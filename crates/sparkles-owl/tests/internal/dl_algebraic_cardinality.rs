//! Comprehensive tests for OWL 2 DL algebraic cardinality reasoning (F24, item 603).
//!
//! Covers:
//! - Large cardinality bounds (`n = 100`, `1_000`, `100_000`, `1_000_000`) verifying O(poly)
//!   runtime/memory independent of `n` and `m`.
//! - Overlapping qualified restrictions, complement partitions, union/conjunction fillers,
//!   TBox covering clauses, and pigeonhole clashes.
//! - Exact cardinality and odd-parity branch-and-bound integrality gaps at `n = 100_001`.
//! - Forced lower bounds, forced upper bounds, forced universals (`∀R.C`), forced exact
//!   cardinalities, and guarded negative cardinality subsumptions.
//! - Role hierarchy, disjoint roles, role ranges, inverse property domains, active universals,
//!   and inferred filler disjointness/unsatisfiability via forced overlap existentials.
//! - Large data-property cardinality bounds in `dtcheck`.

use crate::classify::{Classifier, Limits};
use crate::model::{Axiom, Class};
use crate::ofn_read;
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

fn classify_counting(body: &str) -> (Classifier, crate::classify::Classification) {
    let ax = parse(body);
    let mut k = Classifier::of(&ax);
    let limits = Limits {
        threads: 1,
        counting: true,
        ..Limits::default()
    };
    let out = k.classify(&limits).expect("classification succeeded");
    (k, out)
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
    // Small pigeonhole (n=10) that combinatorially explodes naive tableau rules.
    let small_unsat = "
        SubClassOf(:A ObjectMinCardinality(10 :r owl:Thing))
        SubClassOf(:A ObjectMaxCardinality(4 :r :B))
        SubClassOf(:A ObjectMaxCardinality(5 :r ObjectComplementOf(:B)))
    ";
    let (k_su, out_su) = classify_counting(small_unsat);
    assert!(out_su.complete, "excluded={:?}", k_su.excluded());
    assert!(!out_su.stats.dl_counting_over);
    assert!(out_su.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    // Large pigeonhole (n = 100_000): 40_000 + 59_999 < 100_000 -> UNSAT, 40_000 + 60_000 -> SAT.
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
    // >= 10 r.(B ⊓ C) + <= 4 r.B + <= 5 r.C -> UNSAT (both at small and large scale).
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

    // Union cover clash: >= 100_000 r.(B ⊔ C) + <= 40_000 r.B + <= 59_999 r.C -> UNSAT;
    // changing 59_999 -> 60_000 -> SAT.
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

    // Disjoint fillers: >= 60_000 r.B + >= 50_000 r.C + Disjoint(B, C) + <= 109_999 r.Thing -> UNSAT;
    // <= 110_000 r.Thing -> SAT.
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

    // Three-way TBox covering clause: Thing ⊑ B ⊔ C ⊔ D.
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
    // Disjoint B, C, D with exact counts:
    //   |r.(B ⊔ C)| = N, |r.(C ⊔ D)| = N, |r.(B ⊔ D)| = N.
    // LP solution is (N/2, N/2, N/2). When N = 100_001 is odd, no integer solution exists!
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

    // Even N = 100_000 has exact integer solution (50_000, 50_000, 50_000) -> SAT.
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
    // 1. Forced lower bound: >= 100_000 r.Thing + <= 40_000 r.(¬B) => >= 60_000 r.B (not >= 60_001).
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

    // 2. Forced universal: >= 100_000 r.B + <= 100_000 r.Thing => ∀r.B.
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

    // 3. Forced upper bound: <= 40_000 r.B + <= 50_000 r.(¬B) => <= 90_000 r.Thing (not <= 89_999).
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

    // 4. Forced exact cardinality: >= 100_000 r.Thing + <= 40_000 r.B + <= 60_000 r.(¬B) => =40_000 r.B.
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

    // 5. Guarded negative cardinality subsumption.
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
}

#[test]
fn role_hierarchy_disjoint_roles_ranges_inverses_and_universals() {
    // Disjoint subroles: s ⊑ r, t ⊑ r, Disjoint(s, t).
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

    // Role hierarchy + filler subsumption entailment: s ⊑ r, B ⊑ C, >= 50_000 s.B => >= 50_000 r.C.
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

    // Inverse property domain acting as range of `r` + universal interaction.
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

    // Active universal ∀r.C prunes ¬C regions.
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
    // B and C are NOT told disjoint; their disjointness is inferred via `:s` and `:P`.
    // >= 100_000 r.B + >= 100_000 r.C + <= 150_000 r.Thing forces >= 50_000 in (B ⊓ C),
    // emitting ∃r.(B ⊓ C) which derives ⊥!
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

    // Relaxing <= 150_000 to <= 200_000 requires 0 overlap -> SAT!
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

    // Inferred single-filler unsatisfiability: B ⊑ ⊥ is inferred via `:s` and `:P`,
    // and >= 100_000 r.Thing + <= 40_000 r.(¬B) forces >= 60_000 r.B -> emits ∃r.B -> A ⊑ ⊥!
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
    // Previously `dtcheck::solve` stepped `x -= 1` one by one and hit `Bounds::nodes = 100_000`!
    // With our algebraic Simplex + B&B solver, 100_000 solves in microseconds.
    let data_unsat = "
        SubClassOf(:A DataMinCardinality(100000 :d xsd:integer))
        SubClassOf(:A DataMaxCardinality(40000 :d DatatypeRestriction(xsd:integer xsd:minInclusive \"0\"^^xsd:integer)))
        SubClassOf(:A DataMaxCardinality(59999 :d DatatypeRestriction(xsd:integer xsd:maxExclusive \"0\"^^xsd:integer)))
    ";
    let t0 = Instant::now();
    let (k_u, out_u) = classify_counting(data_unsat);
    let dt = t0.elapsed();
    assert!(out_u.complete, "excluded={:?}", k_u.excluded());
    assert!(
        out_u.taxonomy.is_subclass(&c("A"), &Class::nothing()),
        "100_000 data values with <= 40_000 non-negative and <= 59_999 negative must derive A ⊑ ⊥"
    );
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
    use crate::classify::Consistency;

    // 1. Rooted inconsistency via large algebraic cardinality clash on an asserted individual.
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
            counting: true,
            rooted: true,
            ..Limits::default()
        })
        .expect("rooted classify");
    assert_eq!(out.consistency, Consistency::Inconsistent);

    // 2. FunctionalObjectProperty + large minimum + disjunction derives clash.
    let func_clash = "
        FunctionalObjectProperty(:r)
        SubClassOf(:A ObjectMinCardinality(100000 :r :B))
        SubClassOf(:X ObjectUnionOf(:Y :Z))
    ";
    let (_, out_f) = classify_counting(func_clash);
    assert!(out_f.complete);
    assert!(out_f.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    // 3. Incremental addition & removal of a tightening large-cardinality bound.
    let base = parse(
        "SubClassOf(:A ObjectMinCardinality(100000 :r owl:Thing))
         SubClassOf(:A ObjectMaxCardinality(40000 :r :B))
         SubClassOf(:A ObjectMaxCardinality(60000 :r ObjectComplementOf(:B)))",
    );
    let tighten = parse("SubClassOf(:A ObjectMaxCardinality(59999 :r ObjectComplementOf(:B)))");
    let mut inc = Classifier::of(&base);
    let lim = Limits {
        threads: 1,
        counting: true,
        ..Limits::default()
    };
    let out_base = inc.classify(&lim).unwrap();
    assert!(!out_base.taxonomy.is_subclass(&c("A"), &Class::nothing()));
    inc.add(tighten.iter());
    let out_tight = inc.classify(&lim).unwrap();
    assert!(out_tight.taxonomy.is_subclass(&c("A"), &Class::nothing()));
    inc.remove(tighten.iter());
    let out_restored = inc.classify(&lim).unwrap();
    assert!(!out_restored.taxonomy.is_subclass(&c("A"), &Class::nothing()));

    // 4. Multi-threaded parity (`threads = 1` vs `threads = 4`).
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
            counting: true,
            ..Limits::default()
        })
        .unwrap();
    let mut k4 = Classifier::of(&mt_ax);
    let o4 = k4
        .classify(&Limits {
            threads: 4,
            counting: true,
            ..Limits::default()
        })
        .unwrap();
    assert_eq!(o1.taxonomy, o4.taxonomy);
    assert!(o4.taxonomy.is_subclass(&c("A"), &Class::nothing()));
    assert!(o4.taxonomy.is_subclass(&c("K"), &c("AtLeast60k")));
}

