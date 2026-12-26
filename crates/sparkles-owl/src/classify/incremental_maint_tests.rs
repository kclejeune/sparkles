//! Equivalence, regression, memory-budget, and scale tests for
//! incremental OWL 2 EL/DL coverage ([`crate::transform::RetainedCoverage`]),
//! incremental taxonomy patching ([`taxonomy::RetainedTaxonomy`]), and warm
//! index maintenance with excluded axioms.

use super::*;
use crate::model::*;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

fn cls(name: &str) -> Class {
    Class::new(format!("urn:inc-maint:{name}"))
}

fn ce(name: &str) -> ClassExpression {
    ClassExpression::Class(cls(name))
}

fn prop(name: &str) -> ObjectPropertyExpression {
    ObjectProperty::new(format!("urn:inc-maint:{name}")).into()
}

fn ind(name: &str) -> Individual {
    Individual::named(format!("urn:inc-maint:{name}"))
}

fn ax(kind: AxiomKind) -> Axiom {
    Axiom::new(kind)
}

fn eq_ax(items: impl IntoIterator<Item = ClassExpression>) -> Axiom {
    ax(AxiomKind::EquivalentClasses(items.into_iter().collect()))
}

fn disj_ax(items: impl IntoIterator<Item = ClassExpression>) -> Axiom {
    ax(AxiomKind::DisjointClasses(items.into_iter().collect()))
}

fn add_one(k: &mut Classifier, held: &mut Vec<Axiom>, a: &Axiom) {
    k.add([a]);
    held.push(a.clone());
}

fn remove_one(k: &mut Classifier, held: &mut Vec<Axiom>, a: &Axiom) {
    k.remove([a]);
    if let Some(pos) = held.iter().position(|x| x == a) {
        held.remove(pos);
    }
}

fn assert_exact_classification(inc: &Classification, fresh: &Classification, label: &str) {
    assert_eq!(
        inc.consistency, fresh.consistency,
        "{label}: consistency mismatch"
    );
    assert_eq!(inc.complete, fresh.complete, "{label}: complete mismatch");
    assert_eq!(
        inc.incomplete, fresh.incomplete,
        "{label}: incomplete classes mismatch"
    );
    assert_eq!(
        inc.taxonomy, fresh.taxonomy,
        "{label}: taxonomy mismatch (bit-for-bit)"
    );
}

fn fresh_classify(axioms: &[Axiom], limits: &Limits) -> Classification {
    Classifier::of(axioms)
        .classify(limits)
        .expect("fresh classification")
}

fn tax_patches() -> usize {
    retained_norm::TAXONOMY_PATCHES.with(|c| c.get())
}

fn cov_patches() -> usize {
    retained_norm::COVERAGE_PATCHES.with(|c| c.get())
}

fn idx_patches() -> usize {
    retained_norm::INDEX_PATCHES.with(|c| c.get())
}

#[test]
fn incremental_taxonomy_add_remove_merge_split_and_unsat() {
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };

    // Base hierarchy:
    //   :Root
    //    ├── :A1 ── :B1 ── :C1
    //    ├── :A2 ── :B2
    //    └── :D1 ── :D2
    let mut held = vec![
        ax(AxiomKind::SubClassOf(ce("A1"), ce("Root"))),
        ax(AxiomKind::SubClassOf(ce("B1"), ce("A1"))),
        ax(AxiomKind::SubClassOf(ce("C1"), ce("B1"))),
        ax(AxiomKind::SubClassOf(ce("A2"), ce("Root"))),
        ax(AxiomKind::SubClassOf(ce("B2"), ce("A2"))),
        ax(AxiomKind::SubClassOf(ce("D1"), ce("Root"))),
        ax(AxiomKind::SubClassOf(ce("D2"), ce("D1"))),
    ];
    let mut k = Classifier::of(&held);
    let out0 = k.classify(&limits).unwrap();
    assert_exact_classification(&out0, &fresh_classify(&held, &limits), "step0 cold");

    // Step 1: First edit warms RetainedNorm + RetainedTaxonomy.
    let e1 = ax(AxiomKind::SubClassOf(ce("C1"), ce("A2")));
    add_one(&mut k, &mut held, &e1);
    let out1 = k.classify(&limits).unwrap();
    assert_exact_classification(&out1, &fresh_classify(&held, &limits), "step1 warm");

    // Step 2: Zero-shift fast path (direct parent removal, no equivalence change).
    let tp0 = tax_patches();
    remove_one(&mut k, &mut held, &e1);
    let out2 = k.classify(&limits).unwrap();
    assert_exact_classification(&out2, &fresh_classify(&held, &limits), "step2 zero-shift");
    assert!(
        tax_patches() > tp0,
        "expected incremental taxonomy patch on zero-shift edit"
    );

    // Step 3: Transitive diamond tightening (B1 < A2 makes C1 < A2 redundant).
    let tp1 = tax_patches();
    let e3a = ax(AxiomKind::SubClassOf(ce("C1"), ce("A2")));
    let e3b = ax(AxiomKind::SubClassOf(ce("B1"), ce("A2")));
    add_one(&mut k, &mut held, &e3a);
    let out3a = k.classify(&limits).unwrap();
    assert_exact_classification(&out3a, &fresh_classify(&held, &limits), "step3a diamond");
    add_one(&mut k, &mut held, &e3b);
    let out3b = k.classify(&limits).unwrap();
    assert_exact_classification(
        &out3b,
        &fresh_classify(&held, &limits),
        "step3b diamond tighten",
    );
    assert!(tax_patches() >= tp1 + 2);

    // Step 4: Equivalence merge (2-way, then 3-way cycle including rep IRI shift).
    let tp2 = tax_patches();
    let e4a = ax(AxiomKind::SubClassOf(ce("A1"), ce("B1")));
    add_one(&mut k, &mut held, &e4a);
    let out4a = k.classify(&limits).unwrap();
    assert_exact_classification(&out4a, &fresh_classify(&held, &limits), "step4a 2-way eq");
    let e4b = ax(AxiomKind::SubClassOf(ce("B1"), ce("C1")));
    add_one(&mut k, &mut held, &e4b);
    let out4b = k.classify(&limits).unwrap();
    assert_exact_classification(&out4b, &fresh_classify(&held, &limits), "step4b 3-way eq");
    assert!(tax_patches() >= tp2 + 2);

    // Step 5: Equivalence split back into distinct nodes.
    let tp3 = tax_patches();
    remove_one(&mut k, &mut held, &e4a);
    let out5a = k.classify(&limits).unwrap();
    assert_exact_classification(&out5a, &fresh_classify(&held, &limits), "step5a split 1");
    remove_one(&mut k, &mut held, &e4b);
    let out5b = k.classify(&limits).unwrap();
    assert_exact_classification(&out5b, &fresh_classify(&held, &limits), "step5b split 2");
    assert!(tax_patches() >= tp3 + 2);

    // Step 6: Class additions (lexicographically before, between, and after existing IRIs)
    // and class removals.
    let tp4 = tax_patches();
    let e6a = ax(AxiomKind::SubClassOf(ce("AAA_First"), ce("A1")));
    let e6b = ax(AxiomKind::SubClassOf(ce("ZZZ_Last"), ce("B2")));
    let e6c = ax(AxiomKind::SubClassOf(ce("B1"), ce("MMM_Mid")));
    for e in [&e6a, &e6b, &e6c] {
        add_one(&mut k, &mut held, e);
    }
    let out6a = k.classify(&limits).unwrap();
    assert_exact_classification(&out6a, &fresh_classify(&held, &limits), "step6a add cls");
    for e in [&e6a, &e6b, &e6c] {
        remove_one(&mut k, &mut held, e);
    }
    let out6b = k.classify(&limits).unwrap();
    assert_exact_classification(&out6b, &fresh_classify(&held, &limits), "step6b rem cls");
    assert!(tax_patches() >= tp4 + 2);

    // Step 7: Unsatisfiable classes (entering BOTTOM_NODE via disjointness + equivalence,
    // then recovering back to ordinary nodes).
    let tp5 = tax_patches();
    let e7_eq = eq_ax([ce("D1"), ce("D1_Alias")]);
    add_one(&mut k, &mut held, &e7_eq);
    let out7a = k.classify(&limits).unwrap();
    assert_exact_classification(&out7a, &fresh_classify(&held, &limits), "step7a alias");

    let e7_disj = disj_ax([ce("D1"), ce("Root")]);
    add_one(&mut k, &mut held, &e7_disj);
    let out7b = k.classify(&limits).unwrap();
    assert_exact_classification(&out7b, &fresh_classify(&held, &limits), "step7b unsat");
    assert!(out7b.taxonomy.unsatisfiable().any(|c| *c == cls("D1")));
    assert!(
        out7b
            .taxonomy
            .unsatisfiable()
            .any(|c| *c == cls("D1_Alias"))
    );
    assert!(out7b.taxonomy.unsatisfiable().any(|c| *c == cls("D2")));

    remove_one(&mut k, &mut held, &e7_disj);
    let out7c = k.classify(&limits).unwrap();
    assert_exact_classification(&out7c, &fresh_classify(&held, &limits), "step7c recover");
    assert_eq!(out7c.taxonomy.unsatisfiable().count(), 0);
    assert!(tax_patches() >= tp5 + 3);

    // Step 8: Global TOP_NODE and inconsistency transitions (clean fallback to full build)
    // followed by recovery back to incremental patching.
    let e8_top = ax(AxiomKind::SubClassOf(
        ClassExpression::Class(Class::thing()),
        ce("Root"),
    ));
    add_one(&mut k, &mut held, &e8_top);
    let out8a = k.classify(&limits).unwrap();
    assert_exact_classification(&out8a, &fresh_classify(&held, &limits), "step8a top eq");

    remove_one(&mut k, &mut held, &e8_top);
    let out8b = k.classify(&limits).unwrap();
    assert_exact_classification(&out8b, &fresh_classify(&held, &limits), "step8b top off");

    let e8_incons = ax(AxiomKind::SubClassOf(
        ClassExpression::Class(Class::thing()),
        ClassExpression::Class(Class::nothing()),
    ));
    add_one(&mut k, &mut held, &e8_incons);
    let out8c = k.classify(&limits).unwrap();
    assert_exact_classification(&out8c, &fresh_classify(&held, &limits), "step8c incons");
    assert_eq!(out8c.consistency, Consistency::Inconsistent);

    remove_one(&mut k, &mut held, &e8_incons);
    let out8d = k.classify(&limits).unwrap();
    assert_exact_classification(&out8d, &fresh_classify(&held, &limits), "step8d cons");
    assert_eq!(out8d.consistency, Consistency::Consistent);

    // Step 9: Repeated zero-change classify matches fresh and preserves memory.
    let again = k.classify(&limits).unwrap();
    assert_exact_classification(&again, &fresh_classify(&held, &limits), "step9 noop");
}

#[test]
fn incremental_taxonomy_randomized_multi_step_equivalence() {
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    let names: Vec<String> = (0..18).map(|i| format!("N{i:02}")).collect();
    let gen_ax = |rng: &mut Rng| -> Axiom {
        let a = &names[rng.below(names.len())];
        let b = &names[rng.below(names.len())];
        let c = &names[rng.below(names.len())];
        match rng.below(10) {
            0..=4 => ax(AxiomKind::SubClassOf(ce(a), ce(b))),
            5 => eq_ax([ce(a), ce(b)]),
            6 => ax(AxiomKind::SubClassOf(
                ClassExpression::and([ce(a), ce(b)]),
                ce(c),
            )),
            7 => ax(AxiomKind::SubClassOf(
                ce(a),
                ClassExpression::some(prop("r"), ce(b)),
            )),
            8 => ax(AxiomKind::SubClassOf(
                ClassExpression::some(prop("r"), ce(a)),
                ce(b),
            )),
            _ => disj_ax([ce(a), ce(b)]),
        }
    };

    for threads in [1usize, 4] {
        let limits = Limits {
            threads,
            ..Limits::default()
        };
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ (threads as u64));
        let mut held: Vec<Axiom> = (0..22).map(|_| gen_ax(&mut rng)).collect();
        let mut k = Classifier::of(&held);
        let init = k.classify(&limits).unwrap();
        assert_exact_classification(
            &init,
            &fresh_classify(&held, &limits),
            &format!("t={threads} init"),
        );

        let tp_before = tax_patches();
        for step in 0..45 {
            if !held.is_empty() && rng.below(2) == 0 {
                let idx = rng.below(held.len());
                let rem = held.remove(idx);
                k.remove([&rem]);
            } else {
                let add = gen_ax(&mut rng);
                add_one(&mut k, &mut held, &add);
            }
            let out = k.classify(&limits).unwrap();
            let fresh = fresh_classify(&held, &limits);
            assert_exact_classification(&out, &fresh, &format!("t={threads} step={step}"));
        }
        assert!(
            tax_patches() > tp_before + 10,
            "t={threads}: expected frequent incremental taxonomy patches, got {}",
            tax_patches() - tp_before
        );
    }
}

#[test]
fn incremental_coverage_exact_equivalence_and_patching() {
    let el_limits = Limits {
        threads: 1,
        el_only: true,
        ..Limits::default()
    };

    // 1. GO/ChEBI-lite style ontology: EL hierarchy + single excluded InverseObjectProperties.
    let mut held = vec![
        ax(AxiomKind::InverseObjectProperties(prop("p"), prop("q"))),
        ax(AxiomKind::SubClassOf(ce("CleanLeaf"), ce("CleanMid"))),
        ax(AxiomKind::SubClassOf(ce("CleanMid"), ce("CleanTop"))),
        ax(AxiomKind::SubClassOf(
            ce("RoleUser"),
            ClassExpression::some(prop("p"), ce("CleanTop")),
        )),
        ax(AxiomKind::SubClassOf(ce("RoleSub"), ce("RoleUser"))),
    ];
    let mut k = Classifier::of(&held);
    let out0 = k.classify(&el_limits).unwrap();
    assert_exact_classification(&out0, &fresh_classify(&held, &el_limits), "cov0 cold");
    assert!(out0.incomplete.contains(&cls("RoleUser")));
    assert!(out0.incomplete.contains(&cls("RoleSub")));
    assert!(!out0.incomplete.contains(&cls("CleanLeaf")));

    // Edit 1: Add bridge connecting CleanMid -> RoleUser (warms norm/tax, patches coverage!).
    let cp0 = cov_patches();
    let bridge = ax(AxiomKind::SubClassOf(ce("CleanMid"), ce("RoleUser")));
    add_one(&mut k, &mut held, &bridge);
    let out1 = k.classify(&el_limits).unwrap();
    assert_exact_classification(&out1, &fresh_classify(&held, &el_limits), "cov1 bridge add");
    assert!(out1.incomplete.contains(&cls("CleanMid")));
    assert!(out1.incomplete.contains(&cls("CleanLeaf")));
    assert!(
        cov_patches() > cp0,
        "expected incremental coverage patch on Edit #1"
    );

    // Edit 2: Remove bridge (CleanMid and CleanLeaf return to complete; ALL THREE patch!).
    let cp1 = cov_patches();
    let tp1 = tax_patches();
    let ip1 = idx_patches();
    remove_one(&mut k, &mut held, &bridge);
    let out2 = k.classify(&el_limits).unwrap();
    assert_exact_classification(&out2, &fresh_classify(&held, &el_limits), "cov2 bridge rem");
    assert!(!out2.incomplete.contains(&cls("CleanMid")));
    assert!(!out2.incomplete.contains(&cls("CleanLeaf")));
    assert!(cov_patches() > cp1, "expected coverage patch on Edit #2");
    assert!(tax_patches() > tp1, "expected taxonomy patch on Edit #2");
    assert!(
        idx_patches() > ip1,
        "expected index patch with excluded InverseObjectProperties on Edit #2"
    );

    // Edit 3: Multi-entity conjunction trigger (ObjectIntersectionOf(:CleanLeaf :CleanTop) <= :RoleUser).
    let conj = ax(AxiomKind::SubClassOf(
        ClassExpression::and([ce("CleanLeaf"), ce("CleanTop")]),
        ce("RoleUser"),
    ));
    add_one(&mut k, &mut held, &conj);
    let out3 = k.classify(&el_limits).unwrap();
    assert_exact_classification(&out3, &fresh_classify(&held, &el_limits), "cov3 conj add");

    remove_one(&mut k, &mut held, &conj);
    let out4 = k.classify(&el_limits).unwrap();
    assert_exact_classification(&out4, &fresh_classify(&held, &el_limits), "cov4 conj rem");

    // Edit 4: Add and remove an excluded ObjectUnionOf axiom (toggles left_out set).
    let union_ax = ax(AxiomKind::SubClassOf(
        ce("CleanTop"),
        ClassExpression::or([ce("U1"), ce("U2")]),
    ));
    add_one(&mut k, &mut held, &union_ax);
    let out5 = k.classify(&el_limits).unwrap();
    assert_exact_classification(&out5, &fresh_classify(&held, &el_limits), "cov5 union add");
    assert!(out5.incomplete.contains(&cls("CleanLeaf")));

    remove_one(&mut k, &mut held, &union_ax);
    let out6 = k.classify(&el_limits).unwrap();
    assert_exact_classification(&out6, &fresh_classify(&held, &el_limits), "cov6 union rem");
    assert!(!out6.incomplete.contains(&cls("CleanLeaf")));

    // Edit 5: Layer 3 assertion & terminology-mode switching (nominal).
    let assert_ax = ax(AxiomKind::ClassAssertion(ce("RoleUser"), ind("i1")));
    add_one(&mut k, &mut held, &assert_ax);
    let out7 = k.classify(&el_limits).unwrap();
    assert_exact_classification(&out7, &fresh_classify(&held, &el_limits), "cov7 assert add");

    let nom_ax = ax(AxiomKind::SubClassOf(
        ce("CleanLeaf"),
        ClassExpression::ObjectOneOf(BTreeSet::from([ind("i1")])),
    ));
    add_one(&mut k, &mut held, &nom_ax);
    let out8 = k.classify(&el_limits).unwrap();
    assert_exact_classification(&out8, &fresh_classify(&held, &el_limits), "cov8 nom add");

    remove_one(&mut k, &mut held, &nom_ax);
    remove_one(&mut k, &mut held, &assert_ax);
    let out9 = k.classify(&el_limits).unwrap();
    assert_exact_classification(&out9, &fresh_classify(&held, &el_limits), "cov9 nom rem");
}

