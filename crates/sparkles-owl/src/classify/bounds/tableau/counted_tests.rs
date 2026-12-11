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
        let mut search = Search {
            kb: &mut kb,
            s,
            st: State {
                test_root: u32::MAX,
                ..State::default()
            },
            deps: Deps::new(),
            stack: Vec::new(),
            next_epoch: 0,
            cur_epoch: 0,
            node_stamp: Vec::new(),
            node_trail: Vec::new(),
            or_trail: Vec::new(),
            dirty_trail: Vec::new(),
            least_trail: Vec::new(),
            mem: Ledger::new(s.meter),
            work: &mut work,
        };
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
        let mut search = Search {
            kb: &mut kb,
            s,
            st: State {
                test_root: u32::MAX,
                ..State::default()
            },
            deps: Deps::new(),
            stack: Vec::new(),
            next_epoch: 0,
            cur_epoch: 0,
            node_stamp: Vec::new(),
            node_trail: Vec::new(),
            or_trail: Vec::new(),
            dirty_trail: Vec::new(),
            least_trail: Vec::new(),
            mem: Ledger::new(s.meter),
            work: &mut work,
        };
        let told = search
            .build_count_told(&preds)
            .ok()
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
        assert_eq!(status, RegionEnumStatus::Complete);
        assert_eq!(
            emitted, 68,
            "67 disjoint fillers must yield exactly 68 target signatures"
        );
        drop(search);

        // Tiny-budget unknown fallback: returns Ok(None) (never false UNSAT!) and restores meter.
        let mut work_tiny = WORK;
        let mut search_tiny = Search {
            kb: &mut kb,
            s,
            st: State {
                test_root: u32::MAX,
                count: CountRuntime {
                    budget: CountBudget {
                        max_regions: 10,
                        ..CountBudget::default()
                    },
                    ..CountRuntime::default()
                },
                ..State::default()
            },
            deps: Deps::new(),
            stack: Vec::new(),
            next_epoch: 0,
            cur_epoch: 0,
            node_stamp: Vec::new(),
            node_trail: Vec::new(),
            or_trail: Vec::new(),
            dirty_trail: Vec::new(),
            least_trail: Vec::new(),
            mem: Ledger::new(s.meter),
            work: &mut work_tiny,
        };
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

    // Injected tight memory limit during counted solve restores meter to entry mark.
    {
        let limits = Limits::default();
        let meter_unbounded = Meter::new(None);
        let s_unb = Scratch {
            meter: &meter_unbounded,
            limits: &limits,
            work: Cell::new(0),
        };
        let mut kb_probe = Kb::read(&rows, &s_unb).unwrap().unwrap();
        let kb_peak = meter_unbounded.peak();
        kb_probe.mem.free(&s_unb);
        assert_eq!(meter_unbounded.live(), 0);

        let tight_cap = kb_peak.saturating_add(4 * 1024);
        let admit = |n: usize| n <= tight_cap;
        let meter = Meter::new(Some(&admit));
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let mark = s.meter.mark();
        if let Ok(Some(mut kb)) = Kb::read(&rows, &s) {
            let a_con = kb.intern(Con::Atom(kb.atom_of[&class("A")]), &s);
            if let Ok(a_con) = a_con {
                let mut work = WORK;
                let mut atoms = Vec::new();
                let res = test(&mut kb, &[a_con], &mut atoms, &mut work, &mut 0, &s);
                assert!(
                    matches!(res, Err(Error::Memory { .. }) | Ok(None)),
                    "expected Error::Memory or None under tight cap, got {res:?}"
                );
            }
            kb.mem.free(&s);
        }
        assert_eq!(s.meter.mark(), mark);
    }
}
