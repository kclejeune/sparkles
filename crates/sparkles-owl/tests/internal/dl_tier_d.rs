//! Tier D of roadmap item 603: the rules of disjunctive ALCHI beside the EL rules, the
//! tests of the candidate subsumers that the total order of atoms leaves as clauses, and
//! the opt-in partial answer of a run that stops, with its consistency state.

use sparkles_owl::classify::{Classification, Classifier, Consistency, Expansion, Limits, Tier};
use sparkles_owl::model::*;
use sparkles_owl::ofn_read;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const EX: &str = "http://ex.org/";

fn c(s: &str) -> Class {
    match s {
        "Nothing" => Class::nothing(),
        _ => Class::new(format!("{EX}{s}")),
    }
}

fn axioms(body: &str) -> Vec<Axiom> {
    ofn_read::parse(&format!(
        "Prefix(:=<{EX}>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(\n{body}\n)"
    ))
    .unwrap()
    .axioms
}

/// Every subsumption between the taxonomy's classes, owl:Thing and owl:Nothing included,
/// with an unsatisfiable class below the marker `⊥` alone, since it is below every class.
fn pairs(t: &sparkles_owl::classify::Taxonomy, cs: &[Class]) -> BTreeSet<(String, String)> {
    let names: BTreeSet<&str> = cs.iter().map(|c| c.as_str()).collect();
    let mut v = BTreeSet::new();
    for x in cs {
        if t.is_unsatisfiable(x) {
            v.insert((x.as_str().to_string(), "⊥".to_string()));
            continue;
        }
        let Some(n) = t.node_of(x) else { continue };
        for k in std::iter::once(n).chain(t.ancestors(n)) {
            for y in &t.node(k).classes {
                if names.contains(y.as_str()) {
                    v.insert((x.as_str().to_string(), y.as_str().to_string()));
                }
            }
        }
    }
    v
}

/// The classes of the axioms' signature, declared or not, with owl:Thing and owl:Nothing.
fn classes(ax: &[Axiom]) -> Vec<Class> {
    let mut cs: BTreeSet<Class> = ax
        .iter()
        .flat_map(|a| a.signature())
        .filter_map(|e| match e {
            Entity::Class(c) => Some(c),
            _ => None,
        })
        .collect();
    cs.insert(Class::thing());
    cs.insert(Class::nothing());
    cs.into_iter().collect()
}

/// Classifies at one and at eight threads, without the order between number restrictions
/// and with it, which is the default, checks that the answers agree and that Tier D took
/// every axiom, and returns one of the default. The order tells a contradiction between a
/// minimum and a maximum that the rules for equalities of successors would otherwise
/// derive, so the runs without it keep those rules under test.
fn whole(body: &str) -> Classification {
    let ax = axioms(body);
    let cs = classes(&ax);
    let mut outs = Vec::new();
    for number_order in [false, true] {
        for threads in [1, 8] {
            let mut k = Classifier::of(&ax);
            let out = k
                .classify(&Limits {
                    threads,
                    counting: true,
                    number_order,
                    ..Limits::default()
                })
                .unwrap();
            assert!(k.excluded().is_empty(), "{:#?}", k.excluded());
            assert_eq!(out.stats.tier, Tier::Disjunctive);
            assert!(out.stats.clauses > 0, "Tier D took no clause");
            assert!(out.complete);
            outs.push(out);
        }
    }
    for out in &outs[1..] {
        assert_eq!(
            pairs(&outs[0].taxonomy, &cs),
            pairs(&out.taxonomy, &cs),
            "the answer depends on the threads or on the order between number restrictions"
        );
    }
    outs.pop().unwrap()
}

fn check(body: &str, yes: &[(&str, &str)], no: &[(&str, &str)]) {
    let out = whole(body);
    for (a, b) in yes {
        assert!(
            out.taxonomy.is_subclass(&c(a), &c(b)),
            "{a} ⊑ {b} is missing"
        );
    }
    for (a, b) in no {
        assert!(
            !out.taxonomy.is_subclass(&c(a), &c(b)),
            "{a} ⊑ {b} is not entailed"
        );
    }
}

/// The limits of a run that counts, which is off by default, with the order between
/// number restrictions, which such a run has by default.
fn counting() -> Limits {
    Limits {
        counting: true,
        ..Limits::default()
    }
}

/// A disjunction that no other axiom meets, so that Tier D takes each case below.
const UNION: &str = "SubClassOf(:Z ObjectUnionOf(:Z1 :Z2))";

#[test]
fn a_case_analysis_finds_the_common_subsumer() {
    check(
        &format!(
            "SubClassOf(:A ObjectUnionOf(:B :C)) SubClassOf(:B :D) SubClassOf(:C :D)
             SubClassOf(:C :E) {UNION}"
        ),
        &[("A", "D")],
        &[("A", "E"), ("A", "B"), ("A", "C")],
    );
}

#[test]
fn a_closed_case_leaves_the_other() {
    // the case B meets B's disjointness with A, which leaves C
    check(
        "SubClassOf(:A ObjectUnionOf(:B :C)) DisjointClasses(:A :B)",
        &[("A", "C")],
        &[("A", "B")],
    );
}

#[test]
fn a_universal_meets_a_disjunctive_successor() {
    // A has an r-successor that is B or C, and every r-successor of A is not C
    check(
        "SubClassOf(:A ObjectSomeValuesFrom(:r ObjectUnionOf(:B :C)))
         SubClassOf(:A ObjectAllValuesFrom(:r ObjectComplementOf(:C)))
         EquivalentClasses(:D ObjectSomeValuesFrom(:r :B))",
        &[("A", "D")],
        &[("D", "A")],
    );
}

#[test]
fn a_universal_over_an_inverse_reaches_the_predecessor() {
    // B's r⁻-successors, A's instances among them, are C or E, and E is excluded
    check(
        "SubClassOf(:A ObjectSomeValuesFrom(:r :B))
         SubClassOf(:B ObjectAllValuesFrom(ObjectInverseOf(:r) ObjectUnionOf(:C :E)))
         DisjointClasses(:A :E)",
        &[("A", "C")],
        &[("B", "C")],
    );
}

#[test]
fn an_exact_cardinality_counts_the_predecessor_alone() {
    // B's r-successor in A has B, its predecessor, as its one r⁻-neighbour in B, so it is
    // D, and A alone has no such neighbour (item 728)
    check(
        "SubClassOf(:B ObjectSomeValuesFrom(:r :A))
         SubClassOf(:A ObjectMaxCardinality(1 ObjectInverseOf(:r) :B))
         EquivalentClasses(:D ObjectIntersectionOf(:A ObjectExactCardinality(1 ObjectInverseOf(:r) :B)))
         EquivalentClasses(:E ObjectSomeValuesFrom(:r :D))",
        &[("B", "E")],
        &[("A", "D"), ("A", "E")],
    );
}

#[test]
fn an_exact_cardinality_counts_the_predecessor_beside_a_successor() {
    // B's r-successor in A has two r⁻-neighbours in F, its predecessor in B and its own
    // successor in C, which the disjointness keeps apart, so it is D (item 728)
    check(
        &format!(
            "SubClassOf(:B ObjectSomeValuesFrom(:r :A))
             SubClassOf(:A ObjectSomeValuesFrom(ObjectInverseOf(:r) :C))
             SubClassOf(:A ObjectMaxCardinality(2 ObjectInverseOf(:r) :F))
             SubClassOf(:B :F) SubClassOf(:C :F) DisjointClasses(:B :C)
             EquivalentClasses(:D ObjectIntersectionOf(:A ObjectExactCardinality(2 ObjectInverseOf(:r) :F)))
             EquivalentClasses(:E ObjectSomeValuesFrom(:r :D)) {UNION}"
        ),
        &[("B", "E")],
        &[("A", "D"), ("A", "E")],
    );
}

#[test]
fn a_complement_on_the_left_is_a_global_case() {
    // ¬B ⊑ C makes everything B or C
    check(
        "Declaration(Class(:A))
         SubClassOf(ObjectComplementOf(:B) :C) SubClassOf(:B :D) SubClassOf(:C :D)",
        &[("A", "D")],
        &[("A", "B"), ("A", "C")],
    );
}

#[test]
fn a_role_hierarchy_carries_the_universal() {
    check(
        &format!(
            "SubObjectPropertyOf(:s :r)
             SubClassOf(:A ObjectSomeValuesFrom(:s :B))
             SubClassOf(:A ObjectAllValuesFrom(:r :C))
             EquivalentClasses(:D ObjectSomeValuesFrom(:s ObjectIntersectionOf(:B :C))) {UNION}"
        ),
        &[("A", "D")],
        &[],
    );
}

#[test]
fn a_transitive_role_carries_a_negative_existential() {
    // the r-path A → B → C, with ∃r.C ⊑ D through the transitive closure
    check(
        &format!(
            "TransitiveObjectProperty(:r)
             SubClassOf(:A ObjectSomeValuesFrom(:r :B))
             SubClassOf(:B ObjectSomeValuesFrom(:r :C))
             SubClassOf(ObjectSomeValuesFrom(:r :C) :D) {UNION}"
        ),
        &[("A", "D"), ("B", "D")],
        &[("C", "D")],
    );
}

#[test]
fn a_transitive_role_carries_a_universal() {
    check(
        &format!(
            "TransitiveObjectProperty(:r)
             SubClassOf(:A ObjectAllValuesFrom(:r :E))
             SubClassOf(:A ObjectSomeValuesFrom(:r :B))
             SubClassOf(:B ObjectSomeValuesFrom(:r :C))
             DisjointClasses(:C :E) {UNION}"
        ),
        &[("A", "Nothing")],
        &[("B", "Nothing")],
    );
}

#[test]
fn a_chain_carries_a_negative_existential() {
    check(
        &format!(
            "SubObjectPropertyOf(ObjectPropertyChain(:p :q) :t)
             SubClassOf(:A ObjectSomeValuesFrom(:p :B))
             SubClassOf(:B ObjectSomeValuesFrom(:q :C))
             SubClassOf(ObjectSomeValuesFrom(:t :C) :D) {UNION}"
        ),
        &[("A", "D")],
        &[("B", "D")],
    );
}

#[test]
fn the_range_of_a_transitive_role_holds_along_its_paths() {
    check(
        &format!(
            "TransitiveObjectProperty(:r)
             SubObjectPropertyOf(:s :r)
             ObjectPropertyRange(:r :R)
             SubClassOf(:A ObjectSomeValuesFrom(:s :B))
             SubClassOf(:B ObjectSomeValuesFrom(:s :C))
             EquivalentClasses(:D ObjectSomeValuesFrom(:s ObjectSomeValuesFrom(:s ObjectIntersectionOf(:C :R))))
             {UNION}"
        ),
        &[("A", "D")],
        &[],
    );
}

/// The ontology of the partial answers: chains of cases whose common subsumers hold, over
/// existential restrictions, universals and an inverse role, large enough that a run
/// stops part way at many points.
fn many(n: usize, inconsistent: bool) -> String {
    let mut s = String::new();
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = |m: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % m as u64) as usize
    };
    for i in 0..n {
        s.push_str(&format!("Declaration(Class(:C{i}))\n"));
    }
    for i in 0..n {
        let (b, d) = (next(n), next(n));
        // Ci ⊑ Bi ⊔ Ei with Bi and Ei both below Ci's common subsumer Ki
        s.push_str(&format!(
            "SubClassOf(:C{i} ObjectUnionOf(:B{i} :E{i}))
             SubClassOf(:B{i} :K{i}) SubClassOf(:E{i} :K{i}) SubClassOf(:B{i} :C{b})
             SubClassOf(:K{i} ObjectSomeValuesFrom(:r :C{d}))
             SubClassOf(:E{i} ObjectAllValuesFrom(ObjectInverseOf(:r) :F{d}))
             SubClassOf(ObjectSomeValuesFrom(:r :F{i}) :G{b})\n"
        ));
    }
    if inconsistent {
        // every element has a successor that is a case of two empty classes
        s.push_str(
            "SubClassOf(owl:Thing ObjectSomeValuesFrom(:s ObjectUnionOf(:N1 :N2)))
             SubClassOf(:N1 owl:Nothing) SubClassOf(:N2 :N3) DisjointClasses(:N3 :N2)\n",
        );
    }
    s
}

/// Checks a partial answer against the full one: its subsumptions are among the full
/// answer's, a class it reports complete has its full answer, and an undecided
/// consistency leaves every class open.
fn check_partial(part: &Classification, full: &Classification, cs: &[Class]) {
    let got = pairs(&part.taxonomy, cs);
    let want = pairs(&full.taxonomy, cs);
    // a class that the full answer makes unsatisfiable is below every class
    let extra: Vec<_> = got
        .difference(&want)
        .filter(|(x, _)| !want.contains(&(x.clone(), "⊥".to_string())))
        .collect();
    assert!(extra.is_empty(), "a partial answer has {extra:?}");
    if part.complete_for_taken {
        assert_eq!(got, want);
        return;
    }
    let open: BTreeSet<&Class> = part.incomplete.iter().collect();
    if part.consistency == Consistency::Unknown {
        for x in cs {
            if *x != Class::thing() && *x != Class::nothing() {
                assert!(
                    open.contains(x),
                    "{x:?} is complete with the consistency unknown"
                );
            }
        }
    }
    let wrong = if full.consistent {
        Consistency::Inconsistent
    } else {
        Consistency::Consistent
    };
    assert_ne!(
        part.consistency, wrong,
        "the partial answer contradicts the consistency"
    );
    for x in cs {
        if open.contains(x) || *x == Class::thing() || *x == Class::nothing() {
            continue;
        }
        let above = |a: &BTreeSet<(String, String)>| -> BTreeSet<String> {
            a.iter()
                .filter(|(p, _)| p == x.as_str())
                .map(|(_, q)| q.clone())
                .collect()
        };
        assert_eq!(above(&got), above(&want), "{x:?} is reported complete");
    }
}

/// Stops the run at the `k`-th poll of its cancellation, which falls at the same point of
/// a run on one thread every time.
fn cancelled_at(k: usize, threads: usize, expansion: Expansion) -> Limits {
    let polls = Arc::new(AtomicUsize::new(0));
    Limits {
        threads,
        expansion,
        partial: true,
        cancelled: Some(Arc::new(move || polls.fetch_add(1, Ordering::Relaxed) >= k)),
        ..Limits::default()
    }
}