#[test]
fn incremental_caches_shed_cleanly_under_memory_cap_and_pool() {
    let mut held = vec![ax(AxiomKind::InverseObjectProperties(prop("p"), prop("q")))];
    for i in 0..200 {
        held.push(ax(AxiomKind::SubClassOf(
            ce(&format!("C{i:03}")),
            ce(&format!("G{}", i % 20)),
        )));
    }
    held.push(ax(AxiomKind::SubClassOf(
        ce("G0"),
        ClassExpression::some(prop("p"), ce("G1")),
    )));
    let base_limits = Limits {
        threads: 1,
        el_only: true,
        ..Limits::default()
    };

    // Calibrate fresh peak without optional retained caches.
    let fresh = fresh_classify(&held, &base_limits);
    let cap = fresh.stats.peak_memory;

    // 1. Run cold + two incremental edits under a per-call shared charge pool & cap.
    let make_limits = |limit: usize| {
        let charged = Arc::new(AtomicUsize::new(0));
        let charged_c = charged.clone();
        let lim = Limits {
            threads: 1,
            el_only: true,
            max_memory: Some(limit),
            charge: Some(Arc::new(move |n| {
                charged_c
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
                        let next = cur.checked_add(n)?;
                        (next <= limit).then_some(next)
                    })
                    .is_ok()
            })),
            ..Limits::default()
        };
        (lim, charged)
    };

    let pool_cap = cap.saturating_mul(2);
    let (capped_limits, charged) = make_limits(pool_cap);
    let mut k = Classifier::of(&held);
    let out0 = k.classify(&capped_limits).unwrap();
    assert_exact_classification(&out0, &fresh, "mem0 cold");
    assert!(out0.stats.peak_memory <= pool_cap);

    let edit = ax(AxiomKind::SubClassOf(ce("C001"), ce("G2")));
    add_one(&mut k, &mut held, &edit);
    charged.store(0, Ordering::SeqCst);
    let out1 = k.classify(&capped_limits).unwrap();
    assert_exact_classification(&out1, &fresh_classify(&held, &base_limits), "mem1 add");
    assert!(out1.stats.peak_memory <= pool_cap);

    remove_one(&mut k, &mut held, &edit);
    charged.store(0, Ordering::SeqCst);
    let out2 = k.classify(&capped_limits).unwrap();
    assert_exact_classification(&out2, &fresh_classify(&held, &base_limits), "mem2 rem");
    assert!(out2.stats.peak_memory <= pool_cap);

    // 2. Tight cap right at the fresh peak of the edited ontology: optional retained
    //    caches must shed cleanly without failing classification.
    add_one(&mut k, &mut held, &edit);
    let fresh_edited = fresh_classify(&held, &base_limits);
    let tight_cap = fresh_edited.stats.peak_memory;
    let (tight_limits, tight_charged) = make_limits(tight_cap);
    tight_charged.store(0, Ordering::SeqCst);
    let out3 = k.classify(&tight_limits).unwrap();
    assert_exact_classification(&out3, &fresh_edited, "mem3 tight");
    assert!(
        out3.stats.peak_memory <= tight_cap,
        "peak={} tight_cap={} mem={} tax={} cov={} charged={} has_norm={} has_tax={} has_cov={}",
        out3.stats.peak_memory,
        tight_cap,
        out3.stats.memory,
        out3.stats.taxonomy_memory,
        out3.stats.coverage_memory,
        tight_charged.load(Ordering::SeqCst),
        k.sat.retained_norm.is_some(),
        k.sat.retained_taxonomy.is_some(),
        k.sat.retained_coverage.is_some(),
    );
}

#[test]
fn incremental_local_edits_patch_and_match_a_fresh_run() {
    // Realistic 4,000-class EL ontology with 1 excluded InverseObjectProperties axiom
    // (mirroring GO / ChEBI lite's partial EL + coverage + taxonomy profile).
    const N_GROUPS: usize = 80;
    const PER_GROUP: usize = 50;
    let mut held = Vec::with_capacity(N_GROUPS * PER_GROUP * 2 + 64);
    held.push(ax(AxiomKind::InverseObjectProperties(
        prop("part_of"),
        prop("has_part"),
    )));
    for g in 0..N_GROUPS {
        held.push(ax(AxiomKind::SubClassOf(
            ce(&format!("G{g:03}")),
            ce("Root"),
        )));
        for j in 0..PER_GROUP {
            let cur = format!("C{g:03}_{j:03}");
            let parent = if j == 0 {
                format!("G{g:03}")
            } else {
                format!("C{g:03}_{:03}", j - 1)
            };
            held.push(ax(AxiomKind::SubClassOf(ce(&cur), ce(&parent))));
            if j % 5 == 0 {
                let target = format!("G{:03}", (g + 1) % N_GROUPS);
                held.push(ax(AxiomKind::SubClassOf(
                    ce(&cur),
                    ClassExpression::some(prop("rel"), ce(&target)),
                )));
            }
        }
    }
    // One branch uses `part_of`, making that branch incomplete while leaving 79/80 branches complete.
    held.push(ax(AxiomKind::SubClassOf(
        ce("G000"),
        ClassExpression::some(prop("part_of"), ce("Root")),
    )));

    let limits = Limits {
        threads: 1,
        el_only: true,
        ..Limits::default()
    };

    let mut k = Classifier::of(&held);
    let cold = k.classify(&limits).unwrap();

    // Edit 1 (warms RetainedNorm + RetainedTaxonomy; RetainedCoverage already patches).
    let edit_a = ax(AxiomKind::SubClassOf(ce("C010_049"), ce("G011")));
    add_one(&mut k, &mut held, &edit_a);
    let warm1 = k.classify(&limits).unwrap();

    // Fresh classification on the edited ontology for exact equivalence.
    let fresh = fresh_classify(&held, &limits);
    assert_exact_classification(&warm1, &fresh, "bench warm1");

    // Edit 2 (remove) and Edit 3 (restore) exercise all three incremental paths together.
    let cp_before = cov_patches();
    let tp_before = tax_patches();
    let ip_before = idx_patches();

    remove_one(&mut k, &mut held, &edit_a);
    let warm_rem = k.classify(&limits).unwrap();
    assert_exact_classification(&warm_rem, &cold, "bench warm_rem");

    add_one(&mut k, &mut held, &edit_a);
    let warm_add = k.classify(&limits).unwrap();
    assert_exact_classification(&warm_add, &fresh, "bench warm_add");

    assert!(
        cov_patches() >= cp_before + 2,
        "expected coverage patches on warm edits"
    );
    assert!(
        tax_patches() >= tp_before + 2,
        "expected taxonomy patches on warm edits"
    );
    assert!(
        idx_patches() >= ip_before + 2,
        "expected index patches on warm edits"
    );
}

#[test]
fn layer2_empty_top_module_stale_consistency_regression() {
    // Exact 3-axiom reproducer from Sol Review r1 (P1 #1):
    // Base has `EquivalentClasses(:A :B)` + excluded `ClassAssertion(ObjectUnionOf(:A :B) :a)`.
    // Layer 2 initially hits the exclusion in `bottom_mod(∅)` and finds no exclusion in
    // `top_mod(∅)`. Adding `DisjointClasses(:A :B)` enters `top_mod(∅)` and exposes the
    // exclusion while leaving Layer 3's base unchanged.
    for threads in [1usize, 4] {
        let base = crate::ofn_read::parse(
            "Prefix(:=<urn:layer2:>)\nOntology(\n\
             EquivalentClasses(:A :B)\n\
             ClassAssertion(ObjectUnionOf(:A :B) :a)\n\
             )",
        )
        .unwrap();
        let edit =
            crate::ofn_read::parse("Prefix(:=<urn:layer2:>)\nOntology(\nDisjointClasses(:A :B)\n)")
                .unwrap();
        let limits = Limits {
            el_only: true,
            threads,
            ..Limits::default()
        };

        let mut warm = Classifier::of(&base.axioms);
        let before = warm.classify(&limits).unwrap();
        let base_kinds: Vec<&AxiomKind> = base.axioms.iter().map(|a| &a.kind).collect();
        let cold_before = Saturation::new()
            .classify(&base_kinds, None, &limits)
            .unwrap();
        assert_exact_classification(&before, &cold_before, &format!("t={threads} before"));
        assert_eq!(before.consistency, Consistency::Consistent);
        assert!(before.incomplete.is_empty());

        let cp_before = cov_patches();
        warm.add(&edit.axioms);
        let after = warm.classify(&limits).unwrap();
        assert!(
            cov_patches() > cp_before,
            "t={threads}: expected warm RetainedCoverage path on DisjointClasses addition"
        );

        let all_kinds: Vec<&AxiomKind> = base
            .axioms
            .iter()
            .chain(&edit.axioms)
            .map(|a| &a.kind)
            .collect();
        let cold_after = Saturation::new()
            .classify(&all_kinds, None, &limits)
            .unwrap();
        assert_exact_classification(&after, &cold_after, &format!("t={threads} after add"));
        assert_eq!(after.consistency, Consistency::Unknown);
        assert_eq!(after.incomplete.len(), 2);

        // Removing DisjointClasses restores Consistent / 0 incomplete identically to cold.
        warm.remove(&edit.axioms);
        let restored = warm.classify(&limits).unwrap();
        assert_exact_classification(&restored, &cold_before, &format!("t={threads} restored"));
        assert_eq!(restored.consistency, Consistency::Consistent);
        assert!(restored.incomplete.is_empty());
    }
}

#[test]
fn coverage_default_work_budget_shrink_matches_cold() {
    // Exact reproducers from Sol Review r1 (2,500 pairs) and r2 (2,044 pairs,
    // `work-budget-r2.rs`): removing independent declarations shrinks the default work
    // budget without altering any module. At 2,044 pairs the default budget sits strictly
    // between retained empty-trigger extraction work and cold full-scan work, so both a
    // warm shrink and a direct warm build must match cold `coverage_over` and `incomplete`.
    use std::fmt::Write as _;

    let mut pad_src = String::from("Prefix(:=<urn:coverage-budget:>)\nOntology(\n");
    for i in 0..2000 {
        writeln!(pad_src, "Declaration(Class(:D{i}))").unwrap();
    }
    pad_src.push(')');
    let padding = crate::ofn_read::parse(&pad_src).unwrap();

    let limits = Limits {
        el_only: true,
        threads: 1,
        ..Limits::default()
    };

    for pairs in [2044usize, 2500] {
        let mut source = String::from(
            "Prefix(:=<urn:coverage-budget:>)\nOntology(\nInverseObjectProperties(:r :q)\n",
        );
        for i in 0..pairs {
            writeln!(
                source,
                "SubClassOf(:X{i} :S)\nSubClassOf(ObjectIntersectionOf(:X{i} :S) :Y)"
            )
            .unwrap();
        }
        source.push(')');
        let base = crate::ofn_read::parse(&source).unwrap();

        let kinds: Vec<&AxiomKind> = base.axioms.iter().map(|a| &a.kind).collect();
        let pad_kinds: Vec<&AxiomKind> = padding.axioms.iter().map(|a| &a.kind).collect();
        let all_kinds: Vec<&AxiomKind> = kinds
            .iter()
            .copied()
            .chain(pad_kinds.iter().copied())
            .collect();
        let cold = Saturation::new().classify(&kinds, None, &limits).unwrap();
        assert!(
            cold.stats.coverage_over,
            "pairs={pairs}: expected cold to hit default work budget"
        );

        // 1. `Saturation` API (identical axiom slice order): warm shrink matches cold
        //    bit-for-bit on `coverage_over`, `incomplete`, `consistency`, and `taxonomy`.
        let mut warm_sat = Saturation::new();
        let sat_before = warm_sat.classify(&all_kinds, None, &limits).unwrap();
        assert!(!sat_before.stats.coverage_over, "pairs={pairs} sat before");
        assert!(sat_before.incomplete.is_empty(), "pairs={pairs} sat before");
        let sat_after = warm_sat
            .classify(
                &kinds,
                Some(Changes {
                    added: &[],
                    removed: &pad_kinds,
                }),
                &limits,
            )
            .unwrap();
        assert_eq!(
            sat_after.stats.coverage_over, cold.stats.coverage_over,
            "pairs={pairs} sat warm shrink vs cold"
        );
        assert_exact_classification(
            &sat_after,
            &cold,
            &format!("sat work budget shrink pairs={pairs}"),
        );

        // 2. `Classifier` API (`work-budget-r2.rs`): both warm shrink and direct `Classifier`
        //    report `coverage_over = true` and non-empty `incomplete` matching cold
        //    (note `Classifier` stores axioms in `FxHashMap`, so axiom order differs slightly
        //    from input slice order when cold runs out of work at the exact budget edge).
        let mut warm = Classifier::of(base.axioms.iter().chain(&padding.axioms));
        let before = warm.classify(&limits).unwrap();
        assert!(!before.stats.coverage_over, "pairs={pairs} before");
        assert!(before.incomplete.is_empty(), "pairs={pairs} before");

        warm.remove(&padding.axioms);
        let after = warm.classify(&limits).unwrap();
        assert_eq!(
            after.stats.coverage_over, cold.stats.coverage_over,
            "pairs={pairs} warm shrink vs cold"
        );
        assert!(
            !after.incomplete.is_empty(),
            "pairs={pairs} warm incomplete"
        );
        assert_eq!(after.consistency, cold.consistency);
        assert_eq!(after.taxonomy, cold.taxonomy);

        let mut direct = Classifier::of(&base.axioms);
        let direct_out = direct.classify(&limits).unwrap();
        assert_eq!(
            direct_out.stats.coverage_over, cold.stats.coverage_over,
            "pairs={pairs} direct warm vs cold"
        );
        assert!(
            !direct_out.incomplete.is_empty(),
            "pairs={pairs} direct incomplete"
        );
        assert_eq!(direct_out.consistency, cold.consistency);
        assert_eq!(direct_out.taxonomy, cold.taxonomy);
    }
}

