//! Item 1705's rooted bounds. Two changes keep a rooted run of the disjunctive rules
//! within its work bound on ontologies whose frontier grew with every hypothesis of a
//! successor: conditional clauses skip unfolding existentials with no positive occurrence,
//! and a context that answers no query ranks the named classes over x by id. Each case
//! runs on one thread with the changes on and with them off, and the taxonomies must
//! agree, or match HermiT 1.4.5's where the old rules cannot finish.

use super::dl_rules::{with_named_total, with_negative_exist_inert};
use super::*;
use std::sync::Arc;

const EX: &str = "http://ex.org/";

fn class(name: &str) -> crate::model::Class {
    crate::model::Class::new(format!("{EX}{name}"))
}

fn axioms(body: &str) -> Vec<crate::model::Axiom> {
    crate::ofn_read::parse(&format!(
        "Prefix(:=<{EX}>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(\n{body}\n)"
    ))
    .unwrap_or_else(|e| panic!("parsing: {e:?}"))
    .axioms
}

/// A two-level covering tree with disjoint siblings, the shape of BFO 1.1's top level.
const TREE: &[(&str, &[&str])] = &[
    ("Entity", &["Occ", "Cont"]),
    ("Cont", &["DC", "IC", "SR"]),
    ("IC", &["ME", "OB", "Site"]),
    ("ME", &["FOP", "Obj", "OA"]),
    ("Occ", &["PE", "STR", "TR"]),
    ("PE", &["Proc", "PB", "PA"]),
    ("DC", &["SDC", "GDC"]),
    ("TR", &["CTR", "STR2"]),
];

fn tree(out: &mut String) {
    for (parent, children) in TREE {
        let cs: Vec<String> = children.iter().map(|c| format!(":{c}")).collect();
        out.push_str(&format!(
            "EquivalentClasses(:{parent} ObjectUnionOf({}))\nDisjointClasses({})\n",
            cs.join(" "),
            cs.join(" ")
        ));
    }
}

/// The leaves of [`TREE`], sorted.
fn leaves() -> Vec<&'static str> {
    let mut v: Vec<&str> = TREE
        .iter()
        .flat_map(|(_, cs)| cs.iter().copied())
        .filter(|c| !TREE.iter().any(|(p, _)| p == c))
        .collect();
    v.sort_unstable();
    v
}

/// The shape of ore_ont_5359: processes defined by a universal over `hp` on their
/// participants, participants that take `pi`, the inverse of `hp`, back to their process,
/// and domains and ranges of both roles, so that every `hp`-successor holds `∃pi.⊤`,
/// which no axiom asserts.
fn participation(n: usize) -> String {
    let mut s = String::from(
        "InverseObjectProperties(:hp :pi)\n\
         ObjectPropertyDomain(:hp :Occ)\nObjectPropertyRange(:hp :Cont)\n\
         ObjectPropertyDomain(:pi :Cont)\nObjectPropertyRange(:pi :Occ)\n",
    );
    tree(&mut s);
    for i in 0..n {
        s.push_str(&format!(
            "EquivalentClasses(:P{i} ObjectIntersectionOf(:Proc ObjectAllValuesFrom(:hp :A{i})))\n\
             SubClassOf(:A{i} :Obj)\nSubClassOf(:A{i} ObjectAllValuesFrom(:pi :P{i}))\n"
        ));
        if i > 0 {
            s.push_str(&format!("SubClassOf(:A{i} :A{})\n", i - 1));
        }
    }
    s.push_str("ClassAssertion(:P0 :a)\n");
    s
}

/// One hypothetical successor, of `∃r.T` with `T` under the covering tree, takes a marker
/// `M_j` from each `K_j`, and each marker is disjoint from two leaves. Under each marker
/// the incomparable named classes made one clause for every cut of the tree that the
/// marker leaves open. From `K_12` on, the markers exclude every leaf, so the successor is
/// unsatisfiable and `K_j ⊑ D_i` for every `i ≤ j`.
fn markers(m: usize) -> String {
    let mut s = String::new();
    tree(&mut s);
    let leaves = leaves();
    s.push_str("SubClassOf(:T :Entity)\n");
    for j in 0..m {
        s.push_str(&format!(
            "SubClassOf(:K{j} ObjectUnionOf(:D{j} ObjectSomeValuesFrom(:r :T)))\n\
             SubClassOf(:K{j} ObjectAllValuesFrom(:r :M{j}))\n\
             DisjointClasses(:M{j} :{})\nDisjointClasses(:M{j} :{})\n\
             SubClassOf(:M{j} ObjectAllValuesFrom(ObjectInverseOf(:r) :G{}))\n",
            leaves[j % leaves.len()],
            leaves[(3 * j + 5) % leaves.len()],
            j % 5
        ));
        if j > 0 {
            s.push_str(&format!("SubClassOf(:K{j} :K{})\n", j - 1));
        }
    }
    s.push_str(&format!("ClassAssertion(:K{} :a)\n", m - 1));
    s
}

