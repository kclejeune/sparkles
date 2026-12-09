//! The Horn rules with individuals (roadmap item 692, F24 "The Horn rules with
//! individuals"): the exchange between a context and its individual, singular contexts,
//! R7 over the predecessors of a singular context, R8 over roles that clash through a
//! nominal, universal restrictions on the top property, functional data properties and
//! keys beside the Horn rules, and the conjunction contexts a world creates. Each case
//! gives the entailments and non-entailments written from the semantics, which HermiT
//! agrees with, on one and eight threads.

use sparkles_owl::classify::{Classification, Classifier, Consistency, Limits, Tier};
use sparkles_owl::model::*;
use sparkles_owl::ofn_read;

const EX: &str = "http://ex.org/";

fn c(s: &str) -> Class {
    Class::new(format!("{EX}{s}"))
}

fn axioms(body: &str) -> Vec<Axiom> {
    let doc = ofn_read::parse(&format!(
        "Prefix(:=<{EX}>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nPrefix(xsd:=<http://www.w3.org/2001/XMLSchema#>)\nOntology(\n{body}\n)"
    ))
    .unwrap();
    doc.axioms
}

/// Classifies at one and at eight threads, checks that the answers are the same, and
/// returns one with the axioms left out.
fn run(body: &str) -> (Classification, Vec<sparkles_owl::classify::Excluded>) {
    run_axioms(&axioms(body))
}

fn run_axioms(ax: &[Axiom]) -> (Classification, Vec<sparkles_owl::classify::Excluded>) {
    let mut outs = Vec::new();
    for threads in [1, 8] {
        let mut k = Classifier::of(ax);
        let out = k
            .classify(&Limits {
                threads,
                ..Limits::default()
            })
            .unwrap();
        outs.push((out, k.excluded()));
    }
    let (b, _) = outs.pop().unwrap();
    let (a, ex) = outs.pop().unwrap();
    let pairs = |o: &Classification| -> Vec<(String, String)> {
        let t = &o.taxonomy;
        let cs: Vec<Class> = t.classes().cloned().collect();
        let mut v = Vec::new();
        for x in &cs {
            for y in &cs {
                if t.is_subclass(x, y) {
                    v.push((x.as_str().to_string(), y.as_str().to_string()));
                }
            }
        }
        v.sort();
        v
    };
    assert_eq!(pairs(&a), pairs(&b), "the answer depends on the threads");
    assert_eq!(
        a.consistency, b.consistency,
        "the consistency depends on the threads"
    );
    (a, ex)
}

/// Asserts that the whole ontology is taken by the Horn rules and that each pair is
/// entailed or not.
fn check(body: &str, yes: &[(&str, &str)], no: &[(&str, &str)]) -> Classification {
    let (out, ex) = run(body);
    assert!(ex.is_empty(), "left out: {ex:#?}");
    assert_eq!(out.stats.tier, Tier::Horn, "the Horn rules ran");
    let t = &out.taxonomy;
    for (a, b) in yes {
        assert!(t.is_subclass(&c(a), &c(b)), "{a} ⊑ {b} is entailed");
    }
    for (a, b) in no {
        assert!(!t.is_subclass(&c(a), &c(b)), "{a} ⊑ {b} is not entailed");
    }
    out
}

fn unsat(body: &str, classes: &[&str], sat: &[&str]) -> Classification {
    let (out, ex) = run(body);
    assert!(ex.is_empty(), "left out: {ex:#?}");
    for a in classes {
        assert!(out.taxonomy.is_unsatisfiable(&c(a)), "{a} is unsatisfiable");
    }
    for a in sat {
        assert!(!out.taxonomy.is_unsatisfiable(&c(a)), "{a} is satisfiable");
    }
    out
}

#[test]
fn r7_two_predecessors_of_a_nominal_through_an_inverse_functional_role() {
    // every A has r to a, and so has b, so every A is b
    check(
        "SubClassOf(:A ObjectSomeValuesFrom(:r ObjectOneOf(:a)))
         SubClassOf(:B ObjectSomeValuesFrom(:r ObjectOneOf(:a)))
         InverseFunctionalObjectProperty(:r)
         ClassAssertion(:B :b)
         ClassAssertion(:P :b)",
        &[("A", "B"), ("A", "P")],
        &[("B", "A"), ("P", "A")],
    );
}

#[test]
fn r7_cascades_through_three_singular_contexts() {
    // A and B are b, every C has s to that one element and so has d, so C is d
    check(
        "SubClassOf(:A ObjectSomeValuesFrom(:r ObjectOneOf(:a)))
         SubClassOf(:B ObjectSomeValuesFrom(:r ObjectOneOf(:a)))
         InverseFunctionalObjectProperty(:r)
         ClassAssertion(:B :b)
         SubClassOf(:C ObjectSomeValuesFrom(:s :A))
         SubClassOf(:D ObjectSomeValuesFrom(:s :B))
         InverseFunctionalObjectProperty(:s)
         ClassAssertion(:D :d)
         SubClassOf(:E ObjectSomeValuesFrom(:t :C))
         SubClassOf(:F ObjectSomeValuesFrom(:t :D))
         InverseFunctionalObjectProperty(:t)
         ClassAssertion(:F :f)",
        &[("A", "B"), ("C", "D"), ("E", "F")],
        &[("B", "A"), ("D", "C"), ("F", "E"), ("C", "A")],
    );
}

#[test]
fn r8_two_disjoint_roles_to_one_nominal_from_one_source() {
    unsat(
        "DisjointObjectProperties(:r :s)
         SubClassOf(:A ObjectSomeValuesFrom(:r ObjectOneOf(:a)))
         SubClassOf(:A ObjectSomeValuesFrom(:s ObjectOneOf(:a)))
         SubClassOf(:B ObjectSomeValuesFrom(:r ObjectOneOf(:a)))
         SubClassOf(:C ObjectSomeValuesFrom(:s ObjectOneOf(:a)))",
        &["A"],
        &["B", "C"],
    );
}

#[test]
fn r8_through_a_context_that_derives_the_individual() {
    unsat(
        "DisjointObjectProperties(:r :s)
         SubClassOf(:A ObjectSomeValuesFrom(:r :C))
         SubClassOf(:C ObjectOneOf(:a))
         SubClassOf(:A ObjectSomeValuesFrom(:s ObjectOneOf(:a)))",
        &["A"],
        &["C"],
    );
}

