//! Ground-body containment with both selection rules disabled. The non-root ground-body
//! cut and filtered marker return keep each fixture within the default rooted bound
//! and give HermiT's taxonomy across thread counts and expansion strategies.

use super::dl_contain_harness::{
    ContainFixture, ContainRun, FIXTURE_R1_H41F, FIXTURE_R1_MEET, FIXTURE_S5B_S5E, FIXTURE_Z1N,
    assert_contain_run, declared_classes, oracle_pairs,
};
use sparkles_owl::classify::Expansion;
use sparkles_owl::ofn_read;

/// Minimal 7-axiom sibling (`v5_7_9.ofn`) that passes `ROOTED_WORK_BOUND` (676k work)
/// without Layer 1 under `SELECT_GROUND=0`. HermiT 1.4.5 oracle: consistent, no
/// non-trivial named subsumptions.
const V5_7_9: &str = "Prefix(:=<http://example.org/pf3#>)
Ontology(<http://example.org/pf3>
Declaration(Class(:K))
Declaration(Class(:B))
Declaration(Class(:D))
Declaration(Class(:Ans))
Declaration(Class(:G))
Declaration(ObjectProperty(:p))
Declaration(ObjectProperty(:r))
Declaration(NamedIndividual(:a))
Declaration(NamedIndividual(:b))
Declaration(NamedIndividual(:c))
Declaration(Class(:Z))
Declaration(Class(:H))
Declaration(ObjectProperty(:s))
SubClassOf(:K ObjectUnionOf(ObjectOneOf(:b) ObjectHasValue(:p :a)))
SubClassOf(:K ObjectAllValuesFrom(:p :B))
SubClassOf(:B ObjectSomeValuesFrom(:r :D))
SubClassOf(:D ObjectOneOf(:b :c))
SubClassOf(:Z ObjectSomeValuesFrom(:s :K))
SubClassOf(ObjectSomeValuesFrom(:p ObjectSomeValuesFrom(:r ObjectOneOf(:c))) :H)
SubClassOf(:Z ObjectAllValuesFrom(:s ObjectOneOf(:b :c)))
)";

/// Minimal 17-axiom reproduction (`min.ofn`) of `g1-051_p0012` that passes 4M conclusions
/// and 1 GiB without Layers 1 + 3 under `SELECT_GROUND=0`. HermiT 1.4.5 oracle:
/// consistent, `C1 ⊑ Nothing`, `Thing ⊑ C0` (hence `C2, C3, C4 ⊑ C0`).
const MIN_P0012: &str = "Prefix(:=<http://example.org/d#>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
Declaration(Class(:C0))
Declaration(Class(:C1))
Declaration(Class(:C2))
Declaration(Class(:C3))
Declaration(Class(:C4))
Declaration(ObjectProperty(:r0))
Declaration(ObjectProperty(:r1))
Declaration(NamedIndividual(:a0))
Declaration(NamedIndividual(:a2))
Declaration(NamedIndividual(:a3))
SubClassOf(ObjectHasValue(ObjectInverseOf(:r1) :a0) :C2)
SubClassOf(ObjectSomeValuesFrom(ObjectInverseOf(:r1) ObjectAllValuesFrom(:r1 :C4)) :C3)
SubClassOf(:C0 ObjectUnionOf(:C2 ObjectSomeValuesFrom(:r0 :C3)))
SubClassOf(ObjectSomeValuesFrom(:r1 :C0) ObjectHasValue(owl:topObjectProperty :a2))
SubClassOf(:C0 ObjectComplementOf(:C1))
SubClassOf(ObjectSomeValuesFrom(owl:topObjectProperty ObjectComplementOf(:C0)) ObjectOneOf(:a0))
SubClassOf(ObjectSomeValuesFrom(:r1 ObjectIntersectionOf(:C4 :C1)) ObjectSomeValuesFrom(:r1 ObjectHasValue(owl:topObjectProperty :a2)))
SubClassOf(:C0 ObjectUnionOf(:C3 :C4))
HasKey(:C3 (:r0 :r1) ())
ClassAssertion(ObjectUnionOf(:C0 :C4) :a0)
ClassAssertion(:C2 :a3)
ObjectPropertyAssertion(:r1 :a2 :a2)
ObjectPropertyAssertion(:r0 :a3 :a0)
ObjectPropertyAssertion(:r0 :a0 :a0)
ObjectPropertyAssertion(:r1 :a0 :a0)
DifferentIndividuals(:a0 :a2)
DifferentIndividuals(:a0 :a3)
)";