struct Run {
    complete: bool,
    rooted_over: bool,
    work: usize,
    taxonomy: Taxonomy,
}

/// One-thread classification with counting and the rooted rules, `new` setting both of
/// item 1705's changes.
fn run(ax: &[crate::model::Axiom], new: bool, work: Option<usize>, expansion: Expansion) -> Run {
    with_named_total(new, || {
        with_negative_exist_inert(new, || {
            let mut k = Classifier::of(ax);
            let out = k
                .classify(&Limits {
                    threads: 1,
                    counting: true,
                    rooted: true,
                    dl_work: work,
                    expansion,
                    ..Limits::default()
                })
                .expect("a classification");
            Run {
                complete: out.complete,
                rooted_over: out.stats.dl_rooted_over,
                work: out.stats.dl_work,
                taxonomy: out.taxonomy,
            }
        })
    })
}

fn same_taxonomy(a: &Run, b: &Run, case: &str) {
    assert_eq!(
        format!("{:?}", a.taxonomy.axioms()),
        format!("{:?}", b.taxonomy.axioms()),
        "{case}: taxonomies differ"
    );
}

#[test]
fn participation_cycles_finish_within_two_thirds_of_the_old_work() {
    let ax = axioms(&participation(8));
    for expansion in [Expansion::Cautious, Expansion::Eager] {
        let case = format!("participation 8 {expansion:?}");
        let old = run(&ax, false, None, expansion);
        assert!(
            old.complete && !old.rooted_over,
            "{case}: the old rules finish"
        );
        let bound = old.work * 2 / 3;
        let new = run(&ax, true, Some(bound), expansion);
        assert!(
            new.complete && !new.rooted_over,
            "{case}: the new rules finish within {bound} of the old {}",
            old.work
        );
        same_taxonomy(&old, &new, &case);
        let old_bounded = run(&ax, false, Some(bound), expansion);
        assert!(
            old_bounded.rooted_over,
            "{case}: the old rules pass {bound}"
        );
        // P_i ⊑ P_{i-1} through ∀hp.A_i ⊑ ∀hp.A_{i-1}
        assert!(
            new.taxonomy.is_subclass(&class("P7"), &class("P0")),
            "{case}"
        );
    }
}

#[test]
fn hypotheses_over_a_covering_tree_finish_with_hermit_s_taxonomy() {
    let ax = axioms(&markers(16));
    for expansion in [Expansion::Cautious, Expansion::Eager] {
        let case = format!("markers 16 {expansion:?}");
        let bound = 131_072;
        let new = run(&ax, true, Some(bound), expansion);
        assert!(
            new.complete && !new.rooted_over,
            "{case}: finishes within {bound}"
        );
        // the old rules pass 33,554,432 on this input
        let old = run(&ax, false, Some(bound), expansion);
        assert!(old.rooted_over, "{case}: the old rules pass {bound}");
        let t = &new.taxonomy;
        for i in 0..=12 {
            assert!(
                t.is_subclass(&class("K12"), &class(&format!("D{i}"))),
                "{case}: K12 ⊑ D{i}"
            );
        }
        assert!(
            t.is_subclass(&class("K15"), &class("D15")),
            "{case}: K15 ⊑ D15"
        );
        assert!(
            !t.is_subclass(&class("K11"), &class("D0")),
            "{case}: K11 ⋢ D0"
        );
        assert!(
            !t.is_subclass(&class("K12"), &class("D13")),
            "{case}: K12 ⋢ D13"
        );
    }
}

