use super::*;
use std::fmt::Write;
use std::sync::atomic::Ordering;

fn ontology(body: &str) -> Vec<Axiom> {
    let text = format!(
        "Prefix(:=<urn:t:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>) Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>) Ontology({body})"
    );
    crate::ofn_read::parse(&text)
        .unwrap()
        .axioms
        .into_iter()
        .collect()
}

fn class(n: &str) -> Class {
    Class::new(format!("urn:t:{n}"))
}

fn scratch<T>(f: impl FnOnce(&Scratch<'_>) -> T) -> T {
    let limits = Limits::default();
    let admit = |n: usize| n <= 1 << 28;
    let meter = Meter::new(Some(&admit));
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let res = f(&s);
    assert_eq!(meter.live(), 0, "meter must return to zero after scratch");
    res
}

fn sat_mode(body: &str, name: &str, mode: CountedMode) -> Option<bool> {
    let axioms = ontology(body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mark = s.meter.mark();
        let Some(mut kb) = Kb::read_with_mode(&rows, mode, s).unwrap() else {
            assert_eq!(s.meter.mark(), mark);
            return None;
        };
        let a = kb
            .intern(Con::Atom(*kb.atom_of.get(&class(name))?), s)
            .unwrap();
        let mut work = WORK;
        let mut atoms = Vec::new();
        let res = test(&mut kb, &[a], &mut atoms, &mut work, &mut 0, s).unwrap();
        kb.mem.free(s);
        assert_eq!(s.meter.mark(), mark);
        res
    })
}

fn entails_mode(body: &str, sub: &str, sup: &str, mode: CountedMode) -> Option<bool> {
    let axioms = ontology(body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mark = s.meter.mark();
        let Some(mut kb) = Kb::read_with_mode(&rows, mode, s).unwrap() else {
            assert_eq!(s.meter.mark(), mark);
            return None;
        };
        let a = kb
            .intern(Con::Atom(*kb.atom_of.get(&class(sub))?), s)
            .unwrap();
        let b = kb
            .intern(Con::Not(*kb.atom_of.get(&class(sup))?), s)
            .unwrap();
        let mut work = WORK;
        let mut atoms = Vec::new();
        let res = test(&mut kb, &[a, b], &mut atoms, &mut work, &mut 0, s).unwrap();
        kb.mem.free(s);
        assert_eq!(s.meter.mark(), mark);
        res.map(|sat| !sat)
    })
}

type SettleSummary = (bool, Vec<(String, String)>, Vec<(String, String)>);

/// Normalizes `FullAnswer` into `(consistent, sorted_subsumptions, sorted_ind_types)` for exact parity checks.
fn settle_summary(body: &str, mode: CountedMode) -> Option<SettleSummary> {
    let axioms = ontology(body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    let mut sat = Saturation::new();
    let low = sat
        .classify(
            &rows,
            None,
            &Limits {
                bounds: false,
                threads: 1,
                ..Limits::default()
            },
        )
        .unwrap();
    let mut named_inds: Vec<NamedIndividual> = Vec::new();
    for ax in &rows {
        let _ = visit_axiom_entities(ax, &mut |e| {
            if let EntityRef::NamedIndividual(n) = e {
                named_inds.push(n.clone());
            }
            Ok::<(), Error>(())
        });
    }
    named_inds.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    named_inds.dedup();
    let ind_refs: Vec<&NamedIndividual> = named_inds.iter().collect();

    scratch(|s| {
        let before_low = s.meter.mark();
        let low_rows = closure(&low.taxonomy, false, s).unwrap().unwrap();
        let low_types = super::super::types(&sat, &low.taxonomy, &ind_refs, false, s)
            .unwrap()
            .unwrap_or_default();
        let before_settle = s.meter.mark();
        let ans = settle_full_with_mode(
            &rows,
            &low.taxonomy,
            &low_rows,
            &ind_refs,
            &low_types,
            None,
            None,
            mode,
            s,
        )
        .unwrap();
        let summary = match ans {
            None => {
                assert_eq!(s.meter.mark(), before_settle);
                None
            }
            Some(FullAnswer::Inconsistent(_)) => {
                assert_eq!(s.meter.mark(), before_settle);
                Some((false, Vec::new(), Vec::new()))
            }
            Some(FullAnswer::Consistent(proved, _)) => {
                // Re-run lower-bound + proved axioms to get canonical closure (exact taxonomy & types).
                let mut all_axioms: Vec<K> = rows.iter().map(|&k| k.clone()).collect();
                all_axioms.extend(proved.iter().cloned());
                let all_refs: Vec<&K> = all_axioms.iter().collect();
                let mut sat2 = Saturation::new();
                let full = sat2
                    .classify(
                        &all_refs,
                        None,
                        &Limits {
                            bounds: false,
                            threads: 1,
                            ..Limits::default()
                        },
                    )
                    .unwrap();
                let mut subs = Vec::new();
                for cls in full.taxonomy.classes() {
                    if let Some(n) = full.taxonomy.node_of(cls) {
                        for sup_node in full.taxonomy.ancestors(n) {
                            for sup_cls in &full.taxonomy.node(sup_node).classes {
                                subs.push((cls.as_str().to_string(), sup_cls.as_str().to_string()));
                            }
                        }
                    }
                }
                subs.sort();
                subs.dedup();
                let mut itypes = Vec::new();
                for ax in &proved {
                    if let K::ClassAssertion(C::Class(c), Individual::Named(ind)) = ax {
                        itypes.push((ind.as_str().to_string(), c.as_str().to_string()));
                    }
                }
                itypes.sort();
                itypes.dedup();
                let proved_bytes = vec_bytes(&proved).saturating_add(heap(&proved));
                drop(proved);
                s.meter.free(proved_bytes);
                assert_eq!(s.meter.mark(), before_settle);
                Some((true, subs, itypes))
            }
        };
        drop(low_types);
        drop(low_rows);
        s.meter.free(s.meter.mark().saturating_sub(before_low));
        summary
    })
}

// ============================================================================
// Acceptance Test 1: ExplicitOnly vs CountedOnly Parity (0, 1, 2, 31, 32)
// ============================================================================

#[test]
fn acceptance_1_explicit_vs_counted_parity() {
    // 1a. Exact/Min/Max bounds 0, 1, 2, 31 (and Min 32) SAT/UNSAT parity.
    for n in [0u32, 1, 2, 31] {
        let body = format!(
            "Declaration(ObjectProperty(:r))
             SubClassOf(:Exact ObjectExactCardinality({n} :r :F))
             SubClassOf(:MinN ObjectMinCardinality({n} :r :F))
             SubClassOf(:MaxN ObjectMaxCardinality({n} :r :F))
             SubClassOf(:Clash ObjectIntersectionOf(ObjectMinCardinality({n1} :r :F) ObjectMaxCardinality({n} :r :F)))
             SubClassOf(:Tight ObjectIntersectionOf(:MinN :MaxN))",
            n1 = n + 1,
        );
        for cls in ["Exact", "MinN", "MaxN", "Clash", "Tight"] {
            let exp = sat_mode(&body, cls, CountedMode::ExplicitOnly);
            let cnt = sat_mode(&body, cls, CountedMode::CountedOnly);
            assert_eq!(exp, cnt, "SAT parity mismatch for n={n}, class={cls}");
            assert!(exp.is_some());
        }
        assert_eq!(
            sat_mode(&body, "Clash", CountedMode::CountedOnly),
            Some(false)
        );
        assert_eq!(
            sat_mode(&body, "Exact", CountedMode::CountedOnly),
            Some(true)
        );
    }

    // 1b. Min 32 parity (ExplicitOnly allows Min <= 32, rejects Max/Exact >= 32; CountedOnly handles both).
    let min32 = "
        SubClassOf(:M32 ObjectMinCardinality(32 :r :F))
        SubClassOf(:M32Clash ObjectIntersectionOf(ObjectMinCardinality(32 :r :F) ObjectMaxCardinality(31 :r :F)))
    ";
    assert_eq!(
        sat_mode(min32, "M32", CountedMode::ExplicitOnly),
        sat_mode(min32, "M32", CountedMode::CountedOnly)
    );
    assert_eq!(
        sat_mode(min32, "M32Clash", CountedMode::ExplicitOnly),
        sat_mode(min32, "M32Clash", CountedMode::CountedOnly)
    );
    assert_eq!(
        sat_mode(min32, "M32Clash", CountedMode::CountedOnly),
        Some(false)
    );

    // 1c. Full taxonomy, consistency, and individual-type parity across rich small ontologies.
    let cases = [
        // Qualified bounds + disjunction + disjointness + role hierarchy + observer
        "SubObjectPropertyOf(:s :r)
         DisjointClasses(:B :C)
         SubClassOf(:A ObjectIntersectionOf(ObjectExactCardinality(2 :r owl:Thing)
             ObjectAllValuesFrom(:r ObjectUnionOf(:B :C))
             ObjectMaxCardinality(1 :r :B)
             ObjectMaxCardinality(1 :r :C)))
         SubClassOf(ObjectSomeValuesFrom(:r :B) :HasB)
         SubClassOf(ObjectSomeValuesFrom(:r :C) :HasC)
         SubClassOf(:Bad ObjectIntersectionOf(ObjectSomeValuesFrom(:s :B) ObjectAllValuesFrom(:r :C)))
         ClassAssertion(:A :a1)",
        // Nominals + hasValue + exact counts + DifferentIndividuals
        "DisjointClasses(:B :C)
         ClassAssertion(:B :n1)
         ClassAssertion(:C :n2)
         DifferentIndividuals(:n1 :n2)
         SubClassOf(:P ObjectIntersectionOf(ObjectHasValue(:r :n1) ObjectExactCardinality(1 :r :B)))
         SubClassOf(:Q ObjectIntersectionOf(ObjectHasValue(:r :n1) ObjectMaxCardinality(1 :r owl:Thing) ObjectSomeValuesFrom(:r :C)))
         ClassAssertion(:P :x)",
        // Inconsistent ABox via cardinality + DifferentIndividuals
        "ObjectPropertyAssertion(:r :hub :n1)
         ObjectPropertyAssertion(:r :hub :n2)
         DifferentIndividuals(:n1 :n2)
         ClassAssertion(ObjectMaxCardinality(1 :r owl:Thing) :hub)",
        // Consistent ABox merging two non-distinct individuals via <=1
        "ObjectPropertyAssertion(:r :hub :n1)
         ObjectPropertyAssertion(:r :hub :n2)
         ClassAssertion(:B :n1)
         ClassAssertion(ObjectMaxCardinality(1 :r owl:Thing) :hub)",
        // Complex filler observer + domain + range
        "ObjectPropertyDomain(:r :Dom)
         ObjectPropertyRange(:r :Rng)
         SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:B :Rng)) :Hit)
         SubClassOf(:Src ObjectSomeValuesFrom(:r :B))
         ClassAssertion(:Src :i0)",
    ];

    for (idx, body) in cases.iter().enumerate() {
        let exp = settle_summary(body, CountedMode::ExplicitOnly);
        let cnt = settle_summary(body, CountedMode::CountedOnly);
        assert!(exp.is_some(), "case {idx} should succeed in ExplicitOnly");
        assert_eq!(exp, cnt, "full parity mismatch on case {idx}");
    }

    // 1d. `settle_with_mode` (class module settling) parity on a consistent class hierarchy case.
    let mod_axioms = ontology(cases[0]);
    let mod_rows: Vec<&K> = mod_axioms.iter().map(|a| &a.kind).collect();
    let mut sat = Saturation::new();
    let low = sat
        .classify(
            &mod_rows,
            None,
            &Limits {
                bounds: false,
                threads: 1,
                ..Limits::default()
            },
        )
        .unwrap();
    let seed_classes: Vec<Class> = low.taxonomy.classes().cloned().collect();
    let seed_refs: Vec<&Class> = seed_classes.iter().collect();
    scratch(|s| {
        let before_low = s.meter.mark();
        let low_rows = closure(&low.taxonomy, false, s).unwrap().unwrap();
        let (exp_out, _) = settle_with_mode(
            &mod_rows,
            &seed_refs,
            true,
            &low.taxonomy,
            &low_rows,
            None,
            CountedMode::ExplicitOnly,
            s,
        )
        .unwrap()
        .expect("settle ExplicitOnly should succeed");
        let (cnt_out, _) = settle_with_mode(
            &mod_rows,
            &seed_refs,
            true,
            &low.taxonomy,
            &low_rows,
            None,
            CountedMode::CountedOnly,
            s,
        )
        .unwrap()
        .expect("settle CountedOnly should succeed");
        let exp_set: std::collections::BTreeSet<String> =
            exp_out.iter().map(|k| format!("{k:?}")).collect();
        let cnt_set: std::collections::BTreeSet<String> =
            cnt_out.iter().map(|k| format!("{k:?}")).collect();
        assert_eq!(exp_set, cnt_set, "settle_with_mode parity mismatch");
        let exp_b = vec_bytes(&exp_out).saturating_add(heap(&exp_out));
        let cnt_b = vec_bytes(&cnt_out).saturating_add(heap(&cnt_out));
        drop(exp_out);
        drop(cnt_out);
        s.meter.free(exp_b.saturating_add(cnt_b));
        drop(low_rows);
        s.meter.free(s.meter.mark().saturating_sub(before_low));
    });
}

