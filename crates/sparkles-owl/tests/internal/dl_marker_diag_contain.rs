//! Marker return diagnostics with both selection rules and the non-root ground-body
//! cut disabled. These fixtures complete under the uncut differential arm.

use super::dl_contain_harness::{
    ContainFixture, ContainRun, FIXTURE_R1_H41F, FIXTURE_R1_MEET, FIXTURE_S5B_S5E, FIXTURE_Z1N,
    assert_contain_run, oracle_pairs, signature_classes,
};
use sparkles_owl::classify::{Classifier, Expansion, Limits};
use sparkles_owl::ofn_read;

/// A cardinality fuzz case of the lane's corpus with its cardinality axioms removed: the
/// root returns `1 ≈ 3 → 0 ≉ 1 ∨ 3 ≈ f(2)`, and the holders' premise `→ 0 ≈ 1` makes the
/// product a tautology. HermiT 1.4.5 oracle: consistent, no non-trivial named subsumptions.
const CASE: &str = "Prefix(:=<http://example.org/f#>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(<http://example.org/f#o>
ObjectPropertyAssertion(:r1 :a0 :a2)
ObjectPropertyRange(:r1 ObjectOneOf(:a0 :a3))
ObjectPropertyDomain(:r2 :C2)
SubClassOf(:C3 ObjectSomeValuesFrom(:r0 :C0))
SubObjectPropertyOf(:r0 :r1)
ObjectPropertyAssertion(:r1 :a2 :a2)
DisjointClasses(:C1 :C4)
ObjectPropertyRange(:r0 :C5)
SubObjectPropertyOf(:r0 :r0)
ClassAssertion(ObjectSomeValuesFrom(:r1 :C1) :a1)
SubClassOf(:Q ObjectUnionOf(:Q1 :Q2))
)";

const CASE_FIXTURE: ContainFixture = ContainFixture {
    name: "case",
    prefix: "http://example.org/f#",
    src: CASE,
    unsat: &[],
    top: &[],
    subs: &[],
};

#[test]
fn parallel_saturation_applies_the_test_arm_on_helpers() {
    use crate::classify::dl_rules::{TestArm, TestArmGuard, test_arm};
    use crate::classify::saturate::{HELPER, WORKER, with_force_helper_work};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let arm = TestArm {
        select_ground: false,
        ground_body_cut: false,
        sel_partners_x: false,
        join_exempt: 2,
    };
    let _arm = TestArmGuard::install(Some(arm));
    let axioms = ofn_read::parse(CASE).unwrap().axioms;
    let observed = Arc::new(AtomicBool::new(false));
    let helper_observed = Arc::clone(&observed);
    let answer = with_force_helper_work(|| {
        Classifier::of(&axioms).classify(&Limits {
            threads: 4,
            rooted: true,
            dl_steps: false,
            cancelled: Some(Arc::new(move || {
                if WORKER.get() == HELPER {
                    assert_eq!(test_arm(), Some(arm));
                    helper_observed.store(true, Ordering::Relaxed);
                }
                false
            })),
            ..Limits::default()
        })
    })
    .unwrap();
    assert!(answer.complete);
    assert!(
        observed.load(Ordering::Relaxed),
        "a helper must apply the arm"
    );
}

#[test]
fn a_tautological_return_product_is_owed_nothing() {
    use crate::classify::dl_rules::{TestArm, TestArmGuard};
    let _arm = TestArmGuard::install(Some(TestArm {
        select_ground: false,
        ground_body_cut: false,
        sel_partners_x: false,
        join_exempt: 2,
    }));
    let ax = ofn_read::parse(CASE).unwrap().axioms;
    let case_classes = signature_classes(&ax);
    assert_eq!(
        case_classes.len(),
        11,
        "CASE signature should include all 9 named classes plus owl:Thing and owl:Nothing"
    );
    let case_want = oracle_pairs(&CASE_FIXTURE, &case_classes);
    for (threads, expansion, dl_steps) in [
        (1, Expansion::Cautious, true),
        (1, Expansion::Eager, true),
        (4, Expansion::Cautious, false),
        (4, Expansion::Eager, false),
    ] {
        // Explicit mode 1 preserves the original unfiltered product coverage, alongside
        // default filtered mode 129 and repair off.
        for (label, marker_mode, repair) in [
            ("unfiltered_1", 1u8, true),
            ("default_cf_129", 0u8, true),
            ("repair_off", 0u8, false),
        ] {
            let at = format!("{threads} threads {expansion:?}, {label}");
            assert_contain_run(
                &at,
                &ax,
                &case_classes,
                &case_want,
                ContainRun {
                    threads,
                    expansion,
                    dl_steps,
                    marker_mode,
                    repair,
                    check_rooted_over: false,
                    // The stepped schedule isolates the tautological product.
                    // Parallel schedules can expose other returns that the
                    // repair-off control does not deliver. Both repair modes
                    // still owe zero deficits on every schedule.
                    always_check_deficits: dl_steps,
                },
                "CASE taxonomy mismatch vs HermiT oracle",
            );
        }
    }

    // Anchor the uncut 0/0 control arm against the same HermiT oracle taxonomies asserted
    // by `dl_ground_body_cut_contain` on the fixtures that complete without Layer 1.
    for f in [
        FIXTURE_Z1N,
        FIXTURE_R1_MEET,
        FIXTURE_R1_H41F,
        FIXTURE_S5B_S5E,
    ] {
        let ax = ofn_read::parse(f.src).expect(f.name).axioms;
        let classes = signature_classes(&ax);
        let want = oracle_pairs(&f, &classes);
        for (label, marker_mode, repair) in
            [("repair_off", 0u8, false), ("unfiltered_1", 1u8, true)]
        {
            let at = format!("uncut 0/0 {} [{label}]", f.name);
            assert_contain_run(
                &at,
                &ax,
                &classes,
                &want,
                ContainRun {
                    threads: 1,
                    expansion: Expansion::Cautious,
                    dl_steps: true,
                    marker_mode,
                    repair,
                    check_rooted_over: true,
                    always_check_deficits: false,
                },
                "uncut control mismatch vs HermiT oracle",
            );
        }
    }
}