/// A hypothetical successor must split on a named disjunction that its order does not
/// make maximal before Pred returns the consequence: `A ⊑ Z ⊔ ∃r.E` is conditional, so
/// `E` reaches the successor as a marker. The variants give `E` a covering by two classes,
/// a covering whose first class is covered again, and a covering by a class and a
/// singleton, and the negative twins drop one consequence.
#[test]
fn a_hypothetical_successor_still_splits_on_every_named_disjunct() {
    let common = "SubClassOf(:A ObjectUnionOf(:Z ObjectSomeValuesFrom(:r :E)))\n\
                  SubClassOf(:Z :G)\nClassAssertion(:A :a)\n";
    let back = |c: &str| format!("SubClassOf(:{c} ObjectAllValuesFrom(ObjectInverseOf(:r) :G))\n");
    let cases: Vec<(&str, String, bool)> = vec![
        (
            "two",
            format!(
                "SubClassOf(:E ObjectUnionOf(:B :C))\n{}{}",
                back("B"),
                back("C")
            ),
            true,
        ),
        (
            "two negative",
            format!("SubClassOf(:E ObjectUnionOf(:B :C))\n{}", back("B")),
            false,
        ),
        (
            "nested",
            format!(
                "SubClassOf(:E ObjectUnionOf(:B :C))\nSubClassOf(:B ObjectUnionOf(:B1 :B2))\n{}{}{}",
                back("B1"),
                back("B2"),
                back("C")
            ),
            true,
        ),
        (
            "nested negative",
            format!(
                "SubClassOf(:E ObjectUnionOf(:B :C))\nSubClassOf(:B ObjectUnionOf(:B1 :B2))\n{}{}",
                back("B1"),
                back("C")
            ),
            false,
        ),
        (
            "nominal",
            format!(
                "SubClassOf(:E ObjectUnionOf(:B ObjectOneOf(:o)))\n{}\
                 ClassAssertion(ObjectAllValuesFrom(ObjectInverseOf(:r) :G) :o)\n",
                back("B")
            ),
            true,
        ),
        (
            "nominal negative",
            format!(
                "SubClassOf(:E ObjectUnionOf(:B ObjectOneOf(:o)))\n{}",
                back("B")
            ),
            false,
        ),
    ];
    for (name, body, holds) in cases {
        let ax = axioms(&format!("{common}{body}"));
        for expansion in [Expansion::Cautious, Expansion::Eager] {
            let case = format!("{name} {expansion:?}");
            let new = run(&ax, true, None, expansion);
            let old = run(&ax, false, None, expansion);
            assert!(new.complete && old.complete, "{case}");
            same_taxonomy(&old, &new, &case);
            assert_eq!(
                new.taxonomy.is_subclass(&class("A"), &class("G")),
                holds,
                "{case}"
            );
        }
    }
}

/// `∃pi.⊤` occurs only negatively through the domain of `pi`, and every `hp`-successor
/// holds it through the inverse link, where it gives the domain without a successor of
/// its own. A positive occurrence of the same restriction still makes the successor, whose
/// range gives its holder a universal's filler back over `hp`.
#[test]
fn an_existential_restriction_without_a_positive_occurrence_keeps_its_consequences() {
    let common = "InverseObjectProperties(:hp :pi)\nObjectPropertyDomain(:pi :Cont)\n\
                  SubClassOf(:Cont ObjectAllValuesFrom(:pi :Back))\n\
                  SubClassOf(:J ObjectUnionOf(:Z ObjectSomeValuesFrom(:hp :W)))\n\
                  SubClassOf(:Z :Back)\nClassAssertion(:J :a)\n";
    let positive = "ObjectPropertyRange(:pi :Occ)\n\
                    SubClassOf(:Occ ObjectAllValuesFrom(:hp :Mark))\n\
                    SubClassOf(:K ObjectUnionOf(:X ObjectSomeValuesFrom(:pi owl:Thing)))\n\
                    SubClassOf(:X :Mark)\nClassAssertion(:K :b)\n";
    for (name, body) in [
        ("negative only", String::new()),
        ("positive", positive.to_string()),
    ] {
        let ax = axioms(&format!("{common}{body}"));
        for expansion in [Expansion::Cautious, Expansion::Eager] {
            let case = format!("{name} {expansion:?}");
            let new = run(&ax, true, None, expansion);
            let old = run(&ax, false, None, expansion);
            assert!(new.complete && old.complete, "{case}");
            same_taxonomy(&old, &new, &case);
            // the successor W is a Cont by the domain of pi, so J is a Back
            assert!(
                new.taxonomy.is_subclass(&class("J"), &class("Back")),
                "{case}"
            );
            if !body.is_empty() {
                // K's pi-successor is an Occ by the range, and its ∀hp.Mark reaches K
                assert!(
                    new.taxonomy.is_subclass(&class("K"), &class("Mark")),
                    "{case}"
                );
            }
        }
    }
}

/// A full unary profile can be witnessed by one domain element. A role, an
/// inequality or a queryable name fixes its subject even with the same profile.
#[test]
fn unary_assertion_retraction_checks_every_occurrence_and_type() {
    let mut ax = axioms(
        "ClassAssertion(:A _:a) ClassAssertion(:B _:a)
        ClassAssertion(:B _:b) ClassAssertion(:A _:b)
        ClassAssertion(:A _:c)
        ClassAssertion(:A _:d) ClassAssertion(:B _:d) DifferentIndividuals(_:d _:c)
        ClassAssertion(:A _:e) ClassAssertion(:B _:e) ObjectPropertyAssertion(:r _:e :i)
        ClassAssertion(:A _:f) ClassAssertion(:B _:f) NegativeObjectPropertyAssertion(:r :i _:f)
        ClassAssertion(:A :j) ClassAssertion(:B :j)",
    );
    for _ in 0..2 {
        let refs: Vec<_> = ax.iter().map(|a| &a.kind).collect();
        let (kept, _) = interchangeable(&refs, 0, &Limits::default()).unwrap();
        let kept = kept.expect("the two rows of b share a representative");
        let omitted: Vec<_> = refs.iter().filter(|r| !kept.contains(r)).collect();
        assert_eq!(omitted.len(), 2);
        for k in omitted {
            assert!(
                matches!(k, AxiomKind::ClassAssertion(_, Individual::Anonymous(a)) if a.label() == "b")
            );
        }
        ax.reverse();
    }
}