// ============================================================================
// Acceptance Test 2: Large & Nested Cardinalities + u32::MAX Overflow Guard
// ============================================================================

#[test]
fn acceptance_2_large_nested_and_u32_max() {
    let body = "
        SubClassOf(:A ObjectIntersectionOf(
            ObjectMinCardinality(1000000 :r :F)
            ObjectMaxCardinality(1000000 :r :F)))
        SubClassOf(:F ObjectSomeValuesFrom(:s :G))
        SubClassOf(:F ObjectExactCardinality(500000 :s :H))
    ";
    let axioms = ontology(body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mark = s.meter.mark();
        let mut kb = Kb::read(&rows, s)
            .unwrap()
            .expect("Auto should admit large card");
        assert!(
            kb.counted.active,
            "Auto mode must activate counted proxy mode"
        );
        let a_con = kb.intern(Con::Atom(kb.atom_of[&class("A")]), s).unwrap();
        let mut work = WORK;
        let mut search = Search::new(&mut kb, s, &mut work);
        assert_eq!(search.run(&[a_con], true, None).unwrap(), Some(true));
        // Bounded proxy node count independent of 1_000_000 and 500_000!
        assert!(
            search.st.nodes.len() <= 16,
            "expected bounded proxy nodes, got {}",
            search.st.nodes.len()
        );
        drop(search);
        kb.mem.free(s);
        assert_eq!(s.meter.mark(), mark);
    });

    // Adding `F ⊑ <=499_999 s.H` makes `A` UNSAT.
    let unsat_body = format!("{body} SubClassOf(:F ObjectMaxCardinality(499999 :s :H))");
    assert_eq!(sat_mode(&unsat_body, "A", CountedMode::Auto), Some(false));

    // `¬(<=4_294_967_295 r.F)` complement (`4_294_967_296`) must never overflow!
    let max_u32_body = "
        SubClassOf(:OverU32Max ObjectComplementOf(ObjectMaxCardinality(4294967295 :r :F)))
        SubClassOf(:OverClash ObjectIntersectionOf(
            ObjectComplementOf(ObjectMaxCardinality(4294967295 :r :F))
            ObjectMaxCardinality(4294967295 :r :F)))
    ";
    assert_eq!(
        sat_mode(max_u32_body, "OverU32Max", CountedMode::Auto),
        Some(true)
    );
    assert_eq!(
        sat_mode(max_u32_body, "OverClash", CountedMode::Auto),
        Some(false)
    );
}

// ============================================================================
// Acceptance Test 3: Uniform-Copy, Observers, Domain, Range, Guarded & Late Universal
// ============================================================================

#[test]
fn acceptance_3_uniform_copy_and_observers() {
    let body = "
        DisjointClasses(:B :C)
        SubClassOf(:Uniform ObjectIntersectionOf(
            ObjectExactCardinality(2 :r owl:Thing)
            ObjectAllValuesFrom(:r ObjectUnionOf(:B :C))
            ObjectMaxCardinality(1 :r :B)
            ObjectMaxCardinality(1 :r :C)))
        SubObjectPropertyOf(:s :r)
        SubClassOf(ObjectSomeValuesFrom(:r :F) :D)
        SubClassOf(:ObsClash ObjectIntersectionOf(
            ObjectMinCardinality(1 :s :F)
            ObjectComplementOf(:D)))
        ObjectPropertyDomain(:domR :DomC)
        SubObjectPropertyOf(:domS :domR)
        SubClassOf(:DomClash ObjectIntersectionOf(
            ObjectMinCardinality(1 :domS owl:Thing)
            ObjectComplementOf(:DomC)))
        ObjectPropertyRange(:rngR :RngC)
        SubObjectPropertyOf(:rngS :rngR)
        SubClassOf(:RngClash ObjectIntersectionOf(
            ObjectMinCardinality(1 :rngS owl:Thing)
            ObjectAllValuesFrom(:rngR ObjectComplementOf(:RngC))))
        SubClassOf(ObjectIntersectionOf(:Guard ObjectSomeValuesFrom(:r :F)) :GuardedD)
        SubClassOf(:GuardedClash ObjectIntersectionOf(:Guard ObjectMinCardinality(1 :s :F) ObjectComplementOf(:GuardedD)))
        SubClassOf(:UnguardedSat ObjectIntersectionOf(ObjectComplementOf(:Guard) ObjectMinCardinality(1 :s :F) ObjectComplementOf(:GuardedD)))
        SubClassOf(:LateTrigger ObjectAllValuesFrom(:lateR ObjectComplementOf(:LateF)))
        SubClassOf(ObjectSomeValuesFrom(:lateR :LateF) :LateTrigger)
        SubClassOf(:LateUnivClash ObjectMinCardinality(1000 :lateR :LateF))
    ";
    assert_eq!(
        sat_mode(body, "Uniform", CountedMode::CountedOnly),
        Some(true)
    );
    assert_eq!(
        sat_mode(body, "ObsClash", CountedMode::CountedOnly),
        Some(false)
    );
    assert_eq!(
        sat_mode(body, "DomClash", CountedMode::CountedOnly),
        Some(false)
    );
    assert_eq!(
        sat_mode(body, "RngClash", CountedMode::CountedOnly),
        Some(false)
    );
    assert_eq!(
        sat_mode(body, "GuardedClash", CountedMode::CountedOnly),
        Some(false)
    );
    assert_eq!(
        sat_mode(body, "UnguardedSat", CountedMode::CountedOnly),
        Some(true)
    );
    assert_eq!(
        sat_mode(body, "LateUnivClash", CountedMode::Auto),
        Some(false)
    );
}

// ============================================================================
// Acceptance Test 4: Role Hierarchy, Named Anchors & IFP Counterexample
// ============================================================================

#[test]
fn acceptance_4_hierarchy_anchors_and_ifp() {
    // Role hierarchy: compatible vs disjoint subroles.
    let compat = "
        SubObjectPropertyOf(:s :r)
        SubObjectPropertyOf(:t :r)
        SubClassOf(:A ObjectIntersectionOf(
            ObjectMinCardinality(1 :s owl:Thing)
            ObjectMinCardinality(1 :t owl:Thing)
            ObjectMaxCardinality(1 :r owl:Thing)))
    ";
    assert_eq!(sat_mode(compat, "A", CountedMode::CountedOnly), Some(true));
    let disj = format!("{compat} DisjointObjectProperties(:s :t)");
    assert_eq!(sat_mode(&disj, "A", CountedMode::CountedOnly), Some(false));

    // Large role hierarchy (`subevent` + subproperty).
    let large_hier = "
        SubObjectPropertyOf(:subSub :subevent)
        SubObjectPropertyOf(:otherSub :subevent)
        SubClassOf(:BigCompat ObjectIntersectionOf(
            ObjectExactCardinality(1000000 :subevent owl:Thing)
            ObjectMinCardinality(600000 :subSub owl:Thing)
            ObjectMinCardinality(600000 :otherSub owl:Thing)))
    ";
    assert_eq!(
        sat_mode(large_hier, "BigCompat", CountedMode::Auto),
        Some(true)
    );
    let large_disj = format!("{large_hier} DisjointObjectProperties(:subSub :otherSub)");
    assert_eq!(
        sat_mode(&large_disj, "BigCompat", CountedMode::Auto),
        Some(false)
    );

    // `hasValue(r, a)` + exact count & `=1 r.F, F ⊑ {a}`.
    let anchors = "
        ClassAssertion(:B :a)
        DisjointClasses(:B :C)
        SubClassOf(:HVExact1 ObjectIntersectionOf(ObjectHasValue(:r :a) ObjectExactCardinality(1 :r :B)))
        SubClassOf(:HVExact2 ObjectIntersectionOf(ObjectHasValue(:r :a) ObjectExactCardinality(2 :r :B)))
        SubClassOf(:HVClash ObjectIntersectionOf(
            ObjectHasValue(:r :a)
            ObjectMaxCardinality(1 :r owl:Thing)
            ObjectMinCardinality(1 :r :C)))
        SubClassOf(:F ObjectOneOf(:a))
        SubClassOf(:NomWitness1 ObjectExactCardinality(1 :r :F))
        SubClassOf(:NomWitness2 ObjectExactCardinality(2 :r :F))
    ";
    assert_eq!(
        sat_mode(anchors, "HVExact1", CountedMode::CountedOnly),
        Some(true)
    );
    assert_eq!(
        sat_mode(anchors, "HVExact2", CountedMode::CountedOnly),
        Some(true)
    );
    assert_eq!(
        sat_mode(anchors, "HVClash", CountedMode::CountedOnly),
        Some(false)
    );
    assert_eq!(
        sat_mode(anchors, "NomWitness1", CountedMode::CountedOnly),
        Some(true)
    );
    assert_eq!(
        sat_mode(anchors, "NomWitness2", CountedMode::CountedOnly),
        Some(false)
    );

    // Two names with and without `DifferentIndividuals` (no UNA).
    let two_names = "
        SubClassOf(:F ObjectOneOf(:a))
        SubClassOf(:G ObjectOneOf(:b))
        SubClassOf(:MergeNeeded ObjectIntersectionOf(
            ObjectMinCardinality(1 :r :F)
            ObjectMinCardinality(1 :r :G)
            ObjectMaxCardinality(1 :r owl:Thing)))
        SubClassOf(:HVMerge ObjectIntersectionOf(
            ObjectHasValue(:r :a)
            ObjectHasValue(:r :b)
            ObjectMaxCardinality(1 :r owl:Thing)))
    ";
    assert_eq!(
        sat_mode(two_names, "MergeNeeded", CountedMode::CountedOnly),
        Some(true)
    );
    assert_eq!(
        sat_mode(two_names, "HVMerge", CountedMode::CountedOnly),
        Some(true)
    );
    let two_names_diff = format!("{two_names} DifferentIndividuals(:a :b)");
    assert_eq!(
        sat_mode(&two_names_diff, "MergeNeeded", CountedMode::CountedOnly),
        Some(false)
    );
    assert_eq!(
        sat_mode(&two_names_diff, "HVMerge", CountedMode::CountedOnly),
        Some(false)
    );

    // Inverse-functional counterexample (`>=2 r.F, F ⊑ ∃s.{a}, IFP(s)`):
    // Symbolic mode must decline admission; explicit path solves `<= 32` soundly as UNSAT,
    // and large `>=100` declines cleanly rather than claiming SAT.
    let ifp_small = "
        InverseFunctionalObjectProperty(:s)
        SubClassOf(:F ObjectHasValue(:s :a))
        SubClassOf(:A ObjectMinCardinality(2 :r :F))
    ";
    let axioms = ontology(ifp_small);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mut kb = Kb::read_with_mode(&rows, CountedMode::CountedOnly, s)
            .unwrap()
            .expect("explicit SROIQ(D) still reads IFP <= 32");
        assert!(
            !kb.counted.admitted,
            "IFP must be excluded from symbolic counted admission"
        );
        assert!(!kb.counted.active);
        kb.mem.free(s);
    });
    assert_eq!(sat_mode(ifp_small, "A", CountedMode::Auto), Some(false));

    let ifp_large = "
        InverseFunctionalObjectProperty(:s)
        SubClassOf(:F ObjectHasValue(:s :a))
        SubClassOf(:A ObjectMinCardinality(100 :r :F))
    ";
    assert_eq!(sat_mode(ifp_large, "A", CountedMode::Auto), None);
}

// ============================================================================
// Acceptance Test 5: Learning, Rollback, Cyclic SCCs & `used_blocking` Cache Skip
// ============================================================================