#[test]
fn taxonomy_patch_and_capture_memory_refusal_at_growth_sites() {
    // 1. Long list of singleton nodes: cold capture admits exact 1-slot singleton member
    //    capacity (no 4-slot undercount) and cleanly declines capture without failing build
    //    when cap sits right below `live + capture_bytes`.
    let mut held = Vec::new();
    for i in 0..400 {
        held.push(ax(AxiomKind::SubClassOf(
            ce(&format!("S{i:04}")),
            ce("Root"),
        )));
    }
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    let mut k = Classifier::of(&held);
    let _cold = k.classify(&limits).unwrap();
    let edit1 = ax(AxiomKind::SubClassOf(ce("S0000"), ce("S0001")));
    add_one(&mut k, &mut held, &edit1);
    let warm1 = k.classify(&limits).unwrap();
    let ret_bytes = k
        .sat
        .retained_taxonomy
        .as_ref()
        .expect("captured retained taxonomy on Edit #1")
        .table_bytes();
    // 401 singleton nodes * 4 bytes (not 16 bytes) + compact tables stays tight.
    assert!(ret_bytes > 0);
    // Verify capture refuses cleanly when cap sits strictly below `warm1.stats.memory`
    // while still admitting saturation + taxonomy without retained cache.
    let without_ret = warm1.stats.memory - ret_bytes;
    let tight_cap = without_ret + ret_bytes / 2;
    let mut k2 = Classifier::of(&held[..held.len() - 1]);
    let _ = k2.classify(&limits).unwrap();
    k2.add([&edit1]);
    let capped_out = k2
        .classify(&Limits {
            threads: 1,
            max_memory: Some(tight_cap),
            ..Limits::default()
        })
        .unwrap();
    assert_exact_classification(&capped_out, &warm1, "capture refusal fallback");
    assert!(capped_out.stats.peak_memory <= tight_cap);
    assert!(
        k2.sat.retained_taxonomy.is_none(),
        "tight cap below capture estimate must decline retaining taxonomy"
    );

    // 2. Direct PatchMeter refusal at actual growth sites inside `RetainedTaxonomy::patch`:
    //    verify refusing at `ret.bytes() + small_headroom` triggers `Halt::Memory` BEFORE
    //    allocating remap/materialization buffers, and that an end-to-end `Classifier::classify`
    //    under a tight cap + shared pool falls back cleanly without exceeding `cap_below_patch`.
    let eq_edit = eq_ax([ce("S0002"), ce("S0003"), ce("S0004")]);
    add_one(&mut k, &mut held, &eq_edit);
    let fresh_eq = fresh_classify(&held, &limits);
    {
        let mut k_dir = Classifier::of(&held[..held.len() - 1]);
        let _ = k_dir.classify(&limits).unwrap();
        let warmup = ax(AxiomKind::SubClassOf(ce("S0010"), ce("S0011")));
        k_dir.add([&warmup]);
        let _ = k_dir.classify(&limits).unwrap();
        let mut ret = k_dir
            .sat
            .retained_taxonomy
            .take()
            .expect("retained taxonomy present");
        let s2_ex = k_dir
            .sat
            .interner
            .classes
            .iter()
            .position(|c| *c == cls("S0002"))
            .and_then(|cid| k_dir.sat.interner.get(&index::Node::Class(cid as u32)))
            .expect("interned S0002");
        // the class did not change, and the budgets below are those of its recomputation
        let _all = retained_norm::Scoped::set(&retained_norm::TAXONOMY_ALL_CHANGED, true);
        let ret_only_cap = ret.bytes() + 128;
        let res_ref = ret.patch(&k_dir.sat, true, &[s2_ex], 1, &|| false, &|used| {
            used <= ret_only_cap
        });
        assert!(
            matches!(res_ref, Err(taxonomy::Halt::Memory(used)) if used > ret_only_cap),
            "expected PatchMeter Halt::Memory at growth site, got {:?}",
            res_ref.as_ref().map(|o| o.is_some())
        );

        // 2b. Serial materialization budget test (Sol Review r2 P1):
        //     Measure exact serial peak (`single_peak`), verify a cap strictly between the
        //     single-buffer peak and the double-buffer (`+ num_nodes * size_of::<Node>()`)
        //     peak succeeds because `joined` returns the sole worker vector directly, and
        //     verify `single_peak - 1` refuses cleanly (accounting for built-in IRIs too).
        let single_peak = AtomicUsize::new(0);
        let ok_res = ret
            .patch(&k_dir.sat, true, &[s2_ex], 1, &|| false, &|used| {
                single_peak.fetch_max(used, Ordering::SeqCst);
                true
            })
            .unwrap()
            .expect("serial patch succeeded");
        let node_array_bytes = std::mem::size_of_val(ok_res.0.nodes());
        let exact_single_peak = single_peak.load(Ordering::SeqCst);
        let between_cap = exact_single_peak + node_array_bytes / 2;
        assert!(between_cap < exact_single_peak + node_array_bytes);

        let mid_ok = ret.patch(&k_dir.sat, true, &[s2_ex], 1, &|| false, &|used| {
            used <= between_cap
        });
        assert!(
            matches!(mid_ok, Ok(Some(_))),
            "serial materialization must succeed within cap between single-buffer and overlap peaks"
        );
        let below_exact = exact_single_peak - 1;
        let below_res = ret.patch(&k_dir.sat, true, &[s2_ex], 1, &|| false, &|used| {
            used <= below_exact
        });
        assert!(
            matches!(below_res, Err(taxonomy::Halt::Memory(used)) if used == exact_single_peak),
            "cap 1 byte below serial materialization peak (including built-in IRIs) must refuse"
        );
    }

    let cap_below_patch = fresh_eq.stats.peak_memory;
    let mut k_ref = Classifier::of(&held[..held.len() - 1]);
    let _ = k_ref.classify(&limits).unwrap();
    // Warm RetainedTaxonomy first with unconstrained edit, then apply eq_edit under tight cap.
    let warmup = ax(AxiomKind::SubClassOf(ce("S0010"), ce("S0011")));
    k_ref.add([&warmup]);
    let _ = k_ref.classify(&limits).unwrap();
    k_ref.remove([&warmup]);
    k_ref.add([&eq_edit]);
    assert!(k_ref.sat.retained_taxonomy.is_some());
    let charged = Arc::new(AtomicUsize::new(0));
    let charged_c = charged.clone();
    let bounded = k_ref
        .classify(&Limits {
            threads: 1,
            max_memory: Some(cap_below_patch),
            charge: Some(Arc::new(move |n| {
                charged_c
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
                        let next = cur.checked_add(n)?;
                        (next <= cap_below_patch).then_some(next)
                    })
                    .is_ok()
            })),
            ..Limits::default()
        })
        .unwrap();
    assert_exact_classification(&bounded, &fresh_eq, "patch growth refusal fallback");
    // When incremental admission refuses and `run_with_all` retries fresh, the retained
    // footprint and shared charge pool must stay within `cap_below_patch`.
    assert!(
        bounded.stats.memory <= cap_below_patch,
        "mem={} > cap={}",
        bounded.stats.memory,
        cap_below_patch
    );
    assert!(
        charged.load(Ordering::SeqCst) <= cap_below_patch,
        "charged={} > cap={}",
        charged.load(Ordering::SeqCst),
        cap_below_patch
    );
}

#[test]
fn coverage_meter_free_list_resizes_tombstones_and_running_bytes() {
    use crate::transform::{Meter, RetainedCoverage, Stopped};

    // Build an initial RetainedCoverage with 32 axioms + 1 left-out axiom.
    let mut base_axioms: Vec<AxiomKind> = Vec::new();
    let left_ax = AxiomKind::InverseObjectProperties(prop("p"), prop("q"));
    base_axioms.push(left_ax.clone());
    for i in 0..32 {
        base_axioms.push(AxiomKind::SubClassOf(
            ce(&format!("A{i:03}")),
            ce(&format!("B{i:03}")),
        ));
    }
    let refs: Vec<&AxiomKind> = base_axioms.iter().collect();
    let left_refs = [&left_ax];
    let mut all_classes: Vec<Class> = (0..32)
        .flat_map(|i| [cls(&format!("A{i:03}")), cls(&format!("B{i:03}"))])
        .collect();
    let class_refs: Vec<&Class> = all_classes.iter().collect();

    let meter0 = Meter::new(None);
    let (mut cov, _) = RetainedCoverage::build_and_cover(
        &refs,
        &left_refs,
        true,
        class_refs,
        1_000_000,
        &|| false,
        &meter0,
    )
    .unwrap()
    .expect("RetainedCoverage built");
    assert_eq!(
        cov.bytes(),
        cov.compute_bytes_full(),
        "initial running bytes must match exact physical capacity"
    );

    // 1. Refusal on `free_slots` growth: cap at exact `cov.bytes()` so removing the first
    //    distinct axiom MUST refuse before growing `free_slots`!
    let exact_cap = cov.bytes();
    let admit_exact = |live: usize| live <= exact_cap;
    let meter_free_refuse = Meter::new_with_live(Some(&admit_exact), cov.bytes());
    let rem_one = [&base_axioms[1]];
    let res_free = cov.patch_and_cover(
        &[],
        &rem_one,
        &left_refs,
        true,
        all_classes.iter().collect(),
        1_000_000,
        &|| false,
        &meter_free_refuse,
    );
    assert!(
        matches!(res_free, Err(Stopped::Memory)),
        "expected Stopped::Memory when free_slots growth exceeds exact cap, got {res_free:?}"
    );
    assert_eq!(cov.bytes(), cov.compute_bytes_full());

    // 2. Remove 24 distinct axioms (accumulating tombstones in `axiom_map` and growing
    //    `free_slots`), verifying running bytes stay exact and physical table size is kept.
    let rem_batch: Vec<&AxiomKind> = base_axioms[1..25].iter().collect();
    let meter_rem = Meter::new_with_live(None, cov.bytes());
    let res_rem = cov
        .patch_and_cover(
            &[],
            &rem_batch,
            &left_refs,
            true,
            all_classes.iter().collect(),
            1_000_000,
            &|| false,
            &meter_rem,
        )
        .unwrap();
    assert!(res_rem.is_some());
    assert_eq!(
        cov.bytes(),
        cov.compute_bytes_full(),
        "running bytes after 24 tombstone removals must match exact physical capacity"
    );

    // 3. Re-insert 40 brand-new axioms (triggering tombstone-heavy `axiom_map` rehash AND
    //    two successive retained entity/status/stamp resizes alongside scratch): first verify
    //    that a cap just above `cov.bytes()` refuses inside the resize/rehash, then succeed
    //    with room and verify running bytes remain bit-for-bit exact!
    let mut new_axioms: Vec<AxiomKind> = Vec::new();
    for i in 0..40 {
        let a = format!("N{i:03}");
        let b = format!("M{i:03}");
        all_classes.push(cls(&a));
        all_classes.push(cls(&b));
        new_axioms.push(AxiomKind::SubClassOf(ce(&a), ce(&b)));
    }
    let add_batch: Vec<&AxiomKind> = new_axioms.iter().collect();
    let tight_rehash_cap = cov.bytes() + 512;
    let admit_rehash = |live: usize| live <= tight_rehash_cap;
    let meter_rehash_refuse = Meter::new_with_live(Some(&admit_rehash), cov.bytes());
    let res_refuse = cov.patch_and_cover(
        &add_batch,
        &[],
        &left_refs,
        true,
        all_classes.iter().collect(),
        1_000_000,
        &|| false,
        &meter_rehash_refuse,
    );
    assert!(
        matches!(res_refuse, Err(Stopped::Memory)),
        "expected Stopped::Memory during tombstone-heavy rehash / retained resizes"
    );

    // Rebuild cleanly and run two successive growth patches with headroom, checking exact bytes.
    let meter_fresh = Meter::new(None);
    let (mut cov2, _) = RetainedCoverage::build_and_cover(
        &refs,
        &left_refs,
        true,
        all_classes.iter().collect(),
        1_000_000,
        &|| false,
        &meter_fresh,
    )
    .unwrap()
    .unwrap();
    assert_eq!(cov2.bytes(), cov2.compute_bytes_full());
    for chunk in add_batch.chunks(20) {
        let meter_step = Meter::new_with_live(None, cov2.bytes());
        let out = cov2
            .patch_and_cover(
                chunk,
                &[],
                &left_refs,
                true,
                all_classes.iter().collect(),
                1_000_000,
                &|| false,
                &meter_step,
            )
            .unwrap();
        assert!(out.is_some());
        assert_eq!(
            cov2.bytes(),
            cov2.compute_bytes_full(),
            "running bytes after successive retained resizes must match exact physical capacity"
        );
    }

    // 4. Sol Review r2 (P1): physical hash-table backing capacity must stay monotonic across
    //    heavy tombstones (224 entries -> remove 219 -> re-insert across tombstone rehash).
    let mut tomb_axioms: Vec<AxiomKind> = Vec::with_capacity(300);
    tomb_axioms.push(left_ax.clone());
    let mut tomb_classes: Vec<Class> = vec![cls("S")];
    for i in 0..290 {
        let name = format!("T{i:03}");
        tomb_classes.push(cls(&name));
        tomb_axioms.push(AxiomKind::SubClassOf(ce(&name), ce("S")));
    }
    let init_224: Vec<&AxiomKind> = tomb_axioms[..224].iter().collect();
    let meter_t0 = Meter::new(None);
    let (mut cov_t, _) = RetainedCoverage::build_and_cover(
        &init_224,
        &left_refs,
        true,
        tomb_classes.iter().collect(),
        1_000_000,
        &|| false,
        &meter_t0,
    )
    .unwrap()
    .expect("built 224-entry RetainedCoverage");
    let peak_table_bytes = cov_t.axiom_map_table_bytes();
    let peak_phys_cap = cov_t.axiom_map_phys_cap();
    assert!(peak_phys_cap >= 224 && peak_table_bytes >= 4096);

    // Remove 219 of 224 entries (leaving 5 live entries, 219 tombstones).
    let rem_219: Vec<&AxiomKind> = tomb_axioms[1..220].iter().collect();
    let meter_t1 = Meter::new_with_live(None, cov_t.bytes());
    let out_rem = cov_t
        .patch_and_cover(
            &[],
            &rem_219,
            &left_refs,
            true,
            tomb_classes.iter().collect(),
            1_000_000,
            &|| false,
            &meter_t1,
        )
        .unwrap();
    assert!(out_rem.is_some());
    assert_eq!(cov_t.axiom_map_table_bytes(), peak_table_bytes);
    assert_eq!(cov_t.axiom_map_phys_cap(), peak_phys_cap);
    assert_eq!(cov_t.bytes(), cov_t.compute_bytes_full());

    // Insert 60 new entries one-by-one across the usable-capacity -> rehash boundary:
    // physical backing size must NEVER shrink below `peak_table_bytes`.
    for ax_new in &tomb_axioms[224..284] {
        let meter_ti = Meter::new_with_live(None, cov_t.bytes());
        let out_i = cov_t
            .patch_and_cover(
                &[ax_new],
                &[],
                &left_refs,
                true,
                tomb_classes.iter().collect(),
                1_000_000,
                &|| false,
                &meter_ti,
            )
            .unwrap();
        assert!(out_i.is_some());
        assert!(
            cov_t.axiom_map_table_bytes() >= peak_table_bytes,
            "physical table bytes shrank from {peak_table_bytes} to {}",
            cov_t.axiom_map_table_bytes()
        );
        assert!(cov_t.axiom_map_phys_cap() >= peak_phys_cap);
        assert_eq!(cov_t.bytes(), cov_t.compute_bytes_full());
    }

    // 5. Sol Review r2 (P1): removed slot stays charged as live scratch on `meter` until
    //    `touched_triggers` finishes copying `slot.triggers` and `slot` is dropped.
    let mut wide_ops = Vec::with_capacity(128);
    let mut wide_classes = vec![cls("WideDst"), cls("WarmA"), cls("WarmB")];
    for i in 0..128 {
        let name = format!("WR{i:03}");
        wide_classes.push(cls(&name));
        wide_ops.push(ce(&name));
    }
    let wide_rm = AxiomKind::SubClassOf(ClassExpression::and(wide_ops), ce("WideDst"));
    let warm_slot = AxiomKind::SubClassOf(ce("WarmA"), ce("WarmB"));
    let rm_base = [&left_ax, &wide_rm, &warm_slot];
    let meter_w0 = Meter::new(None);
    let (mut cov_w, _) = RetainedCoverage::build_and_cover(
        &rm_base,
        &left_refs,
        true,
        wide_classes.iter().collect(),
        1_000_000,
        &|| false,
        &meter_w0,
    )
    .unwrap()
    .expect("built wide-removal RetainedCoverage");
    // Pre-allocate `free_slots` capacity by removing & re-adding `warm_slot`, so removing
    // `wide_rm` allocates ONLY `touched_triggers` while `wide_rm`'s `Slot` is still live.
    let m_warm1 = Meter::new_with_live(None, cov_w.bytes());
    cov_w
        .patch_and_cover(
            &[],
            &[&warm_slot],
            &left_refs,
            true,
            wide_classes.iter().collect(),
            1_000_000,
            &|| false,
            &m_warm1,
        )
        .unwrap();
    let m_warm2 = Meter::new_with_live(None, cov_w.bytes());
    cov_w
        .patch_and_cover(
            &[&warm_slot],
            &[],
            &left_refs,
            true,
            wide_classes.iter().collect(),
            1_000_000,
            &|| false,
            &m_warm2,
        )
        .unwrap();
    // Cap is `cov_w.bytes() + 32`: plenty if `wide_rm`'s >1 KiB slot were prematurely freed,
    // but too small for `wide_rm` live + 128-entry `touched_triggers` (`>= 512` bytes).
    let overlap_cap = cov_w.bytes() + 32;
    let admit_overlap = |live: usize| live <= overlap_cap;
    let m_overlap = Meter::new_with_live(Some(&admit_overlap), cov_w.bytes());
    let res_overlap = cov_w.patch_and_cover(
        &[],
        &[&wide_rm],
        &left_refs,
        true,
        wide_classes.iter().collect(),
        1_000_000,
        &|| false,
        &m_overlap,
    );
    assert!(
        matches!(res_overlap, Err(Stopped::Memory)),
        "expected Stopped::Memory when removed slot + touched_triggers overlap exceeds cap, got {res_overlap:?}"
    );
}

