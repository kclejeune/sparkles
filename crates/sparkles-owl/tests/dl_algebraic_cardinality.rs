//! Comprehensive integration tests for OWL 2 DL algebraic cardinality reasoning (F24, item 603).
//!
//! Covers:
//! - Large cardinality bounds (`n = 100`, `1_000`, `100_000`, `1_000_000`) verifying O(poly)
//!   runtime/memory independent of `n` and `m`.
//! - Overlapping qualified restrictions, complement partitions, union/conjunction fillers,
//!   TBox covering clauses (including through untracked intermediates), and pigeonhole clashes.
//! - Exact cardinality and odd-parity branch-and-bound integrality gaps at `n = 100_001`
//!   and multi-group LP gaps > 1.
//! - Forced lower bounds, forced upper bounds, forced universals (`∀R.C`), forced exact
//!   cardinalities, subrole targets, and guarded negative cardinality subsumptions.
//! - Role hierarchy, direct and inherited disjoint roles (including inverses and self-disjoint
//!   roles), compound role ranges, compound active universals, and qualified-zero lowerings.
//! - Inferred filler disjointness/unsatisfiability via admitted overlap feedback (pairs and
//!   triples, including under explicit `max_memory` caps).
//! - Conditional large minima under unresolved disjunctions (clashes and surviving alternatives).
//! - Nominal capacities, `ObjectHasSelf` diagonal counts, ordinary/subrole/rooted successors,
//!   and simple-role enforcement for compact minima.
//! - Exhausted region/solver budget propagation under strict and non-strict modes.
//! - Large data-property cardinality bounds in `dtcheck`.

use sparkles_owl::classify::{Classifier, Consistency, Error, Limits};
use sparkles_owl::model::{Axiom, Class};
use sparkles_owl::ofn_read;
use std::time::Instant;

fn parse(body: &str) -> Vec<Axiom> {
    let doc = format!(
        "Prefix(:=<http://ex.org/>)\n\
         Prefix(owl:=<http://www.w3.org/2002/07/owl#>)\n\
         Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>)\n\
         Ontology(<http://ex.org/alg>\n{body}\n)"
    );
    ofn_read::parse(&doc).unwrap().axioms
}

fn c(name: &str) -> Class {
    Class::new(format!("http://ex.org/{name}"))
}

fn classify_counting(body: &str) -> (Classifier, sparkles_owl::classify::Classification) {
    let ax = parse(body);
    let mut k = Classifier::of(&ax);
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    let out = k.classify(&limits).expect("classification succeeded");
    (k, out)
}

fn classify_strict(
    body: &str,
) -> (
    Classifier,
    Result<sparkles_owl::classify::Classification, sparkles_owl::classify::Error>,
) {
    let ax = parse(body);
    let mut k = Classifier::of(&ax);
    let limits = Limits {
        threads: 1,
        strict: true,
        ..Limits::default()
    };
    let res = k.classify(&limits);
    (k, res)
}

#[test]
fn large_cardinality_clash_and_boundary_satisfiability() {
    for n in [100u32, 1_000, 100_000, 1_000_000] {
        let unsat_body = format!(
            "SubClassOf(:A ObjectMinCardinality({n} :r :B))
             SubClassOf(:A ObjectMaxCardinality({m} :r :B))",
            m = n - 1
        );
        let t0 = Instant::now();
        let (k_u, out_u) = classify_counting(&unsat_body);
        let dt_u = t0.elapsed();
        assert!(
            out_u.complete,
            "n={n} unsat must be complete; excluded={:?}",
            k_u.excluded()
        );
        assert!(!out_u.stats.dl_counting_over, "n={n} unsat");
        assert!(
            out_u.taxonomy.is_subclass(&c("A"), &Class::nothing()),
            "n={n} must prove A ⊑ ⊥"
        );
        assert!(
            dt_u.as_secs() < 2,
            "n={n} unsat took {dt_u:?}, expected compact algebraic time"
        );

        let sat_body = format!(
            "SubClassOf(:A ObjectMinCardinality({n} :r :B))
             SubClassOf(:A ObjectMaxCardinality({n} :r :B))"
        );
        let t1 = Instant::now();
        let (k_s, out_s) = classify_counting(&sat_body);
        let dt_s = t1.elapsed();
        assert!(
            out_s.complete,
            "n={n} sat must be complete; excluded={:?}",
            k_s.excluded()
        );
        assert!(!out_s.stats.dl_counting_over, "n={n} sat");
        assert!(
            !out_s.taxonomy.is_subclass(&c("A"), &Class::nothing()),
            "n={n} boundary must remain satisfiable"
        );
        assert!(
            dt_s.as_secs() < 2,
            "n={n} sat took {dt_s:?}, expected compact algebraic time"
        );
    }
}