#[test]
fn acceptance_5_learning_rollback_and_cyclic_sccs() {
    // Failing disjunct + rollback.
    let disj_rollback = "
        SubClassOf(:A ObjectUnionOf(
            ObjectIntersectionOf(ObjectExactCardinality(1000000 :r :B) ObjectAllValuesFrom(:r ObjectComplementOf(:B)))
            ObjectExactCardinality(1000000 :r :C)))
    ";
    assert_eq!(sat_mode(disj_rollback, "A", CountedMode::Auto), Some(true));

    // Local-clash cut learning (never retries 999,999 numeric variants).
    let local_cut = "
        SubClassOf(:A ObjectIntersectionOf(
            ObjectExactCardinality(1000000 :r owl:Thing)
            ObjectAllValuesFrom(:r ObjectUnionOf(:B :C))))
        SubClassOf(:B ObjectIntersectionOf(:P ObjectComplementOf(:P)))
    ";
    assert_eq!(sat_mode(local_cut, "A", CountedMode::Auto), Some(true));

    // Joint-column clash: `{+B}` alone is SAT and `{+C}` alone is SAT, only `{+B, +C}` together clashes!
    let joint_clash = "
        DisjointClasses(:D :E)
        SubClassOf(ObjectSomeValuesFrom(:r :B) :D)
        SubClassOf(ObjectSomeValuesFrom(:r :C) :E)
        SubClassOf(:A ObjectIntersectionOf(
            ObjectExactCardinality(1000000 :r owl:Thing)
            ObjectAllValuesFrom(:r ObjectUnionOf(:B :C))))
    ";
    assert_eq!(sat_mode(joint_clash, "A", CountedMode::Auto), Some(true));
    // Forcing BOTH `>=1 r.B` and `>=1 r.C` makes the joint clash genuinely UNSAT.
    let joint_unsat = format!(
        "{joint_clash} SubClassOf(:Both ObjectIntersectionOf(:A ObjectMinCardinality(1 :r :B) ObjectMinCardinality(1 :r :C)))"
    );
    assert_eq!(
        sat_mode(&joint_unsat, "Both", CountedMode::Auto),
        Some(false)
    );

    // Anchor rollback across a failing disjunct.
    let anchor_rollback = "
        ClassAssertion(:B :a)
        DisjointClasses(:B :C)
        SubClassOf(:A ObjectUnionOf(
            ObjectIntersectionOf(ObjectHasValue(:r :a) ObjectMaxCardinality(1 :r owl:Thing) ObjectMinCardinality(1 :r :C))
            ObjectExactCardinality(1000000 :r :C)))
    ";
    assert_eq!(
        sat_mode(anchor_rollback, "A", CountedMode::Auto),
        Some(true)
    );

    // Cyclic SCC (`X ⊑ =1_000_000 r.X`) terminates SAT via blocking AND `used_blocking` skips `ModelCache::harvest`!
    let cyclic_sat = "
        SubClassOf(:X ObjectExactCardinality(1000000 :r :X))
    ";
    let axioms = ontology(cyclic_sat);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mark = s.meter.mark();
        let mut kb = Kb::read(&rows, s).unwrap().unwrap();
        assert!(kb.counted.active);
        let x_con = kb.intern(Con::Atom(kb.atom_of[&class("X")]), s).unwrap();
        let mut cache = ModelCache::new();
        let mut atoms = Vec::new();
        let mut work = WORK;
        let sat = run_test(
            &mut kb,
            &[x_con],
            true,
            None,
            &mut atoms,
            Some(&mut cache),
            None,
            &mut work,
            &mut 0,
            s,
        )
        .unwrap();
        assert_eq!(sat, Some(true));
        assert!(
            cache.labels.is_empty(),
            "used_blocking must skip ModelCache::harvest on cyclic SCC"
        );
        cache.free(s.meter);
        kb.mem.free(s);
        assert_eq!(s.meter.mark(), mark);
    });

    // Cyclic SCC with forced `¬X` descendant is UNSAT!
    let cyclic_unsat_1 = "
        SubClassOf(:X ObjectExactCardinality(1000000 :r ObjectIntersectionOf(:X :Kill)))
        SubClassOf(:Kill ObjectAllValuesFrom(:r ObjectComplementOf(:X)))
    ";
    assert_eq!(
        sat_mode(cyclic_unsat_1, "X", CountedMode::Auto),
        Some(false)
    );

    let cyclic_unsat_2 = "
        SubClassOf(:X ObjectIntersectionOf(
            ObjectExactCardinality(1000000 :r :Y)
            ObjectAllValuesFrom(:r ObjectAllValuesFrom(:r ObjectComplementOf(:X)))))
        SubClassOf(:Y ObjectExactCardinality(1000000 :r :X))
    ";
    assert_eq!(
        sat_mode(cyclic_unsat_2, "X", CountedMode::Auto),
        Some(false)
    );
    assert_eq!(
        entails_mode(cyclic_unsat_2, "X", "Y", CountedMode::Auto),
        Some(true)
    );
}

// ============================================================================
// Acceptance Test 6: 67 Disjoint Fillers + Budget Fallback + Stop/Meter Accounting
// ============================================================================

#[test]
fn acceptance_6_67_disjoint_fillers_budget_and_stop_accounting() {
    let mut body = String::new();
    body.push_str("DisjointClasses(");
    for i in 0..67 {
        write!(body, ":F{i} ").unwrap();
    }
    body.push_str(") ");
    body.push_str("SubClassOf(:A ObjectExactCardinality(1000000 :r owl:Thing)) ");
    for i in 0..67 {
        write!(body, "SubClassOf(:A ObjectMinCardinality(10000 :r :F{i})) ").unwrap();
    }
    // 67 * 10_000 = 670_000 <= 1_000_000 -> SAT!
    assert_eq!(sat_mode(&body, "A", CountedMode::Auto), Some(true));

    // Adding `<=669_999 :r owl:Thing` makes it UNSAT!
    let unsat_body = format!("{body} SubClassOf(:A ObjectMaxCardinality(669999 :r owl:Thing))");
    assert_eq!(sat_mode(&unsat_body, "A", CountedMode::Auto), Some(false));

    // Intermediate told superclasses propagate disjointness cleanly (`Sub_i ⊑ Mid_i ⊑ F_i`).
    let mut inter_body = body.clone();
    for i in 0..67 {
        write!(
            inter_body,
            "SubClassOf(:Sub{i} :Mid{i}) SubClassOf(:Mid{i} :F{i}) "
        )
        .unwrap();
    }
    inter_body.push_str("SubClassOf(:InterA ObjectExactCardinality(1000000 :r owl:Thing)) ");
    for i in 0..67 {
        write!(
            inter_body,
            "SubClassOf(:InterA ObjectMinCardinality(10000 :r :Sub{i})) "
        )
        .unwrap();
    }
    assert_eq!(
        sat_mode(&inter_body, "InterA", CountedMode::Auto),
        Some(true)
    );
    let inter_unsat =
        format!("{inter_body} SubClassOf(:InterA ObjectMaxCardinality(669999 :r owl:Thing))");
    assert_eq!(
        sat_mode(&inter_unsat, "InterA", CountedMode::Auto),
        Some(false)
    );

    // Verify exact 68 target signatures via `enumerate_regions_pruned` from KB's told profile.
    let axioms = ontology(&body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mark = s.meter.mark();
        let mut kb = Kb::read(&rows, s).unwrap().unwrap();
        assert!(kb.counted.active);
        let a_con = kb.intern(Con::Atom(kb.atom_of[&class("A")]), s).unwrap();

        // Build interface & told directly for the 67 fillers and verify 68 regions.
        let mut preds = Vec::with_capacity(67);
        for i in 0..67 {
            let aid = kb.atom_of[&class(&format!("F{i}"))];
            preds.push(kb.intern(Con::Atom(aid), s).unwrap());
        }
        let mut work = WORK;
        let mut search = Search::new(&mut kb, s, &mut work);
        let (told, told_credit) = search
            .build_count_told(&preds)
            .expect("build_count_told should succeed");
        let iface = CountInterface {
            roles: vec![0],
            role_sup: vec![vec![0]],
            role_disjoint: vec![vec![]],
            preds,
            rows: vec![],
            observers: vec![],
            role_clauses: vec![],
            forced_false_anon: vec![],
            forced_true_anon: vec![],
            anchors: vec![],
        };
        let mut emitted = 0usize;
        let status = {
            let mut hooks = CountSolveHooks::new(&mut search.mem, search.s, search.work);
            dl_card::enumerate_regions_pruned(
                &iface,
                &told,
                CountBudget::default(),
                &mut hooks,
                |_| {
                    emitted += 1;
                    true
                },
            )
        };
        drop(told);
        search.mem.give(told_credit);
        assert_eq!(search.mem.other, 0);
        assert_eq!(status, RegionEnumStatus::Complete);
        assert_eq!(
            emitted, 68,
            "67 disjoint fillers must yield exactly 68 target signatures"
        );
        drop(search);

        // Tiny-budget unknown fallback: returns Ok(None) (never false UNSAT!) and restores meter.
        let mut work_tiny = WORK;
        let mut search_tiny = Search::new(&mut kb, s, &mut work_tiny);
        search_tiny.st.count.budget.max_regions = 10;
        assert_eq!(search_tiny.run(&[a_con], true, None).unwrap(), None);
        drop(search_tiny);

        // Tiny work budget stop restores meter cleanly.
        let mut work_small = 25usize;
        let mut atoms = Vec::new();
        let res_work = test(&mut kb, &[a_con], &mut atoms, &mut work_small, &mut 0, s).unwrap();
        assert_eq!(res_work, None);

        kb.mem.free(s);
        assert_eq!(s.meter.mark(), mark);
    });

    // Injected cancellation stop restores meter to entry mark.
    {
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel_cb = Arc::clone(&cancel);
        let limits = Limits {
            cancelled: Some(Arc::new(move || cancel_cb.load(Ordering::Relaxed))),
            ..Limits::default()
        };
        let admit = |n: usize| n <= 1 << 28;
        let meter = Meter::new(Some(&admit));
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let mark = s.meter.mark();
        let mut kb = Kb::read(&rows, &s).unwrap().unwrap();
        let a_con = kb.intern(Con::Atom(kb.atom_of[&class("A")]), &s).unwrap();
        cancel.store(true, Ordering::Relaxed);
        let mut work = WORK;
        let mut atoms = Vec::new();
        let res = test(&mut kb, &[a_con], &mut atoms, &mut work, &mut 0, &s);
        assert!(matches!(res, Err(Error::Cancelled)));
        kb.mem.free(&s);
        assert_eq!(s.meter.mark(), mark);
    }

    // Injected tight memory limit that passes KB setup + root setup and specifically hits
    // `Error::Memory` inside the counted solver, then restores meter cleanly to entry mark.
    {
        let limits = Limits::default();
        let meter_probe = Meter::new(None);
        let s_probe = Scratch {
            meter: &meter_probe,
            limits: &limits,
            work: Cell::new(0),
        };
        let mut kb_probe = Kb::read(&rows, &s_probe).unwrap().unwrap();
        let a_probe = kb_probe
            .intern(Con::Atom(kb_probe.atom_of[&class("A")]), &s_probe)
            .unwrap();
        let setup_peak = meter_probe.peak();
        let mut work_probe = WORK;
        let mut atoms_probe = Vec::new();
        assert_eq!(
            test(
                &mut kb_probe,
                &[a_probe],
                &mut atoms_probe,
                &mut work_probe,
                &mut 0,
                &s_probe
            )
            .unwrap(),
            Some(true)
        );
        let solve_peak = meter_probe.peak();
        kb_probe.mem.free(&s_probe);
        assert_eq!(meter_probe.live(), 0);
        assert!(
            solve_peak > setup_peak + CHUNK,
            "counted solve must reserve substantially above KB setup ({solve_peak} vs {setup_peak})"
        );

        // Set cap strictly above KB + initial Search setup (one CHUNK) and strictly below
        // full counted solver peak so failure occurs inside the counted solver, never setup.
        let tight_cap = setup_peak.saturating_add(CHUNK).min(solve_peak - 1);
        let admit = |n: usize| n <= tight_cap;
        let meter = Meter::new(Some(&admit));
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let mark = s.meter.mark();
        let mut kb = Kb::read(&rows, &s)
            .expect("Kb::read must fit under tight_cap")
            .expect("Kb::read must succeed");
        let a_con = kb
            .intern(Con::Atom(kb.atom_of[&class("A")]), &s)
            .expect("intern must fit under tight_cap");
        let after_setup = meter.peak();
        let mut work = WORK;
        let mut atoms = Vec::new();
        let res = test(&mut kb, &[a_con], &mut atoms, &mut work, &mut 0, &s);
        assert!(
            matches!(res, Err(Error::Memory { .. })),
            "expected Error::Memory inside counted solver under tight_cap, got {res:?}"
        );
        assert!(
            meter.peak() > after_setup,
            "solver must have entered and reserved memory beyond setup before hitting cap"
        );
        kb.mem.free(&s);
        assert_eq!(s.meter.mark(), mark);
    }
}