/// Equality choices in a finite range retain their own witnesses. Two
/// different IRIs in an enumeration can still denote the same object.
#[test]
fn functional_enumerated_ranges_preserve_aliases_and_distinct_witnesses() {
    let common = "FunctionalObjectProperty(:r)
        ObjectPropertyRange(:r ObjectOneOf(:u :v))
        SubClassOf(:S ObjectHasValue(:r :b)) SubClassOf(:S ObjectHasValue(:r :c))
        SubClassOf(:B ObjectHasValue(:r :b)) DifferentIndividuals(:b :u)
        SubClassOf(:OnlyV ObjectHasValue(:r :v))
        EquivalentClasses(:V ObjectHasValue(:r :v))
        ClassAssertion(:Noise :n)";
    for expansion in [Expansion::Cautious, Expansion::Eager] {
        for (suffix, clash) in [("", false), ("DifferentIndividuals(:b :c)", true)] {
            let out = run(
                &axioms(&format!("{common}\n{suffix}")),
                true,
                Some(524288),
                expansion,
            );
            assert!(out.complete);
            assert_eq!(
                out.taxonomy
                    .is_subclass(&class("S"), &crate::model::Class::nothing()),
                clash
            );
            assert!(out.taxonomy.is_subclass(&class("B"), &class("V")));
        }
    }
}

#[test]
fn a_ground_functional_value_choice_realizes_only_forced_types() {
    let common = "FunctionalObjectProperty(:r)
        ClassAssertion(ObjectUnionOf(ObjectHasValue(:r :a) ObjectHasValue(:r :b)) :g)
        ObjectPropertyAssertion(:r :g :c)
        ClassAssertion(:Marker :b)";
    let c = crate::model::NamedIndividual::new(format!("{EX}c"));
    let marker = class("Marker");
    for (difference, entailed) in [("", false), ("DifferentIndividuals(:a :c)", true)] {
        let ax = axioms(&format!("{common}\n{difference}"));
        for expansion in [Expansion::Cautious, Expansion::Eager] {
            for threads in [1, 4] {
                let case = format!("{difference:?}, {expansion:?}, {threads} workers");
                let mut classifier = Classifier::of(&ax);
                let result = classifier
                    .classify(&Limits {
                        counting: true,
                        rooted: true,
                        threads,
                        expansion,
                        ..Limits::default()
                    })
                    .unwrap();
                assert!(result.complete && result.consistent, "{case}");
                assert_eq!(result.stats.threads, threads, "{case}");
                let realized = classifier.realization().unwrap();
                let (_, types) = realized.types.iter().find(|(i, _)| i == &c).unwrap();
                assert_eq!(types.contains(&marker), entailed, "{case}");
            }
        }
    }
}

#[test]
fn functional_wine_values_fit_the_bound_without_assuming_names_are_distinct() {
    let ax = axioms(
        "FunctionalObjectProperty(:color)
         EquivalentClasses(:Colour ObjectOneOf(:red :white :rose))
         ObjectPropertyRange(:color :Colour)
         DifferentIndividuals(:red :white :rose)
         SubClassOf(:Wine ObjectExactCardinality(1 :color))
         EquivalentClasses(:Red ObjectHasValue(:color :red))
         SubClassOf(:Negative ObjectHasValue(:color :white))
         ClassAssertion(:Noise :n)
         SubClassOf(:Blend0 :Wine)
         SubClassOf(:Blend0 ObjectHasValue(:color :v0))
         DifferentIndividuals(:v0 :white :rose)
         SubClassOf(:Blend1 :Wine)
         SubClassOf(:Blend1 ObjectHasValue(:color :v1))
         DifferentIndividuals(:v1 :white :rose)",
    );
    for expansion in [Expansion::Cautious, Expansion::Eager] {
        let result = run(&ax, true, Some(131_072), expansion);
        assert!(result.complete, "{expansion:?} exceeded the work bound");
        for blend in ["Blend0", "Blend1"] {
            assert!(result.taxonomy.is_subclass(&class(blend), &class("Red")));
        }
        assert!(
            !result
                .taxonomy
                .is_subclass(&class("Negative"), &class("Red"))
        );
        assert!(!result.taxonomy.is_subclass(&class("Red"), &class("Blend0")));
    }
}