#[test]
fn wide_row_and_already_visited_trigger_list_cancellation() {
    use crate::transform::{Meter, RetainedCoverage, Stopped};

    // 1. Coverage backward walk (Sol Review r2 P2): use 256 distinct triggers repeated
    //    across 32 distinct slots (`256 + 32 = 288 << 4,096` affected cap so `OverCap`
    //    can NEVER fire). Scanning `Hub`'s 32 incoming slots performs 32 * 257 = 8,224
    //    steps, of which 7,936 are already-visited triggers, forcing both cancellation and
    //    tight-budget exhaustion strictly inside the already-visited trigger scan.
    const SHARED_TRIGS: usize = 256;
    const SLOTS: usize = 32;
    let left_ax = AxiomKind::InverseObjectProperties(prop("p"), prop("q"));
    let mut shared_ops = Vec::with_capacity(SHARED_TRIGS);
    let mut classes = Vec::with_capacity(SHARED_TRIGS + SLOTS + 2);
    for i in 0..SHARED_TRIGS {
        let name = format!("W{i:03}");
        classes.push(cls(&name));
        shared_ops.push(ce(&name));
    }
    classes.push(cls("Hub"));
    classes.push(cls("Sink"));
    let mut repeated_axioms: Vec<AxiomKind> = Vec::with_capacity(SLOTS);
    for s in 0..SLOTS {
        let uname = format!("U{s:02}");
        classes.push(cls(&uname));
        let mut ops = shared_ops.clone();
        ops.push(ce(&uname));
        repeated_axioms.push(AxiomKind::SubClassOf(ClassExpression::and(ops), ce("Hub")));
    }
    let mut base_ax: Vec<&AxiomKind> = Vec::with_capacity(SLOTS + 1);
    base_ax.push(&left_ax);
    base_ax.extend(repeated_axioms.iter());
    let left_refs = [&left_ax];

    let meter0 = Meter::new(None);
    let (mut cov, _) = RetainedCoverage::build_and_cover(
        &base_ax,
        &left_refs,
        true,
        classes.iter().collect(),
        2_000_000,
        &|| false,
        &meter0,
    )
    .unwrap()
    .expect("built coverage for repeated already-visited trigger test");

    // 1a. Cancellation fires strictly inside the already-visited trigger scan (after 4,096 steps).
    let polls = AtomicUsize::new(0);
    let stop_mid = || polls.fetch_add(1, Ordering::Relaxed) >= 1;
    let trigger_edit = AxiomKind::SubClassOf(ce("Hub"), ce("Sink"));
    let meter1 = Meter::new_with_live(None, cov.bytes());
    let res = cov.patch_and_cover(
        &[&trigger_edit],
        &[],
        &left_refs,
        true,
        classes.iter().collect(),
        2_000_000,
        &stop_mid,
        &meter1,
    );
    assert!(
        matches!(res, Err(Stopped::Caller)),
        "expected prompt cancellation inside already-visited trigger scan, got {res:?}"
    );
    assert!(polls.load(Ordering::Relaxed) >= 2);

    // 1b. Tight work budget exhausts inside the already-visited trigger scan (`BackwardOutcome::Budget` -> `Ok(None)`).
    let meter_b0 = Meter::new(None);
    let (mut cov_b, _) = RetainedCoverage::build_and_cover(
        &base_ax,
        &left_refs,
        true,
        classes.iter().collect(),
        2_000_000,
        &|| false,
        &meter_b0,
    )
    .unwrap()
    .expect("built coverage for budget check");
    let tight_budget = cov_b.full_work_used() + 2_000;
    let meter_b1 = Meter::new_with_live(None, cov_b.bytes());
    let res_b = cov_b
        .patch_and_cover(
            &[&trigger_edit],
            &[],
            &left_refs,
            true,
            classes.iter().collect(),
            tight_budget,
            &|| false,
            &meter_b1,
        )
        .unwrap();
    assert!(
        res_b.is_none(),
        "expected BackwardOutcome::Budget (Ok(None)) inside already-visited trigger scan"
    );

    // 2. Wide trigger-collection polling on removal and addition, plus wide RHS forward-scan
    //    signature polling (Sol Review r2 P2).
    const WIDE: usize = 5_000;
    let mut wide_conj_ops = Vec::with_capacity(WIDE);
    let mut wide_classes = Vec::with_capacity(WIDE + 4);
    for i in 0..WIDE {
        let name = format!("WT{i:04}");
        wide_classes.push(cls(&name));
        wide_conj_ops.push(ce(&name));
    }
    wide_classes.push(cls("WideHead"));
    wide_classes.push(cls("WideSeed"));
    let wide_lhs =
        AxiomKind::SubClassOf(ClassExpression::and(wide_conj_ops.clone()), ce("WideHead"));
    let wide_rhs = AxiomKind::SubClassOf(ce("WideSeed"), ClassExpression::and(wide_conj_ops));

    // 2a. Removal trigger-collection cancellation: build with `wide_lhs`, then remove it with
    //     a stop that allows `remove_axiom`'s two polls (sig + triggers) and fires on poll #2
    //     strictly inside `patch_and_cover`'s removal trigger collection (`for &t in &slot.triggers`).
    let m_rm0 = Meter::new(None);
    let (mut cov_rm, _) = RetainedCoverage::build_and_cover(
        &[&left_ax, &wide_lhs],
        &left_refs,
        true,
        wide_classes.iter().collect(),
        2_000_000,
        &|| false,
        &m_rm0,
    )
    .unwrap()
    .expect("built wide-lhs coverage");
    let rm_polls = AtomicUsize::new(0);
    let stop_rm = || rm_polls.fetch_add(1, Ordering::Relaxed) >= 2;
    let m_rm1 = Meter::new_with_live(None, cov_rm.bytes());
    let res_rm = cov_rm.patch_and_cover(
        &[],
        &[&wide_lhs],
        &left_refs,
        true,
        wide_classes.iter().collect(),
        2_000_000,
        &stop_rm,
        &m_rm1,
    );
    assert!(
        matches!(res_rm, Err(Stopped::Caller)),
        "expected prompt cancellation inside removal trigger collection, got {res_rm:?}"
    );
    assert_eq!(rm_polls.load(Ordering::Relaxed), 3);

    // 2b. Forward extraction wide RHS signature polling: `WideSeed ⊑ and(WT0000..WT4999)`
    //     has 1 trigger and 5,000 RHS signature entities. Build unconstrained first, then
    //     touch `WideSeed` with a 1-axiom edit so `patch_and_cover` runs `extend_frozen_class`
    //     on `wide_rhs` and cancels strictly inside `for si in 0..slot.sig.len()`.
    let m_fwd0 = Meter::new(None);
    let (mut cov_fwd, _) = RetainedCoverage::build_and_cover(
        &[&left_ax, &wide_rhs],
        &left_refs,
        true,
        vec![&wide_classes[WIDE + 1]],
        2_000_000,
        &|| false,
        &m_fwd0,
    )
    .unwrap()
    .expect("built wide-rhs coverage");
    let touch_seed = AxiomKind::SubClassOf(ce("WideSeed"), ce("WideHead"));
    let fwd_polls = AtomicUsize::new(0);
    // Poll #0 fires on `work.step()` inside `backward_can_reach`; poll #1 fires inside
    // `extend_frozen_class` while scanning the 5,001-entity `slot.sig` of `wide_rhs`.
    let stop_fwd = || fwd_polls.fetch_add(1, Ordering::Relaxed) >= 1;
    let m_fwd1 = Meter::new_with_live(None, cov_fwd.bytes());
    let res_fwd = cov_fwd.patch_and_cover(
        &[&touch_seed],
        &[],
        &left_refs,
        true,
        vec![&wide_classes[WIDE + 1]],
        2_000_000,
        &stop_fwd,
        &m_fwd1,
    );
    assert!(
        matches!(res_fwd, Err(Stopped::Caller)),
        "expected prompt cancellation inside wide RHS signature scan, got {:?}",
        res_fwd.as_ref().map(|o| o.is_some())
    );
    assert_eq!(fwd_polls.load(Ordering::Relaxed), 2);

    // 3. Taxonomy patch: wide subsumer row (5,000 classes above `:Leaf`) with a counting
    //    `stop` invoked directly on `RetainedTaxonomy::patch`, letting the initial checks
    //    pass and firing `Halt::Stopped` inside the wide row copy (`read_visible_subs`).
    let mut tax_ax = Vec::with_capacity(WIDE + 4);
    for i in 0..WIDE {
        tax_ax.push(ax(AxiomKind::SubClassOf(
            ce("Leaf"),
            ce(&format!("Sup{i:04}")),
        )));
    }
    let lim = Limits {
        threads: 1,
        ..Limits::default()
    };
    let mut k = Classifier::of(&tax_ax);
    let _ = k.classify(&lim).unwrap();
    // Warm RetainedTaxonomy on Edit #1.
    let e_warm = ax(AxiomKind::SubClassOf(ce("Leaf"), ce("Extra0")));
    k.add([&e_warm]);
    let _ = k.classify(&lim).unwrap();
    let mut ret = k
        .sat
        .retained_taxonomy
        .take()
        .expect("captured retained taxonomy");
    let leaf_ex = k
        .sat
        .interner
        .classes
        .iter()
        .position(|c| *c == cls("Leaf"))
        .and_then(|cid| k.sat.interner.get(&index::Node::Class(cid as u32)))
        .expect("interned Leaf");

    // Let entry + TOP check + met scan pass (first 5 polls), then cancel inside `read_visible_subs`
    // while scanning the 5,001-entry subsumer row of `:Leaf`.
    let tax_polls = AtomicUsize::new(0);
    let stop_tax = || tax_polls.fetch_add(1, Ordering::Relaxed) >= 5;
    let res_tax = ret.patch(&k.sat, true, &[leaf_ex], 1, &stop_tax, &|_| true);
    assert!(
        matches!(res_tax, Err(taxonomy::Halt::Stopped)),
        "expected Halt::Stopped inside wide subsumer row scan, got {:?}",
        res_tax.as_ref().map(|o| o.is_some())
    );
    assert!(tax_polls.load(Ordering::Relaxed) >= 6);
}

#[test]
fn tracked_el_route_with_individual_and_excluded_axiom_patches_index() {
    // Regression for Sol Review r1 (P2 #7): kept EL ontology with a retained named
    // individual (activating `uses_el_index_diff` tracked route) AND a stable excluded
    // `InverseObjectProperties` axiom must still use in-place `Index::patch` +
    // `PATCHED_INVALIDATIONS` on small named-subclass edits.
    for el_only in [true, false] {
        let limits = Limits {
            threads: 1,
            el_only,
            ..Limits::default()
        };
        // Under `el_only: true`, `InverseObjectProperties` is excluded. Under default
        // `el_only: false`, Horn handles `InverseObjectProperties` and Tier D handles
        // simple-role cardinality, so add `TransitiveObjectProperty(:p)` to make `:p`
        // non-simple: `ObjectMaxCardinality` on a non-simple role is left excluded by
        // both Horn and Tier D while keeping the EL incremental route active.
        let mut held = if el_only {
            vec![ax(AxiomKind::InverseObjectProperties(prop("p"), prop("q")))]
        } else {
            vec![
                ax(AxiomKind::TransitiveObjectProperty(prop("p"))),
                ax(AxiomKind::SubClassOf(
                    ce("RoleCls"),
                    ClassExpression::ObjectMaxCardinality(2, prop("p"), None),
                )),
            ]
        };
        held.extend([
            ax(AxiomKind::ClassAssertion(ce("Base"), ind("i1"))),
            ax(AxiomKind::SubClassOf(ce("A"), ce("Base"))),
            ax(AxiomKind::SubClassOf(ce("B"), ce("A"))),
            ax(AxiomKind::SubClassOf(ce("C"), ce("Base"))),
            ax(AxiomKind::SubClassOf(
                ce("RoleCls"),
                ClassExpression::some(prop("p"), ce("Base")),
            )),
        ]);
        let mut k = Classifier::of(&held);
        let out0 = k.classify(&limits).unwrap();
        assert!(
            !k.excluded().is_empty(),
            "el_only={el_only}: expected at least one excluded axiom"
        );
        assert_exact_classification(
            &out0,
            &fresh_classify(&held, &limits),
            &format!("el_only={el_only} cold"),
        );

        // Edit #1 warms RetainedNorm + Index.counts + RetainedTaxonomy.
        let e1 = ax(AxiomKind::SubClassOf(ce("B"), ce("C")));
        add_one(&mut k, &mut held, &e1);
        let out1 = k.classify(&limits).unwrap();
        assert_exact_classification(
            &out1,
            &fresh_classify(&held, &limits),
            &format!("el_only={el_only} warm1"),
        );

        // Edit #2 must patch index in place on the tracked EL route!
        let ip_before = idx_patches();
        let pi_before = retained_norm::PATCHED_INVALIDATIONS.with(|c| c.get());
        let tp_before = tax_patches();
        let cp_before = cov_patches();

        remove_one(&mut k, &mut held, &e1);
        let out2 = k.classify(&limits).unwrap();
        assert_exact_classification(
            &out2,
            &fresh_classify(&held, &limits),
            &format!("el_only={el_only} warm2"),
        );
        assert!(
            idx_patches() > ip_before,
            "el_only={el_only}: expected in-place Index::patch on tracked EL route with excluded axiom"
        );
        assert!(
            retained_norm::PATCHED_INVALIDATIONS.with(|c| c.get()) > pi_before,
            "el_only={el_only}: expected PATCHED_INVALIDATIONS on tracked EL route with excluded axiom"
        );
        assert!(
            tax_patches() > tp_before,
            "el_only={el_only}: expected incremental taxonomy patch"
        );
        assert!(
            cov_patches() > cp_before,
            "el_only={el_only}: expected incremental coverage patch"
        );
    }
}