/// Full 19-axiom generated ontology `g1-051_p0012.ofn` from roadmap item 1250.
/// HermiT 1.4.5 oracle: consistent, `C1 ⊑ Nothing`, `Thing ⊑ C0`.
const G1_051_P0012: &str = "Prefix(:=<http://example.org/d#>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
Declaration(Class(:C0))
Declaration(Class(:C1))
Declaration(Class(:C2))
Declaration(Class(:C3))
Declaration(Class(:C4))
Declaration(ObjectProperty(:r0))
Declaration(ObjectProperty(:r1))
Declaration(NamedIndividual(:a0))
Declaration(NamedIndividual(:a2))
Declaration(NamedIndividual(:a3))
SubClassOf(ObjectHasValue(ObjectInverseOf(:r1) :a0) :C2)
SubClassOf(ObjectSomeValuesFrom(ObjectInverseOf(:r1) ObjectAllValuesFrom(:r1 :C4)) :C3)
SubClassOf(:C0 ObjectUnionOf(:C2 ObjectSomeValuesFrom(:r0 :C3)))
SubClassOf(ObjectSomeValuesFrom(:r1 :C0) ObjectHasValue(owl:topObjectProperty :a2))
SubClassOf(:C0 ObjectComplementOf(:C1))
SubClassOf(ObjectSomeValuesFrom(owl:topObjectProperty ObjectComplementOf(:C0)) ObjectOneOf(:a0))
SubClassOf(ObjectSomeValuesFrom(:r1 ObjectIntersectionOf(:C4 :C1)) ObjectSomeValuesFrom(:r1 ObjectHasValue(owl:topObjectProperty :a2)))
SubClassOf(:C0 ObjectUnionOf(:C3 :C4))
HasKey(:C1 (owl:topObjectProperty) ())
HasKey(:C3 (:r0 :r1) ())
ClassAssertion(ObjectUnionOf(:C0 :C4) :a0)
ClassAssertion(:C2 :a3)
ObjectPropertyAssertion(:r1 :a2 :a2)
ObjectPropertyAssertion(:r0 :a3 :a0)
ObjectPropertyAssertion(:r0 :a0 :a0)
ObjectPropertyAssertion(:r1 :a0 :a0)
DifferentIndividuals(:a0 :a2)
DifferentIndividuals(:a0 :a3)
DifferentIndividuals(:a2 :a3)
)";