#[test]
fn build_count_told_meters_disjoint_pair_projection_and_uses_compact_groups() {
    let mut body = String::from(
        "Declaration(ObjectProperty(:r)) \
         Declaration(Class(:A)) Declaration(Class(:L)) Declaration(Class(:R)) \
         SubClassOf(ObjectIntersectionOf(:L :R) owl:Nothing) ",
    );
    let n = 40usize;
    let mut qcrs = Vec::with_capacity(2 * n);
    for i in 0..n {
        let _ = write!(
            body,
            "Declaration(Class(:L{i})) SubClassOf(:L{i} :L) \
             Declaration(Class(:R{i})) SubClassOf(:R{i} :R) "
        );
        qcrs.push(format!("ObjectMinCardinality(1 :r :L{i})"));
        qcrs.push(format!("ObjectMinCardinality(1 :r :R{i})"));
    }
    let _ = write!(
        body,
        "SubClassOf(:A ObjectIntersectionOf({}))",
        qcrs.join(" ")
    );
    let axioms = ontology(&body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();

    // 1. Compact group representation + live Ledger credit retention under unbounded meter.
    let (setup_live, setup_peak) = scratch(|s| {
        let mut kb = Kb::read_with_mode(&rows, CountedMode::CountedOnly, s)
            .unwrap()
            .unwrap();
        let mut preds = Vec::with_capacity(2 * n);
        for i in 0..n {
            let l_id = kb.atom_of[&class(&format!("L{i}"))];
            let r_id = kb.atom_of[&class(&format!("R{i}"))];
            preds.push(kb.intern(Con::Atom(l_id), s).unwrap());
            preds.push(kb.intern(Con::Atom(r_id), s).unwrap());
        }
        let kb_usage = (s.meter.live(), s.meter.peak());
        let mut work = WORK;
        let mut search = Search::new(&mut kb, s, &mut work);
        let (told, credit) = search
            .build_count_told(&preds)
            .expect("build_count_told should succeed under generous meter");
        assert!(
            told.disjoint.iter().all(Vec::is_empty),
            "pairwise disjointness must use compact groups rather than O(n²) pairs"
        );
        assert_eq!(
            told.disj_group_members.len(),
            1,
            "Disjoint(L, R) must produce exactly one compact 2-side group"
        );
        assert_eq!(
            told.disj_group_members[0].len(),
            2 * n,
            "compact group must hold 2n members instead of 2n² pairs"
        );
        assert!(credit > 0 && search.mem.other == credit);
        drop(told);
        search.mem.give(credit);
        assert_eq!(search.mem.other, 0);

        // 2. Width limit enforced BEFORE projection.
        search.st.count.budget.ilp.max_atoms = 10;
        let over = search.build_count_told(&preds);
        assert!(
            matches!(over, Err(Stop::Over)),
            "expected Stop::Over when preds exceed max_atoms, got {over:?}"
        );
        assert_eq!(search.mem.other, 0);

        drop(search);
        kb.mem.free(s);
        kb_usage
    });

    // 3. Tight Meter cap rejects `build_count_told` via `Error::Memory` and restores meter cleanly.
    let limits = Limits::default();
    // Reading the KB temporarily holds more than its retained representation.
    // Admit exactly the measured setup peak, then bound projection scratch.
    let cap = Cell::new(setup_peak);
    let admit = |bytes: usize| bytes <= cap.get();
    let meter = Meter::new(Some(&admit));
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let mark = s.meter.mark();
    let mut kb = Kb::read_with_mode(&rows, CountedMode::CountedOnly, &s)
        .expect("KB setup must fit its measured peak")
        .expect("KB must read");
    let mut preds = Vec::with_capacity(2 * n);
    for i in 0..n {
        let l_id = kb.atom_of[&class(&format!("L{i}"))];
        let r_id = kb.atom_of[&class(&format!("R{i}"))];
        preds.push(kb.intern(Con::Atom(l_id), &s).unwrap());
        preds.push(kb.intern(Con::Atom(r_id), &s).unwrap());
    }
    assert_eq!(s.meter.live(), setup_live);
    cap.set(setup_live.checked_add(512).unwrap());
    let mut work = WORK;
    let mut search = Search::new(&mut kb, &s, &mut work);
    let res = search.build_count_told(&preds);
    assert!(
        matches!(res, Err(Stop::Fail(Error::Memory { .. }))),
        "expected Error::Memory from build_count_told under tight budget, got {res:?}"
    );
    assert_eq!(search.mem.other, 0);
    drop(search);
    kb.mem.free(&s);
    assert_eq!(s.meter.mark(), mark);
}

#[test]
fn ilp_result_memory_stays_live_through_rc_install_undo_and_drop() {
    // 1. Branched support installation -> undo -> choice pop -> final drop.
    let body = "\
        Declaration(ObjectProperty(:r)) \
        Declaration(Class(:A)) Declaration(Class(:F)) Declaration(Class(:G)) \
        SubClassOf(:A ObjectMinCardinality(2 :r :F)) \
        SubClassOf(:A ObjectMaxCardinality(5 :r :G))";
    let axioms = ontology(body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();

    scratch(|s| {
        let mark = s.meter.mark();
        let mut kb = Kb::read_with_mode(&rows, CountedMode::CountedOnly, s)
            .unwrap()
            .unwrap();
        let a_con = kb.intern(Con::Atom(kb.atom_of[&class("A")]), s).unwrap();
        let comp = kb.counted.role_comp_of[0];
        let mut work = WORK;
        let mut search = Search::new(&mut kb, s, &mut work);
        let root = search.alloc_node(u32::MAX, false, 0).unwrap();
        search.add(root, a_con, 0).unwrap();
        while let Some((x, c)) = search.st.agenda.pop() {
            search.expand(x, c).unwrap();
        }
        let live_before = search.mem.nodes.get();

        // Run `solve_counted`: creates a support choice and installs Branch 0 (`CountPlanState`).
        assert!(search.solve_counted(root, comp).unwrap());
        assert_eq!(search.stack.len(), 1, "branched path must push 1 Choice");
        let installed_plan = Rc::clone(&search.st.nodes[root as usize].count_plans[0]);
        let shared_bytes = installed_plan.shared.bytes;
        let state_bytes = installed_plan.bytes;
        assert!(
            shared_bytes > 0 && state_bytes > 0,
            "shared solver payload and installed plan state must carry positive live bytes"
        );
        let pending_bytes = match &search.stack[0].alts[0] {
            Alt::InstallCountPlan { plan, .. } => plan.bytes,
            _ => panic!("expected Branch 0 to be Alt::InstallCountPlan"),
        };
        let keys_bytes = match &search.stack[0].alts[1] {
            Alt::CountSupportCut { keys, .. } => keys.bytes,
            _ => panic!("expected Branch 1 to be Alt::CountSupportCut"),
        };
        assert!(pending_bytes > 0 && keys_bytes > 0);
        let live_installed = search.mem.nodes.get();
        assert!(
            live_installed >= live_before + shared_bytes + state_bytes + pending_bytes + keys_bytes,
            "live Ledger bytes must include shared payload + plan state + pending + support keys \
             ({live_installed} vs {})",
            live_before + shared_bytes + state_bytes + pending_bytes + keys_bytes
        );

        // Drop our local Rc handle to `installed_plan` before undoing Branch 0 so refcount hits 0.
        drop(installed_plan);
        let choice = search.stack.pop().unwrap();
        search.undo_to(&choice);
        // After undo (while `choice` is still alive), `CountPlanState` has dropped (`-state_bytes`),
        // while `SharedCountPlanData` + `PendingCountPlan` + `TrackedSupportKeys` stay live!
        let live_after_undo = search.mem.nodes.get();
        assert!(
            live_after_undo < live_installed,
            "undo must drop CountPlanState and proxy children bytes"
        );
        assert!(
            live_after_undo >= live_before + shared_bytes + pending_bytes + keys_bytes,
            "shared payload and choice payloads must remain live until Choice drops"
        );
        search.mem.give(choice.bytes);
        drop(choice);
        // After `Choice` drops, `SharedCountPlanData`, `PendingCountPlan`, and `TrackedSupportKeys`
        // all release their live charges cleanly back to `live_before`!
        let live_after_choice_drop = search.mem.nodes.get();
        assert_eq!(
            live_after_choice_drop, live_before,
            "dropping Choice must release shared payload, pending plan, and support keys cleanly"
        );

        // 2. Direct installation without choice alternatives (`undecided.is_empty()`):
        // Mark all enumerated columns `Positive` via a fresh solve_counted after extracting one
        // column from a single-region interface (`>= 2 r.Top` -> 1 column).
        drop(search);
        kb.mem.free(s);
        assert_eq!(s.meter.mark(), mark);
    });

    // Direct installation test (`undecided.is_empty()` -> no `Choice` pushed on `search.stack`).
    let body_direct = "\
        Declaration(ObjectProperty(:r)) \
        Declaration(Class(:A)) \
        SubClassOf(:A ObjectMinCardinality(2 :r owl:Thing))";
    let axioms_direct = ontology(body_direct);
    let rows_direct: Vec<&K> = axioms_direct.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mark = s.meter.mark();
        let mut kb = Kb::read_with_mode(&rows_direct, CountedMode::CountedOnly, s)
            .unwrap()
            .unwrap();
        let a_con = kb.intern(Con::Atom(kb.atom_of[&class("A")]), s).unwrap();
        let comp = kb.counted.role_comp_of[0];
        let mut work = WORK;
        let mut search = Search::new(&mut kb, s, &mut work);
        let root = search.alloc_node(u32::MAX, false, 0).unwrap();
        search.add(root, a_con, 0).unwrap();
        while let Some((x, c)) = search.st.agenda.pop() {
            search.expand(x, c).unwrap();
        }

        // First solve to obtain the exact `(interface_sig, sem_key)` of the unique column.
        assert!(search.solve_counted(root, comp).unwrap());
        let first_plan = Rc::clone(&search.st.nodes[root as usize].count_plans[0]);
        let sig = first_plan.interface_sig;
        let only_key = SemanticRegionKey::from_region(
            &first_plan.shared.interface,
            &first_plan.shared.columns[0],
        );
        drop(first_plan);
        let choice = search.stack.pop().unwrap();
        search.undo_to(&choice);
        search.mem.give(choice.bytes);
        drop(choice);

        // Pre-record `ColumnAssumption::Positive` on `root` so `undecided.is_empty()` and
        // `solve_counted` installs directly without pushing any `Choice`.
        search
            .record_count_assumption(root, comp, sig, only_key, ColumnAssumption::Positive, 0)
            .unwrap();
        let live_before_direct = search.mem.nodes.get();
        assert!(search.solve_counted(root, comp).unwrap());
        assert!(
            search.stack.is_empty(),
            "direct installation must not push a Choice"
        );
        let direct_plan = Rc::clone(&search.st.nodes[root as usize].count_plans[0]);
        let direct_shared = direct_plan.shared.bytes;
        let direct_state = direct_plan.bytes;
        assert!(direct_shared > 0 && direct_state > 0);
        let live_after_direct = search.mem.nodes.get();
        assert!(
            live_after_direct >= live_before_direct + direct_shared + direct_state,
            "direct installation must retain live Ledger bytes for SharedCountPlanData and CountPlanState"
        );
        drop(direct_plan);

        // Pruning the installed plan must drop both `CountPlanState` and `SharedCountPlanData`.
        search.prune_count_plan(root, comp).unwrap();
        let live_after_prune = search.mem.nodes.get();
        assert!(
            live_after_prune <= live_after_direct - direct_shared - direct_state,
            "pruning direct plan must release both shared payload and plan state charges"
        );
        drop(search);
        kb.mem.free(s);
        assert_eq!(s.meter.mark(), mark);
    });
}

#[test]
fn observer_target_above_16_preds_is_split_and_honors_width_budget() {
    // 17 pairwise disjoint fillers F0..F16 + global observer `∃r.G ⊑ C1 ⊔ C2`, where `A ⊑ ¬C1 ⊓ ¬C2`.
    // Because `D = C1 ⊔ C2` is not syntactically negated by a single literal in `A`'s label,
    // `∃r.G ⊑ D` takes the active observer registration path at `preds.len() == 17 >= 16`.
    let mut body = String::from(
        "Declaration(ObjectProperty(:r)) \
         Declaration(Class(:A)) Declaration(Class(:G)) \
         Declaration(Class(:C1)) Declaration(Class(:C2)) \
         SubClassOf(ObjectSomeValuesFrom(:r :G) ObjectUnionOf(:C1 :C2)) \
         SubClassOf(:A ObjectComplementOf(:C1)) \
         SubClassOf(:A ObjectComplementOf(:C2)) ",
    );
    let mut names = Vec::with_capacity(17);
    let mut qcrs = Vec::with_capacity(17);
    for i in 0..17 {
        let _ = write!(body, "Declaration(Class(:F{i})) ");
        names.push(format!(":F{i}"));
        qcrs.push(format!("ObjectMinCardinality(1 :r :F{i})"));
    }
    let _ = write!(
        body,
        "DisjointClasses({}) SubClassOf(:A ObjectIntersectionOf({}))",
        names.join(" "),
        qcrs.join(" ")
    );

    // 1. Default budget: 18th predicate `G` is registered and split on every proxy child (SAT).
    assert_eq!(sat_mode(&body, "A", CountedMode::CountedOnly), Some(true));
    assert_eq!(sat_mode(&body, "A", CountedMode::ExplicitOnly), Some(true));

    let axioms = ontology(&body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mark = s.meter.mark();
        let mut kb = Kb::read_with_mode(&rows, CountedMode::CountedOnly, s)
            .unwrap()
            .unwrap();
        let a_con = kb.intern(Con::Atom(kb.atom_of[&class("A")]), s).unwrap();
        let g_con = kb.intern(Con::Atom(kb.atom_of[&class("G")]), s).unwrap();
        let not_g = kb.not(g_con, s).unwrap();
        let mut work = WORK;
        let mut search = Search::new(&mut kb, s, &mut work);
        assert_eq!(search.run(&[a_con], true, None).unwrap(), Some(true));
        let root = search.rep(search.st.test_root);
        let plan = &search.st.nodes[root as usize].count_plans[0];
        let g_idx = plan
            .shared
            .interface
            .preds
            .iter()
            .position(|&p| p == g_con)
            .expect("18th observer target predicate G must be registered in interface.preds");
        assert!(
            plan.shared.interface.preds.len() >= 18,
            "expected >= 18 tracked predicates, got {}",
            plan.shared.interface.preds.len()
        );
        assert!(
            plan.shared
                .interface
                .observers
                .iter()
                .any(|o| o.target == Some((g_idx, true))),
            "observer for 18th target G must be registered in interface.observers"
        );
        for &(_, child) in &plan.children {
            assert!(
                search.has(child, g_con) || search.has(child, not_g),
                "every proxy child must explicitly split on 18th observer target G"
            );
            assert!(
                search.has(child, not_g),
                "because +G triggers C1 ⊔ C2 contradicting ¬C1 ⊓ ¬C2, live proxy must choose ¬G"
            );
        }
        drop(search);

        // 2. Tight width cap (`max_atoms = 17`): registering 18th predicate `G` must return
        // explicit unknown (`Ok(None)`), never silently dropping the observer.
        let mut work_cap = WORK;
        let mut search_cap = Search::new(&mut kb, s, &mut work_cap);
        search_cap.st.count.budget.ilp.max_atoms = 17;
        assert_eq!(
            search_cap.run(&[a_con], true, None).unwrap(),
            None,
            "exceeding max_atoms on 18th observer predicate must return explicit unknown (None)"
        );
        drop(search_cap);
        kb.mem.free(s);
        assert_eq!(s.meter.mark(), mark);
    });

    // 3. Semantic UNSAT check: forcing `F0..F16 ⊑ G` triggers the 18th observer and clashes.
    let mut unsat_body = body.clone();
    for i in 0..17 {
        let _ = write!(unsat_body, " SubClassOf(:F{i} :G)");
    }
    assert_eq!(
        sat_mode(&unsat_body, "A", CountedMode::CountedOnly),
        Some(false)
    );
    assert_eq!(
        sat_mode(&unsat_body, "A", CountedMode::ExplicitOnly),
        Some(false)
    );
}