#[test]
fn coverage_base_signature_trigger_edge_growth_matches_cold() {
    // Exact reproducer from Sol Review r3 (`work-budget-r3.rs`):
    // Nonempty base (`owl:Thing ⊑ ⊓(B0..B599)` + excluded `InverseObjectProperties`) where
    // an edit replaces 2,000 independent declarations with 1,200 axioms that stay
    // bottom-local for the base (`(A_i ⊓ B0..B599) ⊑ Z`) yet add 1,200 * 600 trigger edges
    // to base entities checked by both Layer 2 and Layer 3 cold base passes.
    use std::fmt::Write as _;

    const WIDTH: usize = 600;
    const COUNT: usize = 1_200;
    let base_classes: String = (0..WIDTH).map(|i| format!(" :B{i}")).collect();
    let base_doc = crate::ofn_read::parse(&format!(
        "Prefix(:=<urn:r3:>) Ontology(InverseObjectProperties(:r :q) \
         SubClassOf(owl:Thing ObjectIntersectionOf({base_classes})))"
    ))
    .unwrap();

    let mut add_src = String::from("Prefix(:=<urn:r3:>) Ontology(");
    for i in 0..COUNT {
        write!(
            add_src,
            " SubClassOf(ObjectIntersectionOf(:A{i} {base_classes}) :Z)"
        )
        .unwrap();
    }
    add_src.push(')');
    let added_doc = crate::ofn_read::parse(&add_src).unwrap();

    let mut pad_src = String::from("Prefix(:=<urn:r3:>) Ontology(");
    for i in 0..2_000 {
        write!(pad_src, " Declaration(Class(:D{i}))").unwrap();
    }
    pad_src.push(')');
    let padding_doc = crate::ofn_read::parse(&pad_src).unwrap();

    let base: Vec<&AxiomKind> = base_doc.axioms.iter().map(|a| &a.kind).collect();
    let added: Vec<&AxiomKind> = added_doc.axioms.iter().map(|a| &a.kind).collect();
    let padding: Vec<&AxiomKind> = padding_doc.axioms.iter().map(|a| &a.kind).collect();
    let initial: Vec<&AxiomKind> = base.iter().chain(&padding).copied().collect();
    let final_input: Vec<&AxiomKind> = base.iter().chain(&added).copied().collect();

    let limits = Limits {
        el_only: true,
        threads: 1,
        ..Limits::default()
    };

    let mut warm = Saturation::new();
    let before = warm.classify(&initial, None, &limits).unwrap();
    assert_eq!(before.consistency, Consistency::Consistent);
    assert!(!before.stats.coverage_over);
    assert!(before.incomplete.is_empty());

    let after = warm
        .classify(
            &final_input,
            Some(Changes {
                added: &added,
                removed: &padding,
            }),
            &limits,
        )
        .unwrap();
    let cold = Saturation::new()
        .classify(&final_input, None, &limits)
        .unwrap();

    assert_eq!(cold.consistency, Consistency::Unknown);
    assert!(cold.stats.coverage_over);
    assert_eq!(after.stats.coverage_over, cold.stats.coverage_over);
    assert_exact_classification(&after, &cold, "r3 base-signature trigger edge growth");

    // Direct fresh classification through `Saturation` on `final_input` also matches cold.
    let mut direct = Saturation::new();
    let direct_out = direct.classify(&final_input, None, &limits).unwrap();
    assert_eq!(direct_out.stats.coverage_over, cold.stats.coverage_over);
    assert_exact_classification(&direct_out, &cold, "r3 direct build");
}

fn tax_zero_change_reuses() -> usize {
    retained_norm::TAXONOMY_ZERO_CHANGE_REUSES.with(|c| c.get())
}

#[test]
fn stable_taxonomy_reuses_private_nodes_and_preserves_pinned_readers() {
    let limits = Limits {
        threads: 1,
        el_only: true,
        ..Limits::default()
    };
    let mut held: Vec<_> = (0..128)
        .map(|i| ax(AxiomKind::SubClassOf(ce(&format!("Leaf{i}")), ce("Root"))))
        .collect();
    let mut k = Classifier::of(&held);
    drop(k.classify(&limits).unwrap());
    let first = ax(AxiomKind::SubClassOf(ce("Leaf1"), ce("Leaf2")));
    add_one(&mut k, &mut held, &first);
    let warm = k.classify(&limits).unwrap();
    let ptr = warm.taxonomy.nodes().as_ptr();
    drop(warm);
    let second = ax(AxiomKind::SubClassOf(ce("Leaf2"), ce("Leaf3")));
    add_one(&mut k, &mut held, &second);
    let pinned = k.classify(&limits).unwrap();
    assert_eq!(pinned.taxonomy.nodes().as_ptr(), ptr);
    assert_exact_classification(&pinned, &fresh_classify(&held, &limits), "private patch");
    let original = pinned.taxonomy.nodes().to_vec();
    remove_one(&mut k, &mut held, &second);
    let restored = k.classify(&limits).unwrap();
    assert_exact_classification(&restored, &fresh_classify(&held, &limits), "pinned patch");
    assert_eq!(pinned.taxonomy.nodes(), original);
}

#[test]
fn zero_change_immutable_taxonomy_reuse_and_snapshot_isolation() {
    let limits = Limits {
        threads: 1,
        el_only: true,
        ..Limits::default()
    };
    let mut held = vec![
        ax(AxiomKind::InverseObjectProperties(prop("p"), prop("q"))),
        ax(AxiomKind::SubClassOf(ce("A1"), ce("Root"))),
        ax(AxiomKind::SubClassOf(ce("B1"), ce("A1"))),
        ax(AxiomKind::SubClassOf(ce("C1"), ce("B1"))),
        ax(AxiomKind::SubClassOf(ce("A2"), ce("Root"))),
        ax(AxiomKind::SubClassOf(ce("B2"), ce("A2"))),
        ax(AxiomKind::SubClassOf(
            ce("A2"),
            ClassExpression::some(prop("p"), ce("B2")),
        )),
    ];

    let mut k = Classifier::of(&held);
    let out0 = k.classify(&limits).unwrap();
    assert_exact_classification(&out0, &fresh_classify(&held, &limits), "o1 step0 cold");

    // Warm RetainedTaxonomy (and its cached immutable Arc snapshot) on Edit #1.
    let warm_edit = ax(AxiomKind::SubClassOf(ce("C1"), ce("A2")));
    add_one(&mut k, &mut held, &warm_edit);
    let out1 = k.classify(&limits).unwrap();
    assert_exact_classification(&out1, &fresh_classify(&held, &limits), "o1 step1 warm");
    {
        let ret = k
            .sat
            .retained_taxonomy
            .as_ref()
            .expect("RetainedTaxonomy captured on Edit #1");
        assert!(ret.cached_bytes() > 0);
        assert_eq!(ret.bytes(), ret.table_bytes() + ret.cached_bytes());
        assert!(ret.caches(&out1.taxonomy));
        assert!(out1.stats.memory <= out1.stats.peak_memory);
    }
    let out1_nodes_before = out1.taxonomy.nodes().to_vec();

    // Zero-change edit: adding a Declaration for an already-met class is a real
    // incremental edit that leaves all EL contexts and the class signature untouched
    // (zero dirty named classes, zero added/removed classes) and must reuse the cached
    // immutable Taxonomy in O(1).
    let redundant = ax(AxiomKind::Declaration(Entity::Class(cls("Root"))));
    add_one(&mut k, &mut held, &redundant);
    let reuses_before = tax_zero_change_reuses();
    let patches_before = tax_patches();
    let out_zero = k.classify(&limits).unwrap();
    assert_eq!(
        tax_zero_change_reuses(),
        reuses_before + 1,
        "zero-change edit must reuse cached immutable Taxonomy in O(1)"
    );
    assert_eq!(tax_patches(), patches_before + 1);
    assert!(
        out_zero.taxonomy.shares_storage(&out1.taxonomy),
        "zero-change edit must share the same immutable Arc storage"
    );
    assert_eq!(out_zero.taxonomy.nodes(), out1_nodes_before.as_slice());
    assert_exact_classification(&out_zero, &fresh_classify(&held, &limits), "o1 zero-change");

    // Hold `out1` and `out_zero` alive across a structural edit that merges A1 and B1.
    let merge_edit = ax(AxiomKind::SubClassOf(ce("A1"), ce("B1")));
    add_one(&mut k, &mut held, &merge_edit);
    remove_one(&mut k, &mut held, &redundant);
    let out_edit = k.classify(&limits).unwrap();
    assert_exact_classification(&out_edit, &fresh_classify(&held, &limits), "o1 merge");
    assert!(
        !out_edit.taxonomy.shares_storage(&out1.taxonomy),
        "structural edit must publish a fresh immutable snapshot"
    );
    assert_eq!(
        out1.taxonomy.nodes(),
        out1_nodes_before.as_slice(),
        "caller holding old Taxonomy across edit must see unmutated nodes()"
    );
    assert_eq!(
        out_zero.taxonomy.nodes(),
        out1_nodes_before.as_slice(),
        "shared zero-change Taxonomy must remain unmutated across later edit"
    );
    assert_eq!(out1.taxonomy.equivalents(&cls("A1")).len(), 1);
    assert_eq!(out_edit.taxonomy.equivalents(&cls("A1")).len(), 2);

    // Still holding `out1`, `out_zero`, and `out_edit`, restore back to the `out1` state.
    remove_one(&mut k, &mut held, &merge_edit);
    let out_restored = k.classify(&limits).unwrap();
    assert_exact_classification(
        &out_restored,
        &fresh_classify(&held, &limits),
        "o1 restored",
    );
    assert_exact_classification(&out_restored, &out1, "o1 restored matches out1");
    assert_eq!(out_restored.taxonomy.nodes(), out1_nodes_before.as_slice());
    // Both old snapshots (`out1` and `out_edit`) remain intact after the restore.
    assert_eq!(out1.taxonomy.equivalents(&cls("A1")).len(), 1);
    assert_eq!(out_edit.taxonomy.equivalents(&cls("A1")).len(), 2);
    assert_eq!(out_restored.taxonomy.equivalents(&cls("A1")).len(), 1);
    assert_eq!(
        out1.taxonomy.estimated_bytes(),
        out_restored.taxonomy.estimated_bytes()
    );

    // Another zero-change edit after restore reuses the newly cached snapshot in O(1).
    let reuses_after_restore = tax_zero_change_reuses();
    let out_zero2 = k.classify(&limits).unwrap();
    assert_eq!(tax_zero_change_reuses(), reuses_after_restore + 1);
    assert!(out_zero2.taxonomy.shares_storage(&out_restored.taxonomy));
    assert_exact_classification(
        &out_zero2,
        &fresh_classify(&held, &limits),
        "o1 zero-change after restore",
    );
}

#[test]
fn cold_retained_norm_capture_and_edit1_patching() {
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    let mut held = Vec::new();
    for i in 0..80 {
        held.push(ax(AxiomKind::SubClassOf(
            ce(&format!("C{i:03}")),
            ce("Root"),
        )));
    }

    // One-shot `Saturation::classify(..., None, ...)` does NOT capture RetainedNorm or counts.
    let refs: Vec<&AxiomKind> = held.iter().map(|a| &a.kind).collect();
    let mut oneshot = Saturation::new();
    let _ = oneshot.classify(&refs, None, &limits).unwrap();
    assert!(
        oneshot.retained_norm.is_none(),
        "one-shot classify() must not capture RetainedNorm"
    );
    assert!(
        oneshot
            .index
            .as_ref()
            .and_then(|ix| ix.counts.as_ref())
            .is_none(),
        "one-shot classify() must not capture patch::Counts"
    );

    // Incremental-intent `Classifier::classify` captures RetainedNorm + patch::Counts cold.
    let mut k = Classifier::of(&held);
    let cold = k.classify(&limits).unwrap();
    assert_exact_classification(&cold, &fresh_classify(&held, &limits), "cold capture");
    assert!(
        k.sat.retained_norm.is_some(),
        "cold Classifier run must capture RetainedNorm when budget admits"
    );
    assert!(
        k.sat
            .index
            .as_ref()
            .and_then(|ix| ix.counts.as_ref())
            .is_some(),
        "cold Classifier run must capture patch::Counts when budget admits"
    );

    // Edit #1 immediately patches RetainedNorm and Index in place instead of rebuilding.
    let edit1 = ax(AxiomKind::SubClassOf(ce("C000"), ce("C001")));
    add_one(&mut k, &mut held, &edit1);
    let norm_patches_before = retained_norm::PATCHES.with(|c| c.get());
    let ix_patches_before = idx_patches();
    let out1 = k.classify(&limits).unwrap();
    assert_exact_classification(&out1, &fresh_classify(&held, &limits), "edit1 patched");
    assert_eq!(
        retained_norm::PATCHES.with(|c| c.get()),
        norm_patches_before + 1,
        "Edit #1 must patch cold RetainedNorm instead of re-normalizing all axioms"
    );
    assert_eq!(
        idx_patches(),
        ix_patches_before + 1,
        "Edit #1 must patch Index in place using cold patch::Counts"
    );
}

#[test]
fn cold_retained_norm_sheds_cleanly_under_tight_budget() {
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    let mut held = Vec::new();
    for i in 0..400 {
        held.push(ax(AxiomKind::SubClassOf(
            ce(&format!("N{i:04}")),
            ce("Root"),
        )));
    }

    // Calibrate bare cold peak with RetainedNorm disabled.
    let bare = {
        let _off = retained_norm::Scoped::set(&retained_norm::OFF, true);
        let mut k_bare = Classifier::of(&held);
        let out = k_bare.classify(&limits).unwrap();
        assert!(k_bare.sat.retained_norm.is_none());
        out
    };
    let bare_peak = bare.stats.peak_memory;

    // Unconstrained cold Classifier captures RetainedNorm + patch::Counts and uses more memory.
    let mut k_warm = Classifier::of(&held);
    let warm = k_warm.classify(&limits).unwrap();
    assert!(k_warm.sat.retained_norm.is_some());
    assert!(
        k_warm
            .sat
            .index
            .as_ref()
            .and_then(|ix| ix.counts.as_ref())
            .is_some()
    );
    assert!(warm.stats.memory > bare.stats.memory);

    // Under a tight cap & shared pool at `bare_peak`, cold RetainedNorm + patch::Counts
    // must shed cleanly without failing classification.
    let charged = Arc::new(AtomicUsize::new(0));
    let charged_c = charged.clone();
    let tight_limits = Limits {
        threads: 1,
        max_memory: Some(bare_peak),
        charge: Some(Arc::new(move |n| {
            charged_c
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
                    let next = cur.checked_add(n)?;
                    (next <= bare_peak).then_some(next)
                })
                .is_ok()
        })),
        ..Limits::default()
    };
    let mut k_capped = Classifier::of(&held);
    let capped = k_capped
        .classify(&tight_limits)
        .expect("cold Classifier must shed RetainedNorm cleanly under tight cap");
    assert_exact_classification(&capped, &bare, "cold tight cap shed");
    assert!(
        capped.stats.peak_memory <= bare_peak,
        "peak={} must stay within bare_peak={bare_peak}",
        capped.stats.peak_memory
    );
    assert!(charged.load(Ordering::SeqCst) <= bare_peak);
    assert!(
        k_capped.sat.retained_norm.is_none(),
        "tight cap must shed cold RetainedNorm"
    );
    assert!(
        k_capped
            .sat
            .index
            .as_ref()
            .and_then(|ix| ix.counts.as_ref())
            .is_none(),
        "shedding cold RetainedNorm must also drop patch::Counts"
    );

    // Refusing only `keep_norm` via EXTRA_ESTIMATE drops `ix.counts` cleanly too.
    let _extra = retained_norm::Scoped::set(&retained_norm::EXTRA_ESTIMATE, usize::MAX / 4);
    let mut k_keep_refused = Classifier::of(&held);
    let out_ref = k_keep_refused
        .classify(&Limits {
            threads: 1,
            max_memory: Some(warm.stats.peak_memory.saturating_mul(2)),
            ..Limits::default()
        })
        .expect("keep_norm refusal must not fail classification");
    assert_exact_classification(&out_ref, &bare, "keep_norm refusal");
    assert!(k_keep_refused.sat.retained_norm.is_none());
    assert!(
        k_keep_refused
            .sat
            .index
            .as_ref()
            .and_then(|ix| ix.counts.as_ref())
            .is_none()
    );
}