/// A query assumption can force two enumerands equal. The equality also rewrites
/// a value on a different property, but only under that assumption.
#[test]
fn a_functional_value_merge_reaches_another_property_only_in_its_query() {
    let body = "FunctionalObjectProperty(:color)
        EquivalentClasses(:Color ObjectOneOf(:red :white))
        ObjectPropertyRange(:color :Color)
        SubClassOf(:Blend ObjectHasValue(:color :red))
        SubClassOf(:Blend ObjectHasValue(:color :white))
        SubClassOf(:Probe ObjectHasValue(:origin :red))
        SubClassOf(:Blend :Probe)
        EquivalentClasses(:Answer ObjectHasValue(:origin :white))
        ClassAssertion(:Probe :sample)";
    for expansion in [Expansion::Cautious, Expansion::Eager] {
        for (difference, clash) in [("", false), ("DifferentIndividuals(:red :white)", true)] {
            let result = run(
                &axioms(&format!("{body}\n{difference}")),
                true,
                Some(524288),
                expansion,
            );
            assert!(result.complete);
            assert!(
                result
                    .taxonomy
                    .is_subclass(&class("Blend"), &class("Answer"))
            );
            assert_eq!(
                result
                    .taxonomy
                    .is_subclass(&class("Blend"), &crate::model::Class::nothing()),
                clash
            );
            assert!(
                !result
                    .taxonomy
                    .is_subclass(&class("Probe"), &class("Answer"))
            );
        }
    }
}

/// [`run`] with item 1705's value cases, the at-most rule's covered edges and the ground
/// atoms that a context's units decide, each forced on or off.
fn run_values(
    ax: &[crate::model::Axiom],
    [cases, cover, truths]: [bool; 3],
    work: Option<usize>,
    expansion: Expansion,
) -> Run {
    super::dl_norm::with_value_cases(cases, || {
        super::dl_rules::with_at_most_cover(cover, || {
            super::dl_rules::with_ground_truths(truths, || run(ax, true, work, expansion))
        })
    })
}

/// A bound that the comparison arms of the value tests finish within.
const VALUES_OLD: usize = 1 << 24;

/// A functional property with an enumerated range below a property with a domain and a
/// range of its own, above a property that is not functional, with universals over it.
const VALUES: &str = "FunctionalObjectProperty(:body)
    SubObjectPropertyOf(:body :descriptor)
    SubObjectPropertyOf(:lightly :body)
    ObjectPropertyDomain(:descriptor :Wine)
    ObjectPropertyRange(:descriptor :Descriptor)
    ObjectPropertyRange(:body :Body)
    ObjectPropertyRange(:lightly ObjectOneOf(:light))
    EquivalentClasses(:Body ObjectOneOf(:full :medium :light))
    DifferentIndividuals(:full :medium :light)
    SubClassOf(:Wine ObjectExactCardinality(1 :body))
    EquivalentClasses(:Full ObjectIntersectionOf(:Wine ObjectHasValue(:body :full)))
    EquivalentClasses(:Light ObjectIntersectionOf(:Wine ObjectHasValue(:body :light)))
    EquivalentClasses(:NotLight ObjectIntersectionOf(:Wine
        ObjectAllValuesFrom(:body ObjectOneOf(:full :medium))))
    SubClassOf(:Hearty ObjectIntersectionOf(:Wine ObjectAllValuesFrom(:body ObjectOneOf(:full))))
    SubClassOf(:Odd ObjectIntersectionOf(:Wine
        ObjectAllValuesFrom(:body ObjectComplementOf(:Body))))
    SubClassOf(:Thin ObjectIntersectionOf(:Wine ObjectSomeValuesFrom(:lightly owl:Thing)))
    EquivalentClasses(:Described ObjectSomeValuesFrom(:descriptor :Descriptor))
    SubClassOf(:Table :Wine)
    ClassAssertion(:Table :w)";

#[test]
fn value_cases_keep_the_taxonomy_under_subroles_domains_and_ranges() {
    let ax = axioms(VALUES);
    let nothing = crate::model::Class::nothing();
    for expansion in [Expansion::Cautious, Expansion::Eager] {
        let case = format!("values {expansion:?}");
        let old = run_values(&ax, [false; 3], Some(VALUES_OLD), expansion);
        assert!(old.complete, "{case}: without the value cases");
        let new = run_values(&ax, [true; 3], Some(old.work / 8), expansion);
        assert!(new.complete && !new.rooted_over, "{case}: within the bound");
        same_taxonomy(&old, &new, &case);
        let below = |a: &str, b: &str| new.taxonomy.is_subclass(&class(a), &class(b));
        assert!(below("Hearty", "Full"), "{case}");
        assert!(below("Full", "NotLight"), "{case}");
        assert!(below("Thin", "Light"), "{case}");
        assert!(
            below("Wine", "Described") && below("Described", "Wine"),
            "{case}"
        );
        assert!(new.taxonomy.is_subclass(&class("Odd"), &nothing), "{case}");
        for class_name in ["Wine", "Table", "NotLight", "Thin"] {
            assert!(!below(class_name, "Full"), "{case}: {class_name}");
            assert!(
                !new.taxonomy.is_subclass(&class(class_name), &nothing),
                "{case}: {class_name}"
            );
        }
    }
}