/// 16-axiom deletion (`d00.ofn`) that explodes even with marker repair off under
/// `SELECT_GROUND=0` without Layer 1. HermiT 1.4.5 oracle: consistent, `C1 ⊑ Nothing`,
/// `Thing ⊑ C0`.
const D00: &str = "Prefix(:=<http://example.org/d#>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
Declaration(Class(:C0))
Declaration(Class(:C1))
Declaration(Class(:C2))
Declaration(Class(:C3))
Declaration(Class(:C4))
Declaration(ObjectProperty(:r0))
Declaration(ObjectProperty(:r1))
Declaration(NamedIndividual(:a0))
Declaration(NamedIndividual(:a2))
Declaration(NamedIndividual(:a3))
SubClassOf(ObjectSomeValuesFrom(ObjectInverseOf(:r1) ObjectAllValuesFrom(:r1 :C4)) :C3)
SubClassOf(:C0 ObjectUnionOf(:C2 ObjectSomeValuesFrom(:r0 :C3)))
SubClassOf(ObjectSomeValuesFrom(:r1 :C0) ObjectHasValue(owl:topObjectProperty :a2))
SubClassOf(:C0 ObjectComplementOf(:C1))
SubClassOf(ObjectSomeValuesFrom(owl:topObjectProperty ObjectComplementOf(:C0)) ObjectOneOf(:a0))
SubClassOf(ObjectSomeValuesFrom(:r1 ObjectIntersectionOf(:C4 :C1)) ObjectSomeValuesFrom(:r1 ObjectHasValue(owl:topObjectProperty :a2)))
SubClassOf(:C0 ObjectUnionOf(:C3 :C4))
HasKey(:C3 (:r0 :r1) ())
ClassAssertion(ObjectUnionOf(:C0 :C4) :a0)
ClassAssertion(:C2 :a3)
ObjectPropertyAssertion(:r1 :a2 :a2)
ObjectPropertyAssertion(:r0 :a3 :a0)
ObjectPropertyAssertion(:r0 :a0 :a0)
ObjectPropertyAssertion(:r1 :a0 :a0)
DifferentIndividuals(:a0 :a2)
DifferentIndividuals(:a0 :a3)
)";

/// This fixture is the generated neighbour `H1.ofn` of `g1-051_p0012`, which falls back
/// under a 4 million conclusion limit without the cut when marker repair is off, filtered
/// or unfiltered. HermiT 1.4.5 classifies it as consistent with `C1 ⊑ Nothing` and
/// `Thing ⊑ C0`.
const H1: &str = "Prefix(:=<http://example.org/d#>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
Declaration(Class(:C0))
Declaration(Class(:C1))
Declaration(Class(:C2))
Declaration(Class(:C3))
Declaration(Class(:C4))
Declaration(ObjectProperty(:r0))
Declaration(ObjectProperty(:r1))
Declaration(NamedIndividual(:a0))
Declaration(NamedIndividual(:a2))
Declaration(NamedIndividual(:b0))
SubClassOf(ObjectHasValue(ObjectInverseOf(:r1) :a0) :C2)
SubClassOf(ObjectSomeValuesFrom(ObjectInverseOf(:r1) ObjectAllValuesFrom(:r1 :C4)) :C3)
SubClassOf(:C0 ObjectUnionOf(:C2 ObjectSomeValuesFrom(:r0 :C3)))
SubClassOf(ObjectSomeValuesFrom(:r1 :C0) ObjectHasValue(owl:topObjectProperty :a2))
SubClassOf(:C0 ObjectComplementOf(:C1))
SubClassOf(ObjectSomeValuesFrom(owl:topObjectProperty ObjectComplementOf(:C0)) ObjectOneOf(:a0))
SubClassOf(ObjectSomeValuesFrom(:r1 ObjectIntersectionOf(:C4 :C1)) ObjectSomeValuesFrom(:r1 ObjectHasValue(owl:topObjectProperty :a2)))
SubClassOf(:C0 ObjectUnionOf(:C3 :C4))
HasKey(:C3 (:r0 :r1) ())
ClassAssertion(ObjectUnionOf(:C0 :C4) :a0)
ClassAssertion(:C2 :a2)
ObjectPropertyAssertion(:r1 :a2 :a2)
ObjectPropertyAssertion(:r0 :a2 :a0)
ObjectPropertyAssertion(:r0 :a0 :a0)
ObjectPropertyAssertion(:r1 :a0 :a0)
DifferentIndividuals(:a0 :a2)
ClassAssertion(:C2 :b0)
ObjectPropertyAssertion(:r0 :b0 :a0)
DifferentIndividuals(:a0 :b0)
)";