#[test]
fn taxonomy_shared_lease_lifetime_and_drop_cached() {
    use std::sync::atomic::AtomicU64;

    let domain = sparkles_budget::MemoryDomain::new();
    let live = Arc::new(AtomicU64::new(0));
    let l_res = live.clone();
    let l_rel = live.clone();
    let parent = domain.parent(
        move |bytes| {
            l_res.fetch_add(bytes, Ordering::SeqCst);
            Ok(())
        },
        move |bytes| {
            l_rel.fetch_sub(bytes, Ordering::SeqCst);
        },
    );
    let make_lease = |bytes: usize| -> Arc<sparkles_budget::MemoryLease> {
        Arc::new(parent.reserve(bytes as u64).expect("lease reserve"))
    };

    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    let mut held = vec![
        ax(AxiomKind::SubClassOf(ce("A"), ce("Root"))),
        ax(AxiomKind::SubClassOf(ce("B"), ce("A"))),
        ax(AxiomKind::SubClassOf(ce("C"), ce("B"))),
    ];
    let mut k = Classifier::of(&held);
    let _ = k.classify(&limits).unwrap();

    // 1. Coverage-stopped / unpersisted drop: dropping cached taxonomy on Saturation
    //    ensures `RetainedTaxonomy` does not keep `Arc<TaxonomyData>` (or its lease) alive
    //    after the transient `Taxonomy` handle is dropped, while keeping integer tables.
    let edit1 = ax(AxiomKind::SubClassOf(ce("C"), ce("Root")));
    add_one(&mut k, &mut held, &edit1);
    let out1 = k.classify(&limits).unwrap();
    assert!(!out1.taxonomy.has_shared_memory());
    let tax_bytes = out1.taxonomy.estimated_bytes();
    out1.taxonomy.keep_shared_memory(make_lease(tax_bytes));
    assert!(out1.taxonomy.has_shared_memory());
    assert_eq!(live.load(Ordering::SeqCst), tax_bytes as u64);

    let table_before = k
        .sat
        .retained_taxonomy
        .as_ref()
        .expect("retained taxonomy")
        .table_bytes();
    k.sat.drop_cached_taxonomy();
    {
        let ret = k.sat.retained_taxonomy.as_ref().expect("tables kept");
        assert_eq!(ret.cached_bytes(), 0);
        assert_eq!(ret.bytes(), table_before);
    }
    drop(out1);
    assert_eq!(
        live.load(Ordering::SeqCst),
        0,
        "dropping transient Taxonomy after drop_cached_taxonomy must release storage lease"
    );

    // 2. Zero-change republication: a zero-change edit reuses the same `Arc<TaxonomyData>`
    //    which already carries its storage lease (`has_shared_memory() == true`), so the
    //    republication does not double-charge the pool and the lease stays live exactly
    //    until all handles (old publication, new publication, and RetainedTaxonomy) drop.
    let edit2 = ax(AxiomKind::SubClassOf(ce("B"), ce("Root")));
    add_one(&mut k, &mut held, &edit2);
    let out2 = k.classify(&limits).unwrap();
    assert!(!out2.taxonomy.has_shared_memory());
    let tax_bytes2 = out2.taxonomy.estimated_bytes();
    out2.taxonomy.keep_shared_memory(make_lease(tax_bytes2));
    assert_eq!(live.load(Ordering::SeqCst), tax_bytes2 as u64);

    let decl = ax(AxiomKind::Declaration(Entity::Class(cls("Root"))));
    add_one(&mut k, &mut held, &decl);
    let out_zero = k.classify(&limits).unwrap();
    assert!(out_zero.taxonomy.shares_storage(&out2.taxonomy));
    assert!(
        out_zero.taxonomy.has_shared_memory(),
        "zero-change reused Taxonomy must report existing shared storage lease"
    );
    // No duplicate lease was charged for `out_zero`.
    assert_eq!(live.load(Ordering::SeqCst), tax_bytes2 as u64);

    // Dropping old publication `out2` keeps the single lease alive for `out_zero` + cache.
    drop(out2);
    assert_eq!(live.load(Ordering::SeqCst), tax_bytes2 as u64);

    // Dropping `out_zero` keeps the single lease alive while `RetainedTaxonomy` caches it.
    drop(out_zero);
    assert_eq!(live.load(Ordering::SeqCst), tax_bytes2 as u64);

    // Dropping the cached snapshot releases the last `Arc<TaxonomyData>` and its lease.
    k.sat.drop_cached_taxonomy();
    assert_eq!(live.load(Ordering::SeqCst), 0);
}

#[test]
fn cold_retained_norm_sheds_for_immediate_coverage_under_tight_budget() {
    let mut held = vec![ax(AxiomKind::InverseObjectProperties(prop("p"), prop("q")))];
    for i in 0..250 {
        held.push(ax(AxiomKind::SubClassOf(
            ce(&format!("C{i:03}")),
            ce(&format!("G{}", i % 25)),
        )));
    }
    held.push(ax(AxiomKind::SubClassOf(
        ce("G0"),
        ClassExpression::some(prop("p"), ce("G1")),
    )));
    let base_limits = Limits {
        threads: 1,
        el_only: true,
        ..Limits::default()
    };

    // Calibrate bare cold peak (including immediate coverage) with RetainedNorm disabled.
    let bare = {
        let _off = retained_norm::Scoped::set(&retained_norm::OFF, true);
        let mut k_bare = Classifier::of(&held);
        let out = k_bare.classify(&base_limits).unwrap();
        assert!(k_bare.sat.retained_norm.is_none());
        out
    };
    let bare_peak = bare.stats.peak_memory;

    // Unconstrained cold Classifier captures RetainedNorm + patch::Counts + coverage.
    let mut k_warm = Classifier::of(&held);
    let warm = k_warm.classify(&base_limits).unwrap();
    assert!(k_warm.sat.retained_norm.is_some());
    assert!(warm.stats.peak_memory > bare_peak);

    // Under a tight cap right at `bare_peak` (which allows saturation + taxonomy with cold
    // RetainedNorm, or sheds it during immediate coverage), cold RetainedNorm + patch::Counts
    // must shed cleanly so immediate coverage succeeds without Error::Memory.
    let mut k_tight = Classifier::of(&held);
    let tight = k_tight
        .classify(&Limits {
            threads: 1,
            el_only: true,
            max_memory: Some(bare_peak),
            ..Limits::default()
        })
        .expect("cold Classifier must shed RetainedNorm so immediate coverage succeeds");
    assert_exact_classification(&tight, &bare, "cold coverage shed");
    assert!(!tight.stats.coverage_stopped);
    assert!(
        tight.stats.peak_memory <= bare_peak,
        "peak={} exceeded bare_peak={bare_peak}",
        tight.stats.peak_memory
    );
    assert!(k_tight.sat.retained_norm.is_none());
    assert!(
        k_tight
            .sat
            .index
            .as_ref()
            .and_then(|ix| ix.counts.as_ref())
            .is_none()
    );
}

fn ofn(body: &str) -> Vec<Axiom> {
    crate::ofn_read::parse(&format!("Prefix(:=<urn:inc-maint:>)\nOntology(\n{body}\n)"))
        .expect("test ontology")
        .axioms
}

/// A classification whose coverage is the cold pass, the oracle of the retained coverage.
fn cold_coverage_classify(axioms: &[Axiom], limits: &Limits) -> Classification {
    let was = retained_norm::OFF.with(|c| c.replace(true));
    let out = fresh_classify(axioms, limits);
    retained_norm::OFF.with(|c| c.set(was));
    out
}

/// Checks the bound of the retained coverage of the kept classifier `k` against cold
/// passes over shuffled copies of the held axioms, in the class order of the run's
/// taxonomy, and the incomplete classes of `out` against theirs (roadmap item 955).
fn check_cold_bound(
    k: &Classifier,
    held: &[Axiom],
    out: &Classification,
    seed: &mut u64,
    label: &str,
) {
    use crate::transform::{COLD_DONE, Meter, coverage_refs};
    let bound = k
        .sat
        .retained_coverage
        .as_ref()
        .expect("the kept run keeps its coverage")
        .full_work_used();
    let excluded = k.excluded();
    let left: Vec<&AxiomKind> = excluded.iter().map(|e| &e.axiom).collect();
    let meter = Meter::new(None);
    let classes = by_depth(&out.taxonomy, &meter).expect("class order");
    let want: BTreeSet<&Class> = out.incomplete.iter().collect();
    for _ in 0..3 {
        let mut order: Vec<&AxiomKind> = held.iter().map(|a| &a.kind).collect();
        for i in (1..order.len()).rev() {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            order.swap(i, (*seed % (i as u64 + 1)) as usize);
        }
        COLD_DONE.with(|c| c.set(0));
        let cold = coverage_refs(
            &order,
            &left,
            true,
            classes.clone(),
            usize::MAX / 4,
            &|| false,
            &Meter::new(None),
        )
        .expect("cold pass");
        let done = COLD_DONE.with(|c| c.get());
        assert!(
            done <= bound,
            "{label}: cold work {done} passes the bound {bound}"
        );
        let got: BTreeSet<&Class> = cold.incomplete.iter().copied().collect();
        assert_eq!(got, want, "{label}: incomplete classes of the cold pass");
    }
}

/// Roadmap item 955: the retained coverage bounded the cold pass's work on a dirty class
/// by every trigger edge of the index, so an ontology with more dirty classes than the
/// budget's 1,024 steps per axiom allow never kept it, and every edit ran the cold pass.
/// A chain of 1,300 classes under a class whose module holds a left-out axiom makes each
/// class of the chain dirty, past that bound, and classes whose fillers lie deeper in
/// the chain are dirty without a dirty told superclass, which the closure bounds.
#[test]
fn coverage_is_kept_past_the_bound_of_every_trigger_edge() {
    let limits = Limits {
        threads: 1,
        el_only: true,
        ..Limits::default()
    };
    let n = 1300;
    let mut body = String::from("SubClassOf(:C0 ObjectUnionOf(:D :E))\n");
    for i in 1..n {
        body.push_str(&format!("SubClassOf(:C{i} :C{})\n", i - 1));
    }
    for i in 0..40 {
        body.push_str(&format!(
            "SubClassOf(:A{i} ObjectSomeValuesFrom(:r :B{i}))\nSubClassOf(:B{i} :C{})\n",
            n - 1 - i
        ));
    }
    let mut held = ofn(&body);
    let builds = || retained_norm::COVERAGE_BUILDS.with(|c| c.get());
    let certified = || crate::transform::CERTIFIED.with(|c| c.get());
    let (b0, c0) = (builds(), certified());
    let mut k = Classifier::of(&held);
    let cold = k.classify(&limits).expect("cold run");
    assert!(
        !cold.complete,
        "the left-out axiom leaves the chain incomplete"
    );
    assert!(
        cold.incomplete.len() >= n,
        "every class of the chain is dirty: {} incomplete, {:?} consistency, {} excluded, over {}",
        cold.incomplete.len(),
        cold.consistency,
        k.excluded().len(),
        cold.stats.coverage_over
    );
    assert_eq!(builds(), b0 + 1, "the cold run keeps the retained coverage");
    assert!(certified() > c0, "the told superclasses certify the chain");
    assert_exact_classification(&cold, &cold_coverage_classify(&held, &limits), "cold");
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    check_cold_bound(&k, &held, &cold, &mut seed, "cold");

    let mid = ofn(&format!("SubClassOf(:C{} :C{})", n / 2, n / 2 - 1)).remove(0);
    let filler = ofn("SubClassOf(:A3 ObjectSomeValuesFrom(:r :B3))").remove(0);
    let new = ofn("SubClassOf(:N :C10)").remove(0);
    let narrowed = || crate::transform::NARROWED.with(|c| c.get());
    let narrowed_before = narrowed();
    let steps: [(&Axiom, bool); 6] = [
        (&mid, false),
        (&mid, true),
        (&filler, false),
        (&filler, true),
        (&new, true),
        (&new, false),
    ];
    for (i, &(a, add)) in steps.iter().enumerate() {
        if add {
            add_one(&mut k, &mut held, a);
        } else {
            remove_one(&mut k, &mut held, a);
        }
        let before = cov_patches();
        let out = k.classify(&limits).expect("kept run");
        assert_eq!(
            cov_patches(),
            before + 1,
            "step {i}: the coverage is patched"
        );
        let want = cold_coverage_classify(&held, &limits);
        assert_exact_classification(&out, &want, &format!("step {i}"));
        check_cold_bound(&k, &held, &out, &mut seed, &format!("step {i}"));
    }
    // The removals, the addition of the new class and the return of the filler keep
    // every clean class. The filler's class is in no axiom once the filler goes, so its
    // status stays unknown. The return of the middle link names a class that its removal
    // left clean, so that patch extends every affected class again.
    assert_eq!(
        narrowed() - narrowed_before,
        5,
        "every step but the middle link's return keeps the clean classes"
    );
}

/// The retained coverage's bound on the work of a cold pass holds in every order of the
/// axioms, after the build and after each patch, and its incomplete classes are those of
/// the cold pass (roadmap item 955). Random ontologies with told and existential
/// inclusions, conjunctions on the left and random left-out axioms run the cold pass over
/// shuffled lists and compare its work with the bound.
#[test]
fn retained_coverage_bound_covers_every_cold_order() {
    let (checked, narrowed) = retained_coverage_bound_rounds(0x2545_F491_4F6C_DD1D, 30, 8);
    assert!(checked > 60, "the bound was checked {checked} times");
    assert!(
        narrowed > 10,
        "patches that kept every clean class: {narrowed} of {checked} checks"
    );
}

/// [`retained_coverage_bound_covers_every_cold_order`] over more ontologies and longer
/// edit sequences, most of whose patches keep every clean class (roadmap item 955).
#[test]
fn retained_coverage_narrowed_patches_match_cold_passes() {
    let mut checked = 0;
    let mut narrowed = 0;
    for seed in [
        0x9E37_79B9_7F4A_7C15u64,
        0xD1B5_4A32_D192_ED03,
        0x8CB9_2BA7_2F3D_8DD7,
    ] {
        let (c, n) = retained_coverage_bound_rounds(seed, 40, 16);
        checked += c;
        narrowed += n;
    }
    assert!(checked > 600, "the bound was checked {checked} times");
    assert!(
        narrowed > 150,
        "patches that kept every clean class: {narrowed} of {checked} checks"
    );
}

/// Runs `rounds` random ontologies with up to `edits` patches each and checks the
/// retained coverage against cold passes in shuffled orders after the build and after
/// each patch. Returns the checks and the patches that kept every clean class.
fn retained_coverage_bound_rounds(seed: u64, rounds: usize, edits: usize) -> (usize, usize) {
    use crate::transform::{COLD_DONE, Meter, NARROWED, RetainedCoverage, coverage_refs};
    let narrowed = || NARROWED.with(|c| c.get());
    let narrowed_before = narrowed();
    let mut seed = seed;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let budget = usize::MAX / 4;
    let classes: Vec<Class> = (0..24).map(|i| cls(&format!("X{i}"))).collect();
    let mut checked = 0usize;
    for _ in 0..rounds {
        // The class order of a pass, which a patch may change as the taxonomy's depths
        // change, and from which an edit may drop a class whose declaration goes.
        let mut order: Vec<usize> = (0..classes.len()).collect();
        let random_axiom = |next: &mut dyn FnMut() -> u64| -> AxiomKind {
            let c = |next: &mut dyn FnMut() -> u64| ce(&format!("X{}", next() % 24));
            let r = |next: &mut dyn FnMut() -> u64| {
                prop(if next().is_multiple_of(2) { "r" } else { "s" })
            };
            match next() % 7 {
                5 => AxiomKind::EquivalentClasses(
                    [
                        c(next),
                        ClassExpression::ObjectSomeValuesFrom(r(next), Box::new(c(next))),
                    ]
                    .into_iter()
                    .collect(),
                ),
                6 => AxiomKind::DisjointClasses([c(next), c(next)].into_iter().collect()),
                0 | 1 => AxiomKind::SubClassOf(c(next), c(next)),
                2 => AxiomKind::SubClassOf(
                    c(next),
                    ClassExpression::ObjectSomeValuesFrom(r(next), Box::new(c(next))),
                ),
                3 => AxiomKind::SubClassOf(
                    ClassExpression::ObjectSomeValuesFrom(r(next), Box::new(c(next))),
                    c(next),
                ),
                _ => AxiomKind::SubClassOf(
                    ClassExpression::ObjectIntersectionOf([c(next), c(next)].into_iter().collect()),
                    c(next),
                ),
            }
        };
        let mut axioms: Vec<AxiomKind> = Vec::new();
        for _ in 0..40 {
            let a = random_axiom(&mut next);
            if !axioms.contains(&a) {
                axioms.push(a);
            }
        }
        let mut left: Vec<AxiomKind> = axioms
            .iter()
            .filter(|_| next().is_multiple_of(9))
            .cloned()
            .collect();
        if left.is_empty() {
            left.push(axioms[0].clone());
        }
        let class_refs =
            |order: &[usize]| order.iter().map(|&i| &classes[i]).collect::<Vec<&Class>>();
        let check = |axioms: &[AxiomKind],
                     left: &[AxiomKind],
                     order_classes: &[usize],
                     bound: usize,
                     incomplete: &[&Class],
                     next: &mut dyn FnMut() -> u64| {
            let left_refs: Vec<&AxiomKind> = left.iter().collect();
            for _ in 0..6 {
                let mut order: Vec<&AxiomKind> = axioms.iter().collect();
                for i in (1..order.len()).rev() {
                    order.swap(i, (next() % (i as u64 + 1)) as usize);
                }
                COLD_DONE.with(|c| c.set(0));
                let meter = Meter::new(None);
                let cold = coverage_refs(
                    &order,
                    &left_refs,
                    true,
                    class_refs(order_classes),
                    budget,
                    &|| false,
                    &meter,
                )
                .expect("cold pass");
                let done = COLD_DONE.with(|c| c.get());
                assert!(done <= bound, "cold work {done} passes the bound {bound}");
                assert_eq!(cold.incomplete, incomplete, "incomplete classes");
            }
        };
        let refs: Vec<&AxiomKind> = axioms.iter().collect();
        let left_refs: Vec<&AxiomKind> = left.iter().collect();
        let meter = Meter::new(None);
        let Some((mut cov, out)) = RetainedCoverage::build_and_cover(
            &refs,
            &left_refs,
            true,
            class_refs(&order),
            budget,
            &|| false,
            &meter,
        )
        .expect("build") else {
            continue;
        };
        if !out.consistency_known {
            continue;
        }
        check(
            &axioms,
            &left,
            &order,
            cov.full_work_used(),
            &out.incomplete,
            &mut next,
        );
        checked += 1;
        for _ in 0..edits {
            // move a class to another place, drop one or bring one back
            match next() % 4 {
                0 if order.len() > 1 => {
                    let c = order.remove((next() % order.len() as u64) as usize);
                    order.insert((next() % (order.len() as u64 + 1)) as usize, c);
                }
                1 if order.len() > 12 => {
                    order.remove((next() % order.len() as u64) as usize);
                }
                2 if order.len() < classes.len() => {
                    let missing: Vec<usize> =
                        (0..classes.len()).filter(|i| !order.contains(i)).collect();
                    let c = missing[(next() % missing.len() as u64) as usize];
                    order.insert((next() % (order.len() as u64 + 1)) as usize, c);
                }
                _ => {}
            }
            let (added, removed): (Vec<AxiomKind>, Vec<AxiomKind>) =
                if next().is_multiple_of(2) && axioms.len() > 4 {
                    let a = axioms.remove((next() % axioms.len() as u64) as usize);
                    left.retain(|x| x != &a);
                    (Vec::new(), vec![a])
                } else {
                    let a = random_axiom(&mut next);
                    if axioms.contains(&a) {
                        continue;
                    }
                    axioms.push(a.clone());
                    if next().is_multiple_of(6) {
                        left.push(a.clone());
                    }
                    (vec![a], Vec::new())
                };
            if left.is_empty() {
                break;
            }
            let added_refs: Vec<&AxiomKind> = added.iter().collect();
            let removed_refs: Vec<&AxiomKind> = removed.iter().collect();
            let left_refs: Vec<&AxiomKind> = left.iter().collect();
            let meter = Meter::new_with_live(None, cov.bytes());
            let res = cov
                .patch_and_cover(
                    &added_refs,
                    &removed_refs,
                    &left_refs,
                    true,
                    class_refs(&order),
                    budget,
                    &|| false,
                    &meter,
                )
                .expect("patch");
            let Some(out) = res else {
                break;
            };
            if !out.consistency_known {
                break;
            }
            check(
                &axioms,
                &left,
                &order,
                cov.full_work_used(),
                &out.incomplete,
                &mut next,
            );
            checked += 1;
        }
    }
    (checked, narrowed() - narrowed_before)
}

