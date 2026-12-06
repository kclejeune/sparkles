//! Targeted, randomized differential, memory/cancellation, and directional speedup tests
//! for differential additive EL+ saturation (`diff_el`).

use super::*;
use crate::model::{
    Axiom, AxiomKind, Class, ClassExpression, Entity, Individual, NamedIndividual, ObjectProperty,
    ObjectPropertyExpression, SubObjectPropertyExpression,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

const P: &str = "urn:diff-el:";

fn cls(name: &str) -> Class {
    Class::new(format!("{P}{name}"))
}

fn ce(name: &str) -> ClassExpression {
    ClassExpression::Class(cls(name))
}

fn prop(name: &str) -> ObjectPropertyExpression {
    ObjectProperty::new(format!("{P}{name}")).into()
}

fn ind(name: &str) -> Individual {
    Individual::Named(NamedIndividual::new(format!("{P}{name}")))
}

fn nom(name: &str) -> ClassExpression {
    ClassExpression::ObjectOneOf([ind(name)].into())
}

fn some(r: &str, f: ClassExpression) -> ClassExpression {
    ClassExpression::some(prop(r), f)
}

fn and(cs: impl IntoIterator<Item = ClassExpression>) -> ClassExpression {
    ClassExpression::ObjectIntersectionOf(cs.into_iter().collect())
}

fn has_self(r: &str) -> ClassExpression {
    ClassExpression::ObjectHasSelf(prop(r))
}

fn ax(kind: AxiomKind) -> Axiom {
    Axiom::new(kind)
}

fn sub(a: ClassExpression, b: ClassExpression) -> Axiom {
    ax(AxiomKind::SubClassOf(a, b))
}

fn eq(cs: impl IntoIterator<Item = ClassExpression>) -> Axiom {
    ax(AxiomKind::EquivalentClasses(cs.into_iter().collect()))
}

fn disj(cs: impl IntoIterator<Item = ClassExpression>) -> Axiom {
    ax(AxiomKind::DisjointClasses(cs.into_iter().collect()))
}

fn sub_prop(r: &str, s: &str) -> Axiom {
    ax(AxiomKind::SubObjectPropertyOf(
        SubObjectPropertyExpression::Expression(prop(r)),
        prop(s),
    ))
}

fn chain(rs: &[&str], t: &str) -> Axiom {
    ax(AxiomKind::SubObjectPropertyOf(
        SubObjectPropertyExpression::Chain(rs.iter().map(|r| prop(r)).collect()),
        prop(t),
    ))
}

fn trans(r: &str) -> Axiom {
    ax(AxiomKind::TransitiveObjectProperty(prop(r)))
}

fn refl(r: &str) -> Axiom {
    ax(AxiomKind::ReflexiveObjectProperty(prop(r)))
}

fn range(r: &str, c: ClassExpression) -> Axiom {
    ax(AxiomKind::ObjectPropertyRange(prop(r), c))
}

fn ca(c: ClassExpression, i: &str) -> Axiom {
    ax(AxiomKind::ClassAssertion(c, ind(i)))
}

fn opa(r: &str, a: &str, b: &str) -> Axiom {
    ax(AxiomKind::ObjectPropertyAssertion(prop(r), ind(a), ind(b)))
}

fn has_key(c: ClassExpression, rs: &[&str]) -> Axiom {
    ax(AxiomKind::HasKey(
        c,
        rs.iter().map(|r| prop(r)).collect(),
        std::collections::BTreeSet::new(),
    ))
}

fn realized_has(real: &Realization, ind_name: &str, cls_name: &str) -> bool {
    let target_ind = NamedIndividual::new(format!("{P}{ind_name}"));
    let target_cls = cls(cls_name);
    real.types
        .iter()
        .any(|(i, ts)| i == &target_ind && ts.contains(&target_cls))
}

fn is_unsat(tax: &Taxonomy, cls_name: &str) -> bool {
    let target = cls(cls_name);
    tax.unsatisfiable().any(|c| c == &target)
}

fn decl_c(name: &str) -> Axiom {
    Axiom::declaration(Entity::Class(cls(name)))
}

fn diff_runs() -> usize {
    retained_norm::DIFF_ADDITIVE_RUNS.with(|c| c.get())
}

fn lim(threads: usize) -> Limits {
    Limits {
        threads,
        ..Limits::default()
    }
}

/// Asserts exact equivalence of consistency, taxonomy, realization, and per-class
/// descriptions between an incremental classifier and a fresh from-scratch classifier.
fn assert_equivalent_to_fresh(
    k: &Classifier,
    inc: &Classification,
    held: &[Axiom],
    limits: &Limits,
    label: &str,
) {
    let mut fresh_k = Classifier::of(held);
    let fresh = fresh_k.classify(limits).expect("fresh classify");
    assert_eq!(inc.consistent, fresh.consistent, "{label}: consistent");
    assert_eq!(inc.complete, fresh.complete, "{label}: complete");
    assert_eq!(inc.taxonomy, fresh.taxonomy, "{label}: taxonomy");
    assert_eq!(
        k.realization(),
        fresh_k.realization(),
        "{label}: realization"
    );
    for c in fresh.taxonomy.classes() {
        assert_eq!(
            k.describe(c),
            fresh_k.describe(c),
            "{label}: describe({})",
            c.as_str()
        );
    }
}

/// Applies an additive EL+ batch to `k`, asserts differential additive saturation ran
/// with zero cleared contexts, and verifies exact equivalence against fresh classification.
fn apply_diff_add(
    k: &mut Classifier,
    held: &mut Vec<Axiom>,
    added: &[Axiom],
    limits: &Limits,
    label: &str,
) -> Classification {
    let runs_before = diff_runs();
    k.add(added.iter());
    held.extend(added.iter().cloned());
    let out = k.classify(limits).expect("incremental classify");
    assert!(
        out.stats.incremental,
        "{label}: expected incremental run, got {:?}",
        out.stats
    );
    assert_eq!(
        out.stats.cleared, 0,
        "{label}: differential additive EL+ saturation must clear 0 contexts, got {:?}",
        out.stats
    );
    assert!(
        diff_runs() > runs_before,
        "{label}: expected DIFF_ADDITIVE_RUNS to increment"
    );
    assert_equivalent_to_fresh(k, &out, held, limits, label);
    out
}

#[test]
fn diff_el_subclass_equivalent_and_arc_reuse() {
    for threads in [1, 4] {
        let limits = lim(threads);
        let mut held = vec![
            sub(ce("A0"), ce("A1")),
            sub(ce("A1"), ce("A2")),
            sub(ce("A2"), ce("Root")),
            sub(ce("B0"), ce("B1")),
            sub(ce("B1"), ce("Root")),
        ];
        let mut k = Classifier::of(&held);
        let cold = k.classify(&limits).unwrap();
        assert_equivalent_to_fresh(&k, &cold, &held, &limits, "cold");

        // Edit #1: add a new subclass link (warms RetainedTaxonomy + runs diff_el).
        let out1 = apply_diff_add(
            &mut k,
            &mut held,
            &[sub(ce("A0"), ce("B1"))],
            &limits,
            "add sub",
        );
        assert!(out1.taxonomy.is_subclass(&cls("A0"), &cls("B1")));

        // Edit #2: redundant entailed subclass must reuse Arc<TaxonomyData> in O(1).
        let out2 = apply_diff_add(
            &mut k,
            &mut held,
            &[sub(ce("A0"), ce("Root"))],
            &limits,
            "redundant sub",
        );
        assert!(
            out2.taxonomy.shares_storage(&out1.taxonomy),
            "threads={threads}: redundant additive EL+ edit must reuse immutable Taxonomy Arc"
        );

        // Edit #3: EquivalentClasses merging two existing branches + introducing a new class.
        let out3 = apply_diff_add(
            &mut k,
            &mut held,
            &[eq([ce("A1"), ce("B0"), ce("Merged")])],
            &limits,
            "add eq",
        );
        assert!(out3.taxonomy.equivalents(&cls("A1")).contains(&cls("B0")));
        assert!(
            out3.taxonomy
                .equivalents(&cls("A1"))
                .contains(&cls("Merged"))
        );
        assert!(out3.taxonomy.is_subclass(&cls("A0"), &cls("Merged")));
    }
}

#[test]
fn diff_el_intersections_and_existentials() {
    for threads in [1, 4] {
        let limits = lim(threads);
        let mut held = vec![
            sub(ce("A"), ce("P")),
            sub(ce("A"), ce("Q")),
            sub(ce("C"), some("r", ce("A"))),
            sub(ce("D"), ce("A")),
        ];
        let mut k = Classifier::of(&held);
        let _ = k.classify(&limits).unwrap();

        // Add negative intersection firing on existing context `A` and `D`.
        let out1 = apply_diff_add(
            &mut k,
            &mut held,
            &[sub(and([ce("P"), ce("Q")]), ce("PQ"))],
            &limits,
            "neg conj",
        );
        assert!(out1.taxonomy.is_subclass(&cls("A"), &cls("PQ")));
        assert!(out1.taxonomy.is_subclass(&cls("D"), &cls("PQ")));

        // Add negative existential firing through existing backward link `C ->(r) A`.
        let out2 = apply_diff_add(
            &mut k,
            &mut held,
            &[sub(some("r", ce("PQ")), ce("HasPQ"))],
            &limits,
            "neg exist",
        );
        assert!(out2.taxonomy.is_subclass(&cls("C"), &cls("HasPQ")));

        // Introduce a brand-new role `s` (exercises Mode B diff_indices cleanly).
        let out3 = apply_diff_add(
            &mut k,
            &mut held,
            &[
                sub(ce("E"), some("s", ce("HasPQ"))),
                sub(some("s", ce("HasPQ")), ce("Deep")),
            ],
            &limits,
            "new role exist",
        );
        assert!(out3.taxonomy.is_subclass(&cls("E"), &cls("Deep")));
    }
}

#[test]
fn diff_el_role_hierarchy_chains_and_transitivity() {
    for threads in [1, 4] {
        let limits = lim(threads);
        let mut held = vec![
            sub(ce("A"), some("r1", ce("B"))),
            sub(ce("B"), some("r2", ce("C"))),
            sub(ce("C"), some("r3", ce("D"))),
            sub(some("t", ce("C")), ce("ReachC")),
            sub(some("u", ce("D")), ce("ReachD")),
            sub(some("r1", ce("C")), ce("TransC")),
            sub(some("s_sup", ce("B")), ce("SupB")),
        ];
        let mut k = Classifier::of(&held);
        let _ = k.classify(&limits).unwrap();

        // 1. Additive role hierarchy `r1 ⊑ s_sup`.
        let out1 = apply_diff_add(
            &mut k,
            &mut held,
            &[sub_prop("r1", "s_sup")],
            &limits,
            "subrole",
        );
        assert!(out1.taxonomy.is_subclass(&cls("A"), &cls("SupB")));

        // 2. Additive role chain `r1 o r2 ⊑ t` (newly requires forward links on r2).
        let out2 = apply_diff_add(
            &mut k,
            &mut held,
            &[chain(&["r1", "r2"], "t")],
            &limits,
            "chain r1 o r2 -> t",
        );
        assert!(out2.taxonomy.is_subclass(&cls("A"), &cls("ReachC")));

        // 3. Extend to 3-step composition `t o r3 ⊑ u` (also tests linear -> non-linear transition on `t`).
        let out3 = apply_diff_add(
            &mut k,
            &mut held,
            &[chain(&["t", "r3"], "u")],
            &limits,
            "chain t o r3 -> u",
        );
        assert!(out3.taxonomy.is_subclass(&cls("A"), &cls("ReachD")));

        // 4. Additive transitivity + subrole closing a transitive path `r2 ⊑ r1`, `Transitive(r1)`.
        let out4 = apply_diff_add(
            &mut k,
            &mut held,
            &[sub_prop("r2", "r1"), trans("r1")],
            &limits,
            "transitive r1",
        );
        assert!(out4.taxonomy.is_subclass(&cls("A"), &cls("TransC")));
    }
}

#[test]
fn diff_el_ranges_and_chain_range_violation_fallback() {
    for threads in [1, 4] {
        let limits = lim(threads);
        let mut held = vec![
            sub(ce("A"), some("r", ce("F"))),
            sub(and([ce("F"), ce("R")]), ce("FR")),
            sub(some("r", ce("FR")), ce("GotFR")),
            sub(ce("L"), has_self("r")),
            ca(ce("A"), "a1"),
            opa("r", "a1", "b1"),
            decl_c("R"),
        ];
        let mut k = Classifier::of(&held);
        let _ = k.classify(&limits).unwrap();

        // Additive ObjectPropertyRange(r, R) changes `Exist(r, F).succ` -> `Conj(F, R)`,
        // propagates `R` to self-loop `L`, and updates individual `b1`'s realized types!
        let out1 = apply_diff_add(
            &mut k,
            &mut held,
            &[range("r", ce("R"))],
            &limits,
            "add range r -> R",
        );
        assert!(out1.taxonomy.is_subclass(&cls("A"), &cls("GotFR")));
        assert!(out1.taxonomy.is_subclass(&cls("L"), &cls("R")));
        let real = k.realization().expect("realization");
        assert!(
            realized_has(&real, "b1", "R"),
            "b1 must realize R via additive ObjectPropertyRange"
        );

        // Now add a role chain `s1 o s2 ⊑ r` that violates OWL 2 EL Profiles §2.2.6
        // (`check_chain_ranges`: target role `r` has range `R`, while `s2` does not).
        // Must fall back cleanly and deterministically to full re-classification!
        let violating = chain(&["s1", "s2"], "r");
        k.add([&violating]);
        held.push(violating);
        let out2 = k.classify(&limits).unwrap();
        assert_equivalent_to_fresh(&k, &out2, &held, &limits, "chain-range violation fallback");
    }
}

#[test]
fn diff_el_reflexive_and_has_self() {
    let limits = lim(1);
    let mut held = vec![
        sub(has_self("s"), ce("HasS")),
        sub(some("s", ce("Base")), ce("SomeSBase")),
        sub(ce("A"), ce("Base")),
        sub_prop("r", "s"),
    ];
    let mut k = Classifier::of(&held);
    let _ = k.classify(&limits).unwrap();

    // Adding ReflexiveObjectProperty(r) seeds `Loop(r)` on every existing context,
    // firing `r ⊑ s` -> `HasSelf(s) ⊑ HasS` and `Back(A, r)` -> `Some(s, Base) ⊑ SomeSBase`.
    let out1 = apply_diff_add(&mut k, &mut held, &[refl("r")], &limits, "add reflexive r");
    assert!(out1.taxonomy.is_subclass(&cls("A"), &cls("HasS")));
    assert!(out1.taxonomy.is_subclass(&cls("A"), &cls("SomeSBase")));

    // Adding a range to reflexive superrole `s` propagates `Srange` to every existing context.
    let out2 = apply_diff_add(
        &mut k,
        &mut held,
        &[range("s", ce("Srange"))],
        &limits,
        "add range on reflexive superrole",
    );
    assert!(out2.taxonomy.is_subclass(&cls("A"), &cls("Srange")));
}

#[test]
fn diff_el_nominals_haskey_and_realization() {
    for threads in [1, 4] {
        let limits = lim(threads);
        let mut held = vec![
            ca(ce("Person"), "alice"),
            ca(ce("Person"), "bob"),
            ca(ce("VIP"), "alice"),
            opa("hasId", "alice", "id1"),
            opa("hasId", "bob", "id1"),
            sub(ce("VIP"), ce("Guest")),
            sub(ce("Member"), nom("alice")),
            sub(and([ce("Guest"), ce("Member")]), ce("MergedGoal")),
            decl_c("Other"),
        ];
        let mut k = Classifier::of(&held);
        let _ = k.classify(&limits).unwrap();

        // 1. Additive ClassAssertion + SubClassOf updating realization & nominal propagation.
        let _ = apply_diff_add(
            &mut k,
            &mut held,
            &[sub(ce("VIP"), ce("Special")), ca(ce("Other"), "bob")],
            &limits,
            "add class assertion & sub",
        );

        // 2. Additive HasKey(Person, (hasId)) merges `alice` and `bob` in Phase 2!
        let _ = apply_diff_add(
            &mut k,
            &mut held,
            &[has_key(ce("Person"), &["hasId"])],
            &limits,
            "add HasKey",
        );
        let real = k.realization().expect("realization");
        assert!(
            realized_has(&real, "bob", "Special"),
            "bob must inherit Special from alice via additive HasKey merge"
        );
        assert!(
            realized_has(&real, "alice", "Other"),
            "alice must inherit Other from bob via additive HasKey merge"
        );
    }
}

#[test]
fn diff_el_disjoint_and_bottom_propagation() {
    for threads in [1, 4] {
        let limits = lim(threads);
        let mut held = vec![
            sub(ce("Child"), ce("P1")),
            sub(ce("Child"), ce("P2")),
            sub(ce("Holder"), some("r", ce("Child"))),
            sub(ce("Outer"), some("s", ce("Holder"))),
            sub(ce("Safe"), ce("P1")),
            sub(ce("ExplicitBot"), ce("Safe")),
        ];
        let mut k = Classifier::of(&held);
        let _ = k.classify(&limits).unwrap();

        // Additive DisjointClasses makes `Child` unsatisfiable and propagates Bottom through
        // existing backward links to `Holder` and `Outer`, while leaving `Safe` satisfiable.
        let out1 = apply_diff_add(
            &mut k,
            &mut held,
            &[disj([ce("P1"), ce("P2"), ce("P3")])],
            &limits,
            "add disjoint",
        );
        assert!(is_unsat(&out1.taxonomy, "Child"));
        assert!(is_unsat(&out1.taxonomy, "Holder"));
        assert!(is_unsat(&out1.taxonomy, "Outer"));
        assert!(!is_unsat(&out1.taxonomy, "Safe"));

        // Additive SubClassOf(ExplicitBot, owl:Nothing).
        let out2 = apply_diff_add(
            &mut k,
            &mut held,
            &[sub(
                ce("ExplicitBot"),
                ClassExpression::Class(Class::nothing()),
            )],
            &limits,
            "add explicit bottom",
        );
        assert!(is_unsat(&out2.taxonomy, "ExplicitBot"));
        assert!(!is_unsat(&out2.taxonomy, "Safe"));
    }
}

/// An additive range edit that points an existing successor at a conjunction whose
/// context is already bottom sends that context a new backward link, which makes the
/// predecessor unsatisfiable as a fresh run does.
#[test]
fn diff_el_range_edit_propagates_bottom_through_new_backward_link() {
    for threads in [1, 4] {
        let limits = lim(threads);
        let mut held = vec![
            sub(ce("A"), some("r", ce("F"))),
            sub(ce("Z"), some("s", and([ce("F"), ce("R")]))),
            disj([ce("F"), ce("R")]),
        ];
        let mut k = Classifier::of(&held);
        let cold = k.classify(&limits).unwrap();
        assert!(is_unsat(&cold.taxonomy, "Z"));
        assert!(!is_unsat(&cold.taxonomy, "A"));

        let out = apply_diff_add(
            &mut k,
            &mut held,
            &[range("r", ce("R"))],
            &limits,
            "add range r -> R over a bottom conjunction",
        );
        assert!(
            is_unsat(&out.taxonomy, "A"),
            "A ⊑ ∃r.(F ⊓ R) with F and R disjoint is unsatisfiable"
        );
        assert!(is_unsat(&out.taxonomy, "Z"));
    }
}

#[test]
fn diff_el_removals_and_non_el_fallback() {
    let limits = lim(1);
    let r_sub = sub_prop("r", "s");
    let c_sub = sub(ce("A"), ce("B"));
    let mut held = vec![
        c_sub.clone(),
        sub(ce("B"), ce("C")),
        sub(ce("X"), some("r", ce("A"))),
        sub(some("s", ce("C")), ce("Goal")),
    ];
    let mut k = Classifier::of(&held);
    let _ = k.classify(&limits).unwrap();

    // Additive EL+ role addition uses differential saturation.
    let _ = apply_diff_add(
        &mut k,
        &mut held,
        std::slice::from_ref(&r_sub),
        &limits,
        "add role",
    );

    // 1. Removing a role axiom falls back cleanly.
    k.remove([&r_sub]);
    held.retain(|a| a != &r_sub);
    let out_rm_role = k.classify(&limits).unwrap();
    assert_equivalent_to_fresh(&k, &out_rm_role, &held, &limits, "remove role fallback");
    assert!(!out_rm_role.taxonomy.is_subclass(&cls("X"), &cls("Goal")));

    // 2. Removing a class axiom falls back cleanly.
    k.remove([&c_sub]);
    held.retain(|a| a != &c_sub);
    let out_rm_cls = k.classify(&limits).unwrap();
    assert_equivalent_to_fresh(&k, &out_rm_cls, &held, &limits, "remove class fallback");
    assert!(!out_rm_cls.taxonomy.is_subclass(&cls("A"), &cls("C")));

    // 3. Adding a non-EL+ axiom (ObjectUnionOf / InverseObjectProperties) falls back cleanly.
    let non_el = sub(ce("U"), ClassExpression::or([ce("A"), ce("B")]));
    k.add([&non_el]);
    held.push(non_el.clone());
    let out_non_el = k.classify(&limits).unwrap();
    assert_equivalent_to_fresh(&k, &out_non_el, &held, &limits, "non-EL union fallback");

    // Removing the non-EL+ axiom re-enters EL+ cleanly.
    k.remove([&non_el]);
    held.retain(|a| a != &non_el);
    let out_back = k.classify(&limits).unwrap();
    assert_equivalent_to_fresh(&k, &out_back, &held, &limits, "return to EL+");
}

#[test]
fn diff_el_tight_memory_pool_and_cancellation() {
    let mut held = Vec::new();
    for i in 0..300 {
        held.push(sub(ce(&format!("C{i:03}")), ce(&format!("G{}", i % 20))));
    }
    held.push(sub(ce("G0"), some("r", ce("G1"))));
    held.push(sub(some("r", ce("G1")), ce("Target")));

    let open_lim = lim(1);
    let mut k = Classifier::of(&held);
    let _cold = k.classify(&open_lim).unwrap();
    // Warm RetainedTaxonomy on Edit #1.
    let e1 = sub(ce("G1"), ce("G2"));
    k.add([&e1]);
    held.push(e1);
    let _warm1 = k.classify(&open_lim).unwrap();
    assert!(k.sat.retained_taxonomy.is_some());

    // Measure bare fresh peak for Edit #2.
    let e2 = sub(ce("G2"), ce("G3"));
    let mut after = held.clone();
    after.push(e2.clone());
    let bare_peak = {
        let _off = retained_norm::Scoped::set(&retained_norm::OFF, true);
        let mut kf = Classifier::of(&after);
        kf.classify(&open_lim).unwrap().stats.peak_memory
    };

    // 1. Tight memory cap right at bare fresh peak after unconstrained warm run:
    //    must shed retained state cleanly and stay strictly within `bare_peak`.
    k.add([&e2]);
    let tight = Limits {
        threads: 1,
        max_memory: Some(bare_peak),
        ..Limits::default()
    };
    let out_tight = k
        .classify(&tight)
        .expect("tight cap must shed retained state and succeed");
    assert!(
        out_tight.stats.peak_memory <= bare_peak,
        "peak={} exceeded tight cap={bare_peak}",
        out_tight.stats.peak_memory
    );
    assert_equivalent_to_fresh(&k, &out_tight, &after, &open_lim, "tight memory shed");

    // 2. Shared pool `charge` callback compliance on differential additive EL+ edit.
    let mut kp = Classifier::of(&held);
    let _ = kp.classify(&open_lim).unwrap();
    let charged = Arc::new(AtomicUsize::new(0));
    let cap_pool = bare_peak * 4;
    let c_ref = charged.clone();
    let pool_lim = Limits {
        threads: 1,
        max_memory: Some(cap_pool),
        charge: Some(Arc::new(move |more| {
            let next = c_ref.fetch_add(more, Ordering::SeqCst) + more;
            if next <= cap_pool {
                true
            } else {
                c_ref.fetch_sub(more, Ordering::SeqCst);
                false
            }
        })),
        ..Limits::default()
    };
    kp.add([&e2]);
    let out_pool = kp.classify(&pool_lim).unwrap();
    assert!(charged.load(Ordering::SeqCst) <= cap_pool);
    assert_equivalent_to_fresh(&kp, &out_pool, &after, &open_lim, "pool charge");

    // 3. Cancellation compliance during additive EL+ update.
    let mut kc = Classifier::of(&held);
    let _ = kc.classify(&open_lim).unwrap();
    kc.add([&e2]);
    let cancel = Arc::new(AtomicBool::new(true));
    let c_flag = cancel.clone();
    let cancel_lim = Limits {
        threads: 1,
        cancelled: Some(Arc::new(move || c_flag.load(Ordering::Relaxed))),
        ..Limits::default()
    };
    let err = kc.classify(&cancel_lim).unwrap_err();
    assert!(
        matches!(err, Error::Cancelled),
        "expected Cancelled, got {err:?}"
    );
    // Classifier recovers cleanly after cancellation.
    let recovered = kc.classify(&open_lim).unwrap();
    assert_equivalent_to_fresh(&kc, &recovered, &after, &open_lim, "post-cancel recovery");
}

/// A new existential rule over a filler with more predecessors than one poll interval
/// polls while the seeding scan expands those predecessors, so a cancellation that
/// arrives inside that loop stops the run, and the next run matches a fresh one.
#[test]
fn diff_el_cancellation_inside_high_fan_in_expansion() {
    const PREDECESSORS: usize = 5_000;
    let open_lim = lim(1);
    let mut held = Vec::with_capacity(PREDECESSORS + 1);
    for i in 0..PREDECESSORS {
        held.push(sub(ce(&format!("P{i:05}")), some("r", ce("Hub"))));
    }
    held.push(decl_c("Goal"));
    let mut k = Classifier::of(&held);
    let _ = k.classify(&open_lim).unwrap();

    let rule = sub(some("r", ce("Hub")), ce("Goal"));
    k.add([&rule]);
    held.push(rule);
    let entered = retained_norm::DIFF_ADDITIVE_ENTERED.with(|c| c.get());
    let in_scan_lim = Limits {
        threads: 1,
        cancelled: Some(Arc::new(|| {
            diff_el::IN_FAN_IN_SCAN.with(std::cell::Cell::get)
        })),
        ..Limits::default()
    };
    let err = k.classify(&in_scan_lim).unwrap_err();
    assert!(
        matches!(err, Error::Cancelled),
        "expected a cancellation inside the predecessor expansion, got {err:?}"
    );
    assert!(
        retained_norm::DIFF_ADDITIVE_ENTERED.with(|c| c.get()) > entered,
        "the stopped run took differential additive EL+ saturation"
    );
    assert!(!diff_el::IN_FAN_IN_SCAN.with(std::cell::Cell::get));

    let recovered = k.classify(&open_lim).unwrap();
    assert_equivalent_to_fresh(&k, &recovered, &held, &open_lim, "post fan-in cancel");
    assert!(recovered.taxonomy.is_subclass(&cls("P00000"), &cls("Goal")));
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn usize(&mut self, n: usize) -> usize {
        (self.next() as usize) % n
    }
}

fn rand_el_axiom(rng: &mut Rng, n_cls: usize, n_inds: usize) -> Axiom {
    let rc = |rng: &mut Rng| ce(&format!("C{}", rng.usize(n_cls)));
    let ri = |rng: &mut Rng| format!("i{}", rng.usize(n_inds));
    // Roles `r0 < r1 < r2` form a strictly regular role hierarchy / chain order, while
    // `r3` and `r4` carry ranges without being chain targets, keeping generated ontologies
    // strictly inside the OWL 2 EL+ profile (respecting §2.2.6 chain-range regularity).
    let any_role = |rng: &mut Rng| format!("r{}", rng.usize(5));

    match rng.usize(16) {
        0..=2 => sub(rc(rng), rc(rng)),
        3 => eq([rc(rng), rc(rng)]),
        4 => sub(and([rc(rng), rc(rng)]), rc(rng)),
        5 => sub(rc(rng), and([rc(rng), rc(rng)])),
        6 => {
            let r = any_role(rng);
            sub(rc(rng), some(&r, rc(rng)))
        }
        7 => {
            let r = any_role(rng);
            sub(some(&r, rc(rng)), rc(rng))
        }
        8 => {
            // Strictly ordered subroles (`r0 ⊑ r1`, `r1 ⊑ r2`, `r0 ⊑ r2`, `r3 ⊑ r4`).
            match rng.usize(4) {
                0 => sub_prop("r0", "r1"),
                1 => sub_prop("r1", "r2"),
                2 => sub_prop("r0", "r2"),
                _ => sub_prop("r3", "r4"),
            }
        }
        9 => {
            // Regular chains targeting `r1` or `r2` (never targeting range-bearing `r3`/`r4`).
            match rng.usize(3) {
                0 => chain(&["r0", "r0"], "r1"),
                1 => chain(&["r0", "r1"], "r2"),
                _ => chain(&["r1", "r0"], "r2"),
            }
        }
        10 => {
            if rng.usize(2) == 0 {
                trans("r2")
            } else {
                let r = any_role(rng);
                refl(&r)
            }
        }
        11 => {
            // Ranges on `r3`/`r4` (no chain targets `r3`/`r4`).
            let r = if rng.usize(2) == 0 { "r3" } else { "r4" };
            range(r, rc(rng))
        }
        12 => disj([rc(rng), rc(rng)]),
        13 => {
            let i = ri(rng);
            ca(rc(rng), &i)
        }
        14 => {
            let r = any_role(rng);
            let i = ri(rng);
            let j = ri(rng);
            opa(&r, &i, &j)
        }
        _ => {
            if rng.usize(2) == 0 {
                let i = ri(rng);
                sub(rc(rng), nom(&i))
            } else {
                let r = any_role(rng);
                has_key(rc(rng), &[&r])
            }
        }
    }
}

#[test]
fn diff_el_randomized_equivalence() {
    for (seed_idx, &seed) in [0x51a7_0001u64, 0x51a7_0002, 0x51a7_0003, 0x51a7_0004]
        .iter()
        .enumerate()
    {
        let threads = if seed_idx % 2 == 0 { 1 } else { 4 };
        let limits = lim(threads);
        let mut rng = Rng(seed);
        let n_cls = 16;
        let n_inds = 4;

        let mut held: Vec<Axiom> = Vec::new();
        for _ in 0..24 {
            let a = rand_el_axiom(&mut rng, n_cls, n_inds);
            if !held.contains(&a) {
                held.push(a);
            }
        }
        let mut k = Classifier::of(&held);
        let out0 = k.classify(&limits).unwrap();
        assert_equivalent_to_fresh(&k, &out0, &held, &limits, &format!("seed={seed} cold"));

        let mut additive_steps = 0usize;
        for step in 0..18 {
            if step == 8 && !held.is_empty() {
                // Occasional removal to test fallback + re-entry.
                let idx = rng.usize(held.len());
                let rm = held.remove(idx);
                k.remove([&rm]);
                let out = k.classify(&limits).unwrap();
                assert_equivalent_to_fresh(
                    &k,
                    &out,
                    &held,
                    &limits,
                    &format!("seed={seed} step={step} rm"),
                );
                continue;
            }
            if step == 13 {
                // Occasional non-EL+ union addition then removal on next step.
                let u = sub(ce("C0"), ClassExpression::or([ce("C1"), ce("C2")]));
                if !held.contains(&u) {
                    k.add([&u]);
                    held.push(u.clone());
                    let out = k.classify(&limits).unwrap();
                    assert_equivalent_to_fresh(
                        &k,
                        &out,
                        &held,
                        &limits,
                        &format!("seed={seed} step={step} non-el add"),
                    );
                    k.remove([&u]);
                    held.retain(|a| a != &u);
                    let out = k.classify(&limits).unwrap();
                    assert_equivalent_to_fresh(
                        &k,
                        &out,
                        &held,
                        &limits,
                        &format!("seed={seed} step={step} non-el rm"),
                    );
                }
                continue;
            }
            // Purely additive EL+ batch of 1..=3 axioms.
            let batch_len = 1 + rng.usize(3);
            let mut batch = Vec::new();
            for _ in 0..batch_len {
                let a = rand_el_axiom(&mut rng, n_cls, n_inds);
                if !held.contains(&a) && !batch.contains(&a) {
                    batch.push(a);
                }
            }
            if batch.is_empty() {
                continue;
            }
            let runs_before = diff_runs();
            k.add(batch.iter());
            held.extend(batch);
            let out = k.classify(&limits).unwrap();
            if diff_runs() > runs_before {
                assert!(out.stats.incremental);
                assert_eq!(
                    out.stats.cleared, 0,
                    "seed={seed} step={step}: additive EL+ differential run must clear 0 contexts"
                );
                additive_steps += 1;
            }
            assert_equivalent_to_fresh(
                &k,
                &out,
                &held,
                &limits,
                &format!("seed={seed} step={step} add"),
            );
        }
        assert!(
            additive_steps >= 8,
            "seed={seed}: expected majority of additive EL+ steps to run differentially, got {additive_steps}"
        );
    }
}

#[test]
fn diff_el_10k_class_speedup() {
    const N: usize = 10_000;
    let limits = lim(1);
    let mut base: Vec<Axiom> = Vec::with_capacity(N * 2 + 50);
    // 10,000 classes organized into 500 20-class chains with cross-chain existentials and
    // intersections so saturation does realistic EL+ work.
    for g in 0..500 {
        let off = g * 20;
        for j in 0..19 {
            base.push(sub(
                ce(&format!("C{:05}", off + j + 1)),
                ce(&format!("C{:05}", off + j)),
            ));
        }
        base.push(sub(ce(&format!("C{:05}", off)), ce("TopGroup")));
        if g > 0 {
            base.push(sub(
                ce(&format!("C{:05}", off + 5)),
                some("partOf", ce(&format!("C{:05}", (g - 1) * 20 + 3))),
            ));
            base.push(sub(
                some("partOf", ce(&format!("C{:05}", (g - 1) * 20 + 2))),
                ce(&format!("C{:05}", off + 4)),
            ));
        }
        base.push(sub(
            and([
                ce(&format!("C{:05}", off + 10)),
                ce(&format!("C{:05}", off + 1)),
            ]),
            ce(&format!("C{:05}", off + 2)),
        ));
    }
    base.push(sub_prop("partOf", "relatedTo"));

    let mut k = Classifier::of(&base);
    let cold = k.classify(&limits).unwrap();

    // Warm RetainedTaxonomy with a genuinely new initial edit so steady-state incremental
    // classification measures differential saturation + incremental taxonomy patch.
    let warmup = sub(ce("C00019"), ce("C00017"));
    k.add([&warmup]);
    let mut held = base.clone();
    held.push(warmup);
    let _warm1 = k.classify(&limits).unwrap();
    assert!(
        k.sat.retained_taxonomy.is_some(),
        "expected warm1 to capture RetainedTaxonomy"
    );

    // 10 newly added EL+ axioms spanning subclass, intersection, existential, and role hierarchy.
    let added10 = vec![
        sub(ce("C00019"), ce("C00040")),
        sub(ce("C00119"), ce("C00140")),
        sub(ce("C00219"), ce("C00240")),
        sub(ce("C00319"), ce("C00340")),
        sub(ce("C00419"), ce("C00440")),
        sub(and([ce("C00019"), ce("C00040")]), ce("C00060")),
        sub(ce("C00519"), some("partOf", ce("C00019"))),
        sub(some("relatedTo", ce("C00060")), ce("C00080")),
        sub(ce("C00619"), ce("C00640")),
        sub(ce("C00719"), ce("C00740")),
    ];
    let mut after = held.clone();
    after.extend(added10.iter().cloned());

    // Measure full from-scratch classification of `after`.
    let t_full = Instant::now();
    let full = Classifier::of(&after).classify(&limits).unwrap();
    let full_ms = t_full.elapsed().as_secs_f64() * 1000.0;

    // Measure differential additive EL+ classification of the 10 added axioms.
    let runs_before = diff_runs();
    k.add(added10.iter());
    let t_inc = Instant::now();
    let inc = k.classify(&limits).unwrap();
    let inc_ms = t_inc.elapsed().as_secs_f64() * 1000.0;

    assert!(inc.stats.incremental);
    assert_eq!(inc.stats.cleared, 0);
    assert!(diff_runs() > runs_before);
    assert_eq!(inc.consistent, full.consistent);
    assert_eq!(inc.taxonomy, full.taxonomy);

    // Also measure cold -> Edit #1 (before RetainedTaxonomy is warm) to report both!
    let mut k_edit1 = Classifier::of(&held);
    let _ = k_edit1.classify(&limits).unwrap();
    k_edit1.add(added10.iter());
    let t_edit1 = Instant::now();
    let edit1 = k_edit1.classify(&limits).unwrap();
    let edit1_ms = t_edit1.elapsed().as_secs_f64() * 1000.0;
    assert!(edit1.stats.incremental);
    assert_eq!(edit1.stats.cleared, 0);
    assert_eq!(edit1.taxonomy, full.taxonomy);

    // Timings here are reported for orientation only. Speed claims come from matched,
    // repeated benchmark runs, so the test asserts only exact parity and the path.
    eprintln!(
        "diff_el_10k_class_speedup: N={N} full={full_ms:.2}ms (sat={:.2}ms idx={:.2}ms tax={:.2}ms) | \
         diff_warm={inc_ms:.2}ms (sat={:.2}ms idx={:.2}ms tax={:.2}ms, speedup={:.1}x) | \
         diff_edit1={edit1_ms:.2}ms (sat={:.2}ms idx={:.2}ms tax={:.2}ms, speedup={:.1}x) | \
         cold={:.2}ms",
        full.stats.saturation.as_secs_f64() * 1000.0,
        full.stats.index.as_secs_f64() * 1000.0,
        full.stats.taxonomy.as_secs_f64() * 1000.0,
        inc.stats.saturation.as_secs_f64() * 1000.0,
        inc.stats.index.as_secs_f64() * 1000.0,
        inc.stats.taxonomy.as_secs_f64() * 1000.0,
        full_ms / inc_ms.max(0.001),
        edit1.stats.saturation.as_secs_f64() * 1000.0,
        edit1.stats.index.as_secs_f64() * 1000.0,
        edit1.stats.taxonomy.as_secs_f64() * 1000.0,
        full_ms / edit1_ms.max(0.001),
        (cold.stats.index + cold.stats.saturation + cold.stats.taxonomy).as_secs_f64() * 1000.0,
    );
}