/// Three functional properties over enumerated ranges, as the wine descriptors have,
/// with values that are told, excluded by a universal, or left open.
fn descriptors() -> String {
    let mut s = String::new();
    for (role, values) in [
        ("body", ["full", "medium", "light"]),
        ("flavor", ["strong", "moderate", "delicate"]),
        ("sugar", ["dry", "offdry", "sweet"]),
    ] {
        let named: Vec<String> = values.iter().map(|v| format!(":{v}")).collect();
        s.push_str(&format!(
            "FunctionalObjectProperty(:{role})\n\
             ObjectPropertyRange(:{role} :R_{role})\n\
             EquivalentClasses(:R_{role} ObjectOneOf({all}))\n\
             DifferentIndividuals({all})\n\
             SubClassOf(:Wine ObjectExactCardinality(1 :{role}))\n",
            all = named.join(" ")
        ));
        for v in values {
            s.push_str(&format!(
                "EquivalentClasses(:Is_{v} ObjectIntersectionOf(:Wine ObjectHasValue(:{role} :{v})))\n"
            ));
        }
    }
    s.push_str(
        "SubClassOf(:Dessert ObjectIntersectionOf(:Wine
            ObjectAllValuesFrom(:sugar ObjectOneOf(:offdry :sweet))
            ObjectAllValuesFrom(:body ObjectOneOf(:full :medium))))
         SubClassOf(:Ice ObjectIntersectionOf(:Dessert ObjectHasValue(:sugar :sweet)
            ObjectAllValuesFrom(:flavor ObjectOneOf(:strong))))
         EquivalentClasses(:NotDry ObjectIntersectionOf(:Wine
            ObjectAllValuesFrom(:sugar ObjectOneOf(:offdry :sweet))))
         SubClassOf(:Plain :Wine)
         ClassAssertion(:Plain :p)",
    );
    s
}

#[test]
fn covered_edges_and_held_truths_change_no_taxonomy_and_save_work() {
    let ax = axioms(&descriptors());
    for expansion in [Expansion::Cautious, Expansion::Eager] {
        let case = format!("descriptors {expansion:?}");
        let all = run_values(&ax, [true, false, false], Some(VALUES_OLD), expansion);
        assert!(all.complete, "{case}: every pair");
        let cover = run_values(&ax, [true, true, false], Some(VALUES_OLD), expansion);
        assert!(cover.complete && !cover.rooted_over, "{case}: covered");
        same_taxonomy(&all, &cover, &case);
        assert!(cover.work < all.work, "{case}: {} {}", cover.work, all.work);
        // the constants' own types as units finish the run within the stock counting bound
        let held = run_values(&ax, [true; 3], Some(262_144), expansion);
        assert!(held.complete && !held.rooted_over, "{case}: held truths");
        same_taxonomy(&all, &held, &case);
        assert!(
            held.work < cover.work,
            "{case}: {} {}",
            held.work,
            cover.work
        );
        let below = |a: &str, b: &str| cover.taxonomy.is_subclass(&class(a), &class(b));
        assert!(
            below("Ice", "Is_sweet") && below("Ice", "Is_strong"),
            "{case}"
        );
        assert!(
            below("Dessert", "NotDry") && below("Is_sweet", "NotDry"),
            "{case}"
        );
        assert!(
            !below("Dessert", "Is_sweet") && !below("Plain", "NotDry"),
            "{case}"
        );
        assert!(
            !below("Ice", "Is_full") && !below("NotDry", "Dessert"),
            "{case}"
        );
    }
}

/// Item 1705, review of `3e2a34597`: the equivalence that enumerates the range holds a
/// maximum that the run does not count, so the run leaves the axiom out and reports it
/// as excluded. The enumeration then decides no subsumption. With a maximum that the
/// run counts, the same axioms entail it.
#[test]
fn an_excluded_enumeration_decides_no_subsumption() {
    let ontology = |most: u32| {
        axioms(&format!(
            "FunctionalObjectProperty(:r)
             ObjectPropertyRange(:r :V)
             EquivalentClasses(:V ObjectOneOf(:a :b) ObjectMaxCardinality({most} :s))
             SubClassOf(:A ObjectMinCardinality(1 :r))
             EquivalentClasses(:B ObjectUnionOf(ObjectHasValue(:r :a) ObjectHasValue(:r :b)))"
        ))
    };
    for expansion in [Expansion::Cautious, Expansion::Eager] {
        for cases in [false, true] {
            let case = format!("{expansion:?}, value cases {cases}");
            let kept = run_values(&ontology(3), [cases; 3], Some(VALUES_OLD), expansion);
            assert!(kept.complete, "{case}");
            assert!(
                kept.taxonomy.is_subclass(&class("A"), &class("B")),
                "{case}: the kept enumeration"
            );
            let excluded = run_values(&ontology(u32::MAX), [cases; 3], Some(VALUES_OLD), expansion);
            assert!(
                !excluded.taxonomy.is_subclass(&class("A"), &class("B")),
                "{case}: the excluded enumeration"
            );
        }
    }
}