/// Roadmap item 955, the first review of the narrowed coverage patches: a dirty class
/// stops the cold extension of a later class at its turn, so the share of that class
/// holds only while the dirty class stays before it. Removing `Declaration(Class(:r))`
/// takes the class `:r` out of the class order, while `:r` stays a property and no
/// logical axiom changes, and the cold extensions of the dirty classes after it then
/// run on past `:r` along a chain of properties. The patch extends those classes again
/// in the new order, so the bound still covers every cold order.
#[test]
fn coverage_shares_follow_a_dirty_class_that_leaves_the_class_order() {
    let limits = Limits {
        threads: 1,
        el_only: true,
        ..Limits::default()
    };
    let (n, m) = (60, 300);
    let mut body =
        String::from("Declaration(Class(:r))\nInverseObjectProperties(:r :q)\nSubClassOf(:W :V)\n");
    for i in 0..n {
        body.push_str(&format!(
            "SubClassOf(:Z{i} :W)\n\
             SubClassOf(:Z{i} ObjectSomeValuesFrom(:r owl:Thing))\n\
             SubClassOf(:Z{i} ObjectSomeValuesFrom(:p0 owl:Thing))\n"
        ));
    }
    for j in 0..m {
        body.push_str(&format!("SubObjectPropertyOf(:p{j} :p{})\n", j + 1));
    }
    let mut held = ofn(&body);
    let builds = || retained_norm::COVERAGE_BUILDS.with(|c| c.get());
    let b0 = builds();
    let mut k = Classifier::of(&held);
    let cold = k.classify(&limits).expect("cold run");
    assert!(
        !cold.complete,
        "the left-out axiom leaves the classes incomplete"
    );
    assert_eq!(builds(), b0 + 1, "the cold run keeps the retained coverage");
    assert!(
        cold.incomplete
            .iter()
            .any(|c| c.as_str() == "urn:inc-maint:r"),
        "the class :r is dirty"
    );
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    check_cold_bound(&k, &held, &cold, &mut seed, "cold");

    let decl = ofn("Declaration(Class(:r))").remove(0);
    for (i, add) in [false, true, false].into_iter().enumerate() {
        if add {
            add_one(&mut k, &mut held, &decl);
        } else {
            remove_one(&mut k, &mut held, &decl);
        }
        let before = cov_patches();
        let out = k.classify(&limits).expect("kept run");
        assert_eq!(
            cov_patches(),
            before + 1,
            "step {i}: the coverage is patched"
        );
        assert_eq!(
            out.incomplete
                .iter()
                .any(|c| c.as_str() == "urn:inc-maint:r"),
            add,
            "step {i}: :r is a class only while declared"
        );
        let want = cold_coverage_classify(&held, &limits);
        assert_exact_classification(&out, &want, &format!("step {i}"));
        check_cold_bound(&k, &held, &out, &mut seed, &format!("step {i}"));
    }
}

/// [`coverage_shares_follow_a_dirty_class_that_leaves_the_class_order`] on the retained
/// coverage alone, where an edit that changes no axiom moves the dirty class `:r` from
/// the front of the class order to its end, so that it no longer stops the cold
/// extensions of the classes before it, and then drops it.
#[test]
fn coverage_shares_follow_a_dirty_class_that_moves_later() {
    use crate::transform::{COLD_DONE, Meter, RetainedCoverage, coverage_refs};
    let (n, m) = (40, 200);
    let mut body = String::from("InverseObjectProperties(:r :q)\n");
    for i in 0..n {
        body.push_str(&format!(
            "SubClassOf(:Z{i} ObjectSomeValuesFrom(:r owl:Thing))\n\
             SubClassOf(:Z{i} ObjectSomeValuesFrom(:p0 owl:Thing))\n"
        ));
    }
    for j in 0..m {
        body.push_str(&format!("SubObjectPropertyOf(:p{j} :p{})\n", j + 1));
    }
    let held = ofn(&body);
    let axioms: Vec<&AxiomKind> = held.iter().map(|a| &a.kind).collect();
    let left: Vec<&AxiomKind> = vec![axioms[0]];
    let r = cls("r");
    let zs: Vec<Class> = (0..n).map(|i| cls(&format!("Z{i}"))).collect();
    let front: Vec<&Class> = std::iter::once(&r).chain(zs.iter()).collect();
    let back: Vec<&Class> = zs.iter().chain(std::iter::once(&r)).collect();
    let gone: Vec<&Class> = zs.iter().collect();
    let budget = usize::MAX / 4;
    let (mut cov, out) = RetainedCoverage::build_and_cover(
        &axioms,
        &left,
        true,
        front.clone(),
        budget,
        &|| false,
        &Meter::new(None),
    )
    .expect("build")
    .expect("the coverage is kept");
    assert_eq!(out.incomplete.len(), n + 1, "every class is dirty");
    let mut seed = 0xD1B5_4A32_D192_ED03u64;
    let mut check = |classes: &[&Class], bound: usize, label: &str| {
        for _ in 0..6 {
            let mut order = axioms.clone();
            for i in (1..order.len()).rev() {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                order.swap(i, (seed % (i as u64 + 1)) as usize);
            }
            COLD_DONE.with(|c| c.set(0));
            coverage_refs(
                &order,
                &left,
                true,
                classes.to_vec(),
                budget,
                &|| false,
                &Meter::new(None),
            )
            .expect("cold pass");
            let done = COLD_DONE.with(|c| c.get());
            assert!(
                done <= bound,
                "{label}: cold work {done} passes the bound {bound}"
            );
        }
    };
    check(&front, cov.full_work_used(), "build");
    for (classes, label) in [(&back, "moved"), (&gone, "dropped"), (&front, "back")] {
        let meter = Meter::new_with_live(None, cov.bytes());
        let out = cov
            .patch_and_cover(
                &[],
                &[],
                &left,
                true,
                classes.clone(),
                budget,
                &|| false,
                &meter,
            )
            .expect("patch")
            .expect("the coverage is patched");
        assert_eq!(
            out.incomplete.len(),
            classes.len(),
            "{label}: every class is dirty"
        );
        check(classes, cov.full_work_used(), label);
    }
}

/// Roadmap item 955, the first review of the seed list's certificate: the seed list of
/// each operand of a wide conjunction on the left holds the same axiom, and the
/// certificate read the whole signature of that axiom for each of them without counting
/// the reads, `n * n` reads for `n` operands. It now reads the alternatives that make the
/// axiom non-local first, which end at the first operand that neither the base nor the
/// seed holds, and counts each read as a step of the pass.
#[test]
fn the_seed_certificate_reads_a_wide_conjunction_once_per_seed() {
    use crate::transform::{Meter, RetainedCoverage, SEED_READS, coverage_refs};
    let n = 2000;
    let operands: Vec<String> = (0..n).map(|i| format!(":C{i}")).collect();
    let held = ofn(&format!(
        "InverseObjectProperties(:r :q)\nSubClassOf(ObjectIntersectionOf({}) :D)",
        operands.join(" ")
    ));
    let axioms: Vec<&AxiomKind> = held.iter().map(|a| &a.kind).collect();
    let left: Vec<&AxiomKind> = vec![axioms[0]];
    let classes: Vec<Class> = (0..n)
        .map(|i| cls(&format!("C{i}")))
        .chain([cls("D")])
        .collect();
    let refs = || classes.iter().collect::<Vec<&Class>>();
    let before = SEED_READS.with(|c| c.get());
    let (_, out) = RetainedCoverage::build_and_cover(
        &axioms,
        &left,
        true,
        refs(),
        usize::MAX / 4,
        &|| false,
        &Meter::new(None),
    )
    .expect("build")
    .expect("the coverage is kept");
    let reads = SEED_READS.with(|c| c.get()) - before;
    assert!(
        reads <= 3 * n,
        "the certificate read {reads} entities for {n} operands"
    );
    let cold = coverage_refs(
        &axioms,
        &left,
        true,
        refs(),
        usize::MAX / 4,
        &|| false,
        &Meter::new(None),
    )
    .expect("cold pass");
    assert_eq!(out.incomplete, cold.incomplete, "incomplete classes");
}

/// Roadmap item 1365, the first review of the profile and checker memos: a kept run
/// checks its edit's added axioms for the profile and for checker components before it
/// leaves out those checks of every axiom, and the edit's checks ask the run's
/// cancellation. A kept run cancelled at each of its about 300 asks in turn fails
/// cleanly, and the next run gives a fresh classification's answer.
#[test]
fn kept_runs_cancelled_at_each_ask_start_again() {
    let base = ofn("SubClassOf(:A :B)\nSubClassOf(:B ObjectSomeValuesFrom(:r :C))");
    let mut body = String::new();
    for i in 0..2100 {
        body.push_str(&format!("SubClassOf(:N{i} :A)\n"));
    }
    let batch = ofn(&body);
    let mut held = base.clone();
    held.extend(batch.iter().cloned());
    for el_only in [true, false] {
        let plain = Limits {
            threads: 1,
            el_only,
            ..Limits::default()
        };
        let want = fresh_classify(&held, &plain);
        let kept = || {
            let mut k = Classifier::of(&base);
            k.classify(&plain).expect("cold run");
            k.add(batch.iter());
            k
        };
        // the asks of an uncancelled kept run
        let asks = Arc::new(AtomicUsize::new(0));
        let counted = asks.clone();
        let counting = Limits {
            cancelled: Some(Arc::new(move || {
                counted.fetch_add(1, Ordering::Relaxed);
                false
            })),
            ..plain.clone()
        };
        let mut k = kept();
        let out = k.classify(&counting).expect("kept run");
        assert_exact_classification(&out, &want, "uncancelled");
        let n = asks.load(Ordering::Relaxed);
        assert!(n >= 3, "el_only {el_only}: the kept run asks {n} times");
        let mut cancelled = 0;
        for at in 1..=n {
            let calls = Arc::new(AtomicUsize::new(0));
            let seen = calls.clone();
            let stopping = Limits {
                cancelled: Some(Arc::new(move || {
                    seen.fetch_add(1, Ordering::Relaxed) + 1 >= at
                })),
                ..plain.clone()
            };
            let mut k = kept();
            match k.classify(&stopping) {
                Err(Error::Cancelled) => cancelled += 1,
                Ok(_) => {}
                Err(e) => panic!("el_only {el_only}: ask {at} of {n}: {e:?}"),
            }
            let out = k.classify(&plain).expect("the run after the cancelled one");
            assert_exact_classification(&out, &want, &format!("el_only {el_only}, ask {at}"));
        }
        assert!(cancelled > 0, "el_only {el_only}: a run was cancelled");
    }
}

/// Roadmap item 1365: a kept EL-only run over axioms inside OWL 2 EL whose edit adds none
/// outside it leaves out the profile check of every axiom. A run whose list holds an
/// axiom outside OWL 2 EL checks the next list again, and the run after an edit that
/// removes that axiom finds the list inside OWL 2 EL again. Without `el_only` the rooted
/// planner's scan decides the profile before the run.
#[test]
fn kept_runs_inside_el_leave_out_the_profile_check() {
    let skipped = || retained_norm::PROFILE_SCANS_SKIPPED.with(|c| c.get());
    let limits = Limits {
        threads: 1,
        el_only: true,
        ..Limits::default()
    };
    let mut held = ofn("SubClassOf(:A :B)\n\
         SubClassOf(:B ObjectSomeValuesFrom(:r :C))\n\
         SubClassOf(ObjectSomeValuesFrom(:r :C) :D)\n\
         EquivalentClasses(:E ObjectIntersectionOf(:A :D))");
    let mut k = Classifier::of(&held);
    let before = skipped();
    k.classify(&limits).expect("cold run");
    assert_eq!(skipped(), before, "the cold run checks the profile");
    let inside = ofn("SubClassOf(:C :F)").remove(0);
    let outside = ofn("SubClassOf(:F ObjectUnionOf(:A :G))").remove(0);
    let steps: [(&Axiom, bool, bool); 5] = [
        (&inside, true, true),
        (&outside, true, false),
        (&inside, false, false),
        (&outside, false, false),
        (&inside, true, true),
    ];
    for (i, &(a, add, skips)) in steps.iter().enumerate() {
        if add {
            add_one(&mut k, &mut held, a);
        } else {
            remove_one(&mut k, &mut held, a);
        }
        let before = skipped();
        let out = k.classify(&limits).expect("kept run");
        assert_eq!(
            skipped() - before,
            usize::from(skips),
            "step {i}: whether the profile check is left out"
        );
        let want = fresh_classify(&held, &limits);
        assert_exact_classification(&out, &want, &format!("step {i}"));
    }
}

/// Roadmap item 1365: a kept run whose last axioms gave the datatype checker nothing,
/// and whose edit adds nothing that may, leaves out that check of every axiom. A run
/// over a list with an axiom that may give the checker a component checks the next list
/// again.
#[test]
fn kept_runs_without_checker_data_leave_out_the_checker_check() {
    let skipped = || retained_norm::DT_SCANS_SKIPPED.with(|c| c.get());
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    let mut held = ofn("SubClassOf(:A :B)\n\
         SubClassOf(:B ObjectSomeValuesFrom(:r :C))\n\
         SubClassOf(ObjectSomeValuesFrom(:r :C) :D)\n\
         SubClassOf(:D DataSomeValuesFrom(:d xsd:integer))");
    let mut k = Classifier::of(&held);
    let before = skipped();
    k.classify(&limits).expect("cold run");
    assert_eq!(skipped(), before, "the cold run checks every axiom");
    let plain = ofn("SubClassOf(:C :F)").remove(0);
    let checker = ofn("SubClassOf(:F DataSomeValuesFrom(:e rdf:langString))").remove(0);
    assert!(
        !dtcheck::comp::Comps::may_trigger(&[&plain.kind], &|| false).unwrap(),
        "a plain inclusion gives the checker nothing"
    );
    assert!(
        dtcheck::comp::Comps::may_trigger(&[&checker.kind], &|| false).unwrap(),
        "rdf:langString may give the checker a component"
    );
    // (axiom, add, whether the run may leave out the check)
    let steps: [(&Axiom, bool, bool); 5] = [
        (&plain, true, true),
        (&checker, true, false),
        (&plain, false, false),
        (&checker, false, false),
        (&plain, true, true),
    ];
    let mut total = 0;
    for (i, &(a, add, may_skip)) in steps.iter().enumerate() {
        if add {
            add_one(&mut k, &mut held, a);
        } else {
            remove_one(&mut k, &mut held, a);
        }
        let before = skipped();
        let out = k.classify(&limits).expect("kept run");
        let now = skipped() - before;
        assert!(
            may_skip || now == 0,
            "step {i}: a run after a list with checker data checks every axiom"
        );
        total += now;
        let want = fresh_classify(&held, &limits);
        assert_exact_classification(&out, &want, &format!("step {i}"));
    }
    assert!(total >= 1, "a kept run left out the checker's check");
}