#[test]
fn build_count_told_inner_loop_polls_cancellation() {
    let mut body = String::from(
        "Declaration(ObjectProperty(:r)) \
         Declaration(Class(:L)) Declaration(Class(:R)) \
         SubClassOf(ObjectIntersectionOf(:L :R) owl:Nothing) ",
    );
    let n = 40usize;
    for i in 0..n {
        let _ = write!(
            body,
            "Declaration(Class(:L{i})) SubClassOf(:L{i} :L) \
             Declaration(Class(:R{i})) SubClassOf(:R{i} :R) "
        );
    }
    let axioms = ontology(&body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();

    let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cancel_after = Arc::new(std::sync::atomic::AtomicUsize::new(usize::MAX));
    let polls_cb = Arc::clone(&polls);
    let cancel_cb = Arc::clone(&cancel_after);
    let limits = Limits {
        cancelled: Some(Arc::new(move || {
            let n = polls_cb.fetch_add(1, Ordering::Relaxed) + 1;
            n >= cancel_cb.load(Ordering::Relaxed)
        })),
        ..Limits::default()
    };
    let admit = |bytes: usize| bytes <= 1 << 28;
    let meter = Meter::new(Some(&admit));
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let mark = s.meter.mark();
    let mut kb = Kb::read_with_mode(&rows, CountedMode::CountedOnly, &s)
        .unwrap()
        .unwrap();
    let mut preds = Vec::with_capacity(2 * n);
    for i in 0..n {
        let l_id = kb.atom_of[&class(&format!("L{i}"))];
        let r_id = kb.atom_of[&class(&format!("R{i}"))];
        preds.push(kb.intern(Con::Atom(l_id), &s).unwrap());
        preds.push(kb.intern(Con::Atom(r_id), &s).unwrap());
    }

    // Reset poll counter right before `build_count_told` and cancel on poll #4 (strictly AFTER
    // entering the inner projection loops, well before completion).
    polls.store(0, Ordering::Relaxed);
    cancel_after.store(4, Ordering::Relaxed);
    let mut work = WORK;
    let mut search = Search::new(&mut kb, &s, &mut work);
    let res = search.build_count_told(&preds);
    assert!(
        matches!(res, Err(Stop::Fail(Error::Cancelled))),
        "expected Error::Cancelled inside build_count_told inner loops, got {res:?}"
    );
    assert_eq!(
        polls.load(Ordering::Relaxed),
        4,
        "cancellation must fire inside the inner loop on the 4th bounded poll"
    );
    assert_eq!(search.mem.other, 0);
    drop(search);
    kb.mem.free(&s);
    assert_eq!(s.meter.mark(), mark);
}

#[test]
fn counted_region_cap_checks_all_2048_and_4096_union_assignments() {
    let default_budget = CountBudget::default();
    assert_eq!(default_budget.max_regions, 2048);

    for (fillers, assignments) in [(11, 2048), (12, 4096)] {
        let names: Vec<_> = (0..fillers).map(|i| format!(":B{i}")).collect();
        let mut body = format!(
            "SubClassOf(:A ObjectMinCardinality(100 :r ObjectUnionOf({})))",
            names.join(" "),
        );
        for name in &names {
            write!(body, " SubClassOf(:A ObjectMaxCardinality(8 :r {name}))").unwrap();
        }
        let axioms = ontology(&body);
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();

        scratch(|s| {
            let mut kb = Kb::read_with_mode(&rows, CountedMode::CountedOnly, s)
                .unwrap()
                .unwrap();
            let (role, union) = kb
                .cons
                .iter()
                .find_map(|c| match *c {
                    Con::Least(100, r, q) => Some((r, q)),
                    _ => None,
                })
                .expect("minimum over the union must compile");
            assert!(kb.counted.is_counted_role(role));
            let mut preds: Vec<_> = (0..fillers)
                .map(|i| {
                    let atom = kb.atom_of[&class(&format!("B{i}"))];
                    let pred = kb.intern(Con::Atom(atom), s).unwrap();
                    assert!(kb.cons.iter().any(|c| matches!(*c, Con::Most(8, r, q)
                        if r == role && q == pred)));
                    pred
                })
                .collect();

            let mut work = WORK;
            let mut search = Search::new(&mut kb, s, &mut work);
            let (union, union_positive) = search.canonical_pred(union).unwrap().unwrap();
            preds.push(union);
            let (told, told_credit) = search.build_count_told(&preds).unwrap();
            let interface = CountInterface {
                roles: vec![role],
                role_sup: vec![vec![0]],
                role_disjoint: vec![vec![]],
                preds,
                rows: Vec::new(),
                observers: Vec::new(),
                role_clauses: Vec::new(),
                forced_false_anon: Vec::new(),
                forced_true_anon: Vec::new(),
                anchors: Vec::new(),
            };

            let mut collect = |budget, expected| {
                let mut hooks = CountSolveHooks::new(&mut search.mem, search.s, search.work);
                let (status, regions, retained) =
                    dl_card::enumerate_regions_collected(&interface, &told, budget, &mut hooks);
                assert_eq!(status, expected);
                assert_eq!(hooks.err, None);
                assert!(!hooks.work_exhausted);
                assert_eq!(hooks.held, retained);
                if status == RegionEnumStatus::Complete {
                    assert_eq!(regions.len(), assignments);
                    let mut seen = vec![false; assignments];
                    for region in &regions {
                        assert!(region.roles.get(0));
                        let mut mask = 0;
                        for bit in 0..fillers {
                            let pos = region.positive.get(bit);
                            assert_ne!(pos, region.negative.get(bit));
                            mask |= usize::from(pos) << bit;
                        }
                        let pos = region.positive.get(fillers);
                        assert_ne!(pos, region.negative.get(fillers));
                        assert_eq!(pos == union_positive, mask != 0);
                        assert!(
                            !std::mem::replace(&mut seen[mask], true),
                            "duplicate mask {mask}"
                        );
                    }
                    assert!(seen.into_iter().all(|present| present));
                } else {
                    assert_eq!(regions.capacity(), 0);
                    assert_eq!(retained, 0);
                }
                drop(regions);
                hooks.release(retained);
                assert_eq!(hooks.held, 0);
                drop(hooks);
                assert_eq!(search.mem.other, told_credit);
            };

            if fillers == 11 {
                collect(default_budget, RegionEnumStatus::Complete);
            } else {
                collect(default_budget, RegionEnumStatus::Budget);
                collect(
                    CountBudget {
                        max_regions: 4096,
                        ..default_budget
                    },
                    RegionEnumStatus::Complete,
                );
                // The streaming observer witnesses the default cap being filled before
                // the next leaf causes Budget and the collector discards its prefix.
                let mut emitted = 0;
                let mut hooks = CountSolveHooks::new(&mut search.mem, search.s, search.work);
                let status = dl_card::enumerate_regions_pruned(
                    &interface,
                    &told,
                    default_budget,
                    &mut hooks,
                    |_| {
                        emitted += 1;
                        true
                    },
                );
                assert_eq!(status, RegionEnumStatus::Budget);
                assert_eq!(emitted, 2048);
                assert_eq!(hooks.err, None);
                assert!(!hooks.work_exhausted);
                assert_eq!(hooks.held, 0);
            }

            drop(told);
            search.mem.give(told_credit);
            assert_eq!(search.mem.other, 0);
            drop(search);
            kb.mem.free(s);
        });
    }
}

#[test]
fn same_row_contradiction_honors_complete_and_proved_infeasible_gate() {
    let body = "\
        Declaration(ObjectProperty(:r)) \
        Declaration(Class(:A)) Declaration(Class(:F)) \
        SubClassOf(:A ObjectMinCardinality(100 :r :F)) \
        SubClassOf(:A ObjectMaxCardinality(90 :r :F))";
    let axioms = ontology(body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();

    scratch(|s| {
        let mark = s.meter.mark();
        let mut kb = Kb::read_with_mode(&rows, CountedMode::CountedOnly, s)
            .unwrap()
            .unwrap();
        let a_con = kb.intern(Con::Atom(kb.atom_of[&class("A")]), s).unwrap();

        // With `max_regions: 0`, region enumeration returns `Budget` (not `Complete`), so
        // `≥100 r.F ⊓ ≤90 r.F` MUST return unknown (`None`) rather than taking a shortcut.
        let mut work_budget = WORK;
        let mut search_budget = Search::new(&mut kb, s, &mut work_budget);
        search_budget.st.count.budget.max_regions = 0;
        assert_eq!(
            search_budget.run(&[a_con], true, None).unwrap(),
            None,
            "same-row contradiction must NOT bypass Complete region enumeration proof gate"
        );
        drop(search_budget);

        // Under default budget (`Complete` + `ProvedInfeasible`), returns sound UNSAT.
        let mut work_ok = WORK;
        let mut search_ok = Search::new(&mut kb, s, &mut work_ok);
        assert_eq!(search_ok.run(&[a_con], true, None).unwrap(), Some(false));
        drop(search_ok);

        kb.mem.free(s);
        assert_eq!(s.meter.mark(), mark);
    });
}

// ============================================================================
// Wave DL-15687b: Per-Component `CountedProfile` Admission & Soundness Tests
// ============================================================================

#[test]
fn per_component_counted_with_disjoint_transitive_and_inverse_roles() {
    let body = "
        TransitiveObjectProperty(:t)
        InverseObjectProperties(:u :v)
        SubClassOf(:Clash ObjectIntersectionOf(
            ObjectMinCardinality(1000 :r :A)
            ObjectMaxCardinality(999 :r :A)))
        SubClassOf(:Exact ObjectIntersectionOf(
            ObjectMinCardinality(1000 :r :A)
            ObjectMaxCardinality(1000 :r :A)))
        SubClassOf(:TransChain ObjectIntersectionOf(
            ObjectSomeValuesFrom(:t ObjectSomeValuesFrom(:t :Leaf))
            ObjectAllValuesFrom(:t :InAll)))
        SubClassOf(:TransClash ObjectIntersectionOf(
            ObjectSomeValuesFrom(:t ObjectSomeValuesFrom(:t :Leaf))
            ObjectAllValuesFrom(:t ObjectComplementOf(:Leaf))))
        SubClassOf(:InvSrc ObjectSomeValuesFrom(:u :InvMid))
        SubClassOf(:InvMid ObjectAllValuesFrom(:v :BackProp))
        SubClassOf(:BothSat ObjectIntersectionOf(:Exact :TransChain :InvSrc))
    ";
    let axioms = ontology(body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mark = s.meter.mark();
        let mut kb = Kb::read(&rows, s)
            .unwrap()
            .expect("disjoint transitive + inverse components must still admit counted role :r");
        assert!(kb.counted.admitted);
        assert!(kb.counted.active);
        assert!(!kb.counted.all_counted);

        let r_id = kb
            .role(&ObjectPropertyExpression::Property(ObjectProperty::new(
                "urn:t:r",
            )))
            .unwrap();
        let t_id = kb
            .role(&ObjectPropertyExpression::Property(ObjectProperty::new(
                "urn:t:t",
            )))
            .unwrap();
        let u_id = kb
            .role(&ObjectPropertyExpression::Property(ObjectProperty::new(
                "urn:t:u",
            )))
            .unwrap();
        let v_id = kb
            .role(&ObjectPropertyExpression::Property(ObjectProperty::new(
                "urn:t:v",
            )))
            .unwrap();
        assert!(
            kb.counted.is_counted_role(r_id),
            ":r must be counted-eligible"
        );
        assert!(
            !kb.counted.is_counted_role(inv(r_id)),
            ":r^- is never a counted forward role"
        );
        assert!(
            !kb.counted.is_counted_role(t_id),
            "transitive :t must be non-counted"
        );
        assert!(
            !kb.counted.is_counted_role(u_id),
            "inverse-paired :u must be non-counted"
        );
        assert!(
            !kb.counted.is_counted_role(v_id),
            "inverse-paired :v must be non-counted"
        );

        kb.mem.free(s);
        assert_eq!(s.meter.mark(), mark);
    });

    assert_eq!(sat_mode(body, "Clash", CountedMode::Auto), Some(false));
    assert_eq!(sat_mode(body, "Exact", CountedMode::Auto), Some(true));
    assert_eq!(sat_mode(body, "TransClash", CountedMode::Auto), Some(false));
    assert_eq!(sat_mode(body, "BothSat", CountedMode::Auto), Some(true));
    assert_eq!(
        entails_mode(body, "BothSat", "BackProp", CountedMode::Auto),
        Some(true),
        "inverse entailment on disjoint non-counted component must hold alongside counted plan"
    );
    assert_eq!(
        entails_mode(body, "TransChain", "BackProp", CountedMode::Auto),
        Some(false)
    );
}

#[test]
fn per_component_proxy_backpropagation_and_transitivity_unsat_and_observers() {
    // Proxy node `p` (multiplicity >= 100 on counted role `:r`) carries an existential on a
    // disjoint inverse role `:t` (`A ⊑ ∃t.B`, `B ⊑ ∀t^-.C`, `A ⊓ C ⊑ ⊥`) -> UNSAT on `p`.
    let inv_backprop_unsat = "
        InverseObjectProperties(:t :t_inv)
        SubClassOf(:Src ObjectMinCardinality(100 :r :A))
        SubClassOf(:A ObjectSomeValuesFrom(:t :B))
        SubClassOf(:B ObjectAllValuesFrom(ObjectInverseOf(:t) :C))
        DisjointClasses(:A :C)
    ";
    assert_eq!(
        sat_mode(inv_backprop_unsat, "Src", CountedMode::Auto),
        Some(false),
        "inverse back-propagation from non-counted t-child onto counted proxy p must detect UNSAT"
    );

    // Same pattern via named inverse `:t_inv` + transitive `:tr` inside proxy subtree.
    let trans_and_named_inv = "
        TransitiveObjectProperty(:tr)
        InverseObjectProperties(:t :t_inv)
        SubClassOf(:SrcInvUnsat ObjectMinCardinality(100 :r :A1))
        SubClassOf(:A1 ObjectSomeValuesFrom(:t :B1))
        SubClassOf(:B1 ObjectAllValuesFrom(:t_inv :C1))
        DisjointClasses(:A1 :C1)

        SubClassOf(:SrcTransUnsat ObjectMinCardinality(100 :r :A2))
        SubClassOf(:A2 ObjectIntersectionOf(
            ObjectSomeValuesFrom(:tr ObjectSomeValuesFrom(:tr :Deep))
            ObjectAllValuesFrom(:tr ObjectComplementOf(:Deep))))

        SubClassOf(:SrcObsSat ObjectIntersectionOf(
            ObjectMinCardinality(100 :r :A3)
            ObjectMaxCardinality(100 :r :A3)))
        SubClassOf(:A3 ObjectSomeValuesFrom(:t :B3))
        SubClassOf(:B3 ObjectAllValuesFrom(:t_inv :DerivedOnProxy))
        SubClassOf(ObjectSomeValuesFrom(:r :DerivedOnProxy) :ParentEntailed)
    ";
    assert_eq!(
        sat_mode(trans_and_named_inv, "SrcInvUnsat", CountedMode::Auto),
        Some(false)
    );
    assert_eq!(
        sat_mode(trans_and_named_inv, "SrcTransUnsat", CountedMode::Auto),
        Some(false)
    );
    assert_eq!(
        sat_mode(trans_and_named_inv, "SrcObsSat", CountedMode::Auto),
        Some(true)
    );
    assert_eq!(
        entails_mode(
            trans_and_named_inv,
            "SrcObsSat",
            "ParentEntailed",
            CountedMode::Auto
        ),
        Some(true),
        "concept back-propagated onto proxy p via non-counted inverse must fire source observer"
    );

    // Proxy node `p` (multiplicity 100) under a disjunction where branch 1's proxy clashes via
    // non-counted inverse back-propagation while branch 2 is SAT: verifies backjumping never
    // skips the proxy choice.
    let proxy_branch_rollback = "
        InverseObjectProperties(:t :t_inv)
        SubClassOf(:Choice ObjectUnionOf(
            ObjectMinCardinality(100 :r :Bad)
            ObjectMinCardinality(100 :r :Good)))
        SubClassOf(:Bad ObjectSomeValuesFrom(:t :Trigger))
        SubClassOf(:Trigger ObjectAllValuesFrom(:t_inv :Kill))
        DisjointClasses(:Bad :Kill)
    ";
    assert_eq!(
        sat_mode(proxy_branch_rollback, "Choice", CountedMode::Auto),
        Some(true)
    );

    // Parity between ExplicitOnly and Auto on mixed-component small cardinalities.
    let small_mixed = "
        TransitiveObjectProperty(:tr)
        InverseObjectProperties(:t :t_inv)
        InverseFunctionalObjectProperty(:ifp)
        SubClassOf(:A ObjectIntersectionOf(
            ObjectMinCardinality(2 :r :P)
            ObjectMaxCardinality(2 :r :P)))
        SubClassOf(:P ObjectSomeValuesFrom(:t :Q))
        SubClassOf(:Q ObjectAllValuesFrom(:t_inv :Back))
        SubClassOf(ObjectSomeValuesFrom(:r :Back) :Reached)
        SubClassOf(:BadA ObjectIntersectionOf(:A ObjectComplementOf(:Reached)))
        SubClassOf(:TransBad ObjectIntersectionOf(
            ObjectMinCardinality(2 :r :TNode)
            ObjectAllValuesFrom(:r ObjectAllValuesFrom(:tr ObjectComplementOf(:Leaf)))))
        SubClassOf(:TNode ObjectSomeValuesFrom(:tr ObjectSomeValuesFrom(:tr :Leaf)))
    ";
    for cls in ["A", "BadA", "TransBad"] {
        let exp = sat_mode(small_mixed, cls, CountedMode::ExplicitOnly);
        let auto = sat_mode(small_mixed, cls, CountedMode::Auto);
        let cnt = sat_mode(small_mixed, cls, CountedMode::CountedOnly);
        assert_eq!(
            exp, auto,
            "ExplicitOnly vs Auto mismatch on mixed class {cls}"
        );
        assert_eq!(
            exp, cnt,
            "ExplicitOnly vs CountedOnly mismatch on mixed class {cls}"
        );
    }
    assert_eq!(
        sat_mode(small_mixed, "BadA", CountedMode::Auto),
        Some(false)
    );
    assert_eq!(
        sat_mode(small_mixed, "TransBad", CountedMode::Auto),
        Some(false)
    );
}

#[test]
fn per_component_negative_soundness_connected_non_counted_and_nominals() {
    // 1. `:r` connected to transitive `:t` via `SubObjectPropertyOf`: `:r` is non-counted,
    //    so `n > 32` on `:r` must decline cleanly (`None`).
    let sub_trans = "
        TransitiveObjectProperty(:t)
        SubObjectPropertyOf(:r :t)
        SubClassOf(:A ObjectMinCardinality(40 :r :B))
    ";
    assert_eq!(sat_mode(sub_trans, "A", CountedMode::Auto), None);

    // 2. `:r` connected to inverse-paired `:u` via `SubObjectPropertyOf` (`:u ⊑ :r` or `:r ⊑ :u`):
    let sub_inv = "
        InverseObjectProperties(:u :v)
        SubObjectPropertyOf(:r :u)
        SubClassOf(:A ObjectMinCardinality(40 :r :B))
    ";
    assert_eq!(sat_mode(sub_inv, "A", CountedMode::Auto), None);

    // 3. `:r` connected to transitive or inverse role via `DisjointObjectProperties`:
    let disj_inv = "
        InverseObjectProperties(:u :v)
        DisjointObjectProperties(:r :u)
        SubClassOf(:A ObjectMinCardinality(40 :r :B))
    ";
    assert_eq!(sat_mode(disj_inv, "A", CountedMode::Auto), None);

    // 4. `:r` participates in a property chain -> component is non-counted -> `n > 32` declines.
    let chain_conn = "
        SubObjectPropertyOf(ObjectPropertyChain(:r :w) :z)
        SubClassOf(:A ObjectMinCardinality(40 :r :B))
    ";
    assert_eq!(sat_mode(chain_conn, "A", CountedMode::Auto), None);

    // 5. `:r` has a counted-eligible sibling `:ok` (activating `counted.active == true`),
    //    yet `:bad` is in an inverse component with `n > 32` -> `Kb::read` MUST STILL decline!
    let mixed_large_on_non_counted = "
        InverseObjectProperties(:bad :bad_inv)
        SubClassOf(:Good ObjectMinCardinality(100 :ok :A))
        SubClassOf(:Bad ObjectMinCardinality(40 :bad :B))
    ";
    assert_eq!(
        sat_mode(mixed_large_on_non_counted, "Good", CountedMode::Auto),
        None,
        "n > LEAST on a non-counted role must decline even when another component is counted"
    );

    // 6. `:r` connected to an `ObjectHasSelf` role via `SubObjectPropertyOf` -> non-counted.
    let self_conn = "
        SubObjectPropertyOf(:r :s)
        SubClassOf(:H ObjectHasSelf(:s))
        SubClassOf(:A ObjectMinCardinality(40 :r :B))
    ";
    assert_eq!(sat_mode(self_conn, "A", CountedMode::Auto), None);

    // 7. Mixed module with TBox nominal (`ObjectOneOf` / `ObjectHasValue`) + disjoint
    //    non-counted role MUST disable mixed-component admission so `m >= 2` proxies cannot
    //    share a nominal target under non-counted inverse/IFP rules.
    let nominal_mixed = "
        InverseObjectProperties(:s :s_inv)
        SubClassOf(:F ObjectSomeValuesFrom(:s ObjectOneOf(:a)))
        SubClassOf(:A ObjectMinCardinality(40 :r :F))
    ";
    assert_eq!(sat_mode(nominal_mixed, "A", CountedMode::Auto), None);

    // Verify component eligibility flags explicitly for a connected non-counted role under
    // `n <= 32` (so `Kb::read` succeeds in explicit mode when no eligible role activates it).
    let connected_small = "
        InverseObjectProperties(:u :v)
        DisjointObjectProperties(:r :u)
        SubClassOf(:A ObjectMinCardinality(2 :r :B))
    ";
    let axioms = ontology(connected_small);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mark = s.meter.mark();
        let mut kb = Kb::read(&rows, s).unwrap().unwrap();
        assert!(!kb.counted.admitted);
        assert!(!kb.counted.active);
        let r_id = kb
            .role(&ObjectPropertyExpression::Property(ObjectProperty::new(
                "urn:t:r",
            )))
            .unwrap();
        assert!(!kb.counted.is_counted_role(r_id));
        kb.mem.free(s);
        assert_eq!(s.meter.mark(), mark);
    });
}