#[test]
fn the_projection_requires_a_private_enumerand_and_retained_types() {
    let base = "EquivalentClasses(:C ObjectOneOf(:a :b)) ClassAssertion(:C :a)
        ClassAssertion(:C :b) SubClassOf(:C :Parent) ClassAssertion(:Special :a)";
    let planned = |text: &str| {
        let ax = axioms(text);
        let kinds: Vec<_> = ax.iter().map(|a| &a.kind).collect();
        dl_reduce::plan(&kinds, None, None).is_some_and(|r| r.projection)
    };
    assert!(planned(base));
    for protected in [
        "DifferentIndividuals(:a :b)",
        "SubClassOf(:Other :C)",
        "ClassAssertion(:C :outside)",
        "ClassAssertion(:Other :b)",
    ] {
        assert!(!planned(&format!("{base} {protected}")), "{protected}");
    }
    assert!(!planned(&base.replace("ClassAssertion(:C :b)", "")));
    let mut k = Classifier::of(&axioms(base));
    let classified = k.classify(&Limits::default()).unwrap();
    assert!(classified.complete);
    assert!(
        classified
            .taxonomy
            .is_subclass(&class("C"), &class("Parent"))
    );
    assert!(
        !classified
            .taxonomy
            .is_subclass(&class("C"), &class("Special"))
    );
    let desc = k.describe(&class("Special")).unwrap();
    assert!(
        desc.instances
            .iter()
            .any(|n| n.as_str() == format!("{EX}a"))
    );
    assert!(
        !desc
            .instances
            .iter()
            .any(|n| n.as_str() == format!("{EX}b"))
    );
}