/// This fixture is the generated neighbour `U2.ofn` with a three-way union, which falls
/// back under a 4 million conclusion limit without the cut in every marker-repair mode.
/// HermiT 1.4.5 classifies it as consistent with `C1 ⊑ Nothing` and `Thing ⊑ C0`.
const U2: &str = "Prefix(:=<http://example.org/d#>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
Declaration(Class(:C0))
Declaration(Class(:C1))
Declaration(Class(:C2))
Declaration(Class(:C3))
Declaration(Class(:C4))
Declaration(ObjectProperty(:r0))
Declaration(ObjectProperty(:r1))
Declaration(NamedIndividual(:a0))
Declaration(NamedIndividual(:a2))
Declaration(Class(:C4_1))
SubClassOf(ObjectHasValue(ObjectInverseOf(:r1) :a0) :C2)
SubClassOf(ObjectSomeValuesFrom(ObjectInverseOf(:r1) ObjectAllValuesFrom(:r1 :C4)) :C3)
SubClassOf(:C0 ObjectUnionOf(:C2 ObjectSomeValuesFrom(:r0 :C3)))
SubClassOf(ObjectSomeValuesFrom(:r1 :C0) ObjectHasValue(owl:topObjectProperty :a2))
SubClassOf(:C0 ObjectComplementOf(:C1))
SubClassOf(ObjectSomeValuesFrom(owl:topObjectProperty ObjectComplementOf(:C0)) ObjectOneOf(:a0))
SubClassOf(ObjectSomeValuesFrom(:r1 ObjectIntersectionOf(:C4 :C1)) ObjectSomeValuesFrom(:r1 ObjectHasValue(owl:topObjectProperty :a2)))
SubClassOf(:C0 ObjectUnionOf(:C3 :C4 :C4_1))
HasKey(:C3 (:r0 :r1) ())
ClassAssertion(ObjectUnionOf(:C0 :C4) :a0)
ClassAssertion(:C2 :a2)
ObjectPropertyAssertion(:r1 :a2 :a2)
ObjectPropertyAssertion(:r0 :a2 :a0)
ObjectPropertyAssertion(:r0 :a0 :a0)
ObjectPropertyAssertion(:r1 :a0 :a0)
DifferentIndividuals(:a0 :a2)
SubClassOf(ObjectSomeValuesFrom(ObjectInverseOf(:r1) ObjectAllValuesFrom(:r1 :C4_1)) :C3)
SubClassOf(ObjectSomeValuesFrom(:r1 ObjectIntersectionOf(:C4_1 :C1)) ObjectSomeValuesFrom(:r1 ObjectHasValue(owl:topObjectProperty :a2)))
ClassAssertion(ObjectUnionOf(:C0 :C4_1) :a0)
)";

/// Query-form `x ≈ u` Eq/Factor fixture (`s5g`, item 1220 `s5b`). HermiT 1.4.5 oracle:
/// consistent, `K ⊑ Ans`, `S ⊑ Y`, `Z ⊑ Cq`.
const S5B_S5G: &str = "Prefix(:=<http://example.org/s5g#>)
Ontology(<http://example.org/s5g>
Declaration(Class(:K))
Declaration(Class(:S))
Declaration(Class(:M))
Declaration(Class(:N))
Declaration(Class(:Z))
Declaration(Class(:W))
Declaration(Class(:B))
Declaration(Class(:D))
Declaration(Class(:Cq))
Declaration(Class(:Y))
Declaration(Class(:Ans))
Declaration(ObjectProperty(:r))
Declaration(ObjectProperty(:s))
Declaration(ObjectProperty(:p))
Declaration(ObjectProperty(:t))
Declaration(NamedIndividual(:u))
Declaration(NamedIndividual(:v))
SubClassOf(:K ObjectSomeValuesFrom(:r :S))
SubClassOf(:S ObjectSomeValuesFrom(ObjectInverseOf(:s) ObjectOneOf(:u)))
SubClassOf(:M ObjectAllValuesFrom(:s :Z))
SubClassOf(:Z ObjectOneOf(:u :v))
SubClassOf(:W ObjectAllValuesFrom(:p :B))
ClassAssertion(ObjectSomeValuesFrom(:p :D) :u)
DisjointClasses(:B :D)
ClassAssertion(:Cq :u)
ClassAssertion(:Cq :v)
SubClassOf(:K ObjectSomeValuesFrom(:t ObjectIntersectionOf(ObjectOneOf(:u) ObjectUnionOf(:M :N))))
SubClassOf(:N ObjectAllValuesFrom(ObjectInverseOf(:t) :Ans))
SubClassOf(:S :Y)
SubClassOf(:Y ObjectAllValuesFrom(ObjectInverseOf(:t) :Ans))
SubClassOf(:K ObjectSomeValuesFrom(:t ObjectOneOf(:v)))
)";