#[test]
fn complement_partition_pigeonhole_small_and_large() {
    let small_unsat = "
        SubClassOf(:A ObjectMinCardinality(10 :r owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(4 :r :B))
        SubClassOf(:A ObjectMaxCardinality(5 :r ObjectComplementOf(:B)))
    ";
    let (k_su, out_su) = classify_counting(small_unsat);
    assert!(out_su.complete, "excluded={:?}", k_su.excluded());
    assert!(!out_su.stats.dl_counting_over);
    assert!(out_su.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    let large_unsat = "
        SubClassOf(:A ObjectMinCardinality(100000 :r owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(40000 :r :B))
        SubClassOf(:A ObjectMaxCardinality(59999 :r ObjectComplementOf(:B)))
    ";
    let (k_lu, out_lu) = classify_counting(large_unsat);
    assert!(out_lu.complete, "excluded={:?}", k_lu.excluded());
    assert!(!out_lu.stats.dl_counting_over);
    assert!(out_lu.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    let large_sat = "
        SubClassOf(:A ObjectMinCardinality(100000 :r owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(40000 :r :B))
        SubClassOf(:A ObjectMaxCardinality(60000 :r ObjectComplementOf(:B)))
    ";
    let (k_ls, out_ls) = classify_counting(large_sat);
    assert!(out_ls.complete, "excluded={:?}", k_ls.excluded());
    assert!(!out_ls.stats.dl_counting_over);
    assert!(!out_ls.taxonomy.is_subclass(&c("A"), &Class::nothing()));
}

#[test]
fn overlapping_union_conjunction_and_disjoint_filler_clashes() {
    for (n, m1, m2) in [(10u32, 4u32, 5u32), (100_000, 40_000, 50_000)] {
        let body = format!(
            "SubClassOf(:A ObjectMinCardinality({n} :r ObjectIntersectionOf(:B :C)))
             SubClassOf(:A ObjectMaxCardinality({m1} :r :B))
             SubClassOf(:A ObjectMaxCardinality({m2} :r :C))"
        );
        let (_, out) = classify_counting(&body);
        assert!(out.complete);
        assert!(out.taxonomy.is_subclass(&c("A"), &Class::nothing()));
    }

    let union_unsat = "
        SubClassOf(:A ObjectMinCardinality(100000 :r ObjectUnionOf(:B :C)))
        SubClassOf(:A ObjectMaxCardinality(40000 :r :B))
        SubClassOf(:A ObjectMaxCardinality(59999 :r :C))
    ";
    let (_, out_uu) = classify_counting(union_unsat);
    assert!(out_uu.complete);
    assert!(out_uu.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    let union_sat = "
        SubClassOf(:A ObjectMinCardinality(100000 :r ObjectUnionOf(:B :C)))
        SubClassOf(:A ObjectMaxCardinality(40000 :r :B))
        SubClassOf(:A ObjectMaxCardinality(60000 :r :C))
    ";
    let (_, out_us) = classify_counting(union_sat);
    assert!(out_us.complete);
    assert!(!out_us.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    let disj_unsat = "
        DisjointClasses(:B :C)
        SubClassOf(:A ObjectMinCardinality(60000 :r :B))
        SubClassOf(:A ObjectMinCardinality(50000 :r :C))
        SubClassOf(:A ObjectMaxCardinality(109999 :r owl:Thing))
    ";
    let (_, out_du) = classify_counting(disj_unsat);
    assert!(out_du.complete);
    assert!(out_du.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    let disj_sat = "
        DisjointClasses(:B :C)
        SubClassOf(:A ObjectMinCardinality(60000 :r :B))
        SubClassOf(:A ObjectMinCardinality(50000 :r :C))
        SubClassOf(:A ObjectMaxCardinality(110000 :r owl:Thing))
    ";
    let (_, out_ds) = classify_counting(disj_sat);
    assert!(out_ds.complete);
    assert!(!out_ds.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    let cover_unsat = "
        SubClassOf(owl:Thing ObjectUnionOf(:B :C :D))
        SubClassOf(:A ObjectMinCardinality(100000 :r owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(30000 :r :B))
        SubClassOf(:A ObjectMaxCardinality(30000 :r :C))
        SubClassOf(:A ObjectMaxCardinality(39999 :r :D))
    ";
    let (_, out_cu) = classify_counting(cover_unsat);
    assert!(out_cu.complete);
    assert!(out_cu.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    let cover_sat = "
        SubClassOf(owl:Thing ObjectUnionOf(:B :C :D))
        SubClassOf(:A ObjectMinCardinality(100000 :r owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(30000 :r :B))
        SubClassOf(:A ObjectMaxCardinality(30000 :r :C))
        SubClassOf(:A ObjectMaxCardinality(40000 :r :D))
    ";
    let (_, out_cs) = classify_counting(cover_sat);
    assert!(out_cs.complete);
    assert!(!out_cs.taxonomy.is_subclass(&c("A"), &Class::nothing()));
}

#[test]
fn exact_cardinality_odd_parity_integrality_gap_solved_by_branch_and_bound() {
    let odd_unsat = "
        DisjointClasses(:B :C :D)
        SubClassOf(:A ObjectExactCardinality(100001 :r ObjectUnionOf(:B :C)))
        SubClassOf(:A ObjectExactCardinality(100001 :r ObjectUnionOf(:C :D)))
        SubClassOf(:A ObjectExactCardinality(100001 :r ObjectUnionOf(:B :D)))
    ";
    let (k_u, out_u) = classify_counting(odd_unsat);
    assert!(out_u.complete, "excluded={:?}", k_u.excluded());
    assert!(!out_u.stats.dl_counting_over);
    assert!(
        out_u.taxonomy.is_subclass(&c("A"), &Class::nothing()),
        "odd parity 100_001 has no integer solution and must prove A ⊑ ⊥"
    );

    let even_sat = "
        DisjointClasses(:B :C :D)
        SubClassOf(:A ObjectExactCardinality(100000 :r ObjectUnionOf(:B :C)))
        SubClassOf(:A ObjectExactCardinality(100000 :r ObjectUnionOf(:C :D)))
        SubClassOf(:A ObjectExactCardinality(100000 :r ObjectUnionOf(:B :D)))
    ";
    let (k_s, out_s) = classify_counting(even_sat);
    assert!(out_s.complete, "excluded={:?}", k_s.excluded());
    assert!(!out_s.stats.dl_counting_over);
    assert!(
        !out_s.taxonomy.is_subclass(&c("A"), &Class::nothing()),
        "even parity 100_000 is satisfiable"
    );
}

#[test]
fn forced_cardinality_subsumptions_and_forced_universals() {
    let forced_min = "
        SubClassOf(:A ObjectMinCardinality(100000 :r owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(40000 :r ObjectComplementOf(:B)))
        SubClassOf(ObjectMinCardinality(60000 :r :B) :AtLeast60k)
        SubClassOf(ObjectMinCardinality(60001 :r :B) :AtLeast60k1)
    ";
    let (k1, out1) = classify_counting(forced_min);
    assert!(out1.complete, "excluded={:?}", k1.excluded());
    assert!(!out1.taxonomy.is_subclass(&c("A"), &Class::nothing()));
    assert!(out1.taxonomy.is_subclass(&c("A"), &c("AtLeast60k")));
    assert!(!out1.taxonomy.is_subclass(&c("A"), &c("AtLeast60k1")));

    let forced_univ = "
        SubClassOf(:A ObjectMinCardinality(100000 :r :B))
        SubClassOf(:A ObjectMaxCardinality(100000 :r owl:Thing))
        SubClassOf(ObjectAllValuesFrom(:r :B) :AllB)
        SubClassOf(ObjectAllValuesFrom(:r :C) :AllC)
    ";
    let (k2, out2) = classify_counting(forced_univ);
    assert!(out2.complete, "excluded={:?}", k2.excluded());
    assert!(!out2.taxonomy.is_subclass(&c("A"), &Class::nothing()));
    assert!(out2.taxonomy.is_subclass(&c("A"), &c("AllB")));
    assert!(!out2.taxonomy.is_subclass(&c("A"), &c("AllC")));

    let forced_max = "
        SubClassOf(:A ObjectMaxCardinality(40000 :r :B))
        SubClassOf(:A ObjectMaxCardinality(50000 :r ObjectComplementOf(:B)))
        SubClassOf(ObjectMaxCardinality(90000 :r owl:Thing) :Max90k)
        SubClassOf(ObjectMaxCardinality(89999 :r owl:Thing) :Max89999)
    ";
    let (k3, out3) = classify_counting(forced_max);
    assert!(out3.complete, "excluded={:?}", k3.excluded());
    assert!(!out3.taxonomy.is_subclass(&c("A"), &Class::nothing()));
    assert!(out3.taxonomy.is_subclass(&c("A"), &c("Max90k")));
    assert!(!out3.taxonomy.is_subclass(&c("A"), &c("Max89999")));

    let forced_exact = "
        SubClassOf(:A ObjectMinCardinality(100000 :r owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(40000 :r :B))
        SubClassOf(:A ObjectMaxCardinality(60000 :r ObjectComplementOf(:B)))
        SubClassOf(ObjectExactCardinality(40000 :r :B) :Exact40k)
        SubClassOf(ObjectExactCardinality(40001 :r :B) :Exact40k1)
    ";
    let (k4, out4) = classify_counting(forced_exact);
    assert!(out4.complete, "excluded={:?}", k4.excluded());
    assert!(!out4.taxonomy.is_subclass(&c("A"), &Class::nothing()));
    assert!(out4.taxonomy.is_subclass(&c("A"), &c("Exact40k")));
    assert!(!out4.taxonomy.is_subclass(&c("A"), &c("Exact40k1")));

    let guarded = "
        SubClassOf(:A :G)
        SubClassOf(:A ObjectMinCardinality(100000 :r owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(40000 :r ObjectComplementOf(:B)))
        SubClassOf(ObjectIntersectionOf(:G ObjectMinCardinality(60000 :r :B)) :GuardedOut)
        SubClassOf(:Other ObjectMinCardinality(100000 :r owl:Thing))
        SubClassOf(:Other ObjectMaxCardinality(40000 :r ObjectComplementOf(:B)))
    ";
    let (k5, out5) = classify_counting(guarded);
    assert!(out5.complete, "excluded={:?}", k5.excluded());
    assert!(out5.taxonomy.is_subclass(&c("A"), &c("GuardedOut")));
    assert!(!out5.taxonomy.is_subclass(&c("Other"), &c("GuardedOut")));

    // Subrole upper-bound target: `s ⊑ r`, `A ⊑ ≤99 r.⊤` implies `A ⊑ ≤99 s.⊤`.
    let subrole_target = "
        SubObjectPropertyOf(:s :r)
        SubClassOf(:A ObjectMaxCardinality(99 :r owl:Thing))
        SubClassOf(ObjectMaxCardinality(99 :s owl:Thing) :Goal)
    ";
    let (k6, out6) = classify_counting(subrole_target);
    assert!(out6.complete, "excluded={:?}", k6.excluded());
    assert!(out6.taxonomy.is_subclass(&c("A"), &c("Goal")));
}

#[test]
fn role_hierarchy_disjoint_roles_ranges_inverses_and_universals() {
    let rdis_unsat = "
        SubObjectPropertyOf(:s :r)
        SubObjectPropertyOf(:t :r)
        DisjointObjectProperties(:s :t)
        SubClassOf(:A ObjectMinCardinality(60000 :s :B))
        SubClassOf(:A ObjectMinCardinality(50000 :t :B))
        SubClassOf(:A ObjectMaxCardinality(109999 :r :B))
    ";
    let (_, out_ru) = classify_counting(rdis_unsat);
    assert!(out_ru.complete);
    assert!(out_ru.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    let rdis_sat = "
        SubObjectPropertyOf(:s :r)
        SubObjectPropertyOf(:t :r)
        DisjointObjectProperties(:s :t)
        SubClassOf(:A ObjectMinCardinality(60000 :s :B))
        SubClassOf(:A ObjectMinCardinality(50000 :t :B))
        SubClassOf(:A ObjectMaxCardinality(110000 :r :B))
    ";
    let (_, out_rs) = classify_counting(rdis_sat);
    assert!(out_rs.complete);
    assert!(!out_rs.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    let subprop_sub = "
        SubObjectPropertyOf(:s :r)
        SubClassOf(:B :C)
        SubClassOf(:A ObjectMinCardinality(50000 :s :B))
        SubClassOf(ObjectMinCardinality(50000 :r :C) :Derived)
        SubClassOf(ObjectMinCardinality(50001 :r :C) :TooMuch)
    ";
    let (_, out_sp) = classify_counting(subprop_sub);
    assert!(out_sp.complete);
    assert!(out_sp.taxonomy.is_subclass(&c("A"), &c("Derived")));
    assert!(!out_sp.taxonomy.is_subclass(&c("A"), &c("TooMuch")));

    let inv_domain = "
        InverseObjectProperties(:r :r_inv)
        ObjectPropertyDomain(:r_inv :C)
        SubClassOf(:A ObjectMinCardinality(100000 :r owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(40000 :r :B))
        SubClassOf(:A ObjectMaxCardinality(59999 :r ObjectIntersectionOf(:C ObjectComplementOf(:B))))
    ";
    let (_, out_id) = classify_counting(inv_domain);
    assert!(out_id.complete);
    assert!(out_id.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    let active_univ = "
        SubClassOf(:A ObjectAllValuesFrom(:r :C))
        SubClassOf(:A ObjectMinCardinality(100000 :r owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(40000 :r :B))
        SubClassOf(:A ObjectMaxCardinality(59999 :r ObjectIntersectionOf(:C ObjectComplementOf(:B))))
    ";
    let (_, out_au) = classify_counting(active_univ);
    assert!(out_au.complete);
    assert!(out_au.taxonomy.is_subclass(&c("A"), &Class::nothing()));
}

#[test]
fn inferred_filler_disjointness_and_unsatisfiability_at_large_scale() {
    let inferred_disj_unsat = "
        SubClassOf(:B ObjectSomeValuesFrom(:s :P))
        SubClassOf(:C ObjectAllValuesFrom(:s ObjectComplementOf(:P)))
        SubClassOf(:A ObjectMinCardinality(100000 :r :B))
        SubClassOf(:A ObjectMinCardinality(100000 :r :C))
        SubClassOf(:A ObjectMaxCardinality(150000 :r owl:Thing))
    ";
    let (k1, out1) = classify_counting(inferred_disj_unsat);
    assert!(out1.complete, "excluded={:?}", k1.excluded());
    assert!(
        out1.taxonomy.is_subclass(&c("A"), &Class::nothing()),
        "forced overlap B ⊓ C must detect inferred disjointness and derive A ⊑ ⊥"
    );

    // P1 #6 regression: the same fixture with an explicit 1 GiB memory cap MUST keep overlap
    // validation active and derive A ⊑ ⊥.
    let ax = parse(inferred_disj_unsat);
    let mut k_mem = Classifier::of(&ax);
    let out_mem = k_mem
        .classify(&Limits {
            threads: 1,
            max_memory: Some(1024 * 1024 * 1024),
            ..Limits::default()
        })
        .expect("admitted classification");
    assert!(out_mem.complete, "excluded={:?}", k_mem.excluded());
    assert!(
        out_mem.taxonomy.is_subclass(&c("A"), &Class::nothing()),
        "1 GiB cap must not disable overlap validation"
    );

    let inferred_disj_sat = "
        SubClassOf(:B ObjectSomeValuesFrom(:s :P))
        SubClassOf(:C ObjectAllValuesFrom(:s ObjectComplementOf(:P)))
        SubClassOf(:A ObjectMinCardinality(100000 :r :B))
        SubClassOf(:A ObjectMinCardinality(100000 :r :C))
        SubClassOf(:A ObjectMaxCardinality(200000 :r owl:Thing))
    ";
    let (k2, out2) = classify_counting(inferred_disj_sat);
    assert!(out2.complete, "excluded={:?}", k2.excluded());
    assert!(!out2.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    let inferred_single_unsat = "
        SubClassOf(:B ObjectSomeValuesFrom(:s :P))
        SubClassOf(:B ObjectAllValuesFrom(:s ObjectComplementOf(:P)))
        SubClassOf(:A ObjectMinCardinality(100000 :r owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(40000 :r ObjectComplementOf(:B)))
    ";
    let (k3, out3) = classify_counting(inferred_single_unsat);
    assert!(out3.complete, "excluded={:?}", k3.excluded());
    assert!(out3.taxonomy.is_subclass(&c("A"), &Class::nothing()));
}

#[test]
fn large_data_cardinality_pigeonhole_solved_algebraically() {
    let data_unsat = "
        SubClassOf(:A DataMinCardinality(100000 :d xsd:integer))
        SubClassOf(:A DataMaxCardinality(40000 :d DatatypeRestriction(xsd:integer xsd:minInclusive \"0\"^^xsd:integer)))
        SubClassOf(:A DataMaxCardinality(59999 :d DatatypeRestriction(xsd:integer xsd:maxExclusive \"0\"^^xsd:integer)))
    ";
    let t0 = Instant::now();
    let (k_u, out_u) = classify_counting(data_unsat);
    let dt = t0.elapsed();
    assert!(out_u.complete, "excluded={:?}", k_u.excluded());
    assert!(out_u.taxonomy.is_subclass(&c("A"), &Class::nothing()));
    assert!(dt.as_secs() < 2, "large data cardinality took {dt:?}");

    let data_sat = "
        SubClassOf(:A DataMinCardinality(100000 :d xsd:integer))
        SubClassOf(:A DataMaxCardinality(40000 :d DatatypeRestriction(xsd:integer xsd:minInclusive \"0\"^^xsd:integer)))
        SubClassOf(:A DataMaxCardinality(60000 :d DatatypeRestriction(xsd:integer xsd:maxExclusive \"0\"^^xsd:integer)))
    ";
    let (k_s, out_s) = classify_counting(data_sat);
    assert!(out_s.complete, "excluded={:?}", k_s.excluded());
    assert!(!out_s.taxonomy.is_subclass(&c("A"), &Class::nothing()));
}

#[test]
fn rooted_individuals_inconsistency_incremental_edits_and_multithreaded_parity() {
    let rooted_inconsistent = "
        SubClassOf(:A ObjectMinCardinality(100000 :r owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(40000 :r :B))
        SubClassOf(:A ObjectMaxCardinality(59999 :r ObjectComplementOf(:B)))
        ClassAssertion(:A :a)
    ";
    let ax = parse(rooted_inconsistent);
    let mut k = Classifier::of(&ax);
    let out = k
        .classify(&Limits {
            threads: 1,
            ..Limits::default()
        })
        .expect("rooted classify");
    assert_eq!(out.consistency, Consistency::Inconsistent);

    let func_clash = "
        FunctionalObjectProperty(:r)
        SubClassOf(:A ObjectMinCardinality(100000 :r :B))
        SubClassOf(:X ObjectUnionOf(:Y :Z))
    ";
    let (_, out_f) = classify_counting(func_clash);
    assert!(out_f.complete);
    assert!(out_f.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    let base = parse(
        "SubClassOf(:A ObjectMinCardinality(100000 :r owl:Thing))
         SubClassOf(:A ObjectMaxCardinality(40000 :r :B))
         SubClassOf(:A ObjectMaxCardinality(60000 :r ObjectComplementOf(:B)))",
    );
    let tighten = parse("SubClassOf(:A ObjectMaxCardinality(59999 :r ObjectComplementOf(:B)))");
    let mut inc = Classifier::of(&base);
    let lim = Limits {
        threads: 1,
        ..Limits::default()
    };
    let out_base = inc.classify(&lim).unwrap();
    assert!(!out_base.taxonomy.is_subclass(&c("A"), &Class::nothing()));
    inc.add(tighten.iter());
    let out_tight = inc.classify(&lim).unwrap();
    assert!(out_tight.taxonomy.is_subclass(&c("A"), &Class::nothing()));
    inc.remove(tighten.iter());
    let out_restored = inc.classify(&lim).unwrap();
    assert!(
        !out_restored
            .taxonomy
            .is_subclass(&c("A"), &Class::nothing())
    );

    let mt_body = "
        DisjointClasses(:B :C :D)
        SubClassOf(:A ObjectExactCardinality(100001 :r ObjectUnionOf(:B :C)))
        SubClassOf(:A ObjectExactCardinality(100001 :r ObjectUnionOf(:C :D)))
        SubClassOf(:A ObjectExactCardinality(100001 :r ObjectUnionOf(:B :D)))
        SubClassOf(:K ObjectMinCardinality(100000 :r owl:Thing))
        SubClassOf(:K ObjectMaxCardinality(40000 :r ObjectComplementOf(:B)))
        SubClassOf(ObjectMinCardinality(60000 :r :B) :AtLeast60k)
    ";
    let mt_ax = parse(mt_body);
    let mut k1 = Classifier::of(&mt_ax);
    let o1 = k1
        .classify(&Limits {
            threads: 1,
            ..Limits::default()
        })
        .unwrap();
    let mut k4 = Classifier::of(&mt_ax);
    let o4 = k4
        .classify(&Limits {
            threads: 4,
            ..Limits::default()
        })
        .unwrap();
    assert_eq!(o1.taxonomy, o4.taxonomy);
    assert!(o4.taxonomy.is_subclass(&c("A"), &Class::nothing()));
    assert!(o4.taxonomy.is_subclass(&c("K"), &c("AtLeast60k")));
}

// ============================================================================
// Regression tests for all 12 Sol review round-1 P1 findings
// ============================================================================

#[test]
fn p1_1_core_clash_survives_query_clutter_and_region_overflow_marks_incomplete() {
    // Core clash `>=100 r.B, <=99 r.B` plus 8 unrelated query qualifiers `C0..C7`:
    // core-first solving MUST prove `A ⊑ ⊥` completely despite 2^9 = 512 combined masks.
    let mut clutter = String::from(
        "SubClassOf(:A ObjectMinCardinality(100 :r :B))
         SubClassOf(:A ObjectMaxCardinality(99 :r :B))",
    );
    for i in 0..8 {
        clutter.push_str(&format!(
            "\nSubClassOf(ObjectMinCardinality(100 :r :C{i}) :G{i})"
        ));
    }
    let (k_clutter, out_clutter) = classify_strict(&clutter);
    let out_clutter =
        out_clutter.expect("core clash with query clutter must succeed in strict mode");
    assert!(out_clutter.complete, "excluded={:?}", k_clutter.excluded());
    assert!(out_clutter.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    // Each B participates in both bounds, so the fillers remain active and independent.
    // The sum of the upper bounds is below the minimum of 100 for the union.
    // The ordinary counting solver has room for 256 regions. The counted tableau can
    // settle some instances beyond that, with a separate budget of 2,048 regions.
    for (atoms, maximum, bounds) in [(9, 11, false), (12, 8, true)] {
        let fillers: Vec<_> = (0..atoms).map(|i| format!(":B{i}")).collect();
        let mut overflow = format!(
            "SubClassOf(:A ObjectMinCardinality(100 :r ObjectUnionOf({})))",
            fillers.join(" "),
        );
        for filler in &fillers {
            overflow.push_str(&format!(
                "\nSubClassOf(:A ObjectMaxCardinality({maximum} :r {filler}))"
            ));
        }
        let axioms = parse(&overflow);
        let limits = Limits {
            threads: 1,
            bounds,
            ..Limits::default()
        };
        let strict = Classifier::of(&axioms).classify(&Limits {
            strict: true,
            ..limits.clone()
        });
        assert!(
            matches!(strict, Err(Error::Incomplete(ref excluded)) if !excluded.is_empty()),
            "strict mode must refuse exhausted active regions with {atoms} fillers: {strict:?}"
        );

        let mut classifier = Classifier::of(&axioms);
        let out = classifier.classify(&limits).unwrap();
        assert!(out.stats.dl_counting_over, "{atoms} fillers");
        assert!(
            !out.complete && !classifier.excluded().is_empty(),
            "{atoms} fillers"
        );
    }
}

#[test]
fn p1_2_conditional_large_minima_under_unresolved_disjunctions() {
    // Both branches clash with `<=99 r.Thing` => `A ⊑ ⊥`.
    let both_clash = "
        SubClassOf(:A ObjectUnionOf(ObjectMinCardinality(100 :r :B) ObjectMinCardinality(100 :r :C)))
        SubClassOf(:A ObjectMaxCardinality(99 :r owl:Thing))
    ";
    let (k1, res1) = classify_strict(both_clash);
    let out1 = res1.expect("conditional clash must succeed in strict mode");
    assert!(out1.complete, "excluded={:?}", k1.excluded());
    assert!(out1.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    // Boundary variant with one surviving named alternative: `A` stays satisfiable and `A ⊑ :Goal`.
    let one_survives_named = "
        SubClassOf(:A ObjectUnionOf(ObjectMinCardinality(100 :r :B) :Goal))
        SubClassOf(:A ObjectMaxCardinality(99 :r owl:Thing))
    ";
    let (_, res2) = classify_strict(one_survives_named);
    let out2 = res2.expect("surviving named alternative must succeed");
    assert!(out2.complete);
    assert!(!out2.taxonomy.is_subclass(&c("A"), &Class::nothing()));
    assert!(out2.taxonomy.is_subclass(&c("A"), &c("Goal")));

    // Boundary variant with one surviving cardinality alternative (`>=50 r.C` survives `<=99 r.Thing`).
    let one_survives_card = "
        SubClassOf(:A ObjectUnionOf(ObjectMinCardinality(100 :r :B) ObjectMinCardinality(50 :r :C)))
        SubClassOf(:A ObjectMaxCardinality(99 :r owl:Thing))
        SubClassOf(ObjectMinCardinality(50 :r :C) :Survived)
    ";
    let (_, res3) = classify_strict(one_survives_card);
    let out3 = res3.expect("surviving cardinality alternative must succeed");
    assert!(out3.complete);
    assert!(!out3.taxonomy.is_subclass(&c("A"), &Class::nothing()));
    assert!(out3.taxonomy.is_subclass(&c("A"), &c("Survived")));

    // Multi-clause disjunctive conflict: each branch alone is SAT with `<=150 r.Thing`,
    // but both together clash under `Disjoint(:B :C)` => `A ⊑ :Goal`.
    let multi_clause = "
        DisjointClasses(:B :C)
        SubClassOf(:A ObjectUnionOf(ObjectMinCardinality(100 :r :B) :Goal))
        SubClassOf(:A ObjectUnionOf(ObjectMinCardinality(100 :r :C) :Goal))
        SubClassOf(:A ObjectMaxCardinality(150 :r owl:Thing))
    ";
    let (_, res4) = classify_strict(multi_clause);
    let out4 = res4.expect("multi-clause disjunctive conflict must succeed");
    assert!(out4.complete);
    assert!(!out4.taxonomy.is_subclass(&c("A"), &Class::nothing()));
    assert!(out4.taxonomy.is_subclass(&c("A"), &c("Goal")));
}

#[test]
fn p1_3_inherited_superrole_disjointness_and_inverses() {
    // `s ⊑ p`, `t ⊑ q`, `s ⊑ r`, `t ⊑ r`, `Disjoint(p, q)` with no rows on `p` or `q`.
    let inherited = "
        SubObjectPropertyOf(:s :p)
        SubObjectPropertyOf(:t :q)
        SubObjectPropertyOf(:s :r)
        SubObjectPropertyOf(:t :r)
        DisjointObjectProperties(:p :q)
        SubClassOf(:A ObjectMinCardinality(100 :s owl:Thing))
        SubClassOf(:A ObjectMinCardinality(100 :t owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(199 :r owl:Thing))
    ";
    let (_, res1) = classify_strict(inherited);
    let out1 = res1.expect("inherited disjointness must succeed");
    assert!(out1.complete);
    assert!(out1.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    // Inverse of inherited disjointness: `s⁻ ⊑ p`, `t⁻ ⊑ q`, `Disjoint(p, q)`.
    let inherited_inv = "
        SubObjectPropertyOf(ObjectInverseOf(:s) :p)
        SubObjectPropertyOf(ObjectInverseOf(:t) :q)
        SubObjectPropertyOf(ObjectInverseOf(:s) :r)
        SubObjectPropertyOf(ObjectInverseOf(:t) :r)
        DisjointObjectProperties(:p :q)
        SubClassOf(:A ObjectMinCardinality(100 ObjectInverseOf(:s) owl:Thing))
        SubClassOf(:A ObjectMinCardinality(100 ObjectInverseOf(:t) owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(199 :r owl:Thing))
    ";
    let (_, res2) = classify_strict(inherited_inv);
    let out2 = res2.expect("inverse inherited disjointness must succeed");
    assert!(out2.complete);
    assert!(out2.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    // Single role inheriting two mutually disjoint superroles must be empty (`A ⊑ ⊥`).
    let self_disjoint = "
        SubObjectPropertyOf(:s :p)
        SubObjectPropertyOf(:s :q)
        DisjointObjectProperties(:p :q)
        SubClassOf(:A ObjectMinCardinality(100 :s owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(100 :s owl:Thing))
    ";
    let (_, res3) = classify_strict(self_disjoint);
    let out3 = res3.expect("self-disjoint role must succeed");
    assert!(out3.complete);
    assert!(out3.taxonomy.is_subclass(&c("A"), &Class::nothing()));
}

#[test]
fn p1_4_compound_universals_and_qualified_zero_fillers() {
    let compound_univ = "
        SubClassOf(:A ObjectAllValuesFrom(:r ObjectUnionOf(:B :C)))
        SubClassOf(:A ObjectMinCardinality(100 :r owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(49 :r :B))
        SubClassOf(:A ObjectMaxCardinality(50 :r :C))
    ";
    let (_, res1) = classify_strict(compound_univ);
    let out1 = res1.expect("compound universal must succeed");
    assert!(out1.complete);
    assert!(out1.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    let qualified_zero_comp = "
        SubClassOf(:A ObjectMinCardinality(100 :r owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(0 :r :B))
        SubClassOf(:A ObjectMaxCardinality(99 :r ObjectComplementOf(:B)))
    ";
    let (_, res2) = classify_strict(qualified_zero_comp);
    let out2 = res2.expect("qualified zero with complement must succeed");
    assert!(out2.complete);
    assert!(out2.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    let compound_zero_conj = "
        SubClassOf(:A ObjectMinCardinality(100 :r owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(0 :r ObjectIntersectionOf(:B :C)))
        SubClassOf(:A ObjectMaxCardinality(49 :r ObjectComplementOf(:B)))
        SubClassOf(:A ObjectMaxCardinality(50 :r ObjectComplementOf(:C)))
    ";
    let (_, res3) = classify_strict(compound_zero_conj);
    let out3 = res3.expect("compound qualified zero with conjunction must succeed");
    assert!(out3.complete);
    assert!(out3.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    let compound_univ_conj_comp = "
        SubClassOf(:A ObjectAllValuesFrom(:r ObjectComplementOf(ObjectIntersectionOf(:B :C))))
        SubClassOf(:A ObjectMinCardinality(100 :r owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(49 :r ObjectComplementOf(:B)))
        SubClassOf(:A ObjectMaxCardinality(50 :r ObjectComplementOf(:C)))
    ";
    let (_, res4) = classify_strict(compound_univ_conj_comp);
    let out4 = res4.expect("universal over negated conjunction must succeed");
    assert!(out4.complete);
    assert!(out4.taxonomy.is_subclass(&c("A"), &Class::nothing()));
}

#[test]
fn p1_5_tbox_covering_through_intermediate_and_compound_role_ranges() {
    // Covering clause through untracked intermediate `R`: `D ⊑ R`, `R ⊑ B ⊔ C`.
    let intermediate_cover = "
        SubClassOf(:R ObjectUnionOf(:B :C))
        SubClassOf(:D :R)
        SubClassOf(:A ObjectMinCardinality(100 :r :D))
        SubClassOf(:A ObjectMaxCardinality(49 :r :B))
        SubClassOf(:A ObjectMaxCardinality(50 :r :C))
    ";
    let (_, res1) = classify_strict(intermediate_cover);
    let out1 = res1.expect("intermediate TBox cover must succeed");
    assert!(out1.complete);
    assert!(out1.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    // Compound role range: `Range(r, B ⊔ C)`.
    let compound_range = "
        ObjectPropertyRange(:r ObjectUnionOf(:B :C))
        SubClassOf(:A ObjectMinCardinality(100 :r owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(49 :r :B))
        SubClassOf(:A ObjectMaxCardinality(50 :r :C))
    ";
    let (_, res2) = classify_strict(compound_range);
    let out2 = res2.expect("compound role range must succeed");
    assert!(out2.complete);
    assert!(out2.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    // Role range behind named intermediate class `Ran`: `Range(r, Ran)`, `Ran ⊑ B ⊔ C`.
    let named_range_cover = "
        ObjectPropertyRange(:r :Ran)
        SubClassOf(:Ran ObjectUnionOf(:B :C))
        SubClassOf(:A ObjectMinCardinality(100 :r owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(49 :r :B))
        SubClassOf(:A ObjectMaxCardinality(50 :r :C))
    ";
    let (_, res3) = classify_strict(named_range_cover);
    let out3 = res3.expect("named intermediate role range cover must succeed");
    assert!(out3.complete);
    assert!(out3.taxonomy.is_subclass(&c("A"), &Class::nothing()));
}

#[test]
fn p1_6_impossible_triple_overlap_with_satisfiable_pairs() {
    // Every pair of {B, C, D} is satisfiable in range H, but the triple B ⊓ C ⊓ D clashes with H.
    let triple_clash = "
        SubClassOf(ObjectIntersectionOf(:B :C :D) ObjectSomeValuesFrom(:s :P))
        ObjectPropertyRange(:r :H)
        SubClassOf(:H ObjectAllValuesFrom(:s ObjectComplementOf(:P)))
        SubClassOf(:A ObjectMinCardinality(100 :r :B))
        SubClassOf(:A ObjectMinCardinality(100 :r :C))
        SubClassOf(:A ObjectMinCardinality(100 :r :D))
        SubClassOf(:A ObjectMaxCardinality(100 :r owl:Thing))
    ";
    let (k, res) = classify_strict(triple_clash);
    let out = res.expect("impossible triple overlap must succeed in strict mode");
    assert!(out.complete, "excluded={:?}", k.excluded());
    assert!(
        out.taxonomy.is_subclass(&c("A"), &Class::nothing()),
        "forced triple B ⊓ C ⊓ D must detect clash with range H and derive A ⊑ ⊥"
    );
}

#[test]
fn p1_7_nominal_capacities_and_self_neighbors() {
    // Rooted inconsistency: `>=100 r.{o}` contradicts singleton capacity 1 of `{o}`.
    let nom_unsat = "
        SubClassOf(:A ObjectMinCardinality(100 :r ObjectOneOf(:o)))
        SubClassOf(:A ObjectMaxCardinality(100 :r owl:Thing))
        ClassAssertion(:A :a)
    ";
    let ax_u = parse(nom_unsat);
    let mut ku = Classifier::of(&ax_u);
    let out_u = ku
        .classify(&Limits {
            threads: 1,
            strict: true,
            ..Limits::default()
        })
        .expect("nominal inconsistency classify");
    assert_eq!(out_u.consistency, Consistency::Inconsistent);

    // Satisfiable singleton nominal bound: `>=1 r.{o}` + `<=1 r.Thing`.
    let nom_sat = "
        SubClassOf(:A ObjectMinCardinality(1 :r ObjectOneOf(:o)))
        SubClassOf(:A ObjectMaxCardinality(1 :r owl:Thing))
        ClassAssertion(:A :a)
    ";
    let ax_s = parse(nom_sat);
    let mut ks = Classifier::of(&ax_s);
    let out_s = ks
        .classify(&Limits {
            threads: 1,
            strict: true,
            ..Limits::default()
        })
        .expect("satisfiable nominal classify");
    assert_eq!(out_s.consistency, Consistency::Consistent);

    // Self-neighbor clash: `x` has `r(x, x)` and `C(x)`, plus `>=100 r.¬C` and `<=100 r.Thing` => 101 > 100 => `A ⊑ ⊥`.
    let self_clash = "
        SubClassOf(:A ObjectHasSelf(:r))
        SubClassOf(:A :C)
        SubClassOf(:A ObjectMinCardinality(100 :r ObjectComplementOf(:C)))
        SubClassOf(:A ObjectMaxCardinality(100 :r owl:Thing))
    ";
    let (_, res_sc) = classify_strict(self_clash);
    let out_sc = res_sc.expect("self-neighbor clash must succeed");
    assert!(out_sc.complete);
    assert!(out_sc.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    // Self-neighbor counts toward the lower bound: `Self(r)`, `C`, `>=100 r.C`, `<=100 r.Thing` => SAT.
    let self_sat = "
        SubClassOf(:A ObjectHasSelf(:r))
        SubClassOf(:A :C)
        SubClassOf(:A ObjectMinCardinality(100 :r :C))
        SubClassOf(:A ObjectMaxCardinality(100 :r owl:Thing))
    ";
    let (_, res_ss) = classify_strict(self_sat);
    let out_ss = res_ss.expect("self-neighbor satisfiable must succeed");
    assert!(out_ss.complete);
    assert!(!out_ss.taxonomy.is_subclass(&c("A"), &Class::nothing()));
}

#[test]
fn p1_8_integer_entailment_when_lp_gap_exceeds_one() {
    for count in [2usize, 4] {
        let mut tri = String::new();
        let mut names = Vec::new();
        for i in 0..count {
            let mut name = |suffix: &str| {
                let val = format!(":{suffix}{i}");
                names.push(val.clone());
                val
            };
            let (a, b, c_cls) = (name("B"), name("C"), name("D"));
            for (x, y) in [(&a, &b), (&b, &c_cls), (&c_cls, &a)] {
                tri.push_str(&format!(
                    " SubClassOf(:A ObjectMinCardinality(101 :r ObjectUnionOf({x} {y})))"
                ));
            }
        }
        let n = 152 * count;
        tri.push_str(&format!(" DisjointClasses({})", names.join(" ")));
        tri.push_str(&format!(
            " SubClassOf(:A ObjectMaxCardinality({n} :r owl:Thing))"
        ));
        tri.push_str(&format!(
            " SubClassOf(ObjectExactCardinality({n} :r owl:Thing) :ExactGoal)"
        ));
        tri.push_str(&format!(
            " SubClassOf(ObjectMinCardinality({n} :r owl:Thing) :MinGoal)"
        ));

        let (_, res) = classify_strict(&tri);
        let out = res.expect("multi-group integer entailment must succeed");
        assert!(out.complete);
        assert!(!out.taxonomy.is_subclass(&c("A"), &Class::nothing()));
        assert!(
            out.taxonomy.is_subclass(&c("A"), &c("ExactGoal")),
            "count={count}: must entail Exact({n})"
        );
        assert!(
            out.taxonomy.is_subclass(&c("A"), &c("MinGoal")),
            "count={count}: must entail Min({n})"
        );
    }
}

#[test]
fn p1_11_ordinary_subrole_and_rooted_successors_constrain_compact_minima() {
    // 1. Untracked filler `:C` on counted role `:r`, disjoint from `:B`.
    let untracked = "
        DisjointClasses(:B :C)
        SubClassOf(:A ObjectSomeValuesFrom(:r :C))
        SubClassOf(:A ObjectMinCardinality(100 :r :B))
        SubClassOf(:A ObjectMaxCardinality(100 :r owl:Thing))
    ";
    let (_, r1) = classify_strict(untracked);
    let o1 = r1.expect("untracked existential filler clash");
    assert!(o1.complete);
    assert!(o1.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    // 2. Ordinary existential on subrole `:s ⊑ :r` with `:C` tracked on another role.
    let subrole_exist = "
        DisjointClasses(:B :C)
        SubObjectPropertyOf(:s :r)
        SubClassOf(:A ObjectSomeValuesFrom(:s :C))
        SubClassOf(:A ObjectMinCardinality(100 :r :B))
        SubClassOf(:A ObjectMaxCardinality(100 :r owl:Thing))
        SubClassOf(:Other ObjectMaxCardinality(100 :q :C))
    ";
    let (_, r2) = classify_strict(subrole_exist);
    let o2 = r2.expect("subrole existential clash");
    assert!(o2.complete);
    assert!(o2.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    // 3. Rooted property assertion `r(a, b)` with `¬B(b)` + `A(a)` + `A ⊑ ≥100 r.B ⊓ ≤100 r.⊤`.
    let rooted_assert = "
        ClassAssertion(:A :a)
        ClassAssertion(ObjectComplementOf(:B) :b)
        ObjectPropertyAssertion(:r :a :b)
        SubClassOf(:A ObjectMinCardinality(100 :r :B))
        SubClassOf(:A ObjectMaxCardinality(100 :r owl:Thing))
    ";
    let ax3 = parse(rooted_assert);
    let mut k3 = Classifier::of(&ax3);
    let o3 = k3
        .classify(&Limits {
            threads: 1,
            strict: true,
            ..Limits::default()
        })
        .expect("rooted property assertion clash");
    assert_eq!(o3.consistency, Consistency::Inconsistent);
}

#[test]
fn p1_12_non_simple_compact_minimum_is_rejected_or_excluded() {
    let cases = [
        (
            "transitive",
            "TransitiveObjectProperty(:r)
             SubClassOf(:A ObjectMinCardinality(100 :r :B))
             SubClassOf(:X ObjectUnionOf(:Y :Z))",
        ),
        (
            "role chain",
            "SubObjectPropertyOf(ObjectPropertyChain(:p :q) :r)
             SubClassOf(:A ObjectMinCardinality(100 :r :B))
             SubClassOf(:X ObjectUnionOf(:Y :Z))",
        ),
        (
            "inverse of transitive",
            "TransitiveObjectProperty(:t)
             SubObjectPropertyOf(ObjectInverseOf(:t) :r)
             SubClassOf(:A ObjectMinCardinality(100 :r :B))
             SubClassOf(:X ObjectUnionOf(:Y :Z))",
        ),
    ];

    for (label, body) in cases {
        let (_, strict_res) = classify_strict(body);
        assert!(
            strict_res.is_err(),
            "{label}: strict mode must refuse non-simple compact minimum"
        );

        let (k, out) = classify_counting(body);
        assert!(
            !out.complete,
            "{label}: non-strict mode must not report complete"
        );
        let min_axiom = parse("SubClassOf(:A ObjectMinCardinality(100 :r :B))")
            .into_iter()
            .next()
            .unwrap();
        assert!(
            k.excluded().iter().any(|e| e.axiom == min_axiom.kind),
            "{label}: excluded list must identify original compact minimum axiom, got {:?}",
            k.excluded()
        );
    }
}

#[test]
fn incremental_background_edits_match_fresh_under_memory_limit() {
    let limits = Limits {
        threads: 1,
        max_memory: Some(1024 * 1024 * 1024),
        ..Limits::default()
    };
    let cases = [
        (
            "disjointness",
            "SubClassOf(:A ObjectMinCardinality(100 :r owl:Thing))
             SubClassOf(:A ObjectMaxCardinality(40 :r ObjectComplementOf(:B)))
             SubClassOf(:A ObjectMaxCardinality(40 :r ObjectComplementOf(:C)))
             SubClassOf(:A ObjectMaxCardinality(100 :r owl:Thing))",
            "DisjointClasses(:B :C)",
        ),
        (
            "told edge",
            "SubClassOf(:A ObjectMinCardinality(100 :r owl:Thing))
             SubClassOf(:A ObjectMaxCardinality(40 :r ObjectComplementOf(:B)))
             SubClassOf(:A ObjectMaxCardinality(59 :r :C))",
            "SubClassOf(:B :C)",
        ),
        (
            "covering clause",
            "SubClassOf(:A ObjectMinCardinality(100 :r owl:Thing))
             SubClassOf(:A ObjectMaxCardinality(1 :r ObjectComplementOf(:B)))
             SubClassOf(:A ObjectMaxCardinality(49 :r :C))
             SubClassOf(:A ObjectMaxCardinality(49 :r :D))",
            "SubClassOf(:B ObjectUnionOf(:C :D))",
        ),
    ];
    for (label, base_src, delta_src) in cases {
        let base = parse(base_src);
        let delta = parse(delta_src);
        let mut all = base.clone();
        all.extend(delta.clone());

        let mut k = Classifier::of(&all);
        let out_before = k.classify(&limits).unwrap();
        assert!(
            out_before.taxonomy.is_subclass(&c("A"), &Class::nothing()),
            "{label}: before removal must clash"
        );

        k.remove(delta.iter());
        let out_after_rem = k.classify(&limits).unwrap();
        let out_fresh = Classifier::of(&base).classify(&limits).unwrap();
        assert_eq!(
            out_after_rem
                .taxonomy
                .is_subclass(&c("A"), &Class::nothing()),
            out_fresh.taxonomy.is_subclass(&c("A"), &Class::nothing()),
            "{label}: incremental removal must match fresh base"
        );
        assert!(
            !out_after_rem
                .taxonomy
                .is_subclass(&c("A"), &Class::nothing())
        );

        k.add(delta.iter());
        let out_after_add = k.classify(&limits).unwrap();
        assert!(
            out_after_add
                .taxonomy
                .is_subclass(&c("A"), &Class::nothing()),
            "{label}: incremental re-addition must clash again"
        );
    }
}

#[test]
fn r2_p1_1_intrinsic_nominal_and_disjoint_superrole_upper_bounds() {
    // 1. Unit compact minimum over a singleton nominal with NO explicit `<= m` axiom.
    let unit_nom = "
        SubClassOf(:A ObjectMinCardinality(100 :r ObjectOneOf(:o)))
        ClassAssertion(:A :a)
    ";
    let (k1, r1) = classify_strict(unit_nom);
    let o1 = r1.expect("unit nominal intrinsic upper bound must succeed in strict mode");
    assert!(o1.complete, "excluded={:?}", k1.excluded());
    assert_eq!(o1.consistency, Consistency::Inconsistent);

    // 2. Conditional compact minima over singleton nominals with NO explicit `<= m` axiom.
    let cond_nom = "
        SubClassOf(:A ObjectUnionOf(
            ObjectMinCardinality(100 :r ObjectOneOf(:o))
            ObjectMinCardinality(100 :r ObjectOneOf(:p))
        ))
        ClassAssertion(:A :a)
    ";
    let (k2, r2) = classify_strict(cond_nom);
    let o2 = r2.expect("conditional nominal intrinsic upper bound must succeed in strict mode");
    assert!(o2.complete, "excluded={:?}", k2.excluded());
    assert_eq!(o2.consistency, Consistency::Inconsistent);

    // 3. Conditional nominal + unsatisfiable alternative => inconsistent.
    let cond_nom_unsat_alt = "
        DisjointClasses(:A :Goal)
        SubClassOf(:A ObjectUnionOf(
            ObjectMinCardinality(100 :r ObjectOneOf(:o))
            :Goal
        ))
        ClassAssertion(:A :a)
    ";
    let (k3, r3) = classify_strict(cond_nom_unsat_alt);
    let o3 = r3.expect("conditional nominal + disjoint alternative must succeed");
    assert!(o3.complete, "excluded={:?}", k3.excluded());
    assert_eq!(o3.consistency, Consistency::Inconsistent);

    // 4. Surviving satisfiable alternative stays consistent and entails `A ⊑ Goal`.
    let cond_nom_survives = "
        SubClassOf(:A ObjectUnionOf(
            ObjectMinCardinality(100 :r ObjectOneOf(:o))
            :Goal
        ))
        ClassAssertion(:A :a)
    ";
    let (k4, r4) = classify_strict(cond_nom_survives);
    let o4 = r4.expect("conditional nominal with surviving alternative must succeed");
    assert!(o4.complete, "excluded={:?}", k4.excluded());
    assert_eq!(o4.consistency, Consistency::Consistent);
    assert!(!o4.taxonomy.is_subclass(&c("A"), &Class::nothing()));
    assert!(o4.taxonomy.is_subclass(&c("A"), &c("Goal")));

    // 5. Standalone disjoint superroles with NO explicit `<= m` axiom.
    let standalone_disjoint = "
        SubObjectPropertyOf(:r :p)
        SubObjectPropertyOf(:r :q)
        DisjointObjectProperties(:p :q)
        SubClassOf(:A ObjectMinCardinality(100 :r :B))
    ";
    let (k5, r5) = classify_strict(standalone_disjoint);
    let o5 = r5.expect("standalone disjoint superroles must succeed in strict mode");
    assert!(o5.complete, "excluded={:?}", k5.excluded());
    assert!(o5.taxonomy.is_subclass(&c("A"), &Class::nothing()));
}

#[test]
fn r2_p1_2_disjunctive_overlap_obligations_and_conditional_triple() {
    // 1. Conditionally covered positive overlaps: every witness of `>=100 r.(C ⊔ D)` overlaps
    //    `>=100 r.B` under `<=100 r.Thing`, forcing `(∃r.(B ⊓ C)) ⊔ (∃r.(B ⊓ D))`, both of which
    //    clash with range `H ⊑ ∀s.¬P`.
    let disj_overlap = "
        SubClassOf(ObjectIntersectionOf(:B :C) ObjectSomeValuesFrom(:s :P))
        SubClassOf(ObjectIntersectionOf(:B :D) ObjectSomeValuesFrom(:s :P))
        ObjectPropertyRange(:r :H)
        SubClassOf(:H ObjectAllValuesFrom(:s ObjectComplementOf(:P)))
        SubClassOf(:A ObjectMinCardinality(100 :r :B))
        SubClassOf(:A ObjectMinCardinality(100 :r ObjectUnionOf(:C :D)))
        SubClassOf(:A ObjectMaxCardinality(100 :r owl:Thing))
    ";
    let (k1, r1) = classify_strict(disj_overlap);
    let o1 = r1.expect("disjunctive overlap clash must succeed in strict mode");
    assert!(o1.complete, "excluded={:?}", k1.excluded());
    assert!(
        o1.taxonomy.is_subclass(&c("A"), &Class::nothing()),
        "forced disjunctive overlap (B ⊓ C) ⊔ (B ⊓ D) must derive A ⊑ ⊥"
    );

    // 2. Satisfiable control: dropping `B ⊓ D ⊑ ∃s.P` leaves `B ⊓ D` satisfiable in range `H`.
    let disj_overlap_sat = "
        SubClassOf(ObjectIntersectionOf(:B :C) ObjectSomeValuesFrom(:s :P))
        ObjectPropertyRange(:r :H)
        SubClassOf(:H ObjectAllValuesFrom(:s ObjectComplementOf(:P)))
        SubClassOf(:A ObjectMinCardinality(100 :r :B))
        SubClassOf(:A ObjectMinCardinality(100 :r ObjectUnionOf(:C :D)))
        SubClassOf(:A ObjectMaxCardinality(100 :r owl:Thing))
    ";
    let (k2, r2) = classify_strict(disj_overlap_sat);
    let o2 = r2.expect("satisfiable disjunctive overlap control must succeed");
    assert!(o2.complete, "excluded={:?}", k2.excluded());
    assert!(
        !o2.taxonomy.is_subclass(&c("A"), &Class::nothing()),
        "satisfiable control must keep A satisfiable"
    );

    // 3. Conditional triple: `(>=100 r.D) ⊔ (>=100 r.E)` with `E ⊑ D`, `>=100 r.B`, `>=100 r.C`,
    //    `<=100 r.Thing`, and `B ⊓ C ⊓ D ⊑ ∃s.P` clashing with range `H ⊑ ∀s.¬P`.
    let cond_triple = "
        SubClassOf(ObjectIntersectionOf(:B :C :D) ObjectSomeValuesFrom(:s :P))
        ObjectPropertyRange(:r :H)
        SubClassOf(:H ObjectAllValuesFrom(:s ObjectComplementOf(:P)))
        SubClassOf(:E :D)
        SubClassOf(:A ObjectMinCardinality(100 :r :B))
        SubClassOf(:A ObjectMinCardinality(100 :r :C))
        SubClassOf(:A ObjectMaxCardinality(100 :r owl:Thing))
        SubClassOf(:A ObjectUnionOf(
            ObjectMinCardinality(100 :r :D)
            ObjectMinCardinality(100 :r :E)
        ))
    ";
    let (k3, r3) = classify_strict(cond_triple);
    let o3 = r3.expect("conditional triple overlap clash must succeed in strict mode");
    assert!(o3.complete, "excluded={:?}", k3.excluded());
    assert!(
        o3.taxonomy.is_subclass(&c("A"), &Class::nothing()),
        "conditional triple must propagate overlap obligation and derive A ⊑ ⊥"
    );
}

#[test]
fn r2_p1_3_distinct_rooted_and_ordinary_successors() {
    // 1. Rooted possible-alias control: `b` and `c` may be equal, so 100 `B` + 1 `{b=c}` <= 101 is SAT.
    let rooted_alias_control = "
        SubObjectPropertyOf(:s :r)
        ClassAssertion(:A :a)
        ObjectPropertyAssertion(:s :a :b)
        ObjectPropertyAssertion(:s :a :c)
        ClassAssertion(ObjectComplementOf(:B) :b)
        ClassAssertion(ObjectComplementOf(:B) :c)
        SubClassOf(:A ObjectMinCardinality(100 :r :B))
        SubClassOf(:A ObjectMaxCardinality(101 :r owl:Thing))
    ";
    let (k1, r1) = classify_strict(rooted_alias_control);
    let o1 = r1.expect("rooted alias control must succeed in strict mode");
    assert!(o1.complete, "excluded={:?}", k1.excluded());
    assert_eq!(o1.consistency, Consistency::Consistent);

    // 2. Rooted asserted-distinct: adding `DifferentIndividuals(:b :c)` forces 100 + 2 = 102 > 101.
    let rooted_distinct = format!("{rooted_alias_control}\nDifferentIndividuals(:b :c)");
    let (k2, r2) = classify_strict(&rooted_distinct);
    let o2 = r2.expect("rooted asserted-distinct clash must succeed in strict mode");
    assert!(o2.complete, "excluded={:?}", k2.excluded());
    assert_eq!(o2.consistency, Consistency::Inconsistent);

    // 3. Cross-subrole rooted asserted-distinct: `s1(a, b)` and `s2(a, c)` with `s1, s2 ⊑ r`.
    let cross_subrole_distinct = "
        SubObjectPropertyOf(:s1 :r)
        SubObjectPropertyOf(:s2 :r)
        ClassAssertion(:A :a)
        ObjectPropertyAssertion(:s1 :a :b)
        ObjectPropertyAssertion(:s2 :a :c)
        DifferentIndividuals(:b :c)
        ClassAssertion(ObjectComplementOf(:B) :b)
        ClassAssertion(ObjectComplementOf(:B) :c)
        SubClassOf(:A ObjectMinCardinality(100 :r :B))
        SubClassOf(:A ObjectMaxCardinality(101 :r owl:Thing))
    ";
    let (k3, r3) = classify_strict(cross_subrole_distinct);
    let o3 = r3.expect("cross-subrole rooted distinct clash must succeed in strict mode");
    assert!(o3.complete, "excluded={:?}", k3.excluded());
    assert_eq!(o3.consistency, Consistency::Inconsistent);

    // 4. Two ordinary existential successors with mutually disjoint untracked fillers `C` and `D`:
    //    `Disjoint(B, C, D)`, `A ⊑ ∃r.C`, `A ⊑ ∃r.D`, `A ⊑ ≥100 r.B`, `A ⊑ ≤101 r.Thing` => 102 > 101.
    let ordinary_disjoint_fillers = "
        DisjointClasses(:B :C :D)
        SubClassOf(:A ObjectSomeValuesFrom(:r :C))
        SubClassOf(:A ObjectSomeValuesFrom(:r :D))
        SubClassOf(:A ObjectMinCardinality(100 :r :B))
        SubClassOf(:A ObjectMaxCardinality(101 :r owl:Thing))
    ";
    let (k4, r4) = classify_strict(ordinary_disjoint_fillers);
    let o4 = r4.expect("ordinary disjoint successors clash must succeed in strict mode");
    assert!(o4.complete, "excluded={:?}", k4.excluded());
    assert!(
        o4.taxonomy.is_subclass(&c("A"), &Class::nothing()),
        "two disjoint ordinary existentials plus >=100 r.B must violate <=101 r.Thing"
    );
}

#[test]
fn r2_p2_cumulative_solver_work_exhausts_dl_work_across_small_solves() {
    // Construct many small independent algebraic cardinality contexts so each individual solve
    // is tiny, while cumulative algebraic solver reads bill `WORK_READS` chunks against `dl_work`.
    let mut body = String::new();
    for i in 0..48 {
        body.push_str(&format!(
            "DisjointClasses(:B{i} :C{i})\n\
             SubClassOf(:A{i} ObjectMinCardinality(100 :r{i} :B{i}))\n\
             SubClassOf(:A{i} ObjectMinCardinality(100 :r{i} :C{i}))\n\
             SubClassOf(:A{i} ObjectMaxCardinality(199 :r{i} owl:Thing))\n"
        ));
    }
    let ax = parse(&body);
    let mut k_full = Classifier::of(&ax);
    let full = k_full
        .classify(&Limits {
            threads: 1,
            ..Limits::default()
        })
        .expect("full classification succeeds");
    assert!(full.complete);
    for i in 0..48 {
        assert!(
            full.taxonomy
                .is_subclass(&c(&format!("A{i}")), &Class::nothing())
        );
    }
    assert!(
        full.stats.dl_work >= 48,
        "cumulative small algebraic solves must bill dl_work, got {}",
        full.stats.dl_work
    );

    // Setting `dl_work` strictly below the full cumulative work must trip the work budget.
    let tight_work = (full.stats.dl_work / 3).max(1);
    let mut k_tight = Classifier::of(&ax);
    let tight = k_tight
        .classify(&Limits {
            threads: 1,
            dl_work: Some(tight_work),
            ..Limits::default()
        })
        .expect("non-strict classification falls back on tight dl_work");
    assert!(
        tight.stats.dl_over_budget || tight.stats.dl_counting_over || !tight.complete,
        "tight dl_work={tight_work} (full={}) must exhaust cumulative work budget; stats={:?}",
        full.stats.dl_work,
        tight.stats
    );
}

#[test]
fn r3_p1_1_rooted_const_id_no_false_clash() {
    // Regression for R3 P1.1: `dx.consts` is `(const_id, nom_ex)` (not `(nom_ex, const_id)`).
    // Previously, matching `cid == const_id` against `nom_ex` misread a class `Ex` (e.g. `:B`)
    // as the nominal for `:b4`, synthesizing `B ∧ ¬B = ⊥` and a false clash on satisfiable
    // rooted ontologies at `max = 103..=106` (without irrelevant disjunction) and `min = 65`.
    let make_cycle_case = |min: u32, max: u32, with_trigger: bool| {
        let mut s = format!(
            "ClassAssertion(:A :a)\n\
             SubClassOf(:A ObjectMinCardinality({min} :r :B))\n\
             SubClassOf(:A ObjectMaxCardinality({max} :r owl:Thing))\n"
        );
        if with_trigger {
            s.push_str("SubClassOf(:A ObjectUnionOf(:U1 :U2))\n");
        }
        for i in 1..=5 {
            s.push_str(&format!(
                "ObjectPropertyAssertion(:r :a :b{i})\n\
                 ClassAssertion(ObjectComplementOf(:B) :b{i})\n"
            ));
        }
        for (i, j) in [(1, 2), (2, 3), (3, 4), (4, 5), (5, 1)] {
            s.push_str(&format!("DifferentIndividuals(:b{i} :b{j})\n"));
        }
        s
    };

    for with_trigger in [false, true] {
        for max in 103..=106 {
            let src = make_cycle_case(100, max, with_trigger);
            let (k, r) = classify_strict(&src);
            let o = r.expect("satisfiable rooted 5-cycle must succeed in strict mode");
            assert!(
                o.complete,
                "max={max}, trigger={with_trigger}, excluded={:?}",
                k.excluded()
            );
            assert_eq!(
                o.consistency,
                Consistency::Consistent,
                "max={max}, trigger={with_trigger} must be Consistent (no false clash)"
            );
        }
        for max in 68..=71 {
            let src = make_cycle_case(65, max, with_trigger);
            let (k, r) = classify_strict(&src);
            let o = r.expect("satisfiable rooted 5-cycle (min=65) must succeed in strict mode");
            assert!(
                o.complete,
                "min=65 max={max}, trigger={with_trigger}, excluded={:?}",
                k.excluded()
            );
            assert_eq!(
                o.consistency,
                Consistency::Consistent,
                "min=65 max={max}, trigger={with_trigger} must be Consistent"
            );
        }
    }

    // Minimal reduced satisfiable reproducer (`a`, 4 individuals, no `DifferentIndividuals`).
    let reduced_sat = "
        ClassAssertion(:A :a)
        ObjectPropertyAssertion(:r :a :b1)
        ObjectPropertyAssertion(:r :a :b2)
        ObjectPropertyAssertion(:r :a :b3)
        ObjectPropertyAssertion(:r :a :b4)
        ClassAssertion(ObjectComplementOf(:B) :b4)
        SubClassOf(:A ObjectMinCardinality(100 :r :B))
        SubClassOf(:A ObjectMaxCardinality(104 :r owl:Thing))
    ";
    let (kr, rr) = classify_strict(reduced_sat);
    let or = rr.expect("reduced satisfiable rooted reproducer must succeed");
    assert!(or.complete, "excluded={:?}", kr.excluded());
    assert_eq!(or.consistency, Consistency::Consistent);
}

#[test]
fn r3_p1_2_signed_overlap_feedback_direct_and_conditional() {
    // Regression for R3 P1.2: `B ∧ C ∧ ¬D ⊑ ∃s.P`, `∀s.⊥` (unsatisfiable) requires checking
    // the signed region `(B=1, C=1, D=0)` via `∃r.(B ∧ C ∧ NotD)` rather than unsigned `∃r.(B ∧ C)`.
    let make_direct = |d_cap: u32, with_trigger: bool| {
        let mut s = format!(
            "SubClassOf(:A ObjectMinCardinality(100 :r :B))\n\
             SubClassOf(:A ObjectMinCardinality(100 :r :C))\n\
             SubClassOf(:A ObjectMaxCardinality(100 :r owl:Thing))\n\
             SubClassOf(:A ObjectMaxCardinality({d_cap} :r :D))\n\
             SubClassOf(ObjectIntersectionOf(:B :C ObjectComplementOf(:D)) ObjectSomeValuesFrom(:s :P))\n\
             SubClassOf(owl:Thing ObjectAllValuesFrom(:s owl:Nothing))\n\
             ClassAssertion(:A :a)\n"
        );
        if with_trigger {
            s.push_str("SubClassOf(:A ObjectUnionOf(:U1 :U2))\n");
        }
        s
    };

    for with_trigger in [false, true] {
        // D cap 0 -> Inconsistent
        let (k0, r0) = classify_strict(&make_direct(0, with_trigger));
        let o0 = r0.expect("direct signed overlap cap=0 must succeed");
        assert!(
            o0.complete,
            "trigger={with_trigger}, excluded={:?}",
            k0.excluded()
        );
        assert_eq!(
            o0.consistency,
            Consistency::Inconsistent,
            "direct cap=0 trigger={with_trigger} must be Inconsistent"
        );

        // D cap 99 -> at least 1 successor in B ∧ C ∧ ¬D -> Inconsistent
        let (k99, r99) = classify_strict(&make_direct(99, with_trigger));
        let o99 = r99.expect("direct signed overlap cap=99 must succeed");
        assert!(
            o99.complete,
            "trigger={with_trigger}, excluded={:?}",
            k99.excluded()
        );
        assert_eq!(
            o99.consistency,
            Consistency::Inconsistent,
            "direct cap=99 trigger={with_trigger} must be Inconsistent"
        );

        // D cap 100 -> all 100 successors can lie in B ∧ C ∧ D -> Consistent
        let (k100, r100) = classify_strict(&make_direct(100, with_trigger));
        let o100 = r100.expect("direct signed overlap cap=100 must succeed");
        assert!(
            o100.complete,
            "trigger={with_trigger}, excluded={:?}",
            k100.excluded()
        );
        assert_eq!(
            o100.consistency,
            Consistency::Consistent,
            "direct cap=100 trigger={with_trigger} must be Consistent"
        );
    }

    // Conditional case: `A ⊑ (≤d_cap r.D) ⊔ Q`, `Q ⊑ ⊥`.
    let make_cond = |d_cap: u32| {
        format!(
            "SubClassOf(:A ObjectMinCardinality(100 :r :B))\n\
             SubClassOf(:A ObjectMinCardinality(100 :r :C))\n\
             SubClassOf(:A ObjectMaxCardinality(100 :r owl:Thing))\n\
             SubClassOf(:A ObjectUnionOf(ObjectMaxCardinality({d_cap} :r :D) :Q))\n\
             SubClassOf(:Q owl:Nothing)\n\
             SubClassOf(ObjectIntersectionOf(:B :C ObjectComplementOf(:D)) ObjectSomeValuesFrom(:s :P))\n\
             SubClassOf(owl:Thing ObjectAllValuesFrom(:s owl:Nothing))\n\
             ClassAssertion(:A :a)\n"
        )
    };
    let (kc99, rc99) = classify_strict(&make_cond(99));
    let oc99 = rc99.expect("conditional signed overlap cap=99 must succeed");
    assert!(oc99.complete, "excluded={:?}", kc99.excluded());
    assert_eq!(oc99.consistency, Consistency::Inconsistent);

    let (kc100, rc100) = classify_strict(&make_cond(100));
    let oc100 = rc100.expect("conditional signed overlap cap=100 must succeed");
    assert!(oc100.complete, "excluded={:?}", kc100.excluded());
    assert_eq!(oc100.consistency, Consistency::Consistent);
}

#[test]
fn r3_p1_3_rooted_inequality_graphs_chromatic_and_large_witnesses() {
    // Regression for R3 P1.3:
    // 1. 5-cycle `C_5` has ω(C_5) = 2 < χ(C_5) = 3:
    //    `≥100 r.B`, 5 `r`-successors in `¬B` with 5-cycle `DifferentIndividuals`, `≤102 r.⊤`
    //    is UNSAT (100 + 3 = 103 > 102), while `≤103 r.⊤` is SAT.
    // 2. 4-edge path `P_5` has χ(P_5) = 2: `≤102 r.⊤` is SAT (100 + 2 = 102).
    // 3. `> 32` witnesses (36 pairwise distinct individuals in `¬B`): `100 + 36 = 136 > 135`
    //    must be caught (no silent `<= 32` cutoff), while `≤136 r.⊤` is SAT.
    let make_graph = |edges: &[(u32, u32)], max: u32, with_trigger: bool| {
        let mut s = format!(
            "ClassAssertion(:A :a)\n\
             SubClassOf(:A ObjectMinCardinality(100 :r :B))\n\
             SubClassOf(:A ObjectMaxCardinality({max} :r owl:Thing))\n"
        );
        if with_trigger {
            s.push_str("SubClassOf(:A ObjectUnionOf(:U1 :U2))\n");
        }
        for i in 1..=5 {
            s.push_str(&format!(
                "ObjectPropertyAssertion(:r :a :b{i})\n\
                 ClassAssertion(ObjectComplementOf(:B) :b{i})\n"
            ));
        }
        for &(i, j) in edges {
            s.push_str(&format!("DifferentIndividuals(:b{i} :b{j})\n"));
        }
        s
    };

    let c5 = [(1, 2), (2, 3), (3, 4), (4, 5), (5, 1)];
    let p5 = [(1, 2), (2, 3), (3, 4), (4, 5)];

    for with_trigger in [false, true] {
        let (k_c5_unsat, r_c5_unsat) = classify_strict(&make_graph(&c5, 102, with_trigger));
        let o = r_c5_unsat.expect("C_5 at max=102 must succeed");
        assert!(
            o.complete,
            "trigger={with_trigger}, excluded={:?}",
            k_c5_unsat.excluded()
        );
        assert_eq!(
            o.consistency,
            Consistency::Inconsistent,
            "C_5 (χ=3) with ≥100 r.B and ≤102 r.⊤ must be Inconsistent (trigger={with_trigger})"
        );

        let (k_c5_sat, r_c5_sat) = classify_strict(&make_graph(&c5, 103, with_trigger));
        let o = r_c5_sat.expect("C_5 at max=103 must succeed");
        assert!(
            o.complete,
            "trigger={with_trigger}, excluded={:?}",
            k_c5_sat.excluded()
        );
        assert_eq!(
            o.consistency,
            Consistency::Consistent,
            "C_5 (χ=3) with ≥100 r.B and ≤103 r.⊤ must be Consistent (trigger={with_trigger})"
        );

        let (k_p5_sat, r_p5_sat) = classify_strict(&make_graph(&p5, 102, with_trigger));
        let o = r_p5_sat.expect("P_5 at max=102 must succeed");
        assert!(
            o.complete,
            "trigger={with_trigger}, excluded={:?}",
            k_p5_sat.excluded()
        );
        assert_eq!(
            o.consistency,
            Consistency::Consistent,
            "P_5 (χ=2) with ≥100 r.B and ≤102 r.⊤ must be Consistent (trigger={with_trigger})"
        );
    }

    // 36 (> 32) witnesses in the same `(r, ¬B)` bucket: 31 ordinary existentials
    // `A ⊑ ∃r.X_i` (`Disjoint(B, X_i)`) plus 5 rooted `r(a, w1..w5)` carrying a 5-cycle of
    // explicit `DifferentIndividuals` inequalities. Previously `idxs.len() <= 32` skipped
    // explicit-inequality scanning completely (100 + 1 <= 102, false Consistent).
    // With full `WitnessGraph` scanning, χ(C_5) = 3 forces 100 + 3 = 103 > 102 (Inconsistent)
    // and is Consistent at max = 103.
    let make_large_bucket_with_c5 = |max: u32| {
        let mut s = format!(
            "ClassAssertion(:A :a)\n\
             SubClassOf(:A ObjectMinCardinality(100 :r :B))\n\
             SubClassOf(:A ObjectMaxCardinality({max} :r owl:Thing))\n"
        );
        for i in 1..=31 {
            s.push_str(&format!(
                "DisjointClasses(:B :X{i})\n\
                 SubClassOf(:A ObjectSomeValuesFrom(:r :X{i}))\n"
            ));
        }
        for i in 1..=5 {
            s.push_str(&format!(
                "ObjectPropertyAssertion(:r :a :w{i})\n\
                 ClassAssertion(ObjectComplementOf(:B) :w{i})\n"
            ));
        }
        for (i, j) in [(1, 2), (2, 3), (3, 4), (4, 5), (5, 1)] {
            s.push_str(&format!("DifferentIndividuals(:w{i} :w{j})\n"));
        }
        s
    };
    let ax_unsat = parse(&make_large_bucket_with_c5(102));
    let mut k_l_unsat = Classifier::of(&ax_unsat);
    let o_l_unsat = k_l_unsat
        .classify(&Limits {
            strict: true,
            threads: 1,
            ..Limits::default()
        })
        .expect("36 witnesses + C_5 at max=102 must succeed");
    assert!(o_l_unsat.complete, "excluded={:?}", k_l_unsat.excluded());
    assert_eq!(o_l_unsat.consistency, Consistency::Inconsistent);

    let ax_sat = parse(&make_large_bucket_with_c5(103));
    let mut k_l_sat = Classifier::of(&ax_sat);
    let o_l_sat = k_l_sat
        .classify(&Limits {
            strict: true,
            threads: 1,
            ..Limits::default()
        })
        .expect("36 witnesses + C_5 at max=103 must succeed");
    assert!(o_l_sat.complete, "excluded={:?}", k_l_sat.excluded());
    assert_eq!(o_l_sat.consistency, Consistency::Consistent);
}