#[test]
fn per_component_partitioning_budget_refusal_has_zero_scratch_leak() {
    // Build a module with many roles (both counted-eligible and transitive/inverse chains) so
    // `build_counted_profile`'s union-find and component tables allocate significantly more
    // than a tight cap.
    let mut body = String::new();
    for i in 0..256 {
        writeln!(body, "Declaration(ObjectProperty(:p{i}))").unwrap();
    }
    for i in 0..120 {
        writeln!(body, "SubObjectPropertyOf(:p{i} :p{})", i + 1).unwrap();
    }
    writeln!(body, "TransitiveObjectProperty(:p0)").unwrap();
    writeln!(body, "InverseObjectProperties(:p150 :p151)").unwrap();
    writeln!(body, "SubClassOf(:A ObjectMinCardinality(1000 :p200 :F))").unwrap();
    let axioms = ontology(&body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();

    // Sweep tight memory caps from 0 up to 512 KiB; every refusal must leave `meter.live() == 0`.
    let mut saw_refusal = false;
    let mut saw_success = false;
    for cap in [
        0usize,
        1024,
        4096,
        16 * 1024,
        65536,
        131072,
        262144,
        512 * 1024,
        1 << 22,
    ] {
        let limits = Limits::default();
        let admit = |n: usize| n <= cap;
        let meter = Meter::new(Some(&admit));
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        match Kb::read(&rows, &s) {
            Ok(Some(mut kb)) => {
                saw_success = true;
                assert!(kb.counted.active);
                let p0 = kb
                    .role(&ObjectPropertyExpression::Property(ObjectProperty::new(
                        "urn:t:p0",
                    )))
                    .unwrap();
                let p120 = kb
                    .role(&ObjectPropertyExpression::Property(ObjectProperty::new(
                        "urn:t:p120",
                    )))
                    .unwrap();
                let p200 = kb
                    .role(&ObjectPropertyExpression::Property(ObjectProperty::new(
                        "urn:t:p200",
                    )))
                    .unwrap();
                assert!(!kb.counted.is_counted_role(p0));
                assert!(!kb.counted.is_counted_role(p120));
                assert!(kb.counted.is_counted_role(p200));
                kb.mem.free(&s);
            }
            Ok(None) | Err(_) => {
                saw_refusal = true;
            }
        }
        assert_eq!(
            meter.live(),
            0,
            "meter leaked {} bytes under cap={cap}",
            meter.live()
        );
    }
    assert!(
        saw_refusal,
        "expected at least one budget refusal under tight caps"
    );
    assert!(
        saw_success,
        "expected Kb::read to succeed once cap is generous"
    );
}

#[test]
fn auto_keeps_small_cardinality_on_wide_subproperty_chain_explicit() {
    // P1-1 regression: `ObjectMinCardinality(1 :p0 :B)` on a 33-role subproperty chain must
    // stay on the explicit tableau in `CountedMode::Auto` and return SAT (not Unknown from the
    // ILP solver's 32-role component cap).
    let mut chain_only = String::new();
    for i in 0..33 {
        writeln!(chain_only, "Declaration(ObjectProperty(:p{i}))").unwrap();
    }
    for i in 0..32 {
        writeln!(chain_only, "SubObjectPropertyOf(:p{i} :p{})", i + 1).unwrap();
    }
    writeln!(chain_only, "SubClassOf(:A ObjectMinCardinality(1 :p0 :B))").unwrap();

    let axioms = ontology(&chain_only);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mark = s.meter.mark();
        let mut kb = Kb::read(&rows, s)
            .unwrap()
            .expect("Auto must read small cardinality on 33-role chain");
        assert!(
            !kb.counted.active,
            "Auto must not activate counted mode when no component exceeds LEAST"
        );
        kb.mem.free(s);
        assert_eq!(s.meter.mark(), mark);
    });
    assert_eq!(
        sat_mode(&chain_only, "A", CountedMode::Auto),
        Some(true),
        "Auto must return SAT (not Unknown) for Min(1) on a 33-role subproperty chain"
    );

    // Even when a disjoint component in the same ontology DOES require counted mode (`n = 1000`),
    // the 33-role small-cardinality component must stay explicit while `:r` uses counted mode.
    let mixed_wide = format!(
        "{chain_only}\
         SubClassOf(:Big ObjectMinCardinality(1000 :r :C))\n\
         SubClassOf(:Both ObjectIntersectionOf(:A :Big))\n"
    );
    let mixed_axioms = ontology(&mixed_wide);
    let mixed_rows: Vec<&K> = mixed_axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mark = s.meter.mark();
        let mut kb = Kb::read(&mixed_rows, s)
            .unwrap()
            .expect("Auto must read mixed ontology with wide small-card chain + large-card role");
        assert!(kb.counted.active);
        assert!(!kb.counted.all_counted);
        let r_id = kb
            .role(&ObjectPropertyExpression::Property(ObjectProperty::new(
                "urn:t:r",
            )))
            .unwrap();
        let p0_id = kb
            .role(&ObjectPropertyExpression::Property(ObjectProperty::new(
                "urn:t:p0",
            )))
            .unwrap();
        assert!(
            kb.counted.is_counted_role(r_id),
            ":r has n > LEAST so it must be counted"
        );
        assert!(
            !kb.counted.is_counted_role(p0_id),
            "33-role small-card component :p0 must remain on the explicit tableau in Auto"
        );
        kb.mem.free(s);
        assert_eq!(s.meter.mark(), mark);
    });
    assert_eq!(sat_mode(&mixed_wide, "A", CountedMode::Auto), Some(true));
    assert_eq!(sat_mode(&mixed_wide, "Big", CountedMode::Auto), Some(true));
    assert_eq!(
        sat_mode(&mixed_wide, "Both", CountedMode::Auto),
        Some(true),
        "conjunction of counted :r and explicit 33-role :p0 chain must return SAT"
    );
}