#[test]
fn r8_an_asymmetric_cycle_through_a_nominal_is_inconsistent() {
    let (out, ex) = run("AsymmetricObjectProperty(:r)
         SubClassOf(ObjectOneOf(:a) ObjectSomeValuesFrom(:r :A))
         SubClassOf(:A ObjectSomeValuesFrom(:r ObjectOneOf(:a)))");
    assert!(ex.is_empty(), "left out: {ex:#?}");
    assert_eq!(out.consistency, Consistency::Inconsistent);
}

#[test]
fn a_loop_at_a_nominal_counts_under_a_functional_role() {
    check(
        "EquivalentClasses(:A ObjectOneOf(:a))
         ObjectPropertyAssertion(:r :a :a)
         FunctionalObjectProperty(:r)
         SubClassOf(:A ObjectSomeValuesFrom(:r :B))
         SubClassOf(:A ObjectAllValuesFrom(:s :C))",
        &[("A", "B")],
        &[("B", "A")],
    );
}

#[test]
fn r5_merges_two_nominal_successors_under_a_functional_role() {
    check(
        "SubClassOf(:A ObjectSomeValuesFrom(:r ObjectOneOf(:a)))
         SubClassOf(:A ObjectSomeValuesFrom(:r ObjectOneOf(:b)))
         FunctionalObjectProperty(:r)
         ClassAssertion(:A :x)
         ClassAssertion(:P :a)
         EquivalentClasses(:Q ObjectOneOf(:b))
         SubClassOf(:Z ObjectAllValuesFrom(:s :Y))",
        &[("Q", "P")],
        &[("P", "Q")],
    );
}

#[test]
fn r6_identifies_a_predecessor_with_a_nominal_successor() {
    // every M has r⁻ to n, n has one r-successor, c, so every M is c
    check(
        "ObjectPropertyAssertion(:r :n :c)
         FunctionalObjectProperty(:r)
         SubClassOf(:M ObjectSomeValuesFrom(ObjectInverseOf(:r) ObjectOneOf(:n)))
         ClassAssertion(:P :c)",
        &[("M", "P")],
        &[("P", "M")],
    );
}

#[test]
fn a_universal_on_the_top_property_held_by_a_real_context_holds_everywhere() {
    check(
        "ClassAssertion(:A :a)
         SubClassOf(:A ObjectAllValuesFrom(owl:topObjectProperty :B))
         Declaration(Class(:C))
         SubClassOf(:C :C)",
        &[("C", "B"), ("A", "B")],
        &[("B", "C")],
    );
}

#[test]
fn a_universal_on_the_top_property_held_by_a_class_without_an_instance() {
    // everything is B where D has an instance, so D is B, and C is not
    check(
        "Declaration(NamedIndividual(:a))
         ClassAssertion(:E :a)
         SubClassOf(:D ObjectAllValuesFrom(owl:topObjectProperty :B))
         SubClassOf(:C :C)",
        &[("D", "B")],
        &[("C", "B"), ("E", "B")],
    );
}

#[test]
fn a_functional_data_property_meets_a_universal_in_a_conjunction_context() {
    unsat(
        "SubClassOf(:A ObjectAllValuesFrom(:r :B))
         SubClassOf(:A ObjectSomeValuesFrom(:r :C))
         FunctionalDataProperty(:d)
         SubClassOf(:C DataHasValue(:d \"1\"^^xsd:integer))
         SubClassOf(:B DataHasValue(:d \"2\"^^xsd:integer))
         SubClassOf(:D DataHasValue(:d \"1\"^^xsd:integer))",
        &["A"],
        &["B", "C", "D"],
    );
}

#[test]
fn a_key_merges_two_individuals_beside_the_horn_rules() {
    check(
        "HasKey(:P (:r) ())
         ClassAssertion(:P :a)
         ClassAssertion(:P :b)
         ObjectPropertyAssertion(:r :a :c)
         ObjectPropertyAssertion(:r :b :c)
         ClassAssertion(:A :a)
         EquivalentClasses(:B ObjectOneOf(:b))
         SubClassOf(:X ObjectAllValuesFrom(ObjectInverseOf(:t) :Y))",
        &[("B", "A")],
        &[("A", "B")],
    );
}

#[test]
fn a_horn_class_assertion_reaches_the_rules() {
    check(
        "ClassAssertion(ObjectAllValuesFrom(:r :B) :a)
         ObjectPropertyAssertion(:r :a :b)
         EquivalentClasses(:A ObjectOneOf(:b))",
        &[("A", "B")],
        &[("B", "A")],
    );
}

#[test]
fn a_world_creates_a_conjunction_context_of_its_own() {
    // in A's world A is b, takes ∀s.Y, and its s-successor is C ⊓ Y, whose universal on
    // the inverse gives A Z; B has no s-successor
    check(
        "SubClassOf(:A ObjectSomeValuesFrom(:r ObjectOneOf(:a)))
         InverseFunctionalObjectProperty(:r)
         ClassAssertion(:B :b)
         SubClassOf(:B ObjectSomeValuesFrom(:r ObjectOneOf(:a)))
         SubClassOf(:B ObjectAllValuesFrom(:s :Y))
         SubClassOf(:A ObjectSomeValuesFrom(:s :C))
         SubClassOf(:Y ObjectAllValuesFrom(ObjectInverseOf(:s) :Z))",
        &[("A", "B"), ("A", "Z")],
        &[("B", "Z"), ("C", "Y")],
    );
}

#[test]
fn a_world_runs_r3_on_a_nominal_successor() {
    // D's r-successor is a ⊓ X in D's world, so a is X there, and X's universal on the
    // inverse gives D Z
    check(
        "SubClassOf(:D ObjectSomeValuesFrom(:r ObjectOneOf(:a)))
         SubClassOf(:D ObjectAllValuesFrom(:r :X))
         SubClassOf(:X ObjectAllValuesFrom(ObjectInverseOf(:r) :Z))
         SubClassOf(:E ObjectSomeValuesFrom(:r ObjectOneOf(:a)))",
        &[("D", "Z")],
        &[("E", "Z")],
    );
}

#[test]
fn distinct_predecessors_of_a_nominal_do_not_clash() {
    unsat(
        "DisjointObjectProperties(:r :s)
         SubClassOf(:A ObjectSomeValuesFrom(:r ObjectOneOf(:a)))
         SubClassOf(:B ObjectSomeValuesFrom(:s ObjectOneOf(:a)))
         ClassAssertion(:A :x)
         ClassAssertion(:B :y)",
        &[],
        &["A", "B"],
    );
}

#[test]
fn an_at_least_restriction_above_one_with_nominal_filler_makes_the_class_unsatisfiable() {
    let out = unsat(
        "SubClassOf(:A ObjectMinCardinality(2 :r ObjectOneOf(:a)))
         SubClassOf(:A ObjectAllValuesFrom(:r :B))
         ClassAssertion(:C :c)",
        &["A"],
        &["B", "C"],
    );
    assert_eq!(out.stats.tier, Tier::Horn);
    assert_eq!(out.stats.outside_el.taken, 2);
}

#[test]
fn the_disjunctive_rules_refuse_individuals_when_unrooted_and_take_them_by_default() {
    let body = "SubClassOf(:A ObjectUnionOf(:B :C))
         SubClassOf(:A ObjectAllValuesFrom(:r :D))
         ClassAssertion(:A :a)";
    // without the rooted rules, the union is left out while the Horn rules take the rest
    let ax = axioms(body);
    let mut k = Classifier::of(&ax);
    let out = k
        .classify(&Limits {
            rooted: false,
            ..Limits::default()
        })
        .unwrap();
    let ex = k.excluded();
    assert_eq!(ex.len(), 1, "{ex:#?}");
    assert_eq!(out.stats.tier, Tier::Disjunctive);
    assert_eq!(out.stats.outside_el.taken, 1);
    // by default (roadmap item 823), the rooted run takes both
    let (out, ex) = run(body);
    let rooted = Limits::default().rooted;
    assert_eq!(ex.len(), usize::from(!rooted), "{ex:#?}");
    assert_eq!(out.stats.tier, Tier::Disjunctive);
    assert_eq!(out.stats.outside_el.taken, if rooted { 2 } else { 1 });
}

#[test]
fn a_universal_on_the_inverse_of_the_top_property_is_a_fact_too() {
    // the top property is its own inverse, also when a Horn axiom is the first to name it
    check(
        "ClassAssertion(:A :a)
         SubClassOf(:A ObjectAllValuesFrom(ObjectInverseOf(owl:topObjectProperty) :B))
         SubClassOf(:C :C)",
        &[("C", "B"), ("A", "B")],
        &[("B", "C")],
    );
    let (out, ex) = run(
        "ClassAssertion(ObjectAllValuesFrom(ObjectInverseOf(owl:topObjectProperty) owl:Nothing) :a)",
    );
    assert!(ex.is_empty(), "left out: {ex:#?}");
    assert_eq!(out.consistency, Consistency::Inconsistent);
}

#[test]
fn r7_counts_the_context_itself_through_a_loop_with_a_qualified_filler() {
    // n has r to itself and at most one r-predecessor in B; m is in B with r to n, so m
    // is n
    check(
        "EquivalentClasses(:N ObjectOneOf(:n))
         ObjectPropertyAssertion(:r :n :n)
         SubClassOf(:N ObjectMaxCardinality(1 ObjectInverseOf(:r) :B))
         SubClassOf(:N :B)
         SubClassOf(:M ObjectSomeValuesFrom(:r ObjectOneOf(:n)))
         SubClassOf(:M :B)
         ClassAssertion(:M :m)",
        &[("M", "N"), ("N", "M")],
        &[("B", "M")],
    );
}

// Roadmap item 869: R3 and R5 at a real context send an individual what its successor
// holds, where they made a context for the conjunction that held the individual.

#[test]
fn a_universal_over_an_assertion_reaches_the_individual_without_a_conjunction() {
    // a has r to b and every r-successor of a is in C, so b is in C
    let out = check(
        "ObjectPropertyAssertion(:r :a :b)
         ClassAssertion(ObjectAllValuesFrom(:r :C) :a)
         EquivalentClasses(:Q ObjectOneOf(:b))",
        &[("Q", "C")],
        &[("C", "Q")],
    );
    assert_eq!(out.stats.conjunctions, 0, "b takes C itself");
}

#[test]
fn a_universal_follows_a_transitive_chain_of_assertions_without_conjunctions() {
    // the universal follows the transitive role from a to b and on to d, and each
    // individual in C gives its s-successor M, which a does not
    let out = check(
        "TransitiveObjectProperty(:r)
         ObjectPropertyAssertion(:r :a :b)
         ObjectPropertyAssertion(:r :b :d)
         ObjectPropertyAssertion(:s :d :e)
         ObjectPropertyAssertion(:s :b :f)
         ObjectPropertyAssertion(:s :a :g)
         ClassAssertion(ObjectAllValuesFrom(:r :C) :a)
         SubClassOf(:C ObjectAllValuesFrom(:s :M))
         EquivalentClasses(:Qe ObjectOneOf(:e))
         EquivalentClasses(:Qf ObjectOneOf(:f))
         EquivalentClasses(:Qg ObjectOneOf(:g))",
        &[("Qe", "M"), ("Qf", "M")],
        &[("Qg", "M"), ("M", "Qe")],
    );
    assert_eq!(
        out.stats.conjunctions, 0,
        "each individual takes the fillers itself"
    );
}

#[test]
fn r5_at_a_real_context_merges_into_the_individual_without_a_conjunction() {
    // x has r to a and to b and r is functional, so a and b are one
    let out = check(
        "ObjectPropertyAssertion(:r :x :a)
         ObjectPropertyAssertion(:r :x :b)
         FunctionalObjectProperty(:r)
         ClassAssertion(:P :a)
         ClassAssertion(:S :b)
         EquivalentClasses(:Qa ObjectOneOf(:a))
         EquivalentClasses(:Qb ObjectOneOf(:b))",
        &[("Qa", "Qb"), ("Qb", "Qa"), ("Qa", "S"), ("Qb", "P")],
        &[("P", "Qa"), ("S", "P")],
    );
    assert_eq!(
        out.stats.conjunctions, 0,
        "the two individuals exchange what they hold"
    );
}

#[test]
fn a_real_context_that_is_no_individual_sends_its_universal_to_the_individual() {
    // a's s-successor in D has an instance, whose r-successor is b, so b is in C; E has
    // none that the ontology gives, so its universal says nothing of b
    let out = check(
        "ClassAssertion(ObjectSomeValuesFrom(:s :D) :a)
         SubClassOf(:D ObjectSomeValuesFrom(:r ObjectOneOf(:b)))
         SubClassOf(:D ObjectAllValuesFrom(:r :C))
         SubClassOf(:E ObjectSomeValuesFrom(:r ObjectOneOf(:b)))
         SubClassOf(:E ObjectAllValuesFrom(:r :F))
         SubClassOf(:F ObjectAllValuesFrom(ObjectInverseOf(:r) :Z))
         EquivalentClasses(:Q ObjectOneOf(:b))",
        &[("Q", "C"), ("E", "Z")],
        &[("Q", "F"), ("D", "Z"), ("Q", "Z")],
    );
    // E is not real, so its successor is the conjunction of b and F, and D's is too when
    // its universal comes before the word that it is real
    assert!(
        (1..=2).contains(&out.stats.conjunctions),
        "{} conjunctions",
        out.stats.conjunctions
    );
}

#[test]
fn a_real_context_keeps_the_conjunction_of_a_successor_without_an_individual() {
    // a's r-successor is in B and C, which no individual stands for
    let out = check(
        "ClassAssertion(ObjectSomeValuesFrom(:r :B) :a)
         ClassAssertion(ObjectAllValuesFrom(:r :C) :a)
         SubClassOf(ObjectIntersectionOf(:B :C) :Y)
         SubClassOf(:Y ObjectAllValuesFrom(ObjectInverseOf(:r) :Z))
         EquivalentClasses(:Q ObjectOneOf(:a))",
        &[("Q", "Z")],
        &[("B", "Y"), ("B", "C")],
    );
    assert_eq!(out.stats.conjunctions, 1);
}

#[test]
fn a_universal_over_a_loop_assertion_reaches_the_individual_itself() {
    // a is its own r-successor, so a is in C, which is empty
    let (out, ex) = run("ObjectPropertyAssertion(:r :a :a)
         ClassAssertion(ObjectAllValuesFrom(:r :C) :a)
         SubClassOf(:C owl:Nothing)
         SubClassOf(:D :D)");
    assert!(ex.is_empty(), "left out: {ex:#?}");
    assert_eq!(out.consistency, Consistency::Inconsistent);
    // and a takes what C gives when C is not empty
    let out = check(
        "ObjectPropertyAssertion(:r :a :a)
         ClassAssertion(ObjectAllValuesFrom(:r :C) :a)
         ObjectPropertyAssertion(:s :a :e)
         SubClassOf(:C ObjectAllValuesFrom(:s :M))
         EquivalentClasses(:Qe ObjectOneOf(:e))",
        &[("Qe", "M")],
        &[("M", "Qe")],
    );
    assert_eq!(out.stats.conjunctions, 0);
}

#[test]
fn r5_at_an_individual_that_is_its_own_successor_takes_the_other_successor() {
    // a has r to itself and to b and r is functional, so b is a. a is then in S, which
    // b is asserted in, and S gives a's s-successor e the class M
    let body = "ObjectPropertyAssertion(:r :a :a)
         ObjectPropertyAssertion(:r :a :b)
         FunctionalObjectProperty(:r)
         ClassAssertion(:S :b)
         ObjectPropertyAssertion(:s :a :e)
         SubClassOf(:S ObjectAllValuesFrom(:s :M))
         EquivalentClasses(:Qe ObjectOneOf(:e))";
    // observed through the leaf e alone, a and b make no conjunction
    let out = check(body, &[("Qe", "M")], &[("M", "Qe")]);
    assert_eq!(out.stats.conjunctions, 0);
    // Qa and Qb show that a and b are one. Their contexts take a's successors before a
    // round finds them real, so they keep the conjunctions of R5 and R3, and the count
    // says nothing of a's own context
    check(
        &format!(
            "{body}
         EquivalentClasses(:Qa ObjectOneOf(:a))
         EquivalentClasses(:Qb ObjectOneOf(:b))"
        ),
        &[("Qe", "M"), ("Qa", "Qb"), ("Qb", "Qa"), ("Qa", "S")],
        &[("M", "Qe")],
    );
}

#[test]
fn an_asserted_successor_under_the_domain_of_the_inverse_is_the_individual_itself() {
    // the domain of q is a range of its inverse r, so r(a, b) puts b in C. a links to
    // b's own context, and the run has the contexts of the one that asserts C(b)
    let rest = "InverseObjectProperties(:r :q)
         FunctionalObjectProperty(:r)
         ObjectPropertyAssertion(:r :a :b)
         ObjectPropertyAssertion(:q :b :a)
         ClassAssertion(:P :a)
         EquivalentClasses(:Qb ObjectOneOf(:b))
         EquivalentClasses(:X ObjectSomeValuesFrom(:q :P))";
    let yes = [("Qb", "C"), ("Qb", "X")];
    let no = [("C", "Qb"), ("X", "Qb")];
    let ranged = check(&format!("ObjectPropertyDomain(:q :C)\n{rest}"), &yes, &no);
    let asserted = check(&format!("ClassAssertion(:C :b)\n{rest}"), &yes, &no);
    assert_eq!(ranged.stats.contexts, asserted.stats.contexts);
    assert_eq!(ranged.stats.conjunctions, 0);
}

#[test]
fn successors_by_several_roles_to_one_individual_take_the_universals_of_their_superrole() {
    // a has r1 and r2 to b and r2 to d, both roles under s. Every s-successor of a is
    // in C, and every r1-successor is in D, which nothing makes d
    let out = check(
        "SubObjectPropertyOf(:r1 :s)
         SubObjectPropertyOf(:r2 :s)
         ObjectPropertyAssertion(:r1 :a :b)
         ObjectPropertyAssertion(:r2 :a :b)
         ObjectPropertyAssertion(:r2 :a :d)
         ClassAssertion(ObjectAllValuesFrom(:s :C) :a)
         ClassAssertion(ObjectAllValuesFrom(:r1 :D) :a)
         EquivalentClasses(:Qb ObjectOneOf(:b))
         EquivalentClasses(:Qd ObjectOneOf(:d))",
        &[("Qb", "C"), ("Qb", "D"), ("Qd", "C")],
        &[("Qd", "D"), ("C", "Qb")],
    );
    assert_eq!(out.stats.conjunctions, 0);
}

#[test]
fn r5_at_an_individual_whose_other_successor_holds_it_keeps_what_the_successor_holds() {
    // a has r to itself and to an element of C that is a, and r is functional. Every
    // link of a that R5 counts is a itself or already holds the whole conjunction, so
    // R5 sends a link to no context, and a takes C through the successor that holds it
    check(
        "ObjectPropertyAssertion(:r :a :a)
         ClassAssertion(ObjectSomeValuesFrom(:r ObjectIntersectionOf(ObjectOneOf(:a) :C)) :a)
         FunctionalObjectProperty(:r)
         ObjectPropertyAssertion(:s :a :e)
         SubClassOf(:C ObjectAllValuesFrom(:s :M))
         EquivalentClasses(:Qe ObjectOneOf(:e))",
        &[("Qe", "M")],
        &[("M", "Qe")],
    );
}

#[test]
fn a_link_that_r6_gives_beside_the_asserted_inverse_keeps_what_reads_it() {
    // y bears x by the asserted q, and x inheres in y by the functional p, whose
    // inverse q is. R6 at x identifies its predecessor y with its successor y and gives
    // y a link to x by the inverse of p, which y has by q already. What reads the link
    // by the inverse of p, a universal, a chain and a restriction on it, reads q's
    check(
        "InverseObjectProperties(:p :q)
         FunctionalObjectProperty(:p)
         ObjectPropertyAssertion(:p :x :y)
         ObjectPropertyAssertion(:q :y :x)
         ObjectPropertyAssertion(:t :x :z)
         SubObjectPropertyOf(ObjectPropertyChain(ObjectInverseOf(:p) :t) :u)
         ClassAssertion(ObjectAllValuesFrom(ObjectInverseOf(:p) :F) :y)
         ClassAssertion(:D :z)
         SubClassOf(ObjectSomeValuesFrom(:u :D) :E)
         SubClassOf(ObjectSomeValuesFrom(ObjectInverseOf(:p) :F) :G)
         EquivalentClasses(:Qx ObjectOneOf(:x))
         EquivalentClasses(:Qy ObjectOneOf(:y))",
        &[("Qx", "F"), ("Qy", "E"), ("Qy", "G")],
        &[("Qy", "F"), ("Qx", "E"), ("Qx", "G"), ("F", "Qx")],
    );
}

#[test]
fn a_link_that_r6_gives_beside_the_asserted_inverse_still_clashes() {
    // as above, and the inverse of p is disjoint with s, by which y also links to x
    let (out, _) = run("InverseObjectProperties(:p :q)
         FunctionalObjectProperty(:p)
         ObjectPropertyAssertion(:p :x :y)
         ObjectPropertyAssertion(:q :y :x)
         ObjectPropertyAssertion(:s :y :x)
         DisjointObjectProperties(ObjectInverseOf(:p) :s)
         ClassAssertion(:A :x)");
    assert_eq!(out.consistency, Consistency::Inconsistent);
}

#[test]
fn a_link_that_r6_gives_beside_a_strict_subrole_of_the_inverse_keeps_what_reads_it() {
    // as above with q2 strictly under the inverse of p, so that the link R6 gives y by
    // the inverse of p stands beside y's link by a proper subrole. The universal and the
    // chain on the inverse of p read the link by q2, the functional p at x counts y
    // through it, and w, which also inheres in y, is not x
    check(
        "SubObjectPropertyOf(:q2 ObjectInverseOf(:p))
         FunctionalObjectProperty(:p)
         ObjectPropertyAssertion(:p :x :y)
         ObjectPropertyAssertion(:q2 :y :x)
         ObjectPropertyAssertion(:p :w :y)
         ObjectPropertyAssertion(:t :x :z)
         SubObjectPropertyOf(ObjectPropertyChain(ObjectInverseOf(:p) :t) :u)
         ClassAssertion(ObjectAllValuesFrom(ObjectInverseOf(:p) :F) :y)
         ClassAssertion(:D :z)
         SubClassOf(ObjectSomeValuesFrom(:u :D) :E)
         EquivalentClasses(:Qx ObjectOneOf(:x))
         EquivalentClasses(:Qy ObjectOneOf(:y))
         EquivalentClasses(:Qw ObjectOneOf(:w))",
        &[("Qx", "F"), ("Qw", "F"), ("Qy", "E")],
        &[("Qy", "F"), ("Qx", "E"), ("Qx", "Qw"), ("Qw", "Qx")],
    );
}

#[test]
fn a_link_that_r6_gives_beside_a_strict_subrole_of_the_inverse_still_clashes() {
    let (out, _) = run("SubObjectPropertyOf(:q2 ObjectInverseOf(:p))
         FunctionalObjectProperty(:p)
         ObjectPropertyAssertion(:p :x :y)
         ObjectPropertyAssertion(:q2 :y :x)
         ObjectPropertyAssertion(:s :y :x)
         DisjointObjectProperties(ObjectInverseOf(:p) :s)
         ClassAssertion(:A :x)");
    assert_eq!(out.consistency, Consistency::Inconsistent);
}

#[test]
fn a_covered_successor_preserves_the_classification_of_a_witness() {
    // The inverse roles are equivalent and symmetric. a1 has at most one neighbor,
    // a0, so every C3 instance is a0. Both ends of the asserted link are in its
    // domain C5 and therefore in C4, so a0 is also in C1.
    // On one and eight threads the covered-successor check changes a witness
    // verdict for this fixture. Both paths select the world for C3.
    let fixture = include_str!("../fixtures/horn_individuals/covered_successor_witness.ofn");
    let doc = ofn_read::parse(fixture).unwrap();
    let (out, excluded) = run_axioms(&doc.axioms);
    assert!(excluded.is_empty(), "left out: {excluded:#?}");
    assert_eq!(out.stats.tier, Tier::Horn);
    assert_eq!(out.consistency, Consistency::Consistent);

    let class = |id| Class::new(format!("http://example.org/d#{id}"));
    let neighbor_of_a1 = class("C3");
    let role_domain = class("C5");
    let domain_superclass = class("C4");
    let neighbor_of_c4 = class("C1");
    let t = &out.taxonomy;
    assert!(t.is_subclass(&neighbor_of_a1, &role_domain));
    assert!(t.is_subclass(&neighbor_of_a1, &domain_superclass));
    assert!(t.is_subclass(&neighbor_of_a1, &neighbor_of_c4));
    assert!(t.is_subclass(&role_domain, &domain_superclass));
    assert!(!t.is_subclass(&domain_superclass, &role_domain));
    assert!(!t.is_subclass(&role_domain, &neighbor_of_c4));
}

// Roadmap item 867: at-least restrictions above one beside individuals, unfolded by
// Lemma 2 into fresh, pairwise disjoint fillers.

#[test]
fn at_least_above_one_beside_individuals_satisfiable_cases() {
    // ≥2 r.C and ≥3 r.C beside individuals derive existential and universal consequences
    // without falsely collapsing distinct classes or making them unsatisfiable.
    let out = check(
        "SubClassOf(:A ObjectMinCardinality(2 :r :C))
         SubClassOf(:A ObjectAllValuesFrom(:r :D))
         SubClassOf(:B ObjectMinCardinality(3 :r :C))
         SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:C :D)) :E)
         SubClassOf(ObjectSomeValuesFrom(:r :C) :F)
         ClassAssertion(:A :a)
         EquivalentClasses(:Qa ObjectOneOf(:a))",
        &[
            ("A", "E"),
            ("A", "F"),
            ("B", "F"),
            ("Qa", "A"),
            ("Qa", "E"),
            ("Qa", "F"),
        ],
        &[("A", "B"), ("B", "A"), ("B", "E"), ("C", "D"), ("E", "A")],
    );
    assert_eq!(out.consistency, Consistency::Consistent);

    // ≥2 r.C alongside a nominal successor in C ⊓ D and ≤1 r.D stays consistent because
    // C is not contained in D, so the fresh fillers need not merge with the nominal.
    let out = check(
        "SubClassOf(:A ObjectMinCardinality(2 :r :C))
         SubClassOf(:A ObjectSomeValuesFrom(:r ObjectOneOf(:o)))
         SubClassOf(:A ObjectMaxCardinality(1 :r :D))
         ClassAssertion(:C :o)
         ClassAssertion(:D :o)
         ClassAssertion(:A :a)
         EquivalentClasses(:Qa ObjectOneOf(:a))",
        &[("Qa", "A")],
        &[("A", "Qa"), ("C", "D"), ("D", "C")],
    );
    assert_eq!(out.consistency, Consistency::Consistent);

    // ≥2 r.C beside ≤1 r.D without C ⊑ D stays consistent and satisfiable.
    let out = unsat(
        "SubClassOf(:A ObjectMinCardinality(2 :r :C))
         SubClassOf(:A ObjectMaxCardinality(1 :r :D))
         ClassAssertion(:A :a)",
        &[],
        &["A", "C", "D"],
    );
    assert_eq!(out.consistency, Consistency::Consistent);
}

#[test]
fn at_least_above_one_with_nominal_filler_universal_or_range_is_unsatisfiable() {
    // ≥3 r.{a} makes A unsatisfiable while the ontology stays consistent.
    let out = unsat(
        "SubClassOf(:A ObjectMinCardinality(3 :r ObjectOneOf(:a)))
         ClassAssertion(:C :c)",
        &["A"],
        &["C"],
    );
    assert_eq!(out.consistency, Consistency::Consistent);

    // Real instance of A with ≥2 r.{a} makes the ontology inconsistent.
    let (out, ex) = run("SubClassOf(:A ObjectMinCardinality(2 :r ObjectOneOf(:a)))
         ClassAssertion(:A :x)");
    assert!(ex.is_empty(), "left out: {ex:#?}");
    assert_eq!(out.consistency, Consistency::Inconsistent);

    // ∀r.{a} forces every r-successor of A to be a, clashing with ≥2 r.C.
    let out = unsat(
        "SubClassOf(:A ObjectMinCardinality(2 :r :C))
         SubClassOf(:A ObjectAllValuesFrom(:r ObjectOneOf(:a)))
         ClassAssertion(:D :d)",
        &["A"],
        &["C", "D"],
    );
    assert_eq!(out.consistency, Consistency::Consistent);

    // Self-referential real individual a ∈ A with ≥2 r.C and ∀r.{a} is inconsistent.
    let (out, ex) = run("ClassAssertion(:A :a)
         SubClassOf(:A ObjectMinCardinality(2 :r :C))
         SubClassOf(:A ObjectAllValuesFrom(:r ObjectOneOf(:a)))");
    assert!(ex.is_empty(), "left out: {ex:#?}");
    assert_eq!(out.consistency, Consistency::Inconsistent);

    // Nominal range on r forces all r-successors to be a, making A unsatisfiable.
    let out = unsat(
        "SubClassOf(:A ObjectMinCardinality(2 :r :C))
         ObjectPropertyRange(:r ObjectOneOf(:a))
         ClassAssertion(:D :d)",
        &["A"],
        &["C", "D"],
    );
    assert_eq!(out.consistency, Consistency::Consistent);

    // Dual form: DisjointClasses(:A ≤1 r.C) moves ≤1 r.C to the right as ≥2 r.C.
    let out = unsat(
        "DisjointClasses(:A ObjectMaxCardinality(1 :r :C))
         ObjectPropertyRange(:r ObjectOneOf(:a))
         ClassAssertion(:D :d)",
        &["A"],
        &["C", "D"],
    );
    assert_eq!(out.consistency, Consistency::Consistent);
}

#[test]
fn at_least_above_one_clashes_with_functionality_and_at_most_beside_individuals() {
    // Functional superproperty r forces s-successors to merge.
    let out = unsat(
        "FunctionalObjectProperty(:r)
         SubObjectPropertyOf(:s :r)
         SubClassOf(:A ObjectMinCardinality(2 :s :C))
         SubClassOf(:E ObjectMinCardinality(1 :s :C))
         ClassAssertion(:E :e)",
        &["A"],
        &["C", "E"],
    );
    assert_eq!(out.consistency, Consistency::Consistent);

    // ≥3 s.C with s ⊑ r and ≤1 r.C on a real instance is inconsistent.
    let (out, ex) = run("SubObjectPropertyOf(:s :r)
         SubClassOf(:A ObjectMinCardinality(3 :s :C))
         SubClassOf(:A ObjectMaxCardinality(1 :r :C))
         ClassAssertion(:A :a)");
    assert!(ex.is_empty(), "left out: {ex:#?}");
    assert_eq!(out.consistency, Consistency::Inconsistent);

    // Qualified ≤1 r.D with C ⊑ D merges the disjoint fillers of ≥2 r.C.
    let out = unsat(
        "SubClassOf(:A ObjectMinCardinality(2 :r :C))
         SubClassOf(:A ObjectMaxCardinality(1 :r :D))
         SubClassOf(:C :D)
         ClassAssertion(:E :e)",
        &["A"],
        &["C", "D", "E"],
    );
    assert_eq!(out.consistency, Consistency::Consistent);
}

#[test]
fn at_least_above_one_interacts_with_inverses_subproperties_and_different_individuals() {
    // Every C has s to o and s is inverse functional, so C has at most one instance.
    // R7 at o merges the fresh fillers of ≥2 r.C in A's world.
    let out = unsat(
        "SubClassOf(:A ObjectMinCardinality(2 :r :C))
         SubClassOf(:C ObjectSomeValuesFrom(:s ObjectOneOf(:o)))
         InverseFunctionalObjectProperty(:s)
         ClassAssertion(:D :d)",
        &["A"],
        &["C", "D"],
    );
    assert_eq!(out.consistency, Consistency::Consistent);

    let (out, ex) = run("SubClassOf(:A ObjectMinCardinality(2 :r :C))
         SubClassOf(:C ObjectSomeValuesFrom(:s ObjectOneOf(:o)))
         InverseFunctionalObjectProperty(:s)
         ClassAssertion(:A :a)");
    assert!(ex.is_empty(), "left out: {ex:#?}");
    assert_eq!(out.consistency, Consistency::Inconsistent);

    // InverseObjectProperties with InverseFunctionalObjectProperty makes rinv functional.
    let out = unsat(
        "InverseObjectProperties(:r :rinv)
         InverseFunctionalObjectProperty(:r)
         SubClassOf(:A ObjectMinCardinality(2 :rinv :C))
         ClassAssertion(:B :b)",
        &["A"],
        &["B", "C"],
    );
    assert_eq!(out.consistency, Consistency::Consistent);

    // Inverse universal propagates back to A and its individual a.
    check(
        "InverseObjectProperties(:r :rinv)
         SubClassOf(:A ObjectMinCardinality(2 :r :C))
         SubClassOf(:C ObjectAllValuesFrom(:rinv :D))
         ClassAssertion(:A :a)
         EquivalentClasses(:Qa ObjectOneOf(:a))",
        &[("A", "D"), ("Qa", "A"), ("Qa", "D")],
        &[("D", "A"), ("C", "D")],
    );

    // SubObjectPropertyOf propagates existential consequences from ≥2 r.C to s.
    check(
        "SubObjectPropertyOf(:r :s)
         SubClassOf(:A ObjectMinCardinality(2 :r :C))
         SubClassOf(ObjectSomeValuesFrom(:s :C) :E)
         ClassAssertion(:A :a)
         EquivalentClasses(:Qa ObjectOneOf(:a))",
        &[("A", "E"), ("Qa", "A"), ("Qa", "E")],
        &[("E", "A"), ("C", "E")],
    );

    // DifferentIndividuals beside ≥2 r.C stays consistent.
    let out = unsat(
        "DifferentIndividuals(:a :b)
         ClassAssertion(:A :x)
         SubClassOf(:A ObjectMinCardinality(2 :r :C))
         ObjectPropertyAssertion(:r :x :a)
         ObjectPropertyAssertion(:r :x :b)
         ClassAssertion(:C :a)
         ClassAssertion(:C :b)",
        &[],
        &["A", "C"],
    );
    assert_eq!(out.consistency, Consistency::Consistent);

    // Negative ≥2 r.C (dual ≤1 r.C) with two DifferentIndividuals is inconsistent.
    let (out, ex) = run("DifferentIndividuals(:a :b)
         ObjectPropertyAssertion(:r :x :a)
         ObjectPropertyAssertion(:r :x :b)
         ClassAssertion(:C :a)
         ClassAssertion(:C :b)
         SubClassOf(ObjectMinCardinality(2 :r :C) owl:Nothing)");
    assert!(ex.is_empty(), "left out: {ex:#?}");
    assert_eq!(out.consistency, Consistency::Inconsistent);

    // AsymmetricObjectProperty clashes via R8 when C links back to real individual a.
    let (out, ex) = run("AsymmetricObjectProperty(:r)
         ClassAssertion(:A :a)
         SubClassOf(:A ObjectMinCardinality(2 :r :C))
         SubClassOf(:C ObjectSomeValuesFrom(:r ObjectOneOf(:a)))");
    assert!(ex.is_empty(), "left out: {ex:#?}");
    assert_eq!(out.consistency, Consistency::Inconsistent);
}

#[test]
fn at_least_above_one_beside_individuals_keeps_simple_role_and_bound_guards() {
    // Non-simple role in ≥2 stays left out and reported.
    let (out, ex) = run("TransitiveObjectProperty(:r)
         SubClassOf(:A ObjectMinCardinality(2 :r :C))
         ClassAssertion(:A :a)");
    assert_eq!(ex.len(), 1, "{ex:#?}");
    assert_eq!(out.stats.tier, Tier::Horn);

    // Top object property in ≥2 beside individuals is not simple and stays left out.
    let (out, ex) = run(
        "SubClassOf(:A ObjectMinCardinality(2 owl:topObjectProperty :C))
         ClassAssertion(:A :a)",
    );
    assert_eq!(ex.len(), 1, "{ex:#?}");
    assert_eq!(out.stats.tier, Tier::Horn);

    // The Horn rules take a cardinality of any size with two distinct successors, also
    // when algebraic counting is disabled, and algebraic cardinality takes one above 64
    // whole under default counting (item 603). Both still reject non-simple roles.
    let over_max = axioms(
        "SubClassOf(:A ObjectMinCardinality(65 :r :C))
         ClassAssertion(:A :a)",
    );
    for threads in [1, 8] {
        let mut k = Classifier::of(&over_max);
        let out = k
            .classify(&Limits {
                threads,
                counting: false,
                ..Limits::default()
            })
            .unwrap();
        assert!(k.excluded().is_empty(), "{:#?}", k.excluded());
        assert_eq!(out.stats.tier, Tier::Horn);
        assert_eq!(out.consistency, Consistency::Consistent);
    }
    let (out, ex) = run("SubClassOf(:A ObjectMinCardinality(65 :r :C))
         ClassAssertion(:A :a)");
    assert!(ex.is_empty(), "{ex:#?}");
    assert_eq!(out.stats.tier, Tier::Horn);
    assert_eq!(out.consistency, Consistency::Consistent);

    let (out, ex) = run("TransitiveObjectProperty(:r)
         SubClassOf(:A ObjectMinCardinality(65 :r :C))
         ClassAssertion(:A :a)");
    assert_eq!(ex.len(), 1, "{ex:#?}");
    assert_eq!(out.stats.tier, Tier::Horn);
}

#[test]
fn at_least_above_one_with_keys_self_anonymous_nesting_and_el_datatypes() {
    // HasKey applies only to named individuals, so it equates named instances :c1 and :c2
    // sharing :s-successor :o without falsely collapsing the fresh anonymous fillers of ≥2 r.C.
    let out = check(
        "HasKey(:C (:s) ())
         SubClassOf(:A ObjectMinCardinality(2 :r :C))
         SubClassOf(:C ObjectSomeValuesFrom(:s ObjectOneOf(:o)))
         ClassAssertion(:C :c1)
         ClassAssertion(:C :c2)
         ObjectPropertyAssertion(:s :c1 :o)
         ObjectPropertyAssertion(:s :c2 :o)
         ClassAssertion(:M :c1)
         EquivalentClasses(:Qc1 ObjectOneOf(:c1))
         EquivalentClasses(:Qc2 ObjectOneOf(:c2))",
        &[("Qc1", "Qc2"), ("Qc2", "Qc1"), ("Qc2", "M")],
        &[("A", "C"), ("C", "A")],
    );
    assert_eq!(out.consistency, Consistency::Consistent);
    assert!(!out.taxonomy.is_unsatisfiable(&c("A")));

    // ≥2 r.C alongside ObjectHasSelf(:r) and an anonymous individual derives both
    // self-loop and existential consequences without false unsatisfiability.
    let out = check(
        "SubClassOf(:A ObjectMinCardinality(2 :r :C))
         SubClassOf(:A ObjectHasSelf(:r))
         SubClassOf(ObjectHasSelf(:r) :S)
         SubClassOf(ObjectSomeValuesFrom(:r :C) :E)
         ClassAssertion(:A _:b0)
         ClassAssertion(:D :a)",
        &[("A", "S"), ("A", "E")],
        &[("S", "A"), ("E", "A"), ("A", "C")],
    );
    assert_eq!(out.consistency, Consistency::Consistent);
    assert!(!out.taxonomy.is_unsatisfiable(&c("A")));

    // An irreflexive role beside ObjectHasSelf(:r) and ≥2 r.C on an anonymous individual
    // is inconsistent.
    let (out, ex) = run("IrreflexiveObjectProperty(:r)
         SubClassOf(:A ObjectMinCardinality(2 :r :C))
         SubClassOf(:A ObjectHasSelf(:r))
         ClassAssertion(:A _:b0)");
    assert!(ex.is_empty(), "left out: {ex:#?}");
    assert_eq!(out.consistency, Consistency::Inconsistent);

    // Nested ≥2 r.(≥2 s.C) beside individuals stays satisfiable and propagates consequences.
    let out = check(
        "SubClassOf(:A ObjectMinCardinality(2 :r ObjectMinCardinality(2 :s :C)))
         SubClassOf(ObjectSomeValuesFrom(:s :C) :M)
         SubClassOf(ObjectSomeValuesFrom(:r :M) :E)
         ClassAssertion(:A :a)
         EquivalentClasses(:Qa ObjectOneOf(:a))",
        &[("A", "E"), ("Qa", "A"), ("Qa", "E")],
        &[("E", "A"), ("M", "A"), ("A", "M")],
    );
    assert_eq!(out.consistency, Consistency::Consistent);

    // Nested ≥2 r.(≥2 s.C) with functional s makes A unsatisfiable while keeping C and D satisfiable.
    let out = unsat(
        "FunctionalObjectProperty(:s)
         SubClassOf(:A ObjectMinCardinality(2 :r ObjectMinCardinality(2 :s :C)))
         ClassAssertion(:D :d)",
        &["A"],
        &["C", "D"],
    );
    assert_eq!(out.consistency, Consistency::Consistent);

    // ≥2 r.C where C requires two disjoint OWL 2 EL datatypes on one non-functional data
    // property stays consistent and derives consequences for A and its individual.
    let out = check(
        "SubClassOf(:A ObjectMinCardinality(2 :r :C))
         SubClassOf(:C DataSomeValuesFrom(:d xsd:integer))
         SubClassOf(:C DataSomeValuesFrom(:d xsd:string))
         SubClassOf(ObjectIntersectionOf(DataSomeValuesFrom(:d xsd:integer) DataSomeValuesFrom(:d xsd:string)) :Both)
         SubClassOf(ObjectSomeValuesFrom(:r :Both) :E)
         ClassAssertion(:A :a)
         DataPropertyAssertion(:d :c1 \"1\"^^xsd:integer)
         DataPropertyAssertion(:d :c1 \"s\"^^xsd:string)
         DataPropertyAssertion(:d :c2 \"2\"^^xsd:integer)
         DataPropertyAssertion(:d :c2 \"t\"^^xsd:string)
         EquivalentClasses(:Qa ObjectOneOf(:a))",
        &[("C", "Both"), ("A", "E"), ("Qa", "A"), ("Qa", "E")],
        &[("E", "A"), ("Both", "C")],
    );
    assert_eq!(out.consistency, Consistency::Consistent);
    assert!(!out.taxonomy.is_unsatisfiable(&c("A")));
    assert!(!out.taxonomy.is_unsatisfiable(&c("C")));

    // Making :d functional renders the two disjoint EL datatype existentials unsatisfiable,
    // making :C and :A unsatisfiable and the ontology inconsistent through :a ∈ :A.
    let (out, ex) = run("FunctionalDataProperty(:d)
         SubClassOf(:A ObjectMinCardinality(2 :r :C))
         SubClassOf(:C DataSomeValuesFrom(:d xsd:integer))
         SubClassOf(:C DataSomeValuesFrom(:d xsd:string))
         ClassAssertion(:A :a)");
    assert!(ex.is_empty(), "left out: {ex:#?}");
    assert_eq!(out.consistency, Consistency::Inconsistent);
}

#[test]
fn at_least_above_one_with_non_horn_finite_data_cover_stays_sound() {
    // O_KILLER: consistent under OWL 2 Direct Semantics (y1, y2, y3 form a 3-cycle of
    // r-successors with d in {1, 2, 3}), whereas its Lemma 2 unfolding would be
    // unsatisfiable under full case analysis over DataOneOf(1, 2, 3). The Horn tier
    // unfolds ≥2 r.C (deriving :A ⊑ :E, which ABox assertions alone cannot entail) while
    // never splitting data covers, so it stays sound (consistent) and reports the exact
    // finite-cover diagnostic as used in part.
    const COVER_REASON: &str =
        "a case analysis over data values, which the Horn tier does not make";
    let (out, ex) = run(
        "SubClassOf(:A ObjectMinCardinality(2 :r :C))
         SubClassOf(ObjectSomeValuesFrom(:r :C) :E)
         SubClassOf(:A ObjectMaxCardinality(1 :r DataHasValue(:d \"1\"^^xsd:integer)))
         SubClassOf(:A ObjectMaxCardinality(1 :r DataHasValue(:d \"2\"^^xsd:integer)))
         SubClassOf(:A ObjectMaxCardinality(1 :r DataHasValue(:d \"3\"^^xsd:integer)))
         SubClassOf(:C DataAllValuesFrom(:d DataOneOf(\"1\"^^xsd:integer \"2\"^^xsd:integer \"3\"^^xsd:integer)))
         SubClassOf(:C DataSomeValuesFrom(:d xsd:integer))
         FunctionalDataProperty(:d)
         ClassAssertion(:A :x1) ClassAssertion(:A :x2) ClassAssertion(:A :x3)
         ObjectPropertyAssertion(:r :x1 :y1) ObjectPropertyAssertion(:r :x1 :y2)
         ObjectPropertyAssertion(:r :x2 :y2) ObjectPropertyAssertion(:r :x2 :y3)
         ObjectPropertyAssertion(:r :x3 :y3) ObjectPropertyAssertion(:r :x3 :y1)
         ClassAssertion(:C :y1) ClassAssertion(:C :y2) ClassAssertion(:C :y3)
         DataPropertyAssertion(:d :y1 \"1\"^^xsd:integer)
         DataPropertyAssertion(:d :y2 \"2\"^^xsd:integer)
         DataPropertyAssertion(:d :y3 \"3\"^^xsd:integer)
         ClassAssertion(ObjectMaxCardinality(0 :r DataHasValue(:d \"3\"^^xsd:integer)) :x1)
         ClassAssertion(ObjectMaxCardinality(0 :r DataHasValue(:d \"1\"^^xsd:integer)) :x2)
         ClassAssertion(ObjectMaxCardinality(0 :r DataHasValue(:d \"2\"^^xsd:integer)) :x3)",
    );
    assert!(
        !ex.is_empty()
            && ex
                .iter()
                .all(|e| matches!(e.gap, sparkles_owl::classify::Gap::Partial(COVER_REASON))),
        "expected only finite-cover partial reports, got: {ex:#?}"
    );
    assert!(
        ex.iter().any(|e| matches!(
            &e.axiom,
            AxiomKind::SubClassOf(_, ClassExpression::DataAllValuesFrom(..))
        )),
        "expected the DataAllValuesFrom finite-cover axiom in partial reports, got: {ex:#?}"
    );
    assert!(
        !ex.iter().any(|e| matches!(
            &e.axiom,
            AxiomKind::SubClassOf(_, ClassExpression::ObjectMinCardinality(2, _, _))
        )),
        "expected ObjectMinCardinality(2 :r :C) to be accepted, got: {ex:#?}"
    );
    assert!(out.consistent);
    assert_eq!(out.consistency, Consistency::Unknown);
    assert!(out.taxonomy.is_subclass(&c("A"), &c("E")));
    assert!(!out.taxonomy.is_subclass(&c("E"), &c("A")));
    assert!(!out.taxonomy.is_unsatisfiable(&c("A")));
    assert!(!out.taxonomy.is_unsatisfiable(&c("C")));
    assert!(!out.taxonomy.is_unsatisfiable(&c("E")));
    assert!(!out.complete);
}

#[test]
fn incremental_add_and_remove_of_at_least_above_one_beside_individuals() {
    let base = axioms(
        "ClassAssertion(:D :d)
         ObjectPropertyRange(:r ObjectOneOf(:a))
         SubClassOf(:A :B)
         SubClassOf(:C :D)",
    );
    let more = axioms("SubClassOf(:A ObjectMinCardinality(2 :r :C))");
    let mut fresh = Classifier::of(&base);
    let fresh_out = fresh.classify(&Limits::default()).unwrap();
    assert!(
        fresh.excluded().is_empty(),
        "left out: {:#?}",
        fresh.excluded()
    );

    let mut k = Classifier::of(&base);
    let out = k.classify(&Limits::default()).unwrap();
    assert_eq!(out.consistency, Consistency::Consistent);
    assert!(!out.taxonomy.is_unsatisfiable(&c("A")));
    assert!(out.taxonomy.is_subclass(&c("A"), &c("B")));

    k.add(&more);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(k.excluded().is_empty(), "left out: {:#?}", k.excluded());
    assert!(out.taxonomy.is_unsatisfiable(&c("A")));
    assert!(!out.taxonomy.is_unsatisfiable(&c("C")));

    k.remove(&more);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(k.excluded().is_empty(), "left out: {:#?}", k.excluded());
    assert_eq!(out.consistency, fresh_out.consistency);
    assert!(!out.taxonomy.is_unsatisfiable(&c("A")));
    assert!(out.taxonomy.is_subclass(&c("A"), &c("B")));
    let pairs = |o: &Classification| -> Vec<(String, String)> {
        let t = &o.taxonomy;
        let cs: Vec<Class> = t.classes().cloned().collect();
        let mut v = Vec::new();
        for x in &cs {
            for y in &cs {
                if t.is_subclass(x, y) {
                    v.push((x.as_str().to_string(), y.as_str().to_string()));
                }
            }
        }
        v.sort();
        v
    };
    assert_eq!(pairs(&out), pairs(&fresh_out));
}

// Roadmap item 1025: a link carries the realness of its source only when an at-most
// restriction of the index counts a predecessor linked by its role, and the rule of an
// existential restriction tells an individual or owl:Thing nothing it has known since its
// initialization. R7 must still pair every real predecessor that a restriction counts.

#[test]
fn r7_pairs_a_predecessor_linked_by_a_counted_and_an_uncounted_role() {
    // A reaches a by q, which no restriction counts, and by the inverse functional r
    check(
        "SubClassOf(:A ObjectSomeValuesFrom(:q ObjectOneOf(:a)))
         SubClassOf(:A ObjectSomeValuesFrom(:r ObjectOneOf(:a)))
         SubClassOf(:B ObjectSomeValuesFrom(:r ObjectOneOf(:a)))
         SubObjectPropertyOf(ObjectInverseOf(:q) :t)
         InverseFunctionalObjectProperty(:r)
         ClassAssertion(:B :b)
         ClassAssertion(:P :b)",
        &[("A", "B"), ("A", "P")],
        &[("B", "A"), ("P", "A")],
    );
}

#[test]
fn r7_pairs_a_predecessor_linked_by_a_subrole_of_a_counted_role() {
    // p is under the inverse functional r, so every A is b
    check(
        "SubClassOf(:A ObjectSomeValuesFrom(:p ObjectOneOf(:a)))
         SubObjectPropertyOf(:p :r)
         SubClassOf(:B ObjectSomeValuesFrom(:r ObjectOneOf(:a)))
         InverseFunctionalObjectProperty(:r)
         ClassAssertion(:B :b)
         ClassAssertion(:P :b)",
        &[("A", "B"), ("A", "P")],
        &[("B", "A"), ("P", "A")],
    );
}

#[test]
fn r7_pairs_a_predecessor_whose_link_reaches_the_individual_through_a_context() {
    // A's link goes to C, which is a, so the context of C gives a the link
    check(
        "SubClassOf(:A ObjectSomeValuesFrom(:r :C))
         SubClassOf(:C ObjectOneOf(:a))
         SubClassOf(:B ObjectSomeValuesFrom(:r ObjectOneOf(:a)))
         InverseFunctionalObjectProperty(:r)
         ClassAssertion(:B :b)
         ClassAssertion(:P :b)",
        &[("A", "B"), ("A", "P")],
        &[("B", "A"), ("C", "A"), ("P", "A")],
    );
}

#[test]
fn r7_pairs_the_predecessors_of_an_at_most_restriction_that_comes_last() {
    // a is Q only once b's link reaches it, and only then counts its predecessors
    check(
        "SubClassOf(:A ObjectSomeValuesFrom(:r ObjectOneOf(:a)))
         SubClassOf(:B ObjectSomeValuesFrom(:r ObjectOneOf(:a)))
         ClassAssertion(:B :b)
         ClassAssertion(:P :b)
         SubClassOf(ObjectSomeValuesFrom(ObjectInverseOf(:r) :B) :Q)
         SubClassOf(:Q ObjectMaxCardinality(1 ObjectInverseOf(:r)))",
        &[("A", "B"), ("A", "P")],
        &[("B", "A"), ("A", "Q"), ("P", "A")],
    );
}

#[test]
fn a_predecessor_that_holds_the_filler_late_is_singular_and_counts_its_own_predecessors() {
    // A holds F through a chain, is b by the qualified restriction of a, and then
    // counts its own predecessors by s, of which d is one through b
    check(
        "SubClassOf(ObjectOneOf(:a) ObjectMaxCardinality(1 ObjectInverseOf(:r) :F))
         SubClassOf(:A ObjectSomeValuesFrom(:r ObjectOneOf(:a)))
         SubClassOf(:A :G)
         SubClassOf(:G :H)
         SubClassOf(:H :F)
         SubClassOf(:B ObjectSomeValuesFrom(:r ObjectOneOf(:a)))
         ClassAssertion(:B :b)
         ClassAssertion(:F :b)
         ClassAssertion(:P :b)
         SubClassOf(:A ObjectMaxCardinality(1 ObjectInverseOf(:s)))
         SubClassOf(:C ObjectSomeValuesFrom(:s :A))
         ObjectPropertyAssertion(:s :d :b)
         ClassAssertion(:D :d)",
        &[("A", "B"), ("A", "P"), ("C", "D")],
        &[("B", "A"), ("C", "A"), ("D", "C")],
    );
}

#[test]
fn r7_reads_the_realness_of_the_source_of_a_composed_link_that_an_at_most_restriction_counts() {
    // b reaches a by the chain p ∘ q ⊑ t⁻, so a has b as a t-successor, and t is under s
    // through the top property. The composed link carries no realness of b, which a
    // reads only from b's direct link by u, a role that no at-most restriction counts.
    // With c a k-successor of a by the same s, ≤1 s at a makes b and c the same, which
    // their difference contradicts.
    let (out, ex) = run("SubObjectPropertyOf(owl:topObjectProperty :s)
         SubObjectPropertyOf(ObjectPropertyChain(:p :q) ObjectInverseOf(:t))
         SubClassOf(ObjectOneOf(:a) ObjectMaxCardinality(1 :s))
         ObjectPropertyAssertion(:p :b :x)
         ObjectPropertyAssertion(:q :x :a)
         ObjectPropertyAssertion(:u :b :a)
         SubClassOf(ObjectOneOf(:c) ObjectSomeValuesFrom(ObjectInverseOf(:k) ObjectOneOf(:a)))
         DifferentIndividuals(:b :c)
         DisjointObjectProperties(:l :m)
         SubObjectPropertyOf(:unused :l)
         SubObjectPropertyOf(:unused :m)");
    assert!(ex.is_empty(), "left out: {ex:#?}");
    assert_eq!(out.stats.tier, Tier::Horn, "the Horn rules ran");
    assert_eq!(out.consistency, Consistency::Inconsistent);
}

#[test]
fn top_at_most_from_index_drives_r5_r6_r7_and_loops() {
    // FunctionalObjectProperty(:f) and qualified owl:Thing ⊑ ≤1 :q.:F are lifted to
    // HornIx::top_atmost. Verify R5 (merging two :f-successors), R6 (identifying a
    // predecessor with a loop over :f), qualified R6/R7 with late filler :F, and R7 on
    // a singular context.
    check(
        "FunctionalObjectProperty(:f)
         SubClassOf(:A ObjectSomeValuesFrom(:f :B))
         SubClassOf(:A ObjectSomeValuesFrom(:f :C))
         SubClassOf(ObjectIntersectionOf(:B :C) :BC)
         SubClassOf(ObjectSomeValuesFrom(:f :BC) :HitR5)
         SubClassOf(:LoopCtx ObjectHasSelf(:f))
         SubClassOf(:LoopCtx :LoopMark)
         SubClassOf(:Pred ObjectSomeValuesFrom(ObjectInverseOf(:f) :LoopCtx))
         SubClassOf(owl:Thing ObjectMaxCardinality(1 ObjectInverseOf(:q) :F))
         SubClassOf(:P1 ObjectSomeValuesFrom(:q ObjectOneOf(:a)))
         SubClassOf(:P1 :Mid)
         SubClassOf(:Mid :F)
         SubClassOf(:P2 ObjectSomeValuesFrom(:q ObjectOneOf(:a)))
         ClassAssertion(:P2 :b)
         ClassAssertion(:F :b)
         ClassAssertion(:Target :b)",
        &[
            ("A", "HitR5"),
            ("Pred", "LoopMark"),
            ("P1", "P2"),
            ("P1", "Target"),
        ],
        &[("B", "C"), ("P2", "P1"), ("Target", "P1")],
    );
}

#[test]
fn range_inverse_dedup_reuses_equivalent_domain_and_respects_extra_ranges() {
    // :p and :q are inverses, :q has domain :D, and :p has both range :D (already
    // covered by :q's domain) and range :E (new superconcept on the reused Exist(:q, ⊤)).
    // A strict subrole :p_sub ⊑ :p with range :D is covered, while range :SubOnly on
    // :p_sub must apply only to :p_sub and not to :p.
    check(
        "InverseObjectProperties(:p :q)
         SubObjectPropertyOf(:p_sub :p)
         ObjectPropertyDomain(:q :D)
         ObjectPropertyRange(:p :D)
         ObjectPropertyRange(:p :E)
         ObjectPropertyRange(:p_sub :D)
         ObjectPropertyRange(:p_sub :SubOnly)
         ObjectPropertyAssertion(:p :x :y)
         ObjectPropertyAssertion(:q :y :x)
         ObjectPropertyAssertion(:p_sub :u :v)
         SubClassOf(:HasQ ObjectSomeValuesFrom(:q owl:Thing))
         SubClassOf(:YProbe ObjectOneOf(:y))
         SubClassOf(:VProbe ObjectOneOf(:v))",
        &[
            ("YProbe", "D"),
            ("YProbe", "E"),
            ("HasQ", "D"),
            ("HasQ", "E"),
            ("VProbe", "D"),
            ("VProbe", "E"),
            ("VProbe", "SubOnly"),
        ],
        &[("YProbe", "SubOnly"), ("HasQ", "SubOnly")],
    );
}

#[test]
fn direct_negative_existential_via_forall_propagates_through_links_and_loops() {
    // ∃:r.:F ⊑ :G is rewritten to :F ⊑ ∀:ri.∃:r.:F with direct b.exist dropped (level 7).
    // Verify propagation across property assertions, class existentials, and self-loops.
    check(
        "InverseObjectProperties(:r :ri)
         SubClassOf(ObjectSomeValuesFrom(:r :F) :G)
         ObjectPropertyAssertion(:r :a :b)
         ClassAssertion(:F :b)
         SubClassOf(:AProbe ObjectOneOf(:a))
         SubClassOf(:X ObjectSomeValuesFrom(:r :Y))
         SubClassOf(:Y :F)
         SubClassOf(:LoopS ObjectHasSelf(:r))
         SubClassOf(:LoopS :F)
         SubClassOf(:NoF ObjectSomeValuesFrom(:r :Other))",
        &[("AProbe", "G"), ("X", "G"), ("LoopS", "G")],
        &[("NoF", "G"), ("Y", "G")],
    );
}

#[test]
fn r3_nominal_fast_path_handles_r4_covered_uncovered_multi_flush_and_nominal_filler() {
    // Case 1: paired inverse assertions (:r(:a,:b) and :ri(:b,:a)) so R4 covers ∀:r.:C1.
    // Case 2: unpaired assertion (:r(:a,:b2) with no :ri(:b2,:a)) so R3 must still send.
    // Case 3: second universal ∀:r.:C2 derived in a later chain reaches both :b and :b2.
    check(
        "InverseObjectProperties(:r :ri)
         SubClassOf(:A1 ObjectAllValuesFrom(:r :C1))
         SubClassOf(:A1 :A2)
         SubClassOf(:A2 ObjectAllValuesFrom(:r :C2))
         ObjectPropertyAssertion(:r :a :b)
         ObjectPropertyAssertion(:ri :b :a)
         ObjectPropertyAssertion(:r :a :b2)
         ClassAssertion(:A1 :a)
         SubClassOf(:BProbe ObjectOneOf(:b))
         SubClassOf(:B2Probe ObjectOneOf(:b2))
         SubClassOf(:OtherProbe ObjectOneOf(:other))",
        &[
            ("BProbe", "C1"),
            ("BProbe", "C2"),
            ("B2Probe", "C1"),
            ("B2Probe", "C2"),
        ],
        &[("OtherProbe", "C1"), ("OtherProbe", "C2")],
    );
    // Case 4: universal with a nominal filler must still identify the two nominals
    // (contradicting DifferentIndividuals).
    let (out, ex) = run("InverseObjectProperties(:r :ri)
         SubClassOf(:A ObjectAllValuesFrom(:r ObjectOneOf(:c)))
         ObjectPropertyAssertion(:r :a :b)
         ObjectPropertyAssertion(:ri :b :a)
         ClassAssertion(:A :a)
         DifferentIndividuals(:b :c)");
    assert!(ex.is_empty(), "left out: {ex:#?}");
    assert_eq!(out.stats.tier, Tier::Horn, "the Horn rules ran");
    assert_eq!(out.consistency, Consistency::Inconsistent);
}

/// The Horn rules unfold `≥n r.C` with two distinct successors for every n ≥ 2, since no
/// Horn axiom tells two distinct successors from more: a positive at-most restriction is
/// of one at most, and a minimum above one does not occur in a negative position. Each
/// case gives what the semantics entails, and every n gives the answer of n = 2, also
/// above 64, which the unfolding into n successors left out.
#[test]
fn at_least_of_any_size_answers_as_at_least_two() {
    /// The axioms beside `A ⊑ ≥n r.C`, the classes that are empty and the entailed pairs.
    type Case = (
        &'static str,
        &'static [&'static str],
        &'static [(&'static str, &'static str)],
    );
    let cases: &[Case] = &[
        (
            "SubClassOf(ObjectSomeValuesFrom(:r :C) :D)
             ClassAssertion(:A :a)",
            &[],
            &[("A", "D")],
        ),
        ("SubClassOf(:A ObjectMaxCardinality(1 :r))", &["A"], &[]),
        (
            "SubObjectPropertyOf(:r :s)
             FunctionalObjectProperty(:s)
             ClassAssertion(:B :b)",
            &["A"],
            &[],
        ),
        (
            "SubClassOf(:A ObjectMaxCardinality(1 :r :E))
             SubClassOf(:E :F)",
            &[],
            &[],
        ),
        (
            "SubClassOf(:A ObjectMaxCardinality(1 :r :E))
             SubClassOf(:C :E)",
            &["A"],
            &[],
        ),
        (
            "InverseObjectProperties(:r :q)
             SubClassOf(:C ObjectAllValuesFrom(:q :G))
             SubClassOf(:G ObjectMaxCardinality(1 :r :C))",
            &["A"],
            &[],
        ),
        (
            "SubClassOf(:C ObjectOneOf(:o))
             ClassAssertion(:B :o)",
            &["A"],
            &[],
        ),
    ];
    let names = ["A", "B", "C", "D", "E", "F", "G"];
    for (beside, empty, pairs) in cases {
        let mut first: Option<Vec<(String, String)>> = None;
        for n in [2u32, 3, 7, 64, 65, 300, 4_000_000] {
            let ax = axioms(&format!(
                "SubClassOf(:A ObjectMinCardinality({n} :r :C))\n{beside}"
            ));
            let mut seen = Vec::new();
            for threads in [1, 8] {
                let mut k = Classifier::of(&ax);
                let out = k
                    .classify(&Limits {
                        threads,
                        counting: false,
                        ..Limits::default()
                    })
                    .unwrap();
                assert!(
                    k.excluded().is_empty(),
                    "n={n} {beside}: {:#?}",
                    k.excluded()
                );
                assert_eq!(out.stats.tier, Tier::Horn, "n={n} {beside}");
                assert_eq!(out.consistency, Consistency::Consistent, "n={n} {beside}");
                let t = &out.taxonomy;
                for a in names {
                    assert_eq!(
                        t.is_unsatisfiable(&c(a)),
                        empty.contains(&a),
                        "n={n} {beside}: {a}"
                    );
                }
                for (a, b) in *pairs {
                    assert!(t.is_subclass(&c(a), &c(b)), "n={n} {beside}: {a} ⊑ {b}");
                }
                let mut got = Vec::new();
                for x in names {
                    for y in names {
                        if t.is_subclass(&c(x), &c(y)) {
                            got.push((x.to_string(), y.to_string()));
                        }
                    }
                }
                seen.push(got);
            }
            assert_eq!(seen[0], seen[1], "n={n} {beside}: one and eight threads");
            match &first {
                None => first = seen.pop(),
                Some(want) => assert_eq!(&seen[0], want, "n={n} {beside}"),
            }
        }
    }
}