fn partial_answers(inconsistent: bool) {
    // a debug build runs the rules some ten times slower
    let n = if cfg!(debug_assertions) { 80 } else { 250 };
    let ax = axioms(&many(n, inconsistent));
    let cs = classes(&ax);
    let full = Classifier::of(&ax).classify(&Limits::default()).unwrap();
    assert!(full.complete);
    assert_eq!(full.stats.tier, Tier::Disjunctive);
    assert_eq!(full.consistent, !inconsistent);
    if !inconsistent {
        assert!(full.stats.dl_tests > 0, "the ontology tests no candidate");
    }
    let mut partial = 0;
    // partial answers of the early stops that left the consistency unknown
    let mut early_unknown = 0;
    let mut some_complete = 0;
    // partial answers that stopped after a round of tests
    let mut in_tests = 0;
    for (threads, expansion) in [
        (1, Expansion::Cautious),
        (8, Expansion::Cautious),
        (8, Expansion::Eager),
    ] {
        // the polls of a whole run, so that the stops spread over all of it
        let polls = Arc::new(AtomicUsize::new(0));
        let p = polls.clone();
        let again = Classifier::of(&ax)
            .classify(&Limits {
                threads,
                expansion,
                cancelled: Some(Arc::new(move || {
                    p.fetch_add(1, Ordering::Relaxed);
                    false
                })),
                ..Limits::default()
            })
            .unwrap();
        assert_eq!(pairs(&again.taxonomy, &cs), pairs(&full.taxonomy, &cs));
        let total = polls.load(Ordering::Relaxed);
        // the first stop that answers, and the stops right after it, which come before
        // every root has a context of its own
        let first = (0..total).find(|&k| {
            Classifier::of(&ax)
                .classify(&cancelled_at(k, threads, expansion))
                .is_ok()
        });
        let early = first.map_or(0..0, |f| f..(f + 64).min(total));
        for k in early.clone() {
            let out = Classifier::of(&ax)
                .classify(&cancelled_at(k, threads, expansion))
                .unwrap();
            check_partial(&out, &full, &cs);
            if !out.complete_for_taken {
                partial += 1;
                early_unknown += (out.consistency == Consistency::Unknown) as usize;
            }
        }
        // deadlines from no time on, which stop before the saturation, in it before every
        // root has a context, and later
        for us in [0u64, 1, 2, 5, 10, 20, 50, 100, 200, 500, 1000, 2000, 5000] {
            let limits = Limits {
                threads,
                expansion,
                partial: true,
                deadline: Some(Instant::now() + Duration::from_micros(us)),
                ..Limits::default()
            };
            if let Ok(out) = Classifier::of(&ax).classify(&limits) {
                check_partial(&out, &full, &cs);
            }
        }
        for k in (0..total).step_by((total / 32).max(1)) {
            let mut kl = Classifier::of(&ax);
            let Ok(out) = kl.classify(&cancelled_at(k, threads, expansion)) else {
                // a stop before the saturation starts fails as before
                continue;
            };
            check_partial(&out, &full, &cs);
            if !out.complete_for_taken {
                partial += 1;
                in_tests += (out.stats.dl_tests > 0) as usize;
                if out.incomplete.len() + 2 < cs.len() {
                    some_complete += 1;
                }
            }
        }
        // deadlines from the start of the run on
        let took = {
            let t = Instant::now();
            Classifier::of(&ax)
                .classify(&Limits {
                    threads,
                    expansion,
                    ..Limits::default()
                })
                .unwrap();
            t.elapsed()
        };
        for f in [0.05, 0.2, 0.4, 0.6, 0.8] {
            let mut kl = Classifier::of(&ax);
            let limits = Limits {
                threads,
                expansion,
                partial: true,
                deadline: Some(Instant::now() + took.mul_f64(f).max(Duration::from_micros(10))),
                ..Limits::default()
            };
            if let Ok(out) = kl.classify(&limits) {
                check_partial(&out, &full, &cs);
            }
        }
    }
    assert!(partial > 0, "no stop gave a partial answer");
    // The earliest stops leave the context of owl:Thing open, where an existential
    // restriction on every element is still to be saturated. A consistent ontology's
    // owl:Thing has no successor here and closes before any stop answers.
    if inconsistent {
        assert!(
            early_unknown > 0,
            "no early stop left the consistency unknown"
        );
    }
    if !inconsistent {
        assert!(some_complete > 0, "no partial answer had a complete class");
        assert!(in_tests > 0, "no partial answer stopped among the tests");
    }
}

#[test]
fn a_partial_answer_is_part_of_the_full_one_and_complete_where_it_says() {
    partial_answers(false);
}

#[test]
fn an_unresolved_inconsistency_leaves_every_class_open() {
    partial_answers(true);
}

#[test]
fn partial_answers_top_and_pending_candidate_propagation_are_sound() {
    // Controlled single-thread stop-point probe for Tier D partial-answer soundness:
    // 1. TOP disjunctions with a common consequence entailed via Phase 3 candidate tests
    //    (probing whether skipping `r != TOP` in `partial::record` can certify a named
    //    class complete while missing an entailment from `(TOP, A)`).
    // 2. An existential link `:X -> :Y` where `:Y` has a pending Phase 3 candidate whose
    //    consequence enables a new subsumer `:Z` on `:X` (probing whether running
    //    `has_pending_candidate` after `drop(rev_edges)` fails to propagate openness
    //    backward to `:X`).
    let cases: &[(&str, &str)] = &[
        (
            "top_disjunction_minimal_abc",
            "Declaration(Class(:A)) Declaration(Class(:B)) Declaration(Class(:C))
             SubClassOf(owl:Thing ObjectUnionOf(:A :B))
             SubClassOf(:A :C)
             SubClassOf(:B :C)",
        ),
        (
            "top_disjunction_common_consequence_abc",
            "Declaration(Class(:A)) Declaration(Class(:B)) Declaration(Class(:C))
             Declaration(Class(:X)) Declaration(Class(:Y))
             SubClassOf(owl:Thing ObjectUnionOf(:A :B))
             SubClassOf(:A :C)
             SubClassOf(:B :C)
             SubClassOf(:X :Y)",
        ),
        (
            "top_disjunction_common_consequence_cab",
            "Declaration(Class(:C)) Declaration(Class(:A)) Declaration(Class(:B))
             Declaration(Class(:X)) Declaration(Class(:Y))
             SubClassOf(owl:Thing ObjectUnionOf(:A :B))
             SubClassOf(:A :C)
             SubClassOf(:B :C)
             SubClassOf(:X :Y)",
        ),
        (
            "top_nested_disjunction_with_arm_satisfied_by_x",
            "Declaration(Class(:G)) Declaration(Class(:A)) Declaration(Class(:B))
             Declaration(Class(:P)) Declaration(Class(:Q)) Declaration(Class(:X))
             SubClassOf(owl:Thing ObjectUnionOf(:A :B))
             SubClassOf(:A ObjectUnionOf(:P :Q))
             SubClassOf(:P :G)
             SubClassOf(:Q :G)
             SubClassOf(:B :G)
             SubClassOf(:X :A)",
        ),
        (
            "top_disjunction_with_existential_trigger",
            "Declaration(Class(:A)) Declaration(Class(:B)) Declaration(Class(:C))
             Declaration(Class(:X)) Declaration(Class(:Y)) Declaration(Class(:Z))
             SubClassOf(owl:Thing ObjectUnionOf(:A :B))
             SubClassOf(:A :C)
             SubClassOf(:B :C)
             SubClassOf(:X ObjectSomeValuesFrom(:r :Y))
             SubClassOf(ObjectSomeValuesFrom(:r :C) :Z)",
        ),
        (
            "top_pending_candidate_via_existential_to_top",
            "Declaration(Class(:A)) Declaration(Class(:B)) Declaration(Class(:C))
             Declaration(Class(:X)) Declaration(Class(:Z))
             SubClassOf(owl:Thing ObjectUnionOf(:A :B))
             SubClassOf(:A :C)
             SubClassOf(:B :C)
             SubClassOf(:X :A)
             SubClassOf(:X ObjectSomeValuesFrom(:r owl:Thing))
             SubClassOf(ObjectSomeValuesFrom(:r :C) :Z)",
        ),
        (
            "top_pending_candidate_via_existential_to_y_with_x_satisfying_arm",
            "Declaration(Class(:A)) Declaration(Class(:B)) Declaration(Class(:C))
             Declaration(Class(:X)) Declaration(Class(:Y)) Declaration(Class(:Z))
             SubClassOf(owl:Thing ObjectUnionOf(:A :B))
             SubClassOf(:A :C)
             SubClassOf(:B :C)
             SubClassOf(:X :A)
             SubClassOf(:X ObjectSomeValuesFrom(:r :Y))
             SubClassOf(ObjectSomeValuesFrom(:r :C) :Z)",
        ),
        (
            "existential_target_pending_candidate_abc",
            "Declaration(Class(:A)) Declaration(Class(:B)) Declaration(Class(:C))
             Declaration(Class(:X)) Declaration(Class(:Y)) Declaration(Class(:Z))
             SubClassOf(:X ObjectSomeValuesFrom(:r :Y))
             SubClassOf(:Y ObjectUnionOf(:A :B))
             SubClassOf(:A :C)
             SubClassOf(:B :C)
             SubClassOf(ObjectSomeValuesFrom(:r :C) :Z)",
        ),
        (
            "existential_target_pending_candidate_cab",
            "Declaration(Class(:C)) Declaration(Class(:A)) Declaration(Class(:B))
             Declaration(Class(:X)) Declaration(Class(:Y)) Declaration(Class(:Z))
             SubClassOf(:X ObjectSomeValuesFrom(:r :Y))
             SubClassOf(:Y ObjectUnionOf(:A :B))
             SubClassOf(:A :C)
             SubClassOf(:B :C)
             SubClassOf(ObjectSomeValuesFrom(:r :C) :Z)",
        ),
        (
            "existential_target_deep_disjunction_pending_candidate",
            "Declaration(Class(:A)) Declaration(Class(:B)) Declaration(Class(:C))
             Declaration(Class(:P)) Declaration(Class(:Q)) Declaration(Class(:X))
             Declaration(Class(:Y)) Declaration(Class(:Z))
             SubClassOf(:X ObjectSomeValuesFrom(:r :Y))
             SubClassOf(:Y ObjectUnionOf(:A :B))
             SubClassOf(:A ObjectUnionOf(:P :Q))
             SubClassOf(:P :C)
             SubClassOf(:Q :C)
             SubClassOf(:B :C)
             SubClassOf(ObjectSomeValuesFrom(:r :C) :Z)",
        ),
    ];

    let mut tested_any_candidates = false;
    for &(name, ofn) in cases {
        let ax = axioms(ofn);
        let cs = classes(&ax);
        let full = Classifier::of(&ax).classify(&Limits::default()).unwrap();
        assert!(full.complete, "{name}: full run incomplete");
        assert!(full.consistent, "{name}: full run inconsistent");
        assert_eq!(
            full.stats.tier,
            Tier::Disjunctive,
            "{name}: expected Tier D"
        );
        if full.stats.dl_tests > 0 {
            tested_any_candidates = true;
        }
        for expansion in [Expansion::Cautious, Expansion::Eager] {
            let polls = Arc::new(AtomicUsize::new(0));
            let p = polls.clone();
            let again = Classifier::of(&ax)
                .classify(&Limits {
                    threads: 1,
                    expansion,
                    cancelled: Some(Arc::new(move || {
                        p.fetch_add(1, Ordering::Relaxed);
                        false
                    })),
                    ..Limits::default()
                })
                .unwrap();
            assert_eq!(pairs(&again.taxonomy, &cs), pairs(&full.taxonomy, &cs));
            let total = polls.load(Ordering::Relaxed);
            for k in 0..=total {
                if let Ok(out) = Classifier::of(&ax).classify(&cancelled_at(k, 1, expansion)) {
                    check_partial(&out, &full, &cs);
                    // Also check equivalence classes and owl:Thing subsumptions for every
                    // named class certified complete (not in `out.incomplete`). If a class
                    // `:C` is equivalent to `owl:Thing` in the full taxonomy, certifying `:C`
                    // complete while missing `owl:Thing ⊑ :C` violates partial-answer soundness.
                    let open: BTreeSet<&Class> = out.incomplete.iter().collect();
                    for x in &cs {
                        if *x == Class::thing() || *x == Class::nothing() || open.contains(x) {
                            continue;
                        }
                        let got_eq: BTreeSet<String> = out
                            .taxonomy
                            .equivalents(x)
                            .iter()
                            .map(|c| c.as_str().to_string())
                            .collect();
                        let want_eq: BTreeSet<String> = full
                            .taxonomy
                            .equivalents(x)
                            .iter()
                            .map(|c| c.as_str().to_string())
                            .collect();
                        assert_eq!(
                            got_eq, want_eq,
                            "{name} ({expansion:?}, k={k}): {x:?} certified complete with wrong equivalents (incomplete={:?})",
                            out.incomplete
                        );
                    }
                }
            }
        }
    }
    assert!(
        tested_any_candidates,
        "at least one probe ontology must exercise Phase 3 candidate tests"
    );
}

/// The cases of [`many`] with the successors picked by arithmetic, as the surfaces' tests
/// of the `sparkles` crate and the bindings write them.
fn cases(n: usize) -> String {
    let mut s = String::new();
    for i in 0..n {
        let (b, d) = ((7 * i + 3) % n, (13 * i + 5) % n);
        s.push_str(&format!(
            "SubClassOf(:C{i} ObjectUnionOf(:B{i} :E{i}))
             SubClassOf(:B{i} :K{i}) SubClassOf(:B{i} :C{b}) SubClassOf(:E{i} :K{i})
             SubClassOf(:K{i} ObjectSomeValuesFrom(:r :C{d}))
             SubClassOf(:E{i} ObjectAllValuesFrom(ObjectInverseOf(:r) :F{d}))
             SubClassOf(ObjectSomeValuesFrom(:r :F{i}) :G{b})\n"
        ));
    }
    s
}

#[test]
fn a_deadline_before_a_class_has_a_context_leaves_it_open() {
    // A deadline can stop the saturation before it made the contexts of some classes,
    // whose answers are then not complete, nor is the consistency known while the
    // context of owl:Thing is not made.
    let n = if cfg!(debug_assertions) { 120 } else { 400 };
    let ax = axioms(&cases(n));
    let cs = classes(&ax);
    let one = Limits {
        threads: 1,
        ..Limits::default()
    };
    let t = Instant::now();
    let full = Classifier::of(&ax).classify(&one).unwrap();
    let took = t.elapsed();
    let mut partial = 0;
    let mut d = Duration::from_micros(10);
    while d < took.mul_f64(1.5) {
        let limits = Limits {
            partial: true,
            deadline: Some(Instant::now() + d),
            ..one.clone()
        };
        if let Ok(out) = Classifier::of(&ax).classify(&limits) {
            check_partial(&out, &full, &cs);
            partial += (!out.complete_for_taken) as usize;
        }
        d = d.mul_f64(1.1);
    }
    assert!(partial > 0, "no deadline gave a partial answer");
}