#[test]
fn partitioner_polls_cancellation_every_32_steps_and_charges_inverse_marking() {
    // P1-2 regression:
    // 1. Partitioner loops must poll cancellation directly every 32 steps (not only every 1,024
    //    charged units via `spend`), so even <1,024-unit modules cancel inside `build_counted_profile`.
    // 2. Inverse-equivalence and inverse-disjointness marking passes must charge work and poll.
    let mut decls = String::new();
    for i in 0..64 {
        writeln!(decls, "Declaration(ObjectProperty(:p{i}))").unwrap();
    }
    let decl_axioms = ontology(&decls);
    let decl_rows: Vec<&K> = decl_axioms.iter().map(|a| &a.kind).collect();

    let make_case = |kind: &str, with_inv: bool| -> String {
        let mut body = decls.clone();
        write!(body, "{kind}(").unwrap();
        for i in 0..64 {
            write!(body, ":p{i} ").unwrap();
        }
        if with_inv {
            write!(body, "ObjectInverseOf(:p0)").unwrap();
        }
        writeln!(body, ")").unwrap();
        body
    };

    let run_profile = |base_rows: &[&K],
                       rows: &[&K],
                       cancel_after_val: usize,
                       label: &str|
     -> (Result<Option<()>, Error>, usize, usize) {
        let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cancel_after = Arc::new(std::sync::atomic::AtomicUsize::new(usize::MAX));
        let polls_cb = Arc::clone(&polls);
        let cancel_cb = Arc::clone(&cancel_after);
        let limits = Limits {
            cancelled: Some(Arc::new(move || {
                let n = polls_cb.fetch_add(1, Ordering::Relaxed) + 1;
                n >= cancel_cb.load(Ordering::Relaxed)
            })),
            ..Limits::default()
        };
        let admit = |bytes: usize| bytes <= 1 << 28;
        let meter = Meter::new(Some(&admit));
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let mut kb = Kb::read_with_mode(base_rows, CountedMode::ExplicitOnly, &s)
            .unwrap()
            .unwrap();
        // Reset work & poll counters right before `build_counted_profile`.
        s.work.set(0);
        polls.store(0, Ordering::Relaxed);
        cancel_after.store(cancel_after_val, Ordering::Relaxed);

        let res = kb.build_counted_profile(rows, CountedMode::Auto, &s);
        let work_used = s.work.get();
        let polls_used = polls.load(Ordering::Relaxed);
        kb.mem.free(&s);
        assert_eq!(
            meter.live(),
            0,
            "meter leaked {} bytes after build_counted_profile ({label})",
            meter.live()
        );
        (res, work_used, polls_used)
    };

    for kind in ["EquivalentObjectProperties", "DisjointObjectProperties"] {
        let plain_axioms = ontology(&make_case(kind, false));
        let plain_rows: Vec<&K> = plain_axioms.iter().map(|a| &a.kind).collect();
        let inv_axioms = ontology(&make_case(kind, true));
        let inv_rows: Vec<&K> = inv_axioms.iter().map(|a| &a.kind).collect();

        // Read a declaration-only KB so `sup` and `disjoint_roles` are identical between plain
        // and inverse runs; the only difference in `build_counted_profile` is the `if has_inv`
        // marking pass itself.
        let (plain_res, plain_work, plain_polls) =
            run_profile(&decl_rows, &plain_rows, usize::MAX, kind);
        assert!(plain_res.unwrap().is_some());
        let (inv_res, inv_work, inv_polls) = run_profile(&decl_rows, &inv_rows, usize::MAX, kind);
        assert!(inv_res.unwrap().is_some());

        // The 65-element inverse marking pass must charge work (>= 64 units) and add polls (>= 2).
        assert!(
            inv_work >= plain_work + 64,
            "{kind} inverse marking pass must charge work: plain_work={plain_work}, inv_work={inv_work}"
        );
        assert!(
            inv_polls >= plain_polls + 2,
            "{kind} inverse marking pass must poll cancellation at 32-step cadence: plain_polls={plain_polls}, inv_polls={inv_polls}"
        );

        // Verify cancellation triggers strictly on poll #2 (well before 1,024 work units).
        let (cancel_res, cancel_work, cancel_polls) = run_profile(&decl_rows, &inv_rows, 2, kind);
        assert!(
            matches!(cancel_res, Err(Error::Cancelled)),
            "{kind} expected Error::Cancelled on poll #2, got {cancel_res:?}"
        );
        assert_eq!(cancel_polls, 2);
        assert!(
            cancel_work < RANGE_POLL_STEP,
            "{kind} cancellation must fire well before RANGE_POLL_STEP ({RANGE_POLL_STEP}), got work={cancel_work}"
        );
    }

    // Small role count (2 properties -> 4 init steps, 0 init polls) + 100 ordinary
    // `SubObjectPropertyOf` / `InverseObjectProperties` axioms so polls #1 and #2 must fire
    // strictly inside the outer axiom loop at 32-step cadence.
    let small_decls = "Declaration(ObjectProperty(:p0))\nDeclaration(ObjectProperty(:p1))\n";
    let small_decl_axioms = ontology(small_decls);
    let small_decl_rows: Vec<&K> = small_decl_axioms.iter().map(|a| &a.kind).collect();
    for kind in ["SubObjectPropertyOf", "InverseObjectProperties"] {
        let mut body = small_decls.to_string();
        for _ in 0..100 {
            writeln!(body, "{kind}(:p0 :p1)").unwrap();
        }
        let axioms = ontology(&body);
        let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();

        let (full_res, full_work, full_polls) =
            run_profile(&small_decl_rows, &rows, usize::MAX, kind);
        assert!(full_res.unwrap().is_some());
        assert!(
            full_polls >= 3,
            "{kind} outer axiom loop must poll every 32 iterations: full_polls={full_polls}"
        );
        assert!(
            full_work >= 96,
            "{kind} outer axiom loop must charge work via step_poll: full_work={full_work}"
        );

        for target_poll in [1usize, 2] {
            let (cancel_res, cancel_work, cancel_polls) =
                run_profile(&small_decl_rows, &rows, target_poll, kind);
            assert!(
                matches!(cancel_res, Err(Error::Cancelled)),
                "{kind} expected Error::Cancelled on poll #{target_poll}, got {cancel_res:?}"
            );
            assert_eq!(cancel_polls, target_poll);
            assert!(
                cancel_work < RANGE_POLL_STEP,
                "{kind} cancellation on poll #{target_poll} must fire well before RANGE_POLL_STEP ({RANGE_POLL_STEP}), got work={cancel_work}"
            );
        }
    }
}

#[test]
fn wide_component_over_ilp_limit_declines_cleanly_without_role_list_clone() {
    // P1-3 regression: a >32-role component entering `solve_counted_inner` (when `n > LEAST`) or
    // `verify_count_plan` (in `CountedOnly` with an anchor link) must borrow from `kb.counted`
    // without unadmitted role-list clones and leave zero leaked bytes.
    let mut wide_large = String::new();
    for i in 0..40 {
        writeln!(wide_large, "Declaration(ObjectProperty(:p{i}))").unwrap();
    }
    for i in 0..39 {
        writeln!(wide_large, "SubObjectPropertyOf(:p{i} :p{})", i + 1).unwrap();
    }
    writeln!(
        wide_large,
        "SubClassOf(:A ObjectMinCardinality(100 :p0 :B))"
    )
    .unwrap();
    assert_eq!(
        sat_mode(&wide_large, "A", CountedMode::Auto),
        None,
        "40-role component exceeding ILP max_roles (32) must decline cleanly to Unknown"
    );

    // Exercise `verify_count_plan` on a 40-role component with an ABox anchor link and no card.
    let mut wide_verify = String::new();
    for i in 0..40 {
        writeln!(wide_verify, "Declaration(ObjectProperty(:p{i}))").unwrap();
    }
    for i in 0..39 {
        writeln!(wide_verify, "SubObjectPropertyOf(:p{i} :p{})", i + 1).unwrap();
    }
    writeln!(wide_verify, "Declaration(Class(:Tag))").unwrap();
    writeln!(wide_verify, "ObjectPropertyAssertion(:p0 :i1 :i2)").unwrap();
    assert_eq!(
        sat_mode(&wide_verify, "Tag", CountedMode::CountedOnly),
        Some(true),
        "verify_count_plan on a 40-role counted component with anchor link must succeed cleanly"
    );
}