#[test]
fn ground_body_cut_and_m_return_cf_contain_growth_without_losing_answers() {
    use crate::classify::dl_rules::{TestArm, set_test_arm};
    set_test_arm(Some(TestArm {
        select_ground: false,
        ground_body_cut: true,
        sel_partners_x: false,
        join_exempt: 2,
    }));

    let fixtures = [
        FIXTURE_Z1N,
        ContainFixture {
            name: "v5_7_9",
            prefix: "http://example.org/pf3#",
            src: V5_7_9,
            unsat: &[],
            top: &[],
            subs: &[],
        },
        ContainFixture {
            name: "min_p0012",
            prefix: "http://example.org/d#",
            src: MIN_P0012,
            unsat: &["C1"],
            top: &["C0"],
            subs: &[("C2", "C0"), ("C3", "C0"), ("C4", "C0")],
        },
        ContainFixture {
            name: "g1_051_p0012",
            prefix: "http://example.org/d#",
            src: G1_051_P0012,
            unsat: &["C1"],
            top: &["C0"],
            subs: &[("C2", "C0"), ("C3", "C0"), ("C4", "C0")],
        },
        ContainFixture {
            name: "d00",
            prefix: "http://example.org/d#",
            src: D00,
            unsat: &["C1"],
            top: &["C0"],
            subs: &[("C2", "C0"), ("C3", "C0"), ("C4", "C0")],
        },
        ContainFixture {
            name: "h1",
            prefix: "http://example.org/d#",
            src: H1,
            unsat: &["C1"],
            top: &["C0"],
            subs: &[("C2", "C0"), ("C3", "C0"), ("C4", "C0")],
        },
        ContainFixture {
            name: "u2",
            prefix: "http://example.org/d#",
            src: U2,
            unsat: &["C1"],
            top: &["C0"],
            subs: &[("C2", "C0"), ("C3", "C0"), ("C4", "C0"), ("C4_1", "C0")],
        },
        FIXTURE_R1_MEET,
        FIXTURE_R1_H41F,
        FIXTURE_S5B_S5E,
        ContainFixture {
            name: "s5b_s5g",
            prefix: "http://example.org/s5g#",
            src: S5B_S5G,
            unsat: &[],
            top: &[],
            subs: &[("K", "Ans"), ("S", "Y"), ("Z", "Cq")],
        },
    ];

    let cfgs = [
        (1usize, Expansion::Cautious, true),
        (4usize, Expansion::Eager, false),
    ];

    for f in &fixtures {
        let ax = ofn_read::parse(f.src).expect(f.name).axioms;
        let classes = declared_classes(&ax);
        let want = oracle_pairs(f, &classes);

        // Compare: (repair_off, default_cf_129, unfiltered_1) against the HermiT oracle.
        for (label, marker_mode, repair) in [
            ("repair_off", 0u8, false),
            ("repair_default_cf", 0u8, true),
            ("repair_unfiltered_1", 1u8, true),
        ] {
            for &(threads, expansion, dl_steps) in &cfgs {
                let at = format!(
                    "{} [{label}, t={threads}, {expansion:?}, steps={dl_steps}]",
                    f.name
                );
                assert_contain_run(
                    &at,
                    &ax,
                    &classes,
                    &want,
                    ContainRun {
                        threads,
                        expansion,
                        dl_steps,
                        marker_mode,
                        repair,
                        check_rooted_over: true,
                        always_check_deficits: false,
                    },
                    "taxonomy mismatch vs HermiT oracle",
                );
            }
        }
    }
}