#[test]
fn a_run_without_the_flag_fails_when_stopped() {
    let ax = axioms(&many(200, false));
    let limits = Limits {
        partial: false,
        ..cancelled_at(8, 1, Expansion::Cautious)
    };
    assert!(Classifier::of(&ax).classify(&limits).is_err());
}

#[test]
fn a_chain_holds_in_its_mirror_image_under_inverses() {
    // r0 ∘ r2⁻ ⊑ r0 gives r2 ∘ r0⁻ ⊑ r0⁻, and r0⁻ is r2: A5's r2-successor A0 has an
    // r2-successor in A3 ⊓ A2, which A5 then has as well
    check(
        &format!(
            "SubObjectPropertyOf(ObjectPropertyChain(:r0 ObjectInverseOf(:r2)) :r0)
             InverseObjectProperties(:r2 :r0)
             SubClassOf(:A5 ObjectSomeValuesFrom(:r2 :A0))
             EquivalentClasses(:A0 ObjectSomeValuesFrom(:r2 ObjectIntersectionOf(:A3 :A2)))
             {UNION}"
        ),
        &[("A5", "A0")],
        &[],
    );
}

#[test]
fn a_chain_of_three_holds_in_its_mirror_image_under_inverses() {
    // r ∘ s ∘ t ⊑ u gives t⁻ ∘ s⁻ ∘ r⁻ ⊑ u⁻, with p, q and v the inverses of t, s and r
    check(
        &format!(
            "SubObjectPropertyOf(ObjectPropertyChain(:r :s :t) :u)
             InverseObjectProperties(:p :t) InverseObjectProperties(:q :s)
             InverseObjectProperties(:v :r)
             SubClassOf(:A ObjectSomeValuesFrom(:p ObjectSomeValuesFrom(:q ObjectSomeValuesFrom(:v :B))))
             EquivalentClasses(:D ObjectSomeValuesFrom(ObjectInverseOf(:u) :B))
             {UNION}"
        ),
        &[("A", "D")],
        &[("B", "D")],
    );
}

/// A small random Horn ontology over classes `A0`…`A5` and roles `r0`…`r2`, with
/// inverses, inclusions, transitivity and chains.
fn random_horn(seed: u64) -> String {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = |m: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % m
    };
    let role = |k: u64, inv: bool| {
        if inv {
            format!("ObjectInverseOf(:r{k})")
        } else {
            format!(":r{k}")
        }
    };
    let mut s = String::new();
    for _ in 0..8 + next(6) {
        // three distinct classes, so that no intersection or disjointness collapses
        let a = next(6);
        let b = (a + 1 + next(5)) % 6;
        let c = (0..6).map(|k| (b + 1 + k) % 6).find(|&k| k != a).unwrap();
        let r = role(next(3), next(4) == 0);
        s.push_str(&match next(7) {
            0 => format!("SubClassOf(:A{a} :A{b})\n"),
            1 => format!("SubClassOf(:A{a} ObjectSomeValuesFrom({r} :A{b}))\n"),
            2 => format!("SubClassOf(ObjectSomeValuesFrom({r} :A{a}) :A{b})\n"),
            3 => format!("SubClassOf(:A{a} ObjectAllValuesFrom({r} :A{b}))\n"),
            4 => format!("SubClassOf(ObjectIntersectionOf(:A{a} :A{b}) :A{c})\n"),
            5 => format!(
                "EquivalentClasses(:A{a} ObjectSomeValuesFrom({r} ObjectIntersectionOf(:A{b} :A{c})))\n"
            ),
            _ => format!("DisjointClasses(:A{a} :A{b})\n"),
        });
    }
    for _ in 0..next(3) {
        let (p, q) = (next(3), next(3));
        let inv = next(2) == 0;
        match next(4) {
            0 => s.push_str(&format!("SubObjectPropertyOf(:r{p} {})\n", role(q, inv))),
            1 => s.push_str(&format!("TransitiveObjectProperty(:r{p})\n")),
            2 if p != q => s.push_str(&format!("InverseObjectProperties(:r{p} :r{q})\n")),
            _ => s.push_str(&format!(
                "SubObjectPropertyOf(ObjectPropertyChain(:r{p} {}) :r{p})\n",
                role(q, inv)
            )),
        }
    }
    for a in 0..6 {
        s.push_str(&format!("Declaration(Class(:A{a}))\n"));
    }
    s
}

#[test]
fn tier_d_answers_horn_ontologies_as_the_horn_rules_do() {
    // a union that meets nothing brings Tier D in, and a data restriction that meets
    // nothing keeps it out, so that the Horn rules classify the same Horn axioms
    let mut compared = 0;
    let seeds: u64 = std::env::var("DL_DIFF_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(if cfg!(debug_assertions) { 200 } else { 1000 });
    for seed in 0..seeds {
        let body = random_horn(seed);
        let d = axioms(&format!("{body}{UNION}"));
        let h = axioms(&format!(
            "{body}SubClassOf(:Y DataSomeValuesFrom(:dp owl:real))"
        ));
        let cs: Vec<Class> = (0..6)
            .map(|a| c(&format!("A{a}")))
            .chain([Class::thing(), Class::nothing()])
            .collect();
        let mut kd = Classifier::of(&d);
        let od = kd.classify(&Limits::default()).unwrap();
        let mut kh = Classifier::of(&h);
        let oh = kh.classify(&Limits::default()).unwrap();
        if !kd.excluded().is_empty() || !kh.excluded().is_empty() {
            continue;
        }
        assert_eq!(od.stats.tier, Tier::Disjunctive, "{body}");
        assert!(od.stats.clauses > 0, "{body}");
        compared += 1;
        let (pd, ph) = (pairs(&od.taxonomy, &cs), pairs(&oh.taxonomy, &cs));
        // both are sound and complete on Horn axioms, so their answers agree
        let missing: Vec<_> = ph.difference(&pd).collect();
        let extra: Vec<_> = pd.difference(&ph).collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "seed {seed}: Tier D misses {missing:?} and adds {extra:?}\n{body}"
        );
        // and Tier D is the same on every thread count and strategy
        for (threads, expansion) in [(8, Expansion::Cautious), (4, Expansion::Eager)] {
            let o = Classifier::of(&d)
                .classify(&Limits {
                    threads,
                    expansion,
                    ..Limits::default()
                })
                .unwrap();
            assert_eq!(pairs(&o.taxonomy, &cs), pd, "seed {seed}\n{body}");
        }
    }
    assert!(
        compared > seeds * 3 / 4,
        "only {compared} cases were taken whole"
    );
}

/// A random ALCHI ontology: a random Horn one with a few unions in the heads.
fn random_dl(seed: u64) -> String {
    let mut s = random_horn(seed);
    let mut x = seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1;
    let mut next = |m: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % m
    };
    for _ in 0..1 + next(3) {
        let a = next(6);
        let b = (a + 1 + next(5)) % 6;
        let c = (0..6).map(|k| (b + 1 + k) % 6).find(|&k| k != a).unwrap();
        s.push_str(&match next(3) {
            0 => format!("SubClassOf(:A{a} ObjectUnionOf(:A{b} :A{c}))\n"),
            1 => format!(
                "SubClassOf(:A{a} ObjectSomeValuesFrom(:r{} ObjectUnionOf(:A{b} :A{c})))\n",
                next(3)
            ),
            _ => format!("EquivalentClasses(:A{a} ObjectUnionOf(:A{b} :A{c}))\n"),
        });
    }
    s
}

/// The polls of the cancellation in a whole run.
fn polls_of(ax: &[Axiom], threads: usize) -> usize {
    let polls = Arc::new(AtomicUsize::new(0));
    let p = polls.clone();
    Classifier::of(ax)
        .classify(&Limits {
            threads,
            cancelled: Some(Arc::new(move || {
                p.fetch_add(1, Ordering::Relaxed);
                false
            })),
            ..Limits::default()
        })
        .unwrap();
    polls.load(Ordering::Relaxed)
}

#[test]
fn partial_answers_of_random_ontologies_are_sound_and_complete_where_they_say() {
    let seeds = if cfg!(debug_assertions) { 60 } else { 300 };
    let mut partial = 0;
    for seed in 0..seeds {
        let body = random_dl(seed);
        let ax = axioms(&body);
        let cs = classes(&ax);
        let mut k = Classifier::of(&ax);
        let full = k.classify(&Limits::default()).unwrap();
        if !k.excluded().is_empty() || full.stats.clauses == 0 {
            continue;
        }
        for threads in [1, 8] {
            let total = polls_of(&ax, threads);
            for stop in 0..total {
                let Ok(out) =
                    Classifier::of(&ax).classify(&cancelled_at(stop, threads, Expansion::Cautious))
                else {
                    continue;
                };
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    check_partial(&out, &full, &cs)
                }));
                assert!(
                    r.is_ok(),
                    "seed {seed}, stop {stop}, {threads} threads\n{body}"
                );
                partial += !out.complete_for_taken as usize;
            }
        }
    }
    assert!(partial > 0);
}

#[test]
fn a_memory_stop_answers_in_part() {
    let ax = axioms(&many(if cfg!(debug_assertions) { 40 } else { 120 }, false));
    let cs = classes(&ax);
    let full = Classifier::of(&ax).classify(&Limits::default()).unwrap();
    let peak = full.stats.peak_memory;
    let mut answered = 0;
    for f in 1..20 {
        let cap = peak * f / 20;
        let out = Classifier::of(&ax).classify(&Limits {
            partial: true,
            max_memory: Some(cap),
            ..Limits::default()
        });
        match out {
            Err(sparkles_owl::classify::Error::Memory { .. }) => {}
            Err(e) => panic!("cap {cap}: {e:?}"),
            Ok(out) => {
                assert!(
                    !out.stats.dl_over_budget,
                    "cap {cap} fell back to the Horn tier"
                );
                assert_eq!(out.stats.tier, Tier::Disjunctive);
                check_partial(&out, &full, &cs);
                if !out.complete_for_taken {
                    answered += 1;
                    assert!(
                        out.stats.conclusions > 0,
                        "cap {cap}: no conclusions counted"
                    );
                    // a memory stop is the only one in this run, and its peak passed the cap
                    assert!(
                        out.stats.peak_memory > cap,
                        "cap {cap}: a peak of {}",
                        out.stats.peak_memory
                    );
                }
            }
        }
    }
    assert!(answered > 0, "no cap gave a partial answer");
}

/// A refused completion must release its unadmitted state before unrestricted reuse.
fn check_memory_recovery(k: &mut Classifier, full: &Classification, cs: &[Class], threads: usize) {
    let recovered = k
        .classify(&Limits {
            threads,
            ..Limits::default()
        })
        .unwrap();
    assert!(k.excluded().is_empty());
    assert!(recovered.complete && recovered.incomplete.is_empty());
    assert_eq!(recovered.consistent, full.consistent);
    assert_eq!(recovered.consistency, full.consistency);
    assert_eq!(pairs(&recovered.taxonomy, cs), pairs(&full.taxonomy, cs));
    assert_eq!(
        recovered.taxonomy.unsatisfiable().collect::<BTreeSet<_>>(),
        full.taxonomy.unsatisfiable().collect::<BTreeSet<_>>()
    );
    assert_eq!(recovered.stats.memory, full.stats.memory);
    assert!(recovered.stats.peak_memory >= recovered.stats.memory);
    assert_eq!(recovered.stats.tier, Tier::Disjunctive);
    assert!(!recovered.stats.dl_over_budget);
}

#[test]
fn partial_memory_completion_preserves_tier_and_reuse() {
    let ax = axioms(&many(if cfg!(debug_assertions) { 40 } else { 120 }, false));
    let cs = classes(&ax);
    for threads in [1, 8] {
        let full = Classifier::of(&ax)
            .classify(&Limits {
                threads,
                ..Limits::default()
            })
            .unwrap();
        assert!(full.complete);
        assert_eq!(full.stats.tier, Tier::Disjunctive);
        let mut partials = 0;
        let mut refused = 0;
        // Keep the original finite grid, and include the observed completed-saturation refusal.
        for cap in (1..20)
            .map(|f| full.stats.peak_memory * f / 20)
            .chain([1_635_748])
        {
            let mut k = Classifier::of(&ax);
            match k.classify(&Limits {
                threads,
                partial: true,
                max_memory: Some(cap),
                ..Limits::default()
            }) {
                Err(sparkles_owl::classify::Error::Memory { limit, used }) => {
                    assert_eq!(limit, cap);
                    assert!(used > cap);
                    refused += 1;
                }
                Err(e) => panic!("threads {threads}, cap {cap}: {e:?}"),
                Ok(out) => {
                    assert!(
                        !out.stats.dl_over_budget,
                        "threads {threads}, cap {cap}: weaker tier"
                    );
                    assert_eq!(out.stats.tier, Tier::Disjunctive);
                    assert!(k.excluded().is_empty());
                    check_partial(&out, &full, &cs);
                    if !out.complete_for_taken {
                        partials += 1;
                        assert!(out.stats.conclusions > 0);
                        assert!(out.stats.peak_memory > cap);
                    }
                }
            }
            check_memory_recovery(&mut k, &full, &cs, threads);
        }
        eprintln!("partial completion: threads={threads} partials={partials} refused={refused}");
        assert!(partials > 0, "threads {threads}: no genuine partial answer");
        assert!(refused > 0);
    }
}

