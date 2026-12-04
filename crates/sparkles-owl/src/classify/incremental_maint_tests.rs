//! Equivalence, regression, memory-budget, and local micro-benchmark tests for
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
    assert!(out3.stats.peak_memory <= tight_cap);
}

#[test]
fn incremental_local_microbenchmark_speedup() {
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
    let t0 = Instant::now();
    let cold = k.classify(&limits).unwrap();
    let cold_ms = t0.elapsed().as_secs_f64() * 1e3;

    // Edit 1 (warms RetainedNorm + RetainedTaxonomy; RetainedCoverage already patches).
    let edit_a = ax(AxiomKind::SubClassOf(ce("C010_049"), ce("G011")));
    add_one(&mut k, &mut held, &edit_a);
    let t1 = Instant::now();
    let warm1 = k.classify(&limits).unwrap();
    let warm1_ms = t1.elapsed().as_secs_f64() * 1e3;

    // Fresh classification on the edited ontology for exact equivalence & baseline timing.
    let tf = Instant::now();
    let fresh = fresh_classify(&held, &limits);
    let fresh_ms = tf.elapsed().as_secs_f64() * 1e3;
    assert_exact_classification(&warm1, &fresh, "bench warm1");

    // Edit 2 (remove) and Edit 3 (restore) exercise all three incremental paths together.
    let cp_before = cov_patches();
    let tp_before = tax_patches();
    let ip_before = idx_patches();

    remove_one(&mut k, &mut held, &edit_a);
    let t2 = Instant::now();
    let warm_rem = k.classify(&limits).unwrap();
    let warm_rem_ms = t2.elapsed().as_secs_f64() * 1e3;
    assert_exact_classification(&warm_rem, &cold, "bench warm_rem");

    add_one(&mut k, &mut held, &edit_a);
    let t3 = Instant::now();
    let warm_add = k.classify(&limits).unwrap();
    let warm_add_ms = t3.elapsed().as_secs_f64() * 1e3;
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

    let warm_avg_ms = (warm_rem_ms + warm_add_ms) * 0.5;
    let speedup = fresh_ms / warm_avg_ms.max(0.001);
    eprintln!(
        "OWL incremental microbench (4,081 classes, 1 excluded InverseObjectProperties):\n\
         cold={cold_ms:.2}ms  fresh={fresh_ms:.2}ms  warm1={warm1_ms:.2}ms  \
         warm_rem={warm_rem_ms:.2}ms (idx={:.2}ms sat={:.2}ms tax={:.2}ms cov={:.2}ms)  \
         warm_add={warm_add_ms:.2}ms (idx={:.2}ms sat={:.2}ms tax={:.2}ms cov={:.2}ms)  \
         speedup={speedup:.1}x",
        warm_rem.stats.index.as_secs_f64() * 1e3,
        warm_rem.stats.saturation.as_secs_f64() * 1e3,
        warm_rem.stats.taxonomy.as_secs_f64() * 1e3,
        warm_rem.stats.coverage.as_secs_f64() * 1e3,
        warm_add.stats.index.as_secs_f64() * 1e3,
        warm_add.stats.saturation.as_secs_f64() * 1e3,
        warm_add.stats.taxonomy.as_secs_f64() * 1e3,
        warm_add.stats.coverage.as_secs_f64() * 1e3,
    );
}