#[test]
fn coverage_build_and_patch_release_the_cache_on_stop_or_denial() {
    let held = [
        ax(AxiomKind::InverseObjectProperties(prop("p"), prop("q"))),
        ax(AxiomKind::SubClassOf(
            ce("Dirty"),
            ClassExpression::some(prop("p"), ce("Top")),
        )),
        ax(AxiomKind::SubClassOf(ce("Clean"), ce("Top"))),
    ];
    let axioms: Vec<_> = held.iter().map(|a| &a.kind).collect();
    let limits = Limits {
        threads: 1,
        el_only: true,
        ..Limits::default()
    };
    let cold = cold_coverage_classify(&held, &limits);
    assert!(cold.incomplete.contains(&cls("Dirty")));
    assert!(!cold.incomplete.contains(&cls("Clean")));

    for patch in [false, true] {
        for cancel in [false, true] {
            let mut k = Classifier::of(&held);
            let prev = patch.then(|| {
                k.classify(&limits).unwrap();
                k.sat.retained_coverage.take().unwrap()
            });
            let bytes = prev.as_ref().map_or(0, |cov| cov.bytes());
            // Inject the failure at the coverage boundary, after saturation succeeds.
            let mut run = k
                .classify_admitted(&Limits {
                    cover_later: true,
                    ..limits.clone()
                })
                .unwrap();
            let base = run.classification.stats.memory;
            run.classification.stats.memory += bytes;
            let attempts = Arc::new(AtomicUsize::new(0));
            let calls = attempts.clone();
            let control = Limits {
                cancelled: Some(Arc::new(move || cancel)),
                charge: Some(Arc::new(move |_| {
                    cancel || calls.fetch_add(1, Ordering::Relaxed) != 0
                })),
                ..limits.clone()
            };
            run.limits = control.clone();
            run.admission.paid_memory = 0;
            k.sat
                .cover_incremental(
                    &mut run,
                    &axioms,
                    Some(Changes::default()),
                    prev,
                    bytes,
                    &control,
                )
                .unwrap();
            assert!(k.sat.retained_coverage.is_none());
            let result = run.classification();
            assert_eq!(result.stats.memory, base + result.incomplete_bytes());
            assert_eq!(result.stats.coverage_stopped, cancel);
            if cancel {
                assert!(result.has_all_taxonomy_classes());
                assert!(!result.complete);
                assert_eq!(result.consistency, Consistency::Unknown);
            } else {
                assert!(attempts.load(Ordering::Relaxed) > 1);
                assert_exact_classification(result, &cold, "denied retention");
            }
        }
    }
}

#[test]
fn shared_lookup_tracks_edits_equivalence_and_checked_restart() {
    for threads in [1, 4] {
        let limits = Limits {
            el_only: true,
            threads,
            ..Default::default()
        };
        let mut held: Vec<_> = (0..512)
            .map(|i| ax(AxiomKind::SubClassOf(ce(&format!("Leaf{i}")), ce("Root"))))
            .collect();
        held.push(ax(AxiomKind::ClassAssertion(ce("Leaf0"), ind("alice"))));
        let mut kept = Classifier::of(&held);
        let cold = kept.classify(&limits).unwrap();
        let edge = ax(AxiomKind::SubClassOf(ce("Leaf0"), ce("Leaf1")));
        let back = ax(AxiomKind::SubClassOf(ce("Leaf1"), ce("Leaf0")));
        let mut snapshots = vec![cold.taxonomy];
        for (step, (add, edit)) in [
            (true, &edge),
            (false, &edge),
            (true, &edge),
            (true, &back),
            (false, &back),
        ]
        .into_iter()
        .enumerate()
        {
            let start = Instant::now();
            if add {
                add_one(&mut kept, &mut held, edit);
            } else {
                remove_one(&mut kept, &mut held, edit);
            }
            let current = kept.classify(&limits).unwrap();
            let elapsed = start.elapsed();
            let start = Instant::now();
            let mut fresh = Classifier::of(&held);
            let rebuilt = fresh.classify(&limits).unwrap();
            let fresh_elapsed = start.elapsed();
            assert_exact_classification(&current, &rebuilt, "historical reader");
            let previous = snapshots.last().unwrap();
            let shared = std::ptr::eq(previous.lookup_entries(), current.taxonomy.lookup_entries());
            if step > 0 {
                assert_eq!(shared, step < 3, "step {step}");
            }
            let restarted = Taxonomy::from_parts_checked(
                current.taxonomy.nodes().to_vec(),
                current.taxonomy.lookup_entries().to_vec(),
                || Ok::<_, ()>(()),
            )
            .unwrap()
            .unwrap();
            assert_eq!(restarted, rebuilt.taxonomy);
            let before = kept.realization();
            for name in ["Leaf0", "Leaf1", "Root"] {
                assert_eq!(kept.describe(&cls(name)), fresh.describe(&cls(name)));
            }
            assert_eq!(before, kept.realization());
            assert_eq!(kept.realization(), fresh.realization());
            eprintln!(
                "edit threads={threads} step={step} kept={elapsed:?} fresh={fresh_elapsed:?} peak={} fresh_peak={} previous_snapshot={} lookup_shared={shared} lookup_bytes={}",
                current.stats.peak_memory,
                rebuilt.stats.peak_memory,
                previous.estimated_bytes(),
                size_of_val(previous.lookup_entries())
            );
            snapshots.push(current.taxonomy);
        }
        assert_eq!(snapshots[4].equivalents(&cls("Leaf0")).len(), 2);
        assert_eq!(snapshots[5].equivalents(&cls("Leaf0")).len(), 1);
        assert!(!snapshots[0].is_subclass(&cls("Leaf0"), &cls("Leaf1")));
        assert!(snapshots[1].is_subclass(&cls("Leaf0"), &cls("Leaf1")));
    }
}

#[test]
fn adding_and_removing_a_universal_matches_cold_classification_after_each_edit() {
    let limits = Limits {
        threads: 1,
        ..Default::default()
    };
    let mut held = ofn("SubClassOf(:A ObjectSomeValuesFrom(:p :B))
        SubClassOf(ObjectSomeValuesFrom(:p :C) :D)
        SubClassOf(:E :A) DisjointClasses(:D :F)");
    let edits = ofn("SubClassOf(:A ObjectAllValuesFrom(:p :C))
        SubClassOf(:E :F) SubClassOf(:B :C)");
    let mut kept = Classifier::of(&held);
    let initial = kept.classify(&limits).unwrap();
    assert!(!initial.taxonomy.is_subclass(&cls("A"), &cls("D")));
    // The universal takes the ontology outside EL. The B-to-C edit gives
    // A a second proof of D before the universal is removed.
    for (add, index, entails) in [
        (true, 0, true),
        (true, 1, true),
        (true, 2, true),
        (false, 0, true),
        (false, 2, false),
        (false, 1, false),
    ] {
        if add {
            add_one(&mut kept, &mut held, &edits[index]);
        } else {
            remove_one(&mut kept, &mut held, &edits[index]);
        }
        let out = kept.classify(&limits).unwrap();
        let cold = cold_coverage_classify(&held, &limits);
        assert_exact_classification(&out, &cold, "universal restriction");
        assert_eq!(out.taxonomy.is_subclass(&cls("A"), &cls("D")), entails);
    }
}

/// Removing an axiom that thousands of classes derived through clears all of them, and
/// the taxonomy patch counts only those whose superclasses changed: a redundant axiom
/// reuses the snapshot, a class that lost a superclass is patched alone, and an edit
/// that changes more classes than the bound builds the taxonomy again (roadmap item
/// 1365).
#[test]
fn a_large_removal_patches_the_classes_whose_superclasses_changed() {
    const LEAVES: usize = taxonomy::PATCH_FLOOR + 200;
    let is_a = |a: &str, b: &str| ax(AxiomKind::SubClassOf(ce(a), ce(b)));
    for (threads, individual) in [(1, false), (4, false), (4, true)] {
        let label = format!("{threads} threads, individual {individual}");
        let limits = Limits {
            threads,
            ..Limits::default()
        };
        let mut held: Vec<Axiom> = (0..LEAVES)
            .map(|i| is_a(&format!("Leaf{i}"), "Mid"))
            .collect();
        // the leaves also have `Root` through a link, which the invalidation follows from
        // the removed axiom, where told subsumptions alone would keep the leaves
        // (`retract_tests.rs`)
        held.extend(ofn("SubObjectPropertyOf(:r :s)
             SubClassOf(ObjectSomeValuesFrom(:s :Filler) :Root)"));
        let up = ofn("SubClassOf(:Up ObjectSomeValuesFrom(:r :Filler))").remove(0);
        let redundant = is_a("Mid", "Root");
        let own = is_a("Leaf7", "Side");
        held.extend([
            is_a("Mid", "Up"),
            up.clone(),
            redundant.clone(),
            own.clone(),
        ]);
        held.push(eq_ax([ce("Leaf8"), ce("Twin")]));
        held.push(disj_ax([ce("Leaf9"), ce("Root")]));
        if individual {
            held.push(ax(AxiomKind::ClassAssertion(ce("Side"), ind("a"))));
        }
        let mut k = Classifier::of(&held);
        k.classify(&limits).unwrap();
        // the first edit keeps the taxonomy for the next ones
        let warm = is_a("Extra", "Side");
        add_one(&mut k, &mut held, &warm);
        k.classify(&limits).unwrap();

        let (patched, reused) = (tax_patches(), tax_zero_change_reuses());
        let kept_rows = retained_norm::TAXONOMY_ROWS_KEPT.with(|c| c.get());
        let work = retained_norm::TAX_DIRTY_WORK.with(|c| c.get());
        remove_one(&mut k, &mut held, &redundant);
        let out = k.classify(&limits).unwrap();
        // the invalidation, the saturation and the worlds list a class once each
        let work = retained_norm::TAX_DIRTY_WORK.with(|c| c.get()) - work;
        assert!(
            (LEAVES..=4 * (LEAVES + 16)).contains(&work),
            "{label}: collecting the classes took {work} steps"
        );
        assert!(out.stats.incremental, "{label}");
        assert!(out.stats.cleared > LEAVES, "{label}: every leaf is cleared");
        assert_eq!(tax_patches(), patched + 1, "{label}: redundant");
        assert_eq!(tax_zero_change_reuses(), reused + 1, "{label}: redundant");
        assert!(
            retained_norm::TAXONOMY_ROWS_KEPT.with(|c| c.get()) >= kept_rows + LEAVES,
            "{label}: the leaves keep their superclasses"
        );
        assert_exact_classification(&out, &fresh_classify(&held, &limits), &label);

        // the same axiom goes in a batch with one that a class needs
        add_one(&mut k, &mut held, &redundant);
        k.classify(&limits).unwrap();
        let (patched, reused) = (tax_patches(), tax_zero_change_reuses());
        remove_one(&mut k, &mut held, &redundant);
        remove_one(&mut k, &mut held, &own);
        let out = k.classify(&limits).unwrap();
        assert!(out.stats.cleared > LEAVES, "{label}");
        assert_eq!(tax_patches(), patched + 1, "{label}: one class changed");
        assert_eq!(
            tax_zero_change_reuses(),
            reused,
            "{label}: one class changed"
        );
        assert!(!out.taxonomy.is_subclass(&cls("Leaf7"), &cls("Side")));
        assert_exact_classification(&out, &fresh_classify(&held, &limits), &label);

        // every leaf loses a superclass
        let patched = tax_patches();
        remove_one(&mut k, &mut held, &up);
        let out = k.classify(&limits).unwrap();
        assert!(out.stats.incremental, "{label}");
        assert_eq!(tax_patches(), patched, "{label}: the taxonomy is built");
        assert_exact_classification(&out, &fresh_classify(&held, &limits), &label);
        add_one(&mut k, &mut held, &up);
        let out = k.classify(&limits).unwrap();
        assert_exact_classification(&out, &fresh_classify(&held, &limits), &label);
    }
}

/// The list of cleared classes keeps each class once, at one step for each time it is
/// given, when all but one of its places are taken, and gives up on a class past its
/// marks or its room.
#[test]
fn the_list_of_cleared_classes_keeps_each_once_in_linear_work() {
    let n = 20_000usize;
    let mut list = TaxDirty::with_capacity(n + 1, n + 64);
    assert_eq!(list.bytes(), TaxDirty::bytes_for(n + 1, n + 64));
    let work = retained_norm::TAX_DIRTY_WORK.with(|c| c.get());
    for _ in 0..3 {
        for e in 0..n as index::Ex {
            list.push(e);
        }
    }
    assert_eq!(
        retained_norm::TAX_DIRTY_WORK.with(|c| c.get()) - work,
        3 * n
    );
    assert!(!list.overflow);
    let want: Vec<index::Ex> = (0..n as index::Ex).collect();
    assert_eq!(list.as_slice(), want);
    list.push(n as index::Ex);
    assert!(!list.overflow, "the last place is free");
    list.push(0);
    assert!(!list.overflow, "a listed class needs no place");
    list.push(n as index::Ex + 1);
    assert!(list.overflow, "a new one does");

    let mut list = TaxDirty::with_capacity(4, 64);
    list.push(64);
    assert!(list.overflow, "a class past the marks");
    assert_eq!(TaxDirty::bytes_for(0, 64), 0);
}

/// Batches that remove and restore axioms of a random hierarchy with equivalences,
/// existential restrictions and unsatisfiable classes leave the kept taxonomy equal to a
/// fresh one, which the classes left out of the affected set must not change (roadmap
/// item 1365).
#[test]
fn randomized_removal_batches_keep_the_taxonomy_exact() {
    let mut kept_rows = 0;
    for seed in 1..=12u64 {
        let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut next = |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n as u64) as usize
        };
        let limits = Limits {
            threads: if seed % 2 == 0 { 1 } else { 4 },
            ..Limits::default()
        };
        const N: usize = 60;
        let name = |i: usize| ce(&format!("T{i}"));
        let mut pool: Vec<Axiom> = Vec::new();
        for i in 1..N {
            for _ in 0..1 + next(3) {
                pool.push(ax(AxiomKind::SubClassOf(name(i), name(next(i)))));
            }
        }
        for _ in 0..6 {
            let (a, b) = (next(N), next(N));
            pool.push(ax(AxiomKind::SubClassOf(name(a), name(b))));
            pool.push(ax(AxiomKind::SubClassOf(
                name(b),
                ClassExpression::some(prop("p"), name(a)),
            )));
            pool.push(ax(AxiomKind::SubClassOf(
                ClassExpression::some(prop("p"), name(next(N))),
                name(next(N)),
            )));
        }
        pool.push(disj_ax([name(N - 1), name(N - 2)]));
        pool.push(disj_ax([name(3), name(N / 2)]));
        pool.sort();
        pool.dedup();
        let mut held = pool.clone();
        let mut k = Classifier::of(&held);
        k.classify(&limits).unwrap();
        for step in 0..12 {
            let missing: Vec<Axiom> = pool.iter().filter(|a| !held.contains(a)).cloned().collect();
            for a in &missing {
                if next(2) == 0 {
                    add_one(&mut k, &mut held, a);
                }
            }
            for _ in 0..next(12) {
                if held.len() > 1 {
                    let a = held[next(held.len())].clone();
                    remove_one(&mut k, &mut held, &a);
                }
            }
            let before = retained_norm::TAXONOMY_ROWS_KEPT.with(|c| c.get());
            let out = k.classify(&limits).unwrap();
            kept_rows += retained_norm::TAXONOMY_ROWS_KEPT.with(|c| c.get()) - before;
            assert_exact_classification(
                &out,
                &fresh_classify(&held, &limits),
                &format!("seed {seed} step {step}"),
            );
        }
    }
    assert!(
        kept_rows > 100,
        "the batches left classes out ({kept_rows})"
    );
}