#[test]
fn dl15687c_safe_forward_nominals_admission_and_unconstrained_parity() {
    // 1. Positive: `ObjectHasValue` on pure-forward eligible component alongside disjoint
    //    inverse + transitive components and large cardinality is admitted & active.
    let safe_mixed = "Declaration(ObjectProperty(:card))
        Declaration(ObjectProperty(:unit))
        Declaration(ObjectProperty(:t))
        Declaration(ObjectProperty(:invA))
        Declaration(ObjectProperty(:invB))
        TransitiveObjectProperty(:t)
        InverseObjectProperties(:invA :invB)
        SubClassOf(:Sat ObjectIntersectionOf(
            ObjectExactCardinality(1000 :card :Atom)
            ObjectHasValue(:unit :u1)
            ObjectSomeValuesFrom(:t :T)
            ObjectSomeValuesFrom(:invA :I)
        ))
        SubClassOf(:Unsat ObjectIntersectionOf(
            ObjectMinCardinality(1000 :card :Atom)
            ObjectMaxCardinality(100 :card :Atom)
            ObjectHasValue(:unit :u1)
        ))";
    let safe_ax = ontology(safe_mixed);
    let safe_rows: Vec<&K> = safe_ax.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mark = s.meter.mark();
        let mut kb = Kb::read(&safe_rows, s)
            .unwrap()
            .expect("safe forward ObjectHasValue mixed module must read");
        assert!(kb.counted.admitted);
        assert!(kb.counted.active);
        assert!(kb.counted.safe_forward_nominals);
        kb.mem.free(s);
        assert_eq!(s.meter.mark(), mark);
    });
    assert_eq!(sat_mode(safe_mixed, "Sat", CountedMode::Auto), Some(true));
    assert_eq!(
        sat_mode(safe_mixed, "Unsat", CountedMode::Auto),
        Some(false)
    );

    // 2. Negative: `ObjectHasValue` on an inverse (ineligible) component alongside a large
    //    cardinality MUST decline counted admission (cannot safely duplicate proxy copies into
    //    a backward-observable nominal).
    let unsafe_mixed = "Declaration(ObjectProperty(:card))
        Declaration(ObjectProperty(:invA))
        Declaration(ObjectProperty(:invB))
        InverseObjectProperties(:invA :invB)
        SubClassOf(:A ObjectIntersectionOf(
            ObjectMinCardinality(1000 :card :Atom)
            ObjectHasValue(:invA :u1)
        ))";
    assert_eq!(
        sat_mode(unsafe_mixed, "A", CountedMode::Auto),
        None,
        "ObjectHasValue on an inverse component must decline counted mode"
    );

    // 3. Unconstrained-Most fast path parity: ExplicitOnly vs CountedOnly on small n with
    //    many `Least`s, contradicted observer, role disjointness, and late `Most` via `Or`.
    let mut parity = String::from(
        "Declaration(ObjectProperty(:r))
         Declaration(ObjectProperty(:sub1))
         Declaration(ObjectProperty(:sub2))
         SubObjectPropertyOf(:sub1 :r)
         SubObjectPropertyOf(:sub2 :r)
         DisjointObjectProperties(:sub1 :sub2)
         SubObjectPropertyOf(:badSub :sub1)
         SubObjectPropertyOf(:badSub :sub2)
         SubClassOf(ObjectSomeValuesFrom(:r :BadObs) :Hit)
         DisjointClasses(:Hit :NoHit)
         SubClassOf(:OkMany ObjectIntersectionOf(
             ObjectMinCardinality(2 :r :A) ",
    );
    for i in 0..8 {
        writeln!(parity, "ObjectSomeValuesFrom(:r :Q{i})").unwrap();
    }
    parity.push_str(
        "))
         SubClassOf(:BadObsNode ObjectIntersectionOf(
             :NoHit
             ObjectMinCardinality(2 :r :BadObs)
         ))
         SubClassOf(:BadRoleDisj ObjectMinCardinality(2 :badSub :A))
         SubClassOf(:LateMostNode ObjectIntersectionOf(
             ObjectMinCardinality(3 :r :A)
             ObjectUnionOf(
                 ObjectMaxCardinality(2 :r :A)
                 :AltOk
             )
         ))",
    );
    for cls in ["OkMany", "BadObsNode", "BadRoleDisj", "LateMostNode"] {
        let exp = sat_mode(&parity, cls, CountedMode::ExplicitOnly);
        let cnt = sat_mode(&parity, cls, CountedMode::CountedOnly);
        assert_eq!(exp, cnt, "ExplicitOnly vs CountedOnly mismatch on {cls}");
    }
    assert_eq!(
        entails_mode(&parity, "LateMostNode", "AltOk", CountedMode::CountedOnly),
        Some(true)
    );
}

#[test]
fn dl15687c_counted_back_edge_to_nominal_parent_completes() {
    let axioms = ontology(
        "TransitiveObjectProperty(:t)
         ClassAssertion(ObjectIntersectionOf(ObjectMinCardinality(40 :r :B) ObjectSomeValuesFrom(:r :C)) :a)
         SubClassOf(:B ObjectHasValue(:r :a))",
    );
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mut kb = Kb::read(&rows, s).unwrap().unwrap();
        assert!(kb.counted.active);
        let mut work = 10_000;
        let result = Search::new(&mut kb, s, &mut work).run(&[], true, None);
        kb.mem.free(s);
        assert_eq!(result.unwrap(), Some(true));
    });
}

#[test]
fn dl15687c_unconstrained_admission_and_cancel_inside_anchor_scan() {
    use std::sync::atomic::AtomicUsize;

    let axioms = ontology(
        "SubClassOf(:A ObjectIntersectionOf(
        ObjectMinCardinality(40 :r :B) ObjectSomeValuesFrom(:r :C)))",
    );
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let remaining = Arc::new(AtomicUsize::new(usize::MAX));
    let polls = Arc::clone(&remaining);
    let limits = Limits {
        cancelled: Some(Arc::new(move || polls.fetch_sub(1, Ordering::Relaxed) == 1)),
        ..Limits::default()
    };
    let cap = Cell::new(usize::MAX);
    let accept = |n| n <= cap.get();
    let meter = Meter::new(Some(&accept));
    let s = Scratch {
        limits: &limits,
        meter: &meter,
        work: Cell::new(0),
    };
    let mut kb = Kb::read(&rows, &s).unwrap().unwrap();
    let comp = kb.counted.role_comp_of[0];
    let mut label = Vec::new();
    for (n, name) in [(40, "B"), (1, "C")] {
        let q = kb.intern(Con::Atom(kb.atom_of[&class(name)]), &s).unwrap();
        label.push((kb.intern(Con::Least(n, 0, q), &s).unwrap(), 0));
    }
    let mut work = WORK;
    let mut search = Search::new(&mut kb, &s, &mut work);
    let root = search.alloc_node(u32::MAX, false, 0).unwrap();
    let baseline = (meter.live(), search.mem.other, search.mem.nodes.get());
    search.st.count.budget.ilp.max_atoms = 1;
    assert!(matches!(
        search.try_solve_counted_unconstrained(root, comp, &label, &[]),
        Err(Stop::Over)
    ));
    assert_eq!(
        (meter.live(), search.mem.other, search.mem.nodes.get()),
        baseline
    );
    search.st.count.budget = CountBudget::default();

    // Forty dependency visits put the second poll inside the first row's anchor scan.
    let anchors = vec![(root, vec![0], 0); 40];
    s.work.set(0);
    remaining.store(2, Ordering::Relaxed);
    assert!(matches!(
        search.try_solve_counted_unconstrained(root, comp, &label, &anchors),
        Err(Stop::Fail(Error::Cancelled))
    ));
    assert_eq!(s.work.get(), 64);
    assert_eq!(
        (meter.live(), search.mem.other, search.mem.nodes.get()),
        baseline
    );

    remaining.store(usize::MAX, Ordering::Relaxed);
    cap.set(meter.peak() + 4096);
    let wide = vec![(root, vec![0], 0); 4096];
    assert!(matches!(
        search.try_solve_counted_unconstrained(root, comp, &label, &wide),
        Err(Stop::Fail(Error::Memory { .. }))
    ));
    assert!(meter.peak() <= cap.get());
    assert_eq!(
        (meter.live(), search.mem.other, search.mem.nodes.get()),
        baseline
    );
    assert!(search.st.nodes[root as usize].count_plans.is_empty());

    cap.set(usize::MAX);
    assert_eq!(
        search
            .try_solve_counted_unconstrained(root, comp, &label, &[])
            .unwrap(),
        Some(true)
    );
    let plan = &search.st.nodes[root as usize].count_plans[0];
    assert!(search.mem.nodes.get() >= baseline.2 + plan.bytes + plan.shared.bytes);
    drop(search);
    kb.mem.free(&s);
    assert_eq!(meter.live(), 0);
}

#[test]
fn dl15687c_verification_holds_components_across_nominal_anchor_collection() {
    let mut body = String::from("SubClassOf(:B ObjectHasValue(:r :a))\n");
    for i in 0..64 {
        writeln!(body, "SubObjectPropertyOf(:r :p{i})").unwrap();
    }
    let axioms = ontology(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits::default();
    let cap = Cell::new(usize::MAX);
    let accept = |bytes| bytes <= cap.get();
    let meter = Meter::new(Some(&accept));
    let s = Scratch {
        limits: &limits,
        meter: &meter,
        work: Cell::new(0),
    };
    let mut kb = Kb::read_with_mode(&rows, CountedMode::CountedOnly, &s)
        .unwrap()
        .unwrap();
    let (value, role) = kb
        .cons
        .iter()
        .enumerate()
        .find_map(|(c, con)| match *con {
            Con::Least(1, r, q) if matches!(kb.cons[q as usize], Con::Nom(_)) => {
                Some((c as u32, r))
            }
            _ => None,
        })
        .unwrap();
    let comp = kb.counted.role_comp_of[(role / 2) as usize];
    let mut work = WORK;
    let mut search = Search::new(&mut kb, &s, &mut work);
    search.start(&[], false, None).unwrap();
    let parent = search.st.nom_node[0];
    let child = search.alloc_node(parent, false, 0).unwrap();
    search.add(child, value, 0).unwrap();

    // Leave room for the snapshot copy but not its first new role. Verification
    // must admit both before mutating the node and release the snapshot on refusal.
    let mut padding = Held::new(&meter);
    padding.grow(meter.peak() - meter.live(), &s).unwrap();
    let before = meter.live();
    let spare = search.mem.reserved - search.mem.other - search.mem.nodes.get();
    let fill = spare - search.st.nodes[child as usize].bytes;
    search.mem.take(fill, &s).unwrap();
    cap.set(before + 4 * size_of::<u32>());
    assert!(matches!(
        search.verify_count_plan(),
        Err(Stop::Fail(Error::Memory { .. }))
    ));
    assert!(search.st.nodes[child as usize].up.is_empty());
    assert_eq!(Rc::strong_count(&search.st.nodes[child as usize]), 1);
    assert_eq!(meter.live(), before);
    search.mem.give(fill);
    cap.set(usize::MAX);
    assert!(!search.verify_count_plan().unwrap());
    assert_eq!(search.anchor_dep(child, parent, role), Some(0));
    assert_eq!(Rc::strong_count(&search.st.nodes[child as usize]), 1);
    let width = search.st.nodes[child as usize].up.len();
    assert_eq!(width, 65);

    // Bring live credit up to the previous high-water mark. Allow the first
    // component buffer but refuse its growth before the wide edge is scanned.
    padding.grow(meter.peak() - meter.live(), &s).unwrap();
    let baseline = meter.live();
    cap.set(baseline + 4 * size_of::<u32>());
    s.work.set(0);
    assert!(matches!(
        search.verify_count_plan(),
        Err(Stop::Fail(Error::Memory { .. }))
    ));
    assert!(s.work.get() < width);
    assert_eq!(meter.live(), baseline);
    assert_eq!(meter.peak(), cap.get());

    // The component vector must still be charged when anchor scratch peaks.
    cap.set(usize::MAX);
    {
        let mut held = Held::new(&meter);
        let anchors = search
            .collect_required_anchors(child, comp, &mut held)
            .unwrap();
        assert_eq!(anchors.len(), 1);
        assert_eq!(anchors[0].1.len(), width);
    }
    let anchor_peak = meter.peak();
    cap.set(anchor_peak);
    assert!(matches!(
        search.verify_count_plan(),
        Err(Stop::Fail(Error::Memory { .. }))
    ));
    assert_eq!(meter.live(), baseline);
    assert_eq!(Rc::strong_count(&search.st.nodes[child as usize]), 1);

    cap.set(usize::MAX);
    assert!(search.verify_count_plan().unwrap());
    assert!(meter.peak() >= anchor_peak + width * size_of::<u32>());
    assert_eq!(meter.live(), baseline);
    drop(padding);
    drop(search);
    kb.mem.free(&s);
    assert_eq!(meter.live(), 0);
}

#[test]
fn dl15687c_nonmatching_observers_cancel_on_nominal_back_edge() {
    use std::sync::atomic::AtomicBool;

    let mut body = String::from("ClassAssertion(:Parent :a)\n");
    for i in 0..128 {
        writeln!(
            body,
            "SubClassOf(ObjectSomeValuesFrom(:r :Missing{i}) :Hit{i})"
        )
        .unwrap();
    }
    let axioms = ontology(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let armed = Arc::new(AtomicBool::new(false));
    let cancel = Arc::clone(&armed);
    let limits = Limits {
        cancelled: Some(Arc::new(move || cancel.load(Ordering::Relaxed))),
        ..Limits::default()
    };
    let meter = Meter::new(None);
    let s = Scratch {
        limits: &limits,
        meter: &meter,
        work: Cell::new(0),
    };
    let mut kb = Kb::read_with_mode(&rows, CountedMode::CountedOnly, &s)
        .unwrap()
        .unwrap();
    assert_eq!(kb.counted.observers_by_role[0].len(), 128);
    for verify in [false, true] {
        let mut work = WORK;
        let mut search = Search::new(&mut kb, &s, &mut work);
        search.start(&[], false, None).unwrap();
        let parent = search.st.nom_node[0];
        let child = search.alloc_node(parent, false, 0).unwrap();
        if verify {
            search.add_edge(child, parent, 0, 0).unwrap();
        }
        let baseline = meter.live();
        s.work.set(0);
        armed.store(true, Ordering::Relaxed);
        let result = if verify {
            search.verify_count_plan().map(|_| ())
        } else {
            search.add_edge(child, parent, 0, 0)
        };
        armed.store(false, Ordering::Relaxed);
        assert!(matches!(result, Err(Stop::Fail(Error::Cancelled))));
        assert_eq!(s.work.get(), 32);
        assert_eq!(search.anchor_dep(child, parent, 0), Some(0));
        assert!(search.st.nodes[child as usize].label.is_empty());
        assert_eq!(meter.live(), baseline);
    }
    kb.mem.free(&s);
    assert_eq!(meter.live(), 0);
}