#[test]
fn partial_memory_pool_and_taxonomy_refusals_preserve_tier_and_reuse() {
    // Taxonomy refusal after completed Tier D saturation: use a disjunctive ontology
    // whose taxonomy exceeds saturation's transient peak headroom so `taxonomy_cap`
    // reliably admits saturation's peak while refusing its taxonomy on both 1 and 8 threads.
    let mut tax_src = String::from(
        "SubClassOf(:A ObjectUnionOf(:B :C))\n\
         SubClassOf(:B :D)\n\
         SubClassOf(:C :D)\n",
    );
    for i in 0..250 {
        tax_src.push_str(&format!(
            "SubClassOf(:TaxonomyPaddingClass_{i:04}_RefusalCheck :TaxTop)\n"
        ));
    }
    let tax_ax = axioms(&tax_src);
    let tax_cs = classes(&tax_ax);

    let ax = axioms(&many(if cfg!(debug_assertions) { 40 } else { 120 }, false));
    let cs = classes(&ax);
    for threads in [1, 8] {
        let limits = Limits {
            threads,
            ..Limits::default()
        };
        let tax_full = Classifier::of(&tax_ax).classify(&limits).unwrap();
        let tax_sat = Classifier::of(&tax_ax).saturate(&limits).unwrap();
        // This cap admits completed saturation (including its peak), but not its taxonomy.
        let taxonomy_cap = tax_full.stats.memory - 1;
        assert!(
            taxonomy_cap >= tax_sat.stats.peak_memory,
            "threads={threads}: taxonomy_cap ({taxonomy_cap}) < sat_peak ({})",
            tax_sat.stats.peak_memory
        );
        assert!(tax_full.stats.taxonomy_memory > 0);
        let mut k = Classifier::of(&tax_ax);
        assert!(
            matches!(k.classify(&Limits { partial: true, max_memory: Some(taxonomy_cap), ..limits.clone() }),
            Err(sparkles_owl::classify::Error::Memory { limit, used }) if limit == taxonomy_cap && used > limit)
        );
        check_memory_recovery(&mut k, &tax_full, &tax_cs, threads);

        let full = Classifier::of(&ax).classify(&limits).unwrap();

        // Model a cumulative shared grant, without a hard-limit shortcut.
        let cap = 1_635_748;
        let accepted = Arc::new(AtomicUsize::new(0));
        let denied = Arc::new(AtomicUsize::new(0));
        let (granted, rejected) = (accepted.clone(), denied.clone());
        let mut k = Classifier::of(&ax);
        let out = k.classify(&Limits {
            partial: true,
            charge: Some(Arc::new(move |n| {
                let ok = granted
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |old| {
                        old.checked_add(n).filter(|next| *next <= cap)
                    })
                    .is_ok();
                if !ok {
                    rejected.fetch_add(1, Ordering::SeqCst);
                }
                ok
            })),
            ..limits
        });
        assert!(accepted.load(Ordering::SeqCst) <= cap);
        assert!(denied.load(Ordering::SeqCst) > 0);
        match out {
            Err(sparkles_owl::classify::Error::Memory { limit, .. }) => {
                assert_eq!(limit, usize::MAX)
            }
            Err(e) => panic!("threads {threads}: {e:?}"),
            Ok(out) => {
                assert_eq!(out.stats.tier, Tier::Disjunctive);
                assert!(!out.stats.dl_over_budget);
                assert!(k.excluded().is_empty());
                let covered = accepted.load(Ordering::SeqCst);
                assert!(
                    out.stats.memory <= covered,
                    "threads {threads}: {} output bytes against {covered} paid",
                    out.stats.memory,
                );
                check_partial(&out, &full, &cs);
            }
        }
        eprintln!(
            "pool completion: threads={threads} accepted={} denials={}",
            accepted.load(Ordering::SeqCst),
            denied.load(Ordering::SeqCst)
        );
        check_memory_recovery(&mut k, &full, &cs, threads);
    }
}

/// An intersection of `n` classes Z below a union, each of which holds of A in two cases,
/// so that Hyper has 2^n choices of premises. The other cases' classes come first, so that
/// they rank below the Z classes.
fn wide(n: usize) -> Vec<Axiom> {
    let mut s = String::new();
    for p in ["P", "Q", "Z"] {
        for i in 0..n {
            s.push_str(&format!("Declaration(Class(:{p}{i:02}))\n"));
        }
    }
    for p in ["P", "Q"] {
        for i in 0..n {
            s.push_str(&format!(
                "SubClassOf(:A ObjectUnionOf(:{p}{i:02} :Z{i:02}))\n"
            ));
        }
    }
    s.push_str("SubClassOf(ObjectIntersectionOf(");
    for i in 0..n {
        s.push_str(&format!(":Z{i:02} "));
    }
    s.push_str(") ObjectUnionOf(:D :E))\n");
    axioms(&s)
}

/// Classifies in the order of the axioms, which fixes the order of their classes.
fn in_order(
    ax: &[Axiom],
    limits: &Limits,
) -> Result<Classification, sparkles_owl::classify::Error> {
    let refs: Vec<&AxiomKind> = ax.iter().map(|a| &a.kind).collect();
    sparkles_owl::classify::Saturation::new().classify(&refs, None, limits)
}

#[test]
fn a_wide_case_analysis_stays_within_the_memory_budget() {
    let ax = wide(14);
    let cap = 500_000;
    let out = in_order(
        &ax,
        &Limits {
            max_memory: Some(cap),
            ..Limits::default()
        },
    )
    .unwrap();
    assert!(out.stats.dl_over_budget);
    assert!(
        out.stats.peak_memory <= 2 * cap,
        "a peak of {} under a cap of {cap}",
        out.stats.peak_memory
    );
    let out = in_order(
        &ax,
        &Limits {
            partial: true,
            max_memory: Some(cap),
            ..Limits::default()
        },
    );
    // with the flag, the run answers by Tier D, in part or whole
    let full = in_order(&ax, &Limits::default()).unwrap();
    let cs = classes(&ax);
    if let Ok(out) = out {
        assert!(!out.stats.dl_over_budget);
        assert!(out.stats.peak_memory <= 2 * cap);
        check_partial(&out, &full, &cs);
    }
}

/// A ⊑ B, B ⊑ A ⊔ Cᵢ for 260 classes, past one block of the bounds checks, and B ⊑ D ⊔ E with D and E below F: A's context
/// goes through the choices that are redundant, since A holds, before the one that gives F.
fn redundant_choices() -> Vec<Axiom> {
    let mut s = String::from("SubClassOf(:A :B)\n");
    for i in 0..260 {
        s.push_str(&format!("SubClassOf(:B ObjectUnionOf(:A :C{i:03}))\n"));
    }
    s.push_str("SubClassOf(:B ObjectUnionOf(:D :E))\nSubClassOf(:D :F)\nSubClassOf(:E :F)\n");
    s.push_str("Declaration(Class(:A))\nDeclaration(Class(:F))\n");
    axioms(&s)
}

#[test]
fn a_stop_among_redundant_choices_leaves_the_context_open() {
    let ax = redundant_choices();
    let cs = classes(&ax);
    let full = in_order(&ax, &Limits::default()).unwrap();
    assert!(full.taxonomy.is_subclass(&c("A"), &c("F")));
    let polls = Arc::new(AtomicUsize::new(0));
    let p = polls.clone();
    in_order(
        &ax,
        &Limits {
            cancelled: Some(Arc::new(move || {
                p.fetch_add(1, Ordering::Relaxed);
                false
            })),
            ..Limits::default()
        },
    )
    .unwrap();
    // every stop in a release build, and in a debug one, which runs the rules some ten
    // times slower, the first 64, where A's context goes through its choices, and every
    // third after them
    let step = if cfg!(debug_assertions) { 3 } else { 1 };
    for stop in (0..polls.load(Ordering::Relaxed)).filter(|&k| k < 64 || k % step == 0) {
        if let Ok(out) = in_order(&ax, &cancelled_at(stop, 1, Expansion::Cautious)) {
            check_partial(&out, &full, &cs);
        }
    }
}

/// `m` intersections of `n` classes below unions, each class holding of A in two cases.
fn wide_many(m: usize, n: usize) -> Vec<Axiom> {
    let mut s = String::new();
    for p in ["P", "Q", "Z"] {
        for k in 0..m {
            for i in 0..n {
                s.push_str(&format!("Declaration(Class(:{p}{k}_{i:02}))\n"));
            }
        }
    }
    for p in ["P", "Q"] {
        for k in 0..m {
            for i in 0..n {
                s.push_str(&format!(
                    "SubClassOf(:A ObjectUnionOf(:{p}{k}_{i:02} :Z{k}_{i:02}))\n"
                ));
            }
        }
    }
    for k in 0..m {
        s.push_str("SubClassOf(ObjectIntersectionOf(");
        for i in 0..n {
            s.push_str(&format!(":Z{k}_{i:02} "));
        }
        s.push_str(&format!(") ObjectUnionOf(:D{k} :E{k}))\n"));
    }
    axioms(&s)
}

#[test]
fn a_stop_ends_every_waiting_case_analysis() {
    // products of 2^11 choices, and of 2^8, exactly one block of the bounds' checks
    for (m, n) in [(6, 12), (12, 9)] {
        waiting_case_analyses(&wide_many(m, n));
    }
}

fn waiting_case_analyses(ax: &[Axiom]) {
    let cap = 400_000;
    for partial in [false, true] {
        let out = in_order(
            ax,
            &Limits {
                partial,
                max_memory: Some(cap),
                ..Limits::default()
            },
        );
        if let Ok(out) = out {
            assert!(
                out.stats.peak_memory <= 2 * cap,
                "a peak of {} under a cap of {cap}",
                out.stats.peak_memory
            );
            assert_eq!(out.stats.dl_over_budget, !partial);
        }
    }
}

#[test]
fn a_minimum_above_a_maximum_is_unsatisfiable() {
    check(
        &format!(
            "SubClassOf(:A ObjectMinCardinality(2 :r :B)) SubClassOf(:A ObjectMaxCardinality(1 :r))
             SubClassOf(:E ObjectMinCardinality(2 :r :B)) SubClassOf(:E ObjectMaxCardinality(2 :r))
             SubClassOf(:D :Z) {UNION}"
        ),
        &[("A", "D"), ("A", "E")],
        &[("E", "D"), ("E", "A")],
    );
}

#[test]
fn a_functional_role_merges_its_successors() {
    check(
        &format!(
            "SubClassOf(:A ObjectSomeValuesFrom(:r :B)) SubClassOf(:A ObjectSomeValuesFrom(:r :C))
             FunctionalObjectProperty(:r)
             EquivalentClasses(:D ObjectSomeValuesFrom(:r ObjectIntersectionOf(:B :C))) {UNION}"
        ),
        &[("A", "D")],
        &[("D", "A")],
    );
}

#[test]
fn an_inverse_functional_role_merges_a_successor_with_the_predecessor() {
    // the r-successor of A has at most one r-predecessor, A itself, which is then an E
    check(
        &format!(
            "SubClassOf(:A ObjectSomeValuesFrom(:r :C))
             SubClassOf(:C ObjectSomeValuesFrom(ObjectInverseOf(:r) :E))
             InverseFunctionalObjectProperty(:r) {UNION}"
        ),
        &[("A", "E")],
        &[("C", "E"), ("E", "A")],
    );
}

#[test]
fn a_maximum_on_the_left_is_met_through_a_functional_role() {
    check(
        &format!(
            "SubClassOf(:A ObjectSomeValuesFrom(:r :B)) FunctionalObjectProperty(:r)
             SubClassOf(ObjectMaxCardinality(1 :r :B) :D) {UNION}"
        ),
        &[("A", "D")],
        &[("D", "A")],
    );
}

#[test]
fn a_qualified_maximum_counts_only_its_filler() {
    // two r-successors that are B and C: at most one B leaves both, at most one C too
    check(
        &format!(
            "SubClassOf(:A ObjectMinCardinality(2 :r :B)) SubClassOf(:A ObjectMaxCardinality(1 :r :C))
             DisjointClasses(:B :C)
             SubClassOf(:F ObjectMinCardinality(2 :r :B)) SubClassOf(:F ObjectMaxCardinality(1 :r :G))
             SubClassOf(:B :G) SubClassOf(:D :Z) {UNION}"
        ),
        &[("F", "D")],
        &[("A", "D")],
    );
}

#[test]
fn disjoint_roles_with_a_common_edge_are_unsatisfiable() {
    check(
        &format!(
            "SubClassOf(:A ObjectSomeValuesFrom(:r :B)) SubObjectPropertyOf(:r :s)
             DisjointObjectProperties(:r :s)
             SubClassOf(:E ObjectSomeValuesFrom(:t :B)) DisjointObjectProperties(:r :t)
             SubClassOf(:D :Z) {UNION}"
        ),
        &[("A", "D")],
        &[("E", "D")],
    );
}

/// `body` with every existential restriction on the right of a subclass axiom read as a
/// minimum of two. Without a maximum or a functional role over its role, a minimum of two
/// has a model wherever the existential restriction has one, so the subsumptions agree.
fn with_minimums(body: &str) -> String {
    body.lines()
        .map(|l| match l.split_once(' ') {
            Some((head, rest))
                if head.starts_with("SubClassOf(:A")
                    && rest.starts_with("ObjectSomeValuesFrom(") =>
            {
                format!(
                    "{head} ObjectMinCardinality(2 {}\n",
                    &rest["ObjectSomeValuesFrom(".len()..]
                )
            }
            _ => format!("{l}\n"),
        })
        .collect()
}

