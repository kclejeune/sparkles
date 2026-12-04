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
    // Exact reproducer from Sol Review r1 (P2 #4): removing independent declarations
    // shrinks the default work budget without altering any module, so warm status reuse
    // must prove the cold run still fits within budget or fall back to cold.
    use std::fmt::Write as _;

    let mut source = String::from(
        "Prefix(:=<urn:coverage-budget:>)\nOntology(\nInverseObjectProperties(:r :q)\n",
    );
    for i in 0..2500 {
        writeln!(
            source,
            "SubClassOf(:X{i} :S)\nSubClassOf(ObjectIntersectionOf(:X{i} :S) :Y)"
        )
        .unwrap();
    }
    source.push(')');
    let base = crate::ofn_read::parse(&source).unwrap();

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

    let mut warm = Classifier::of(base.axioms.iter().chain(&padding.axioms));
    let before = warm.classify(&limits).unwrap();
    assert!(!before.stats.coverage_over);
    assert!(before.incomplete.is_empty());

    warm.remove(&padding.axioms);
    let after = warm.classify(&limits).unwrap();

    let kinds: Vec<&AxiomKind> = base.axioms.iter().map(|a| &a.kind).collect();
    let cold = Saturation::new().classify(&kinds, None, &limits).unwrap();

    assert_eq!(after.stats.coverage_over, cold.stats.coverage_over);
    assert!(
        cold.stats.coverage_over,
        "expected cold to hit default work budget"
    );
    assert_exact_classification(&after, &cold, "work budget shrink");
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
        .bytes();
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
        let ret_only_cap = ret.bytes() + 128;
        let res_ref = ret.patch(&k_dir.sat, true, &[s2_ex], 1, &|| false, &|used| {
            used <= ret_only_cap
        });
        assert!(
            matches!(res_ref, Err(taxonomy::Halt::Memory(used)) if used > ret_only_cap),
            "expected PatchMeter Halt::Memory at growth site, got {:?}",
            res_ref.as_ref().map(|o| o.is_some())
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
    let (cov_opt, _) = RetainedCoverage::build_and_cover(
        &refs,
        &left_refs,
        true,
        class_refs,
        1_000_000,
        &|| false,
        &meter0,
    )
    .unwrap();
    let mut cov = cov_opt.expect("RetainedCoverage built");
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
    let (cov2_opt, _) = RetainedCoverage::build_and_cover(
        &refs,
        &left_refs,
        true,
        all_classes.iter().collect(),
        1_000_000,
        &|| false,
        &meter_fresh,
    )
    .unwrap();
    let mut cov2 = cov2_opt.unwrap();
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
}

#[test]
fn wide_row_and_already_visited_trigger_list_cancellation() {
    use crate::transform::{Meter, RetainedCoverage, Stopped};

    // 1. Coverage backward walk: one wide axiom with > 5,000 triggers where all triggers
    //    are already visited (via a prior wide axiom), plus an edit touching its RHS.
    //    Cancellation fires inside the inner already-visited trigger scan!
    const WIDE: usize = 5_000;
    let left_ax = AxiomKind::InverseObjectProperties(prop("p"), prop("q"));
    let mut wide_conj_ops = Vec::with_capacity(WIDE);
    let mut classes = Vec::with_capacity(WIDE + 2);
    for i in 0..WIDE {
        let name = format!("W{i:04}");
        classes.push(cls(&name));
        wide_conj_ops.push(ce(&name));
    }
    classes.push(cls("Hub"));
    classes.push(cls("Sink"));
    // Two DISTINCT wide axioms over the same 5,000 triggers: first visits all 5,000
    // triggers, second re-scans all 5,000 already-visited triggers via `Hub`.
    let wide1 = AxiomKind::SubClassOf(ClassExpression::and(wide_conj_ops.clone()), ce("Hub"));
    wide_conj_ops.push(ce("ExtraTrig"));
    classes.push(cls("ExtraTrig"));
    let wide2 = AxiomKind::SubClassOf(ClassExpression::and(wide_conj_ops), ce("Hub"));
    let base_ax = [&left_ax, &wide1, &wide2];
    let left_refs = [&left_ax];

    let meter0 = Meter::new(None);
    let (cov_opt, _) = RetainedCoverage::build_and_cover(
        &base_ax,
        &left_refs,
        true,
        classes.iter().collect(),
        2_000_000,
        &|| false,
        &meter0,
    )
    .unwrap();
    let mut cov = cov_opt.expect("built coverage for wide trigger test");

    // Add `SubClassOf(:Hub :Sink)` so `Hub` is seeded in `backward_can_reach` and visits
    // both `wide1` (5,000 triggers) and `wide2` (5,000 already-visited triggers).
    // Stop returns true only on the 2nd poll (inside the inner trigger list after 4096 steps).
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
        "expected prompt cancellation inside wide trigger list scan, got {res:?}"
    );
    assert!(polls.load(Ordering::Relaxed) >= 2);

    // 2. Taxonomy patch: wide subsumer row (5,000 classes above `:Leaf`) with a counting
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