#[test]
fn projection_preserves_datatype_checker_inferences() {
    let ax = axioms(
        "EquivalentClasses(:C ObjectOneOf(:a :b)) ClassAssertion(:C :a) ClassAssertion(:C :b)
         SubClassOf(:D DataSomeValuesFrom(:p <http://www.w3.org/1999/02/22-rdf-syntax-ns#langString>))
         DataPropertyRange(:p <http://www.w3.org/2001/XMLSchema#integer>)",
    );
    let mut k = Classifier::of(&ax);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(out.taxonomy.is_subclass(&class("D"), &Class::nothing()));
    assert!(!k.sat.reduced);
}

#[test]
fn projection_preserves_a_taxonomy_when_saturation_is_cancelled() {
    let ax = axioms(
        "EquivalentClasses(:C ObjectOneOf(:a :b)) ClassAssertion(:C :a) ClassAssertion(:C :b)
         SubClassOf(:C :Parent)",
    );
    let mut k = Classifier::of(&ax);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let arm = stop.clone();
    let limits = Limits {
        partial: true,
        threads: 1,
        cancelled: Some(Arc::new(move || stop.load(Ordering::Relaxed))),
        ..Limits::default()
    };
    let out = admission_test::with_hook(
        move |point| {
            if point == admission_test::Point::SaturationStart {
                arm.store(true, Ordering::Relaxed);
            }
        },
        || k.classify(&limits),
    )
    .unwrap();
    assert!(!out.complete_for_taken);
    assert_eq!(out.consistency, Consistency::Unknown);
    let complete = k.classify(&Limits::default()).unwrap();
    assert!(complete.complete);
    assert!(complete.taxonomy.is_subclass(&class("C"), &class("Parent")));
}

#[test]
fn empty_role_projection_closes_inverses_subroles_and_chains() {
    let base = "Declaration(Class(:C)) Declaration(Class(:D))
        Declaration(ObjectProperty(:r)) Declaration(ObjectProperty(:s))
        Declaration(ObjectProperty(:p)) Declaration(ObjectProperty(:q))
        Declaration(ObjectProperty(:inverse))
        ObjectPropertyDomain(:r ObjectUnionOf(:C :D))
        InverseObjectProperties(:s :inverse) SubObjectPropertyOf(:inverse :r)
        SubObjectPropertyOf(ObjectPropertyChain(:p :q) :s)
        ObjectPropertyAssertion(:p :a :b) SubClassOf(:D ObjectAllValuesFrom(:q :C))";
    for (extra, projected) in [
        ("", true),
        ("ObjectPropertyAssertion(:q :b :c)", false),
        ("ReflexiveObjectProperty(:s)", false),
        ("SubClassOf(:D ObjectSomeValuesFrom(:inverse :C))", false),
        ("ObjectPropertyRange(:p ObjectSomeValuesFrom(:r :D))", false),
    ] {
        let mut ax = axioms(&format!("{base} {extra}"));
        for _ in 0..2 {
            let kinds: Vec<_> = ax.iter().map(|a| &a.kind).collect();
            assert_eq!(
                dl_reduce::plan(&kinds, None, None).is_some_and(|r| r.projection),
                projected,
                "{extra}"
            );
            ax.reverse();
        }
    }
}

/// A favorite member cannot choose B and D together. Every upper taxonomy
/// contains X below E, while the original admits an X belonging to B and D.
/// The locality module must refute that last pair before publishing the lower run.
const FINITE_COVER: &str = "
    EquivalentClasses(:U ObjectUnionOf(:A :B))
    EquivalentClasses(:V ObjectUnionOf(:C :D))
    SubClassOf(:X :U)
    SubClassOf(:X :V)
    SubClassOf(:A :E)
    SubClassOf(:C :E)
    SubClassOf(:Counted ObjectExactCardinality(2 :r :F))
    SubObjectPropertyOf(:s :r)
    SubClassOf(:Counted ObjectSomeValuesFrom(:t :F))
    TransitiveObjectProperty(:t)
    SubClassOf(:F ObjectSomeValuesFrom(:t :G))
    SubClassOf(ObjectSomeValuesFrom(:t :G) :Reach)
    ClassAssertion(:X :i)
";

#[test]
fn qualified_counts_and_named_covers_certify_only_the_exact_lower_taxonomy() {
    let rows = axioms(FINITE_COVER);
    let refs: Vec<_> = rows.iter().map(|a| &a.kind).collect();
    let limits = Limits {
        threads: 1,
        max_memory: Some(16 << 20),
        dl_work: Some(8192),
        ..Limits::default()
    };
    assert!(finite_cover::eligible_for_test(&refs));
    let mut sat = Saturation::new();
    let out = sat.classify(&refs, None, &limits).unwrap();
    assert!(sat.reduced && out.complete && out.consistent);
    assert!(out.stats.dl_work > 0 && out.stats.dl_work <= 8192);
    assert!(out.stats.peak_memory <= limits.max_memory.unwrap());
    assert!(!out.taxonomy.is_subclass(&class("X"), &class("E")));
    assert!(out.taxonomy.is_subclass(&class("Counted"), &class("Reach")));
    let mut direct = Saturation::new();
    let expected = direct
        .classify(
            &refs,
            None,
            &Limits {
                partial: true,
                ..limits.clone()
            },
        )
        .unwrap();
    assert!(expected.complete);
    assert_eq!(out.taxonomy, expected.taxonomy);
    assert_eq!(sat.realization(), direct.realization());

    let mut owned = Classifier::of(&rows);
    let first = owned.classify(&limits).unwrap();
    assert_eq!(first.taxonomy, expected.taxonomy);
    let addition = axioms("SubClassOf(:X :E)");
    owned.add(&addition);
    let saturated = owned.saturate(&limits).unwrap();
    assert!(saturated.consistent);
    assert_eq!(saturated.stats.taxonomy_memory, 0);
    assert!(saturated.stats.taxonomy.is_zero());
    assert!(
        owned
            .describe(&class("X"))
            .unwrap()
            .superclasses
            .contains(&class("E"))
    );
}

#[test]
fn finite_cover_guards_reject_unliftable_roles_and_recursive_definitions() {
    for extra in [
        "FunctionalObjectProperty(:r)",
        "SubObjectPropertyOf(:r :ordinary)",
        "InverseObjectProperties(:r :ordinary)",
        "ClassAssertion(:Other :i)",
        "EquivalentClasses(:A ObjectUnionOf(:U :C))",
        "SubClassOf(:Bad ObjectExactCardinality(2 :r :V))",
    ] {
        let rows = axioms(&format!("{FINITE_COVER}\n{extra}"));
        let refs: Vec<_> = rows.iter().map(|a| &a.kind).collect();
        assert!(!finite_cover::eligible_for_test(&refs), "{extra}");
    }
}

#[test]
fn large_named_covers_try_bounds_before_classifying_each_member() {
    let rows = axioms(&format!(
        "{FINITE_COVER}
         EquivalentClasses(:W ObjectUnionOf(:J :K))
         EquivalentClasses(:Z ObjectUnionOf(:L :M))"
    ));
    let mut refs: Vec<_> = rows.iter().map(|a| &a.kind).collect();
    let padding = axioms("SubClassOf(:Pad :End)");
    refs.resize(16_384, &padding[0].kind);
    assert!(finite_cover::eligible_for_test(&refs));
    let limits = Limits {
        threads: 1,
        bounds: true,
        ..Limits::default()
    };
    let mut sat = Saturation::new();
    let out = sat.classify(&refs, None, &limits).unwrap();
    assert!(out.complete && out.consistent && out.stats.bounds_certified);
    assert!(!out.taxonomy.is_subclass(&class("X"), &class("E")));
    assert!(out.taxonomy.is_subclass(&class("Counted"), &class("Reach")));
}