#[test]
fn random_ontologies_answer_the_same_with_counting() {
    // the counting run reads each minimum of two by two successors with disjoint fillers,
    // and a functional role that nothing else names makes the run count
    let seeds: u64 = std::env::var("DL_DIFF_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(if cfg!(debug_assertions) { 60 } else { 300 });
    let mut compared = 0;
    for seed in 0..seeds {
        let body = random_dl(seed);
        let counted = with_minimums(&body);
        if counted == body {
            continue;
        }
        let d = axioms(&format!("{body}{UNION}"));
        let n = axioms(&format!("{counted}{UNION}FunctionalObjectProperty(:q)\n"));
        let cs: Vec<Class> = (0..6)
            .map(|a| c(&format!("A{a}")))
            .chain([Class::thing(), Class::nothing()])
            .collect();
        let mut kd = Classifier::of(&d);
        let od = kd.classify(&counting()).unwrap();
        if !kd.excluded().is_empty() || od.stats.dl_over_budget {
            continue;
        }
        let want = pairs(&od.taxonomy, &cs);
        for (threads, expansion) in [
            (1, Expansion::Cautious),
            (4, Expansion::Cautious),
            (4, Expansion::Eager),
        ] {
            let mut kn = Classifier::of(&n);
            let on = kn
                .classify(&Limits {
                    threads,
                    expansion,
                    ..counting()
                })
                .unwrap();
            let got = pairs(&on.taxonomy, &cs);
            let extra: Vec<_> = got.difference(&want).collect();
            assert!(
                extra.is_empty(),
                "seed {seed}: counting adds {extra:?}\n{counted}"
            );
            if kn.excluded().is_empty() && !on.stats.dl_over_budget {
                let missing: Vec<_> = want.difference(&got).collect();
                assert!(
                    missing.is_empty(),
                    "seed {seed}: counting misses {missing:?}\n{counted}"
                );
                compared += 1;
            }
        }
    }
    assert!(compared > 0, "no case was compared");
    eprintln!("compared {compared} runs");
}

#[test]
fn a_functional_role_answers_as_a_maximum_of_one_on_every_class() {
    // the role axiom and the class axiom state the same, and reach the at-most rule by
    // different normalizations; both merge the successors of every random ontology's r0
    let seeds: u64 = std::env::var("DL_DIFF_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(if cfg!(debug_assertions) { 60 } else { 300 });
    let mut compared = 0;
    for seed in 0..seeds {
        let body = with_minimums(&random_dl(seed));
        let f = axioms(&format!("{body}{UNION}FunctionalObjectProperty(:r0)\n"));
        let m = axioms(&format!(
            "{body}{UNION}SubClassOf(owl:Thing ObjectMaxCardinality(1 :r0))\n"
        ));
        let cs: Vec<Class> = (0..6)
            .map(|a| c(&format!("A{a}")))
            .chain([Class::thing(), Class::nothing()])
            .collect();
        let mut kf = Classifier::of(&f);
        let of = kf.classify(&counting()).unwrap();
        let mut km = Classifier::of(&m);
        let om = km
            .classify(&Limits {
                threads: 4,
                ..counting()
            })
            .unwrap();
        let whole = |k: &Classifier, o: &sparkles_owl::classify::Classification| {
            k.excluded().is_empty() && !o.stats.dl_over_budget
        };
        if whole(&kf, &of) && whole(&km, &om) {
            assert_eq!(
                pairs(&of.taxonomy, &cs),
                pairs(&om.taxonomy, &cs),
                "seed {seed}\n{body}"
            );
            compared += 1;
        }
    }
    assert!(compared > seeds / 2, "only {compared} cases were compared");
}

/// A run that either answers `a ⊑ b` or leaves an axiom out and says so.
fn entailed_or_left_out(body: &str, a: &str, b: &str) {
    let ax = axioms(body);
    let mut k = Classifier::of(&ax);
    let out = k.classify(&counting()).unwrap();
    assert!(
        out.taxonomy.is_subclass(&c(a), &c(b)) || !k.excluded().is_empty(),
        "{a} ⊑ {b} is missing and no axiom is left out"
    );
}

#[test]
fn a_maximum_whose_dual_overflows_is_left_out() {
    entailed_or_left_out(
        &format!(
            "SubClassOf(ObjectMaxCardinality(4294967295 :r) :D)
             SubClassOf(:A ObjectMaxCardinality(0 :r))
             SubClassOf(ObjectExactCardinality(4294967295 :s) :E) {UNION}"
        ),
        "A",
        "D",
    );
}

#[test]
fn an_irreflexive_transitive_symmetric_role_has_no_edge() {
    entailed_or_left_out(
        &format!(
            "TransitiveObjectProperty(:r) SymmetricObjectProperty(:r)
             IrreflexiveObjectProperty(:r) SubClassOf(:A ObjectSomeValuesFrom(:r :B))
             SubClassOf(:D :Z) {UNION}"
        ),
        "A",
        "D",
    );
}

#[test]
fn a_wide_maximum_passes_the_bound_instead_of_enumerating_its_subsets() {
    let mut body = String::from("SubClassOf(:A :M) SubClassOf(:M ObjectMaxCardinality(20 :r))\n");
    for i in 0..40 {
        body.push_str(&format!("SubClassOf(:A ObjectSomeValuesFrom(:r :B{i}))\n"));
    }
    body.push_str(UNION);
    let ax = axioms(&body);
    let mut k = Classifier::of(&ax);
    let out = k.classify(&counting()).unwrap();
    // the answer is sound: A is satisfiable
    assert!(!out.taxonomy.is_subclass(&c("A"), &Class::nothing()));
    assert!(out.stats.dl_over_budget || out.complete_for_taken);
}

#[test]
fn a_maximum_of_many_passes_the_bound_instead_of_making_its_equalities() {
    // one subset of a thousand successors has half a million equalities
    let mut body = String::from("SubClassOf(:A :M) SubClassOf(:M ObjectMaxCardinality(999 :r))\n");
    for i in 0..1001 {
        body.push_str(&format!("SubClassOf(:A ObjectSomeValuesFrom(:r :B{i}))\n"));
    }
    body.push_str(UNION);
    let ax = axioms(&body);
    let mut k = Classifier::of(&ax);
    let out = k.classify(&counting()).unwrap();
    assert!(!out.taxonomy.is_subclass(&c("A"), &Class::nothing()));
    assert!(out.stats.dl_over_budget || out.complete_for_taken);
}

#[test]
fn a_maximum_of_a_hundred_passes_the_bound_instead_of_factoring_its_equalities() {
    // one subset of a hundred successors has about five thousand equalities
    let mut body = String::from("SubClassOf(:A :M) SubClassOf(:M ObjectMaxCardinality(99 :r))\n");
    for i in 0..101 {
        body.push_str(&format!("SubClassOf(:A ObjectSomeValuesFrom(:r :B{i}))\n"));
    }
    body.push_str(UNION);
    let ax = axioms(&body);
    let mut k = Classifier::of(&ax);
    let out = k.classify(&counting()).unwrap();
    assert!(!out.taxonomy.is_subclass(&c("A"), &Class::nothing()));
    assert!(out.stats.dl_over_budget || out.complete_for_taken);
}

/// A counting ontology: A has at least three B-successors by r and at most two r-successors,
/// so that A is unsatisfiable when the run counts, and the disjunction keeps Tier D in use.
const COUNTING: &str = "SubClassOf(:A ObjectMinCardinality(3 :r :B))
SubClassOf(:A ObjectMaxCardinality(2 :r owl:Thing))
SubClassOf(:X ObjectUnionOf(:Y :Z))
SubClassOf(:Y :W)
SubClassOf(:Z :W)";

#[test]
fn a_counting_run_past_its_bound_classifies_again_without_counting() {
    let ax = axioms(COUNTING);
    let cs = classes(&ax);
    let a = c("A");
    // within the default bound the counting gives A no model and X below W
    for threads in [1, 4] {
        let mut k = Classifier::of(&ax);
        let out = k
            .classify(&Limits {
                threads,
                ..counting()
            })
            .unwrap();
        assert!(!out.stats.dl_counting_over && !out.stats.dl_over_budget);
        assert!(out.stats.dl_work > 0);
        assert!(out.taxonomy.is_unsatisfiable(&a));
        assert!(k.excluded().is_empty());
    }
    // a bound of one conclusion is passed on every schedule: the run starts again without
    // counting, which leaves the maximum out and reports it, and the
    // answer is sound, with X below W still found by the case analysis
    let full = pairs(
        &Classifier::of(&ax).classify(&counting()).unwrap().taxonomy,
        &cs,
    );
    let mut answers = BTreeSet::new();
    for threads in [1, 4] {
        for expansion in [Expansion::Cautious, Expansion::Eager] {
            let mut k = Classifier::of(&ax);
            let out = k
                .classify(&Limits {
                    threads,
                    expansion,
                    dl_work: Some(1),
                    ..counting()
                })
                .unwrap();
            assert!(out.stats.dl_counting_over, "{threads} {expansion:?}");
            assert!(out.stats.dl_over_budget);
            assert_eq!(out.stats.tier, Tier::Disjunctive);
            assert!(!out.taxonomy.is_unsatisfiable(&a));
            assert!(!k.excluded().is_empty(), "the maximum is left out");
            let got = pairs(&out.taxonomy, &cs);
            // sound: the full answer has A below ⊥, so below every class
            assert!(full.contains(&("http://ex.org/A".into(), "⊥".into())));
            assert!(!got.contains(&("http://ex.org/A".into(), "⊥".into())));
            assert!(got.contains(&("http://ex.org/X".into(), "http://ex.org/W".into())));
            answers.insert(got);
        }
    }
    assert_eq!(answers.len(), 1);
}

#[test]
fn the_bound_on_derived_conclusions_does_not_stop_a_run_that_does_not_count() {
    let ax = axioms(
        "SubClassOf(:X ObjectUnionOf(:Y :Z))
SubClassOf(:Y :W)
SubClassOf(:Z :W)",
    );
    for threads in [1, 4] {
        let mut k = Classifier::of(&ax);
        let out = k
            .classify(&Limits {
                threads,
                dl_work: Some(1),
                ..counting()
            })
            .unwrap();
        assert!(!out.stats.dl_counting_over && !out.stats.dl_over_budget);
        assert!(k.excluded().is_empty());
        assert!(out.taxonomy.is_subclass(&c("X"), &c("W")));
    }
}

#[test]
fn a_run_without_counting_leaves_the_role_axioms_that_count_out() {
    // Top has an r-successor, r is below s, and r and s are disjoint: every element has an
    // edge that both roles hold, so the ontology is inconsistent when the run counts
    let ax = axioms(
        "SubClassOf(owl:Thing ObjectSomeValuesFrom(:r owl:Thing))
SubObjectPropertyOf(:r :s)
DisjointObjectProperties(:r :s)
SubClassOf(:X ObjectUnionOf(:Y :Z))",
    );
    let mut k = Classifier::of(&ax);
    let out = k.classify(&counting()).unwrap();
    assert!(!out.stats.dl_counting_over);
    assert!(out.taxonomy.is_unsatisfiable(&c("X")));
    let mut k = Classifier::of(&ax);
    let out = k
        .classify(&Limits {
            dl_work: Some(1),
            ..counting()
        })
        .unwrap();
    assert!(out.stats.dl_counting_over);
    // the retry has no rule for the disjoint roles, so it must not report them as taken
    assert!(
        k.excluded()
            .iter()
            .any(|e| format!("{e:?}").contains("DisjointObjectProperties")),
        "{:?}",
        k.excluded()
    );
}

/// Counting is on by default since roadmap item 896, and `counting: false` gives the run
/// without counting, which leaves the axioms that count out.
#[test]
fn counting_false_leaves_the_axioms_that_count_out() {
    let ax = axioms(COUNTING);
    for threads in [1, 4] {
        let mut k = Classifier::of(&ax);
        let out = k
            .classify(&Limits {
                threads,
                counting: false,
                ..Limits::default()
            })
            .unwrap();
        // no attempt to count was made, so none passed a bound
        assert!(!out.stats.dl_counting_over && !out.stats.dl_over_budget);
        assert_eq!(out.stats.tier, Tier::Disjunctive);
        assert!(!out.taxonomy.is_unsatisfiable(&c("A")));
        assert!(!k.excluded().is_empty(), "the maximum is left out");
        assert!(out.taxonomy.is_subclass(&c("X"), &c("W")));
        // the bound sets nothing when the run does not count
        let mut k = Classifier::of(&ax);
        let again = k
            .classify(&Limits {
                threads,
                dl_work: Some(1),
                counting: false,
                ..Limits::default()
            })
            .unwrap();
        assert!(!again.stats.dl_counting_over);
        assert_eq!(again.stats.dl_work, out.stats.dl_work);
    }
}

#[test]
fn a_cardinality_in_a_negative_position_over_a_transitive_role_is_left_out() {
    // r is not simple, so a number restriction over it is outside OWL 2 DL and Tier D
    // leaves the ontology's disjunctive axioms out rather than count the direct neighbours
    // alone: every B has an r-neighbour in C and another in E along the transitive path,
    // which the disjointness keeps apart, so A ⊑ D holds and a count of the direct
    // neighbours misses it (item 728)
    let ax = axioms(&format!(
        "TransitiveObjectProperty(:r)
         SubClassOf(:A ObjectSomeValuesFrom(:s :B))
         SubClassOf(:B ObjectSomeValuesFrom(:r :C))
         SubClassOf(:C ObjectSomeValuesFrom(:r :E))
         DisjointClasses(:C :E)
         SubClassOf(ObjectSomeValuesFrom(:s ObjectMinCardinality(2 :r)) :D) {UNION}"
    ));
    for threads in [1, 4] {
        let mut k = Classifier::of(&ax);
        let out = k
            .classify(&Limits {
                threads,
                ..counting()
            })
            .unwrap();
        assert!(
            out.taxonomy.is_subclass(&c("A"), &c("D")) || !k.excluded().is_empty(),
            "the count over a transitive role misses A ⊑ D and nothing is left out"
        );
    }
    // the exact cardinality takes the same path
    let ax = axioms(&format!(
        "TransitiveObjectProperty(:r) SubClassOf(ObjectExactCardinality(2 :r) :D) {UNION}"
    ));
    let mut k = Classifier::of(&ax);
    k.classify(&counting()).unwrap();
    assert!(
        !k.excluded().is_empty(),
        "a cardinality over a transitive role is left out"
    );
}

#[test]
fn a_rooted_run_keeps_its_translation_of_a_cardinality_in_a_negative_position() {
    // a nominal, an inverse and an at-most restriction together need the Nom rule. In a
    // rooted run with counting, both a minimum and an exact cardinality in a negative
    // position translate through an at-most restriction, which the Nom rule now takes
    // (item 1283). Both runs take every axiom and stay sound
    for card in ["ObjectExactCardinality(2 :r)", "ObjectMinCardinality(2 :r)"] {
        let ax = axioms(&format!(
            "ClassAssertion(:X :a)
             SubClassOf(:B ObjectSomeValuesFrom(ObjectInverseOf(:r) :C))
             SubClassOf({card} :D) {UNION}"
        ));
        let mut k = Classifier::of(&ax);
        let out = k
            .classify(&Limits {
                rooted: true,
                ..counting()
            })
            .unwrap();
        assert!(k.excluded().is_empty(), "{card}: {:?}", k.excluded());
        assert!(!out.taxonomy.is_subclass(&c("B"), &c("D")));
    }
}

#[test]
fn a_wide_redundant_product_is_charged_to_the_memory_budget() {
    // the product of a clause over sixteen body atoms, each held under two disjunctions,
    // derives tens of thousands of distinct conclusions that are all redundant, since A is
    // T already; the product's record of the conclusions it derived counts toward the
    // memory budget, so a budget of a megabyte stops the run (item 728)
    let n = 16;
    let mut body = String::new();
    for i in 0..n {
        body += &format!(
            "SubClassOf(:A ObjectUnionOf(ObjectMaxCardinality(1 :p{i}) :Z{i}))
             SubClassOf(:A ObjectUnionOf(ObjectMaxCardinality(1 :q{i}) :Z{i}))\n"
        );
    }
    let zs: Vec<String> = (0..n).map(|i| format!(":Z{i}")).collect();
    body += &format!(
        "SubClassOf(:A :T)
         SubClassOf(ObjectIntersectionOf({}) ObjectUnionOf(:T :U))",
        zs.join(" ")
    );
    let ax = axioms(&body);
    let mut k = Classifier::of(&ax);
    let out = k.classify(&Limits {
        threads: 1,
        max_memory: Some(1_000_000),
        dl_work: Some(1 << 28),
        partial: true,
        ..counting()
    });
    match out {
        Err(e) => eprintln!("stopped: {e}"),
        Ok(out) => assert!(
            !out.complete_for_taken || out.stats.peak_memory >= 1_000_000,
            "the run finished under the budget with a peak of {} bytes",
            out.stats.peak_memory
        ),
    }
}

#[test]
fn a_short_product_with_wide_conclusions_is_charged_before_its_record_is_dropped() {
    // eight body atoms, seven under two disjunctions and one under one, and a head of a
    // thousand classes: the product has 128 distinct conclusions, fewer than the choices
    // between two checks of the bounds, each as wide as the head, all redundant since A
    // is T, so the record alone passes a megabyte and must be charged before the product
    // ends (item 728)
    let n = 8;
    let mut body = String::new();
    for i in 0..n {
        body += &format!("SubClassOf(:A ObjectUnionOf(ObjectMaxCardinality(1 :p{i}) :Z{i}))\n");
        if i < n - 1 {
            body += &format!("SubClassOf(:A ObjectUnionOf(ObjectMaxCardinality(1 :q{i}) :Z{i}))\n");
        }
    }
    let zs: Vec<String> = (0..n).map(|i| format!(":Z{i}")).collect();
    let us: Vec<String> = (0..1024).map(|i| format!(":U{i}")).collect();
    body += &format!(
        "SubClassOf(:A :T)
         SubClassOf(ObjectIntersectionOf({}) ObjectUnionOf(:T {}))",
        zs.join(" "),
        us.join(" ")
    );
    let ax = axioms(&body);
    let mut k = Classifier::of(&ax);
    let out = k.classify(&Limits {
        threads: 1,
        max_memory: Some(1_000_000),
        dl_work: Some(1 << 28),
        partial: true,
        ..counting()
    });
    match out {
        Err(e) => eprintln!("stopped: {e}"),
        Ok(out) => assert!(
            !out.complete_for_taken || out.stats.peak_memory >= 1_000_000,
            "the run finished under the budget with a peak of {} bytes",
            out.stats.peak_memory
        ),
    }
}

/// `U ⊑ C ⊔ D`, the told union of item 894's regressions of restrictions over U.
const TOLD_UNION: &str = "SubClassOf(:U ObjectUnionOf(:C :D))";

#[test]
fn a_union_filler_whose_cases_overlap_keeps_the_identity() {
    // the cases C and D are not disjoint, so A's one successor may be in both and nothing
    // makes it be: it is in E and need not be in C ⊓ D; H's successors are one, in C and D
    // (item 894)
    check(
        &format!(
            "SubClassOf(:A ObjectIntersectionOf(ObjectSomeValuesFrom(:r :U) ObjectMaxCardinality(1 :r)))
             {TOLD_UNION} SubClassOf(:C :E) SubClassOf(:D :E)
             EquivalentClasses(:F ObjectSomeValuesFrom(:r :E))
             EquivalentClasses(:G ObjectSomeValuesFrom(:r ObjectIntersectionOf(:C :D)))
             SubClassOf(:H ObjectSomeValuesFrom(:r :C)) SubClassOf(:H ObjectSomeValuesFrom(:r :D))
             SubClassOf(:H ObjectMaxCardinality(1 :r)) {UNION}"
        ),
        &[("A", "F"), ("H", "G"), ("H", "F")],
        &[("A", "G"), ("F", "A")],
    );
}

#[test]
fn two_witnesses_below_a_union_take_different_cases() {
    // at most one r-successor in C and at most one in D, so the two witnesses of
    // ≥2 r.U are one in C and one in D (item 894)
    check(
        &format!(
            "SubClassOf(:A ObjectMinCardinality(2 :r :U)) {TOLD_UNION} DisjointClasses(:C :D)
             SubClassOf(:A ObjectMaxCardinality(1 :r :C)) SubClassOf(:A ObjectMaxCardinality(1 :r :D))
             EquivalentClasses(:F ObjectIntersectionOf(ObjectSomeValuesFrom(:r :C) ObjectSomeValuesFrom(:r :D)))
             SubClassOf(:B ObjectMinCardinality(2 :r :U)) SubClassOf(:B ObjectMaxCardinality(1 :r :C))
             SubClassOf(:B ObjectAllValuesFrom(:r :C)) SubClassOf(:E :Z) {UNION}"
        ),
        &[("A", "F"), ("B", "E")],
        &[("F", "A"), ("A", "E")],
    );
}

#[test]
fn two_cases_a_context_supports_independently_keep_their_equality() {
    // A has r-successors in U ⊓ C and in U ⊓ D and at most one r-successor, so the two
    // successors are equal and in the disjoint C and D, and A is unsatisfiable (item 894)
    check(
        &format!(
            "SubClassOf(:A ObjectSomeValuesFrom(:r ObjectIntersectionOf(:U :C)))
             SubClassOf(:A ObjectSomeValuesFrom(:r ObjectIntersectionOf(:U :D)))
             SubClassOf(:A ObjectMaxCardinality(1 :r)) {TOLD_UNION} DisjointClasses(:C :D)
             SubClassOf(:B ObjectIntersectionOf(ObjectSomeValuesFrom(:r :U) ObjectMaxCardinality(1 :r)))
             SubClassOf(:E :Z) {UNION}"
        ),
        &[("A", "Nothing"), ("A", "E")],
        &[("B", "E")],
    );
}

#[test]
fn two_cases_of_two_restrictions_whose_classes_overlap_are_equated() {
    // the one successor is in C ⊔ D and in C ⊔ E with D and E disjoint, so it is in C,
    // which needs the equality of the successors of two different restrictions (item 894)
    check(
        &format!(
            "SubClassOf(:A ObjectSomeValuesFrom(:r ObjectUnionOf(:C :D)))
             SubClassOf(:A ObjectSomeValuesFrom(:r ObjectUnionOf(:C :E)))
             SubClassOf(:A ObjectMaxCardinality(1 :r)) DisjointClasses(:D :E)
             EquivalentClasses(:F ObjectSomeValuesFrom(:r :C)) {UNION}"
        ),
        &[("A", "F")],
        &[("F", "A")],
    );
}

#[test]
fn a_conditional_inequality_certificate_holds_for_witnesses_below_a_union() {
    // ≥2 r.U is conditional in A, and at most one r-successor equates its two witnesses,
    // which their disjoint fillers refute: A is E (item 894)
    check(
        &format!(
            "SubClassOf(:A ObjectUnionOf(ObjectMinCardinality(2 :r :U) :E))
             SubClassOf(:A ObjectMaxCardinality(1 :r)) {TOLD_UNION}
             SubClassOf(:B ObjectUnionOf(ObjectMinCardinality(2 :r :U) :E))
             SubClassOf(:B ObjectMaxCardinality(2 :r)) {UNION}"
        ),
        &[("A", "E")],
        &[("B", "E")],
    );
}

#[test]
fn a_qualification_by_a_case_reaches_the_predecessor() {
    // the successor of ∃r.U is a B in either case of U, which Pred reports to A, where at
    // most one r.B equates it with the B-successor in G: the successor is in U and G
    // (item 894)
    check(
        &format!(
            "SubClassOf(:A ObjectIntersectionOf(ObjectSomeValuesFrom(:r :U) ObjectMaxCardinality(1 :r :B)))
             {TOLD_UNION} SubClassOf(:C :B) SubClassOf(:D :B)
             SubClassOf(:A ObjectSomeValuesFrom(:r ObjectIntersectionOf(:B :G)))
             SubClassOf(:A ObjectMaxCardinality(1 :r :B))
             EquivalentClasses(:F ObjectSomeValuesFrom(:r ObjectIntersectionOf(:U :G))) {UNION}"
        ),
        &[("A", "F")],
        &[("F", "A")],
    );
}

#[test]
fn a_transitive_property_unfolds_under_a_case() {
    // each case of the t-successor has a t-successor in E, and t is transitive, so A has
    // one too; the maximum on s turns counting on (item 894)
    check(
        &format!(
            "SubClassOf(:A ObjectIntersectionOf(ObjectSomeValuesFrom(:t :U) ObjectMaxCardinality(1 :s)))
             {TOLD_UNION} TransitiveObjectProperty(:t)
             SubClassOf(:C ObjectSomeValuesFrom(:t :E)) SubClassOf(:D ObjectSomeValuesFrom(:t :E))
             EquivalentClasses(:F ObjectSomeValuesFrom(:t :E))
             SubClassOf(:A ObjectMaxCardinality(1 :s)) {UNION}"
        ),
        &[("A", "F")],
        &[("F", "A")],
    );
}

#[test]
fn a_case_context_takes_another_case_and_an_exclusion_from_its_predecessors() {
    // A and B both have ∃r.U conditionally, so its successor is hypothetical: A's
    // universal puts A's successor in D, so the case C closes, and B's universal puts B's
    // successor outside C (item 894)
    check(
        &format!(
            "SubClassOf(:A ObjectUnionOf(ObjectSomeValuesFrom(:r :U) :Q))
             SubClassOf(:B ObjectUnionOf(ObjectSomeValuesFrom(:r :U) :Q))
             {TOLD_UNION} DisjointClasses(:C :D) DisjointClasses(:C :X)
             SubClassOf(:A ObjectAllValuesFrom(:r :D)) SubClassOf(:B ObjectAllValuesFrom(:r :X))
             EquivalentClasses(:F ObjectSomeValuesFrom(:r :D))
             EquivalentClasses(:G ObjectSomeValuesFrom(:r :C))
             EquivalentClasses(:FQ ObjectUnionOf(:F :Q))
             SubClassOf(:H ObjectMaxCardinality(1 :r)) {UNION}"
        ),
        &[("A", "FQ"), ("B", "FQ")],
        &[("A", "F"), ("B", "F"), ("A", "G"), ("B", "G")],
    );
}

#[test]
fn disjoint_subroles_with_one_counted_successor_are_unsatisfiable() {
    // the K-successors by r1 and r2 are one r-successor, which both disjoint roles then
    // reach: the equality must carry both role edges (item 894, the merge's regression)
    check(
        &format!(
            "SubObjectPropertyOf(:r1 :r) SubObjectPropertyOf(:r2 :r) DisjointObjectProperties(:r1 :r2)
             SubClassOf(:A ObjectSomeValuesFrom(:r1 :K)) SubClassOf(:A ObjectSomeValuesFrom(:r2 :K))
             SubClassOf(:A ObjectMaxCardinality(1 :r :K))
             SubClassOf(:B ObjectSomeValuesFrom(:r1 :K)) SubClassOf(:B ObjectSomeValuesFrom(:r2 :K))
             SubClassOf(:B ObjectMaxCardinality(2 :r :K)) SubClassOf(:E :Z) {UNION}"
        ),
        &[("A", "Nothing"), ("A", "E")],
        &[("B", "E")],
    );
}

/// The mixed supports of item 894's design: A has an r-successor in U and the conditional
/// ones `X ⊔ ∃r.(U ⊓ c₁)` and `Y ⊔ ∃r.(U ⊓ c₂)`, which the told chain from A to P3 derives
/// later, with c₁ and c₂ the disjoint cases of U. At most one r-successor equates the two
/// conditional successors under `X ⊔ Y ⊔ f₁ ≈ f₂`, so that the disjoint cases put A in
/// `X ⊔ Y`.
fn mixed_supports(x: &str, y: &str, c1: &str, c2: &str) {
    check(
        &format!(
            "SubClassOf(:A ObjectIntersectionOf(ObjectSomeValuesFrom(:r :U) ObjectMaxCardinality(1 :r)))
             {TOLD_UNION} DisjointClasses(:C :D)
             SubClassOf(:A :P1) SubClassOf(:P1 :P2) SubClassOf(:P2 :P3)
             SubClassOf(:P3 ObjectUnionOf(:{x} ObjectSomeValuesFrom(:r ObjectIntersectionOf(:U :{c1}))))
             SubClassOf(:P3 ObjectUnionOf(:{y} ObjectSomeValuesFrom(:r ObjectIntersectionOf(:U :{c2}))))
             EquivalentClasses(:W ObjectUnionOf(:{x} :{y})) {UNION}"
        ),
        &[("A", "W")],
        &[("A", x), ("A", y), ("W", "A")],
    );
}

#[test]
fn source_and_independent_conditional_supports_of_two_cases_keep_the_product() {
    // the product of the two conditional supports must stay, whichever arrives first:
    // the two orders of the names give the two orders of arrival (item 894)
    mixed_supports("X", "Y", "D", "C");
    mixed_supports("Y", "X", "C", "D");
}

#[test]
fn a_count_that_needs_three_terms_in_one_element_equates_all_three() {
    // the one r-successor is the three witnesses at once, which two equalities of pairs
    // do not show alone (item 894)
    check(
        &format!(
            "SubClassOf(:A ObjectSomeValuesFrom(:r :B1)) SubClassOf(:A ObjectSomeValuesFrom(:r :B2))
             SubClassOf(:A ObjectSomeValuesFrom(:r :B3)) SubClassOf(:A ObjectMaxCardinality(1 :r))
             EquivalentClasses(:F ObjectSomeValuesFrom(:r ObjectIntersectionOf(:B1 :B2 :B3)))
             EquivalentClasses(:G ObjectSomeValuesFrom(:r ObjectIntersectionOf(:B1 :B3)))
             SubClassOf(:H ObjectSomeValuesFrom(:r :B1)) SubClassOf(:H ObjectSomeValuesFrom(:r :B2))
             SubClassOf(:H ObjectSomeValuesFrom(:r :B3)) SubClassOf(:H ObjectMaxCardinality(2 :r))
             {UNION}"
        ),
        &[("A", "F"), ("A", "G")],
        &[("H", "F"), ("H", "G"), ("F", "A")],
    );
}

#[test]
fn an_equality_of_successors_that_certificates_refute_when_it_is_made_leaves_the_clause() {
    // the two r-successors are in the disjoint C and D when the at-most rule and the lazy
    // clause of ≥2 r ⊑ G would make them one: A is unsatisfiable and B is a G (item 894)
    check(
        &format!(
            "DisjointClasses(:C :D)
             SubClassOf(:A ObjectSomeValuesFrom(:r :C)) SubClassOf(:A ObjectSomeValuesFrom(:r :D))
             SubClassOf(:A ObjectMaxCardinality(1 :r))
             SubClassOf(:B ObjectSomeValuesFrom(:s :C)) SubClassOf(:B ObjectSomeValuesFrom(:s :D))
             SubClassOf(ObjectMinCardinality(2 :s) :G)
             SubClassOf(:K ObjectSomeValuesFrom(:s :C)) SubClassOf(:K ObjectSomeValuesFrom(:s :E))
             SubClassOf(:E :Z) {UNION}"
        ),
        &[("A", "Nothing"), ("B", "G")],
        &[("K", "G"), ("B", "Nothing")],
    );
}

#[test]
fn an_equality_of_successors_that_a_later_certificate_refutes_closes_the_context() {
    // the successors of P and Q are equated first, and the case analysis of A puts P's in C
    // only later, which meets Q's D in the one element: A is unsatisfiable under the
    // at-most rule and a G under the lazy clause (item 894)
    check(
        &format!(
            "DisjointClasses(:C :D) SubClassOf(:Q :D)
             SubClassOf(:X ObjectAllValuesFrom(:r1 :C)) SubClassOf(:Y ObjectAllValuesFrom(:r1 :C))
             SubObjectPropertyOf(:r1 :r) SubObjectPropertyOf(:r2 :r)
             SubObjectPropertyOf(:r1 :s) SubObjectPropertyOf(:r2 :s)
             SubClassOf(:A ObjectSomeValuesFrom(:r1 :P)) SubClassOf(:A ObjectSomeValuesFrom(:r2 :Q))
             SubClassOf(:A ObjectUnionOf(:X :Y)) SubClassOf(:A ObjectMaxCardinality(1 :r))
             SubClassOf(:B ObjectSomeValuesFrom(:r1 :P)) SubClassOf(:B ObjectSomeValuesFrom(:r2 :Q))
             SubClassOf(:B ObjectUnionOf(:X :Y)) SubClassOf(ObjectMinCardinality(2 :s) :G)
             SubClassOf(:K ObjectSomeValuesFrom(:r1 :P)) SubClassOf(:K ObjectSomeValuesFrom(:r2 :Q))
             SubClassOf(:K ObjectUnionOf(:X :W)) {UNION}"
        ),
        &[("A", "Nothing"), ("B", "G")],
        &[("K", "G"), ("B", "Nothing")],
    );
}

#[test]
fn two_overlapping_equalities_reach_the_element_of_all_three_successors() {
    // at most one r.Q makes the successors of B1 and B2 one, at most one r.R those of B2
    // and B3, so all three are one element, which neither maximum alone shows (item 894)
    check(
        &format!(
            "SubClassOf(:B1 :Q) SubClassOf(:B2 :Q) SubClassOf(:B2 :R) SubClassOf(:B3 :R)
             SubClassOf(:A ObjectSomeValuesFrom(:r :B1)) SubClassOf(:A ObjectSomeValuesFrom(:r :B2))
             SubClassOf(:A ObjectSomeValuesFrom(:r :B3))
             SubClassOf(:A ObjectMaxCardinality(1 :r :Q)) SubClassOf(:A ObjectMaxCardinality(1 :r :R))
             EquivalentClasses(:F ObjectSomeValuesFrom(:r ObjectIntersectionOf(:B1 :B3)))
             EquivalentClasses(:G ObjectSomeValuesFrom(:r ObjectIntersectionOf(:B1 :B2)))
             SubClassOf(:H ObjectSomeValuesFrom(:r :B1)) SubClassOf(:H ObjectSomeValuesFrom(:r :B2))
             SubClassOf(:H ObjectSomeValuesFrom(:r :B3)) SubClassOf(:H ObjectMaxCardinality(1 :r :Q))
             {UNION}"
        ),
        &[("A", "F"), ("A", "G"), ("H", "G")],
        &[("H", "F"), ("F", "A")],
    );
}

#[test]
fn successors_equated_with_each_other_and_the_predecessor_give_it_their_facts() {
    // K's s⁻-neighbours, its predecessor and the witnesses in B1 and B2, are one, so the
    // predecessor is in B1 and B2 and in E, which their conjunction gives (item 894)
    check(
        &format!(
            "SubClassOf(:A ObjectSomeValuesFrom(:s :K))
             SubClassOf(:K ObjectSomeValuesFrom(ObjectInverseOf(:s) :B1))
             SubClassOf(:K ObjectSomeValuesFrom(ObjectInverseOf(:s) :B2))
             SubClassOf(:K ObjectMaxCardinality(1 ObjectInverseOf(:s)))
             SubClassOf(ObjectIntersectionOf(:B1 :B2) :E)
             SubClassOf(:L ObjectSomeValuesFrom(:s :K2))
             SubClassOf(:K2 ObjectSomeValuesFrom(ObjectInverseOf(:s) :B1))
             SubClassOf(:K2 ObjectSomeValuesFrom(ObjectInverseOf(:s) :B2))
             SubClassOf(:K2 ObjectMaxCardinality(2 ObjectInverseOf(:s))) {UNION}"
        ),
        &[("A", "E"), ("A", "B1"), ("A", "B2")],
        &[("L", "E"), ("L", "B1")],
    );
}

#[test]
fn one_element_of_two_successors_takes_a_conditional_fact_of_each() {
    // the r1- and r2-successors are one, which is in C1 unless X and in C2 unless Y, so A
    // is in X ⊔ Y ⊔ ∃r.E with E the conjunction of C1 and C2 (item 894)
    check(
        &format!(
            "SubObjectPropertyOf(:r1 :r) SubObjectPropertyOf(:r2 :r)
             SubClassOf(:A ObjectSomeValuesFrom(:r1 :P)) SubClassOf(:A ObjectSomeValuesFrom(:r2 :Q))
             SubClassOf(:A ObjectMaxCardinality(1 :r))
             SubClassOf(:A ObjectUnionOf(:X ObjectAllValuesFrom(:r1 :C1)))
             SubClassOf(:A ObjectUnionOf(:Y ObjectAllValuesFrom(:r2 :C2)))
             EquivalentClasses(:E ObjectIntersectionOf(:C1 :C2))
             EquivalentClasses(:W ObjectUnionOf(:X :Y ObjectSomeValuesFrom(:r :E))) {UNION}"
        ),
        &[("A", "W")],
        &[("A", "X"), ("A", "Y"), ("W", "A")],
    );
}

#[test]
fn a_qualification_reaches_an_equated_successor_through_the_other_ones_role() {
    // at most one t makes the r1- and r2-successors one, which A's universal on r1 puts in
    // B, so at most one r.B makes it the r3-successor too: the one element is in Q and G
    // (item 894)
    check(
        &format!(
            "SubObjectPropertyOf(:r1 :t) SubObjectPropertyOf(:r2 :t)
             SubObjectPropertyOf(:r1 :r) SubObjectPropertyOf(:r2 :r) SubObjectPropertyOf(:r3 :r)
             SubClassOf(:A ObjectSomeValuesFrom(:r1 :P)) SubClassOf(:A ObjectSomeValuesFrom(:r2 :Q))
             SubClassOf(:A ObjectSomeValuesFrom(:r3 ObjectIntersectionOf(:B :G)))
             SubClassOf(:A ObjectMaxCardinality(1 :t)) SubClassOf(:A ObjectAllValuesFrom(:r1 :B))
             SubClassOf(:A ObjectMaxCardinality(1 :r :B))
             EquivalentClasses(:F ObjectSomeValuesFrom(:r ObjectIntersectionOf(:Q :G)))
             SubClassOf(:H ObjectSomeValuesFrom(:r1 :P)) SubClassOf(:H ObjectSomeValuesFrom(:r2 :Q))
             SubClassOf(:H ObjectSomeValuesFrom(:r3 ObjectIntersectionOf(:B :G)))
             SubClassOf(:H ObjectMaxCardinality(1 :t)) SubClassOf(:H ObjectMaxCardinality(1 :r :B))
             {UNION}"
        ),
        &[("A", "F")],
        &[("H", "F"), ("F", "A")],
    );
}

/// The qualifier of a number restriction is in a negative position: a neighbour counts
/// once it derives the qualifier. A qualifier that is an intersection or an existential
/// restriction gets a name of its own, which the neighbour derives from the operands or
/// from its own neighbour in the filler, over a simple role or a transitive one. No other
/// axiom below registers a qualifier as the left side of an inclusion. A run that gave
/// them no name counted no neighbour and left each class satisfiable (roadmap item 897).
#[test]
fn a_compound_qualifier_of_a_number_restriction_is_counted() {
    // a maximum over an intersection
    check(
        &format!(
            "SubClassOf(:A ObjectMinCardinality(2 :r :C)) SubClassOf(:C :P) SubClassOf(:C :Q)
             SubClassOf(:A ObjectMaxCardinality(1 :r ObjectIntersectionOf(:P :Q))) {UNION}"
        ),
        &[("A", "Nothing")],
        &[("C", "Nothing")],
    );
    // a maximum over an existential restriction on a simple role
    check(
        &format!(
            "SubClassOf(:A ObjectMinCardinality(2 :r :X))
             SubClassOf(:A ObjectMaxCardinality(1 :r ObjectSomeValuesFrom(:s :C)))
             SubClassOf(:X ObjectSomeValuesFrom(:s :D)) SubClassOf(:D :C) {UNION}"
        ),
        &[("A", "Nothing")],
        &[("X", "Nothing")],
    );
    // a maximum over an existential restriction on a transitive role
    check(
        &format!(
            "TransitiveObjectProperty(:t)
             SubClassOf(:A ObjectMinCardinality(2 :r :X))
             SubClassOf(:A ObjectMaxCardinality(1 :r ObjectSomeValuesFrom(:t :C)))
             SubClassOf(:X ObjectSomeValuesFrom(:t :Y))
             SubClassOf(:Y ObjectSomeValuesFrom(:t :C)) {UNION}"
        ),
        &[("A", "Nothing")],
        &[("X", "Nothing")],
    );
    // the same over a restriction that holds in each case of a disjunction, where the
    // role's automaton carries the qualifier and not the EL rules' chains
    check(
        &format!(
            "TransitiveObjectProperty(:t)
             SubClassOf(:A ObjectMinCardinality(2 :r :X))
             SubClassOf(:A ObjectMaxCardinality(1 :r ObjectSomeValuesFrom(:t :C)))
             SubClassOf(:X ObjectUnionOf(ObjectSomeValuesFrom(:t :Y1)
               ObjectSomeValuesFrom(:t :Y2)))
             SubClassOf(:Y1 ObjectSomeValuesFrom(:t :C))
             SubClassOf(:Y2 ObjectSomeValuesFrom(:t :C)) {UNION}"
        ),
        &[("A", "Nothing")],
        &[("X", "Nothing")],
    );
    // a minimum and an exact cardinality in a negative position, item 728's clauses
    check(
        &format!(
            "SubClassOf(ObjectMinCardinality(2 :r ObjectIntersectionOf(:P :Q)) :E)
             SubClassOf(ObjectIntersectionOf(:K ObjectExactCardinality(2 :r
               ObjectIntersectionOf(:P :Q))) :F)
             DisjointClasses(:K1 :K2) SubClassOf(:C :P) SubClassOf(:C :Q)
             SubClassOf(:B ObjectIntersectionOf(:K
               ObjectSomeValuesFrom(:r ObjectIntersectionOf(:C :K1))
               ObjectSomeValuesFrom(:r ObjectIntersectionOf(:C :K2))
               ObjectMaxCardinality(2 :r :P)))
             {UNION}"
        ),
        &[("B", "E"), ("B", "F")],
        &[("B", "Nothing"), ("K", "E")],
    );
    // a minimum within an existential restriction in a negative position, which stays a
    // minimum in a negative position and is item 728's clause, where the minimum on the
    // left of an inclusion above becomes a maximum on its right
    check(
        &format!(
            "SubClassOf(:C :P) SubClassOf(:C :Q)
             SubClassOf(:D ObjectMinCardinality(2 :r :C))
             SubClassOf(:A ObjectSomeValuesFrom(:v :D))
             SubClassOf(ObjectSomeValuesFrom(:v
               ObjectMinCardinality(2 :r ObjectIntersectionOf(:P :Q))) :E)
             SubClassOf(:G ObjectSomeValuesFrom(:v :H))
             SubClassOf(:H ObjectMinCardinality(2 :r :P)) {UNION}"
        ),
        &[("A", "E")],
        &[("A", "Nothing"), ("G", "E")],
    );
}

/// Compound qualifiers whose parts are compound: an existential restriction within an
/// intersection and within another existential restriction, and one over an inverse role.
/// The control class of each case has one neighbour fewer, or a neighbour outside the
/// qualifier, and stays satisfiable.
#[test]
fn a_nested_qualifier_of_a_number_restriction_is_counted() {
    // an intersection with an existential restriction
    check(
        &format!(
            "SubClassOf(:A ObjectMinCardinality(2 :r :X))
             SubClassOf(:A ObjectMaxCardinality(1 :r
               ObjectIntersectionOf(:P ObjectSomeValuesFrom(:s :C))))
             SubClassOf(:X :P) SubClassOf(:X ObjectSomeValuesFrom(:s :C))
             SubClassOf(:B ObjectMinCardinality(2 :r :P))
             SubClassOf(:B ObjectMaxCardinality(1 :r
               ObjectIntersectionOf(:P ObjectSomeValuesFrom(:s :C)))) {UNION}"
        ),
        &[("A", "Nothing")],
        &[("X", "Nothing"), ("B", "Nothing")],
    );
    // an existential restriction over an intersection with an existential restriction
    check(
        &format!(
            "SubClassOf(:A ObjectMinCardinality(2 :r :X))
             SubClassOf(:A ObjectMaxCardinality(1 :r ObjectSomeValuesFrom(:s
               ObjectIntersectionOf(:P ObjectSomeValuesFrom(:t :C)))))
             SubClassOf(:X ObjectSomeValuesFrom(:s :Y))
             SubClassOf(:Y :P) SubClassOf(:Y ObjectSomeValuesFrom(:t :C))
             SubClassOf(:B ObjectMinCardinality(2 :r :X2))
             SubClassOf(:B ObjectMaxCardinality(1 :r ObjectSomeValuesFrom(:s
               ObjectIntersectionOf(:P ObjectSomeValuesFrom(:t :C)))))
             SubClassOf(:X2 ObjectSomeValuesFrom(:s :P)) {UNION}"
        ),
        &[("A", "Nothing")],
        &[("X", "Nothing"), ("B", "Nothing")],
    );
    // an existential restriction over an inverse role, which the counted neighbour's
    // predecessor fills: each of the two witnesses is an r-successor of A, so it has an
    // inverse-r neighbour in A's class K
    check(
        &format!(
            "SubClassOf(:A :K) SubClassOf(:A ObjectMinCardinality(2 :r :X))
             SubClassOf(:A ObjectMaxCardinality(1 :r
               ObjectSomeValuesFrom(ObjectInverseOf(:r) :K)))
             SubClassOf(:B ObjectMinCardinality(2 :r :X))
             SubClassOf(:B ObjectMaxCardinality(1 :r
               ObjectSomeValuesFrom(ObjectInverseOf(:r) :K))) {UNION}"
        ),
        &[("A", "Nothing")],
        &[("X", "Nothing"), ("B", "Nothing")],
    );
}

/// The predecessor is a counted neighbour when it derives the qualifier. `B`'s element
/// below `A` has `A`'s element as an inverse-r neighbour in `P` and `Q` and a second one
/// of its own in a class disjoint from `A`, which a maximum of one equates. No axiom
/// states the intersection of `P` and `Q`.
#[test]
fn a_predecessor_in_a_compound_qualifier_is_counted() {
    check(
        &format!(
            "SubClassOf(:A :P) SubClassOf(:A :Q) SubClassOf(:A :K1)
             SubClassOf(:A ObjectSomeValuesFrom(:r :B))
             SubClassOf(:B ObjectSomeValuesFrom(ObjectInverseOf(:r) :N))
             SubClassOf(:N :P) SubClassOf(:N :Q) SubClassOf(:N :K2)
             DisjointClasses(:K1 :K2)
             SubClassOf(:B ObjectMaxCardinality(1 ObjectInverseOf(:r)
               ObjectIntersectionOf(:P :Q)))
             SubClassOf(:G :P) SubClassOf(:G :K1)
             SubClassOf(:G ObjectSomeValuesFrom(:r :B)) {UNION}"
        ),
        &[("A", "Nothing")],
        &[("B", "Nothing"), ("G", "Nothing")],
    );
}

/// An existential restriction that is a qualifier and also occurs in a positive position,
/// here in `W`. The neighbours derive the qualifier from a successor of their own in a
/// class below its filler, and make no further successor for it. `A` has two
/// r-successors with such a successor, and `B` has one with and one without.
#[test]
fn a_qualifier_that_is_also_a_positive_restriction_is_counted() {
    check(
        &format!(
            "SubClassOf(:A ObjectMinCardinality(2 :r :X))
             SubClassOf(:X ObjectSomeValuesFrom(:s :D)) SubClassOf(:D :C)
             SubClassOf(:A ObjectMaxCardinality(1 :r ObjectSomeValuesFrom(:s :C)))
             SubClassOf(:B ObjectSomeValuesFrom(:r :X)) SubClassOf(:B ObjectSomeValuesFrom(:r :Y))
             DisjointClasses(:X :Y)
             SubClassOf(:B ObjectMaxCardinality(1 :r ObjectSomeValuesFrom(:s :C)))
             SubClassOf(:W ObjectSomeValuesFrom(:s :C)) {UNION}"
        ),
        &[("A", "Nothing")],
        &[("B", "Nothing"), ("X", "Nothing"), ("W", "Nothing")],
    );
}

/// A generated ontology, `fz-0221` of item 894's fuzzing, that is inconsistent through a
/// maximum over an intersection: `owl:Thing` is below `C2`, whose four r1-successors in
/// `C6` each have four in `C4 ⊓ C0`, and `C4` allows two in `C2 ⊓ C1`. A run that gave the
/// qualifier no name reported the ontology consistent and itself complete.
#[test]
fn an_ontology_inconsistent_through_a_maximum_over_an_intersection() {
    let out = whole(&format!(
        "SubObjectPropertyOf(:r0 :r1) EquivalentObjectProperties(:r0 :r2)
         SymmetricObjectProperty(:s)
         SubClassOf(:C0 :C3) SubClassOf(owl:Thing :C2)
         SubClassOf(:C1 ObjectExactCardinality(2 :r0 :C0))
         SubClassOf(:C4 ObjectMinCardinality(2 :r1 :C0))
         SubClassOf(:C1 :C4)
         EquivalentClasses(:C2 ObjectIntersectionOf(:C1 ObjectMinCardinality(2 :r0 :C3)))
         SubClassOf(:C4 ObjectMaxCardinality(2 :r1 ObjectIntersectionOf(:C2 :C1)))
         SubClassOf(:C2 ObjectAllValuesFrom(ObjectInverseOf(:r1) :C2))
         SubClassOf(:C5 ObjectAllValuesFrom(:s :C5))
         SubClassOf(:C0 ObjectAllValuesFrom(:r0 :C2))
         EquivalentClasses(:C2 ObjectIntersectionOf(:C3
           ObjectMinCardinality(3 ObjectInverseOf(:s) :C4)))
         SubClassOf(:C2 ObjectExactCardinality(4 :r1 :C6))
         SubClassOf(:C6 ObjectMinCardinality(4 :r1 ObjectIntersectionOf(:C4 :C0)))
         SubClassOf(:C4 ObjectAllValuesFrom(:r2 :C3))
         {UNION}"
    ));
    assert_eq!(out.consistency, Consistency::Inconsistent);
}

/// Builds an ontology in which `D` holds more disjunctions than a context processes
/// before it gives way. The disjunction `U ⊔ V` puts `D` below `X`, no `r`-successor is
/// in `X`, and each `Q` has `D` as an `r`-successor, so every `Q` and `C` are
/// unsatisfiable. `a`, `b` and `c` disjunctions stand before the disjunction that gives
/// `X1`, between it and the one that gives `X`, and after both, which places the clause
/// that gives `X`. `counts` adds a maximum cardinality that nothing uses, so that a run
/// with counting has a bound on its conclusions.
fn gives_way(a: usize, b: usize, c: usize, counts: bool) -> Vec<Axiom> {
    let mut body = String::from(
        "SubClassOf(:C ObjectSomeValuesFrom(:r :D))
         SubClassOf(:X1 :Z1)
         SubClassOf(:X :Z)\n",
    );
    let mut i = 0;
    let mut disjunctions = |body: &mut String, n: usize| {
        for _ in 0..n {
            *body += &format!(
                "SubClassOf(:D ObjectUnionOf(:P{i} ObjectSomeValuesFrom(:s :Q{i})))
                 SubClassOf(:P{i} :R{i})
                 SubClassOf(:Q{i} ObjectSomeValuesFrom(:r :D))\n"
            );
            i += 1;
        }
    };
    disjunctions(&mut body, a);
    body += "SubClassOf(:D ObjectUnionOf(:U1 :V1))
             SubClassOf(:U1 :X1)
             SubClassOf(:V1 :X1)\n";
    disjunctions(&mut body, b);
    body += "SubClassOf(:D ObjectUnionOf(:U :V))
             SubClassOf(:U :X)
             SubClassOf(:V :X)
             SubClassOf(ObjectSomeValuesFrom(:r :X) owl:Nothing)\n";
    disjunctions(&mut body, c);
    if counts {
        body += "SubClassOf(:Zz ObjectMaxCardinality(1 :t))\n";
    }
    axioms(&body)
}

/// A context that gives way after its share of clauses sends the products of the links
/// and propagations of that activation first. In the second and third ontology the clause
/// that gives `D` the class `X` is the last of a share, so `D` stores the propagation of
/// `owl:Nothing` over `r` and gives way at once. The marks of its next activation start
/// at the ends of its lists, and the sources of its `r` links, which were there before the
/// propagation, never got `owl:Nothing`: 375 of the 511 `Q` were satisfiable on one
/// thread. The first and the last ontology place the clause elsewhere.
#[test]
fn a_context_that_gives_way_sends_the_products_of_its_links_first() {
    let mut failures = Vec::new();
    for (a, b, cc) in [
        (111, 100, 200),
        (111, 100, 300),
        (111, 200, 200),
        (111, 200, 300),
    ] {
        for counts in [false, true] {
            for threads in [1, 4] {
                let ax = gives_way(a, b, cc, counts);
                let out = Classifier::of(&ax)
                    .classify(&Limits {
                        threads,
                        counting: counts,
                        dl_work: Some(1 << 26),
                        ..Limits::default()
                    })
                    .unwrap();
                let run = format!("{a} {b} {cc}, counting {counts}, {threads} threads");
                assert!(out.complete && !out.stats.dl_over_budget, "{run}");
                assert!(out.taxonomy.is_subclass(&c("D"), &c("X")), "{run}");
                let satisfiable = (0..a + b + cc)
                    .filter(|i| !out.taxonomy.is_unsatisfiable(&c(&format!("Q{i}"))))
                    .count();
                if satisfiable > 0 || !out.taxonomy.is_unsatisfiable(&c("C")) {
                    failures.push(format!("{run}: {satisfiable} of the Q are satisfiable"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// K's r-successor C is a D, and the s-successor that K derives only after a case analysis
/// is the same C context. At most one p-successor in B, which both are, makes them one
/// individual, so K ⊑ ∃s.D ⊑ Ans. The qualified role of B comes back from C over the
/// predecessor before the s-restriction arrives. A run that counts either finds K ⊑ Ans
/// or does not answer in full, and with item 1229's repair it answers in full. Without the
/// repair, a run without the root does neither.
#[test]
fn a_late_restriction_into_a_successor_that_already_answered_counts_with_it() {
    let repair = crate::classify::dl_rules::late_unit_mode() == 2;
    for late in [
        "SubClassOf(:K ObjectUnionOf(:X1 :X2))
         SubClassOf(:X1 :A)
         SubClassOf(:X2 :A)",
        // an unrelated union keeps this Horn arrival order on the disjunctive rules
        "SubClassOf(:K ObjectSomeValuesFrom(:r1 :D2))
         SubClassOf(:D2 ObjectAllValuesFrom(ObjectInverseOf(:r1) :A))
         SubClassOf(:Z ObjectUnionOf(:Z1 :Z2))",
    ] {
        let ax = axioms(&format!(
            "SubObjectPropertyOf(:r :p)
             SubObjectPropertyOf(:s :p)
             SubClassOf(:C :B)
             SubClassOf(:K ObjectMaxCardinality(1 :p :B))
             SubClassOf(:K ObjectSomeValuesFrom(:r :C))
             SubClassOf(:K ObjectAllValuesFrom(:r :D))
             {late}
             SubClassOf(:A ObjectSomeValuesFrom(:s :C))
             SubClassOf(ObjectSomeValuesFrom(:s :D) :Ans)
             SubClassOf(:E ObjectSomeValuesFrom(:s :C))"
        ));
        for (threads, expansion) in [
            (1, Expansion::Cautious),
            (4, Expansion::Cautious),
            (1, Expansion::Eager),
            (4, Expansion::Eager),
        ] {
            let mut k = Classifier::of(&ax);
            let out = k
                .classify(&Limits {
                    threads,
                    expansion,
                    counting: true,
                    ..Limits::default()
                })
                .unwrap();
            assert_eq!(out.consistency, Consistency::Consistent);
            assert_eq!(out.stats.tier, Tier::Disjunctive);
            let full = out.complete && k.excluded().is_empty();
            assert!(full || !repair, "the repair answers in full");
            if full {
                assert!(
                    out.taxonomy.is_subclass(&c("K"), &c("Ans")),
                    "K ⊑ Ans is missing"
                );
            } else {
                assert!(out.stats.dl_counting_over, "{:#?}", k.excluded());
            }
            assert!(
                !out.taxonomy.is_subclass(&c("E"), &c("Ans")),
                "E ⊑ Ans is not entailed"
            );
        }
    }
}

/// K's r-successor is a C and a D, and K derives its s-restriction into C only after a case
/// analysis. Under the eager strategy both restrictions reach the one successor whose core
/// is C and D, which sent its clauses over the predecessor when the r-edge was made, and
/// the s-edge comes later. The functional p makes the two successors one, so K ⊑ ∃s.D ⊑ Ans.
/// A run that counts without the root misses it without item 1229's repair, which the default uses.
#[test]
fn a_late_restriction_that_shares_an_eager_successor_counts_with_it() {
    // the repair answers in full with counting
    let repair = crate::classify::dl_rules::late_unit_mode() == 2;
    let ax = axioms(
        "SubClassOf(:K ObjectSomeValuesFrom(:r :C))
         SubClassOf(:K ObjectAllValuesFrom(:r :D))
         SubClassOf(:K ObjectSomeValuesFrom(:r1 ObjectUnionOf(:Y1 :Y2)))
         SubClassOf(:Y1 :Y)
         SubClassOf(:Y2 :Y)
         SubClassOf(ObjectSomeValuesFrom(:r1 :Y) :A)
         SubClassOf(:A :L0)
         SubClassOf(:L0 :L1)
         SubClassOf(:L1 ObjectSomeValuesFrom(:s :C))
         SubClassOf(:C ObjectIntersectionOf(:B :B2))
         SubObjectPropertyOf(:r :p)
         SubObjectPropertyOf(:s :p)
         FunctionalObjectProperty(:p)
         SubClassOf(ObjectSomeValuesFrom(:s :D) :Ans)
         SubClassOf(:E ObjectSomeValuesFrom(:s :C))",
    );
    for (threads, expansion) in [
        (1, Expansion::Cautious),
        (4, Expansion::Cautious),
        (1, Expansion::Eager),
        (4, Expansion::Eager),
    ] {
        let mut k = Classifier::of(&ax);
        let out = k
            .classify(&Limits {
                threads,
                expansion,
                counting: true,
                ..Limits::default()
            })
            .unwrap();
        assert_eq!(out.consistency, Consistency::Consistent);
        let full = out.complete && k.excluded().is_empty();
        assert!(full || !repair, "the repair answers in full");
        if full {
            assert!(!out.stats.dl_counting_over && !out.stats.dl_over_budget);
            assert!(
                out.taxonomy.is_subclass(&c("K"), &c("Ans")),
                "K ⊑ Ans is missing ({threads}, {expansion:?})"
            );
        } else {
            assert!(out.stats.dl_counting_over, "{:#?}", k.excluded());
        }
        assert!(
            !out.taxonomy.is_subclass(&c("E"), &c("Ans")),
            "E ⊑ Ans is not entailed"
        );
    }
}

#[test]
fn an_inclusion_in_a_top_property_keeps_no_run_from_tier_d() {
    // roadmap item 1282: `r ⊑ U` holds of every ontology, in each of its forms and for the
    // top data property, so it leaves the disjunctive rules open to the run
    check(
        &format!(
            "SubObjectPropertyOf(:r owl:topObjectProperty)
             SubObjectPropertyOf(ObjectPropertyChain(:r :s) owl:topObjectProperty)
             SubObjectPropertyOf(ObjectInverseOf(:s) owl:topObjectProperty)
             SubDataPropertyOf(:d owl:topDataProperty)
             SubClassOf(:A ObjectUnionOf(:B :C)) SubClassOf(:B :D) SubClassOf(:C :D)
             SubClassOf(:X ObjectSomeValuesFrom(:r :A))
             SubClassOf(ObjectSomeValuesFrom(:r :D) :Y) {UNION}"
        ),
        &[("A", "D"), ("X", "Y")],
        &[("A", "B"), ("Y", "X")],
    );
}

#[test]
fn a_chain_into_the_top_property_meets_no_range_restriction() {
    // roadmap item 1282: the chain holds of every ontology, so the range of the top
    // property, which its last property lacks, does not leave it out
    let ax = axioms(
        "SubObjectPropertyOf(ObjectPropertyChain(:r :s) owl:topObjectProperty)
         ObjectPropertyRange(owl:topObjectProperty :C) SubClassOf(:A :B)",
    );
    for el_only in [false, true] {
        let mut k = Classifier::of(&ax);
        let out = k
            .classify(&Limits {
                el_only,
                ..Limits::default()
            })
            .unwrap();
        assert!(k.excluded().is_empty(), "{:#?}", k.excluded());
        assert_eq!(out.stats.outside_el.horn, 0);
        assert!(out.taxonomy.is_subclass(&c("A"), &c("B")));
    }
}
