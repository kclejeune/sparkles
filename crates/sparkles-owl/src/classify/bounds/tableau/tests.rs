use super::*;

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

/// Runs `f` with a scratch that admits a quarter of a gibibyte.
fn scratch<T>(f: impl FnOnce(&Scratch<'_>) -> T) -> T {
    let limits = Limits::default();
    let admit = |n: usize| n <= 1 << 28;
    let meter = Meter::new(Some(&admit));
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    f(&s)
}

/// Whether the tableau proves `sub ⊑ sup` in `body`, or `None` outside the fragment.
fn entails(body: &str, sub: &str, sup: &str) -> Option<bool> {
    let axioms = ontology(body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mut kb = Kb::read(&rows, s).unwrap()?;
        let a = kb
            .intern(Con::Atom(*kb.atom_of.get(&class(sub))?), s)
            .unwrap();
        let b = kb
            .intern(Con::Not(*kb.atom_of.get(&class(sup))?), s)
            .unwrap();
        let mut work = WORK;
        let mut atoms = Vec::new();
        let sat = test(&mut kb, &[a, b], &mut atoms, &mut work, &mut 0, s).unwrap()?;
        Some(!sat)
    })
}

/// Whether `name` is satisfiable in `body`.
fn satisfiable(body: &str, name: &str) -> Option<bool> {
    let axioms = ontology(body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mut kb = Kb::read(&rows, s).unwrap()?;
        let a = kb
            .intern(Con::Atom(*kb.atom_of.get(&class(name))?), s)
            .unwrap();
        let mut work = WORK;
        let mut atoms = Vec::new();
        test(&mut kb, &[a], &mut atoms, &mut work, &mut 0, s).unwrap()
    })
}

#[test]
fn a_union_and_a_universal_restriction_give_a_subsumption() {
    let body = "SubClassOf(:A ObjectUnionOf(:B :C)) SubClassOf(:B :D) SubClassOf(:C :D)
        SubClassOf(:E ObjectSomeValuesFrom(:r :A))
        SubClassOf(ObjectSomeValuesFrom(:r :D) :F)
        EquivalentClasses(:G ObjectIntersectionOf(:E ObjectAllValuesFrom(:r :H)))
        SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:A :H)) :K)";
    assert_eq!(entails(body, "A", "D"), Some(true));
    assert_eq!(entails(body, "E", "F"), Some(true));
    assert_eq!(entails(body, "G", "K"), Some(true));
    assert_eq!(entails(body, "E", "K"), Some(false));
    assert_eq!(entails(body, "A", "B"), Some(false));
}

#[test]
fn a_universal_restriction_on_the_left_is_decided() {
    // an element without a successor over `r` has every universal restriction over it
    let body = "EquivalentClasses(:Leaf ObjectAllValuesFrom(:r owl:Nothing))
        EquivalentClasses(:Good ObjectAllValuesFrom(:r :P))
        SubClassOf(:X ObjectIntersectionOf(:Y ObjectAllValuesFrom(:r ObjectIntersectionOf(:P :Q))))";
    assert_eq!(entails(body, "Leaf", "Good"), Some(true));
    assert_eq!(entails(body, "X", "Good"), Some(true));
    assert_eq!(entails(body, "Good", "Leaf"), Some(false));
}

#[test]
fn inverse_and_transitive_properties_propagate() {
    let body = "InverseObjectProperties(:part :partOf) TransitiveObjectProperty(:part)
        SubObjectPropertyOf(:direct :part)
        SubClassOf(:Whole ObjectAllValuesFrom(:part :Piece))
        SubClassOf(:A ObjectSomeValuesFrom(:partOf ObjectSomeValuesFrom(:partOf :Whole)))
        SubClassOf(:B ObjectSomeValuesFrom(:direct ObjectSomeValuesFrom(:direct :T)))
        SubClassOf(ObjectSomeValuesFrom(:part :T) :HasT)
        SubClassOf(:C ObjectSomeValuesFrom(ObjectInverseOf(:direct) :Whole))";
    assert_eq!(entails(body, "A", "Piece"), Some(true));
    assert_eq!(entails(body, "B", "HasT"), Some(true));
    assert_eq!(entails(body, "C", "Piece"), Some(true));
    assert_eq!(entails(body, "B", "Piece"), Some(false));
}

#[test]
fn number_restrictions_merge_and_clash() {
    let body = "SubClassOf(:A ObjectIntersectionOf(ObjectSomeValuesFrom(:r :B) ObjectSomeValuesFrom(:r :C)
            ObjectMaxCardinality(1 :r)))
        SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:B :C)) :Both)
        DisjointClasses(:B :D)
        SubClassOf(:E ObjectIntersectionOf(:A ObjectSomeValuesFrom(:r :D)))
        SubClassOf(:F ObjectIntersectionOf(ObjectMinCardinality(3 :r :B) ObjectMaxCardinality(2 :r)))
        SubClassOf(:G ObjectIntersectionOf(ObjectExactCardinality(2 :r :B) ObjectSomeValuesFrom(:r :C)
            ObjectAllValuesFrom(:r ObjectUnionOf(:B :P))))
        SubClassOf(:H ObjectIntersectionOf(ObjectMinCardinality(2 :r :B) ObjectMaxCardinality(2 :r)
            ObjectSomeValuesFrom(:r :C)))
        SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:B :C)) :Both)";
    assert_eq!(entails(body, "A", "Both"), Some(true));
    assert_eq!(satisfiable(body, "E"), Some(false));
    assert_eq!(satisfiable(body, "F"), Some(false));
    assert_eq!(satisfiable(body, "G"), Some(true));
    assert_eq!(entails(body, "G", "Both"), Some(false));
    assert_eq!(entails(body, "H", "Both"), Some(true));
}

#[test]
fn a_functional_inverse_merges_a_successor_into_the_parent() {
    let body = "InverseObjectProperties(:life :lifeOf) FunctionalObjectProperty(:lifeOf)
        SubClassOf(:Being ObjectSomeValuesFrom(:life :Life))
        SubClassOf(:Life ObjectSomeValuesFrom(:lifeOf :Owner))
        SubClassOf(:Owner :Marked)";
    // the life's owner is the being itself
    assert_eq!(entails(body, "Being", "Marked"), Some(true));
    assert_eq!(entails(body, "Life", "Marked"), Some(false));
}

#[test]
fn a_cycle_is_blocked() {
    // every `A` has a successor that sends `B` back to it
    let body = "InverseObjectProperties(:r :s)
        SubClassOf(:A ObjectSomeValuesFrom(:r :A))
        SubClassOf(:A ObjectAllValuesFrom(:s :B))
        SubClassOf(:B ObjectAllValuesFrom(:s ObjectUnionOf(:C :D)))
        SubClassOf(:Start ObjectIntersectionOf(:A ObjectComplementOf(:B)))
        SubClassOf(:Free ObjectSomeValuesFrom(:r :Free))
        SubClassOf(:Free ObjectAllValuesFrom(:r ObjectUnionOf(:C :D)))";
    assert_eq!(satisfiable(body, "A"), Some(true));
    assert_eq!(satisfiable(body, "Start"), Some(false));
    assert_eq!(entails(body, "A", "B"), Some(true));
    assert_eq!(satisfiable(body, "Free"), Some(true));
    assert_eq!(entails(body, "Free", "C"), Some(false));
    // the first element of a chain is reached from nothing, so nothing is sent to it
    let more = format!("{body} SubClassOf(:Loop ObjectSomeValuesFrom(:s :A))");
    assert_eq!(entails(&more, "Loop", "B"), Some(false));
    assert_eq!(entails(&more, "Loop", "C"), Some(false));
}

#[test]
fn constructs_outside_the_fragment_decline() {
    for body in [
        "TransitiveObjectProperty(:r) SubClassOf(:A ObjectHasSelf(:r))",
        "SubObjectPropertyOf(ObjectPropertyChain(:r :s :r) :s) SubClassOf(:A :B)",
        "SubObjectPropertyOf(ObjectPropertyChain(:p :q) :r) SubObjectPropertyOf(ObjectPropertyChain(:r :q) :p) SubClassOf(:A :B)",
        "TransitiveObjectProperty(:r) SubClassOf(:A ObjectMaxCardinality(1 :r))",
        "SubObjectPropertyOf(ObjectPropertyChain(:p :q) :r) SubClassOf(:A ObjectMaxCardinality(1 :r))",
        "SubClassOf(:A ObjectSomeValuesFrom(owl:topObjectProperty :B))",
        "HasKey(:A (:r) ())",
    ] {
        assert_eq!(satisfiable(body, "A"), None, "{body}");
    }
}

#[test]
fn sriq_reflexive_irreflexive_asymmetric_self_and_chains() {
    let body = "
        ReflexiveObjectProperty(:refl)
        SubClassOf(:A ObjectAllValuesFrom(:refl :B))
        IrreflexiveObjectProperty(:irref)
        SubClassOf(:BadSelf ObjectHasSelf(:irref))
        AsymmetricObjectProperty(:asym)
        SymmetricObjectProperty(:sym)
        SubObjectPropertyOf(:sym :asym)
        SubClassOf(:BadAsym ObjectSomeValuesFrom(:sym :X))
        SubObjectPropertyOf(ObjectPropertyChain(:p :q) :r)
        SubClassOf(:ChainSrc ObjectSomeValuesFrom(:p ObjectSomeValuesFrom(:q :Target)))
        SubClassOf(ObjectSomeValuesFrom(:r :Target) :ChainHit)
        SubObjectPropertyOf(ObjectPropertyChain(:s :t) :t)
        SubObjectPropertyOf(ObjectPropertyChain(:t :s) :t)
        SubClassOf(:TwoSide ObjectSomeValuesFrom(:s ObjectSomeValuesFrom(:t ObjectSomeValuesFrom(:s :Leaf))))
        SubClassOf(ObjectSomeValuesFrom(:t :Leaf) :TwoSideHit)
        SubClassOf(:HasS ObjectIntersectionOf(ObjectHasSelf(:s1) ObjectAllValuesFrom(:s1 :GotSelf)))
        SubClassOf(:MergeSelf ObjectIntersectionOf(ObjectHasSelf(:m) ObjectSomeValuesFrom(:m :Other) ObjectMaxCardinality(1 :m)))
    ";
    assert_eq!(entails(body, "A", "B"), Some(true));
    assert_eq!(satisfiable(body, "BadSelf"), Some(false));
    assert_eq!(satisfiable(body, "BadAsym"), Some(false));
    assert_eq!(entails(body, "ChainSrc", "ChainHit"), Some(true));
    assert_eq!(entails(body, "TwoSide", "TwoSideHit"), Some(true));
    assert_eq!(entails(body, "HasS", "GotSelf"), Some(true));
    assert_eq!(entails(body, "MergeSelf", "Other"), Some(true));
}

#[test]
fn disjoint_reflexive_roles_make_the_module_unsatisfiable() {
    for reflexivity in [
        "ReflexiveObjectProperty(:r) ReflexiveObjectProperty(:s)",
        "ReflexiveObjectProperty(:p) SubObjectPropertyOf(:p :r) SubObjectPropertyOf(:p :s)",
    ] {
        let body = format!("{reflexivity} DisjointObjectProperties(:r :s) SubClassOf(:A :B)");
        assert_eq!(satisfiable(&body, "A"), Some(false));
    }
}

#[test]
fn transitive_subproperty_under_chain_component_propagates() {
    let body = "
        TransitiveObjectProperty(:q)
        SubObjectPropertyOf(:q :s)
        SubObjectPropertyOf(ObjectPropertyChain(:s :t) :r)
        SubClassOf(:A ObjectSomeValuesFrom(:q ObjectSomeValuesFrom(:q ObjectSomeValuesFrom(:t :D))))
        SubClassOf(ObjectSomeValuesFrom(:r :D) :E)
        SubClassOf(:A2 ObjectSomeValuesFrom(:q ObjectSomeValuesFrom(:t :D)))
    ";
    assert_eq!(entails(body, "A2", "E"), Some(true));
    assert_eq!(entails(body, "A", "E"), Some(true));
}

#[test]
fn nested_role_chain_through_equivalent_role_propagates() {
    let body = "
        SubObjectPropertyOf(ObjectPropertyChain(:u :v) :q)
        SubObjectPropertyOf(ObjectPropertyChain(:q :t) :s)
        EquivalentObjectProperties(:r :s)
        SubClassOf(:A ObjectAllValuesFrom(:r :B))
        SubClassOf(:A ObjectSomeValuesFrom(:u ObjectSomeValuesFrom(:v ObjectSomeValuesFrom(:t :C))))
        DisjointClasses(:B :C)
    ";
    assert_eq!(satisfiable(body, "A"), Some(false));
    let body_entail = "
        SubObjectPropertyOf(ObjectPropertyChain(:u :v) :q)
        SubObjectPropertyOf(ObjectPropertyChain(:q :t) :s)
        EquivalentObjectProperties(:r :s)
        SubClassOf(:A ObjectSomeValuesFrom(:u ObjectSomeValuesFrom(:v ObjectSomeValuesFrom(:t :C))))
        SubClassOf(ObjectSomeValuesFrom(:r :C) :E)
    ";
    assert_eq!(entails(body_entail, "A", "E"), Some(true));
}

#[test]
fn build_nfas_respects_memory_and_work_limits() {
    use std::fmt::Write;
    let mut plain_body = String::new();
    for i in 0..800 {
        write!(plain_body, "Declaration(ObjectProperty(:p{i})) ").unwrap();
    }
    let plain_axioms = ontology(&plain_body);
    let plain_rows: Vec<&K> = plain_axioms.iter().map(|a| &a.kind).collect();
    let plain_peak = {
        let limits = Limits::default();
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let mut kb = Kb::read(&plain_rows, &s).unwrap().expect("plain read");
        kb.mem.free(&s);
        assert_eq!(meter.live(), 0);
        meter.peak()
    };

    let chained_body =
        format!("{plain_body} SubObjectPropertyOf(ObjectPropertyChain(:p0 :p1) :p2)");
    let chained_axioms = ontology(&chained_body);
    let chained_rows: Vec<&K> = chained_axioms.iter().map(|a| &a.kind).collect();

    // Tight memory limit: enough for entity/hierarchy collection, too small for `p_reach`
    // (`800 * 800 = 640_000` bytes) in `build_nfas`.
    let cap = plain_peak + 128 * 1024;
    {
        let limits = Limits::default();
        let admit = |n: usize| n <= cap;
        let meter = Meter::new(Some(&admit));
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let err = Kb::read(&chained_rows, &s).err();
        assert!(
            matches!(err, Some(Error::Memory { .. })),
            "expected Memory decline in build_nfas, got {err:?}"
        );
        assert_eq!(meter.live(), 0);
        assert!(meter.peak() <= cap);
    }

    // Tight work budget: passes entity/property collection, trips `s.spend` in `build_nfas`.
    {
        let limits = Limits::default();
        let admit = |n: usize| n <= 1 << 28;
        let meter = Meter::new(Some(&admit));
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(ROW_WORK.saturating_sub(4_000)),
        };
        assert!(Kb::read(&chained_rows, &s).unwrap().is_none());
        assert_eq!(meter.live(), 0);
    }
}

// Every upper candidate lies outside the module. No satisfiability test is
// needed, so only the row traversal can observe the stop or the work bound.
fn outside_module_scan(
    limits: &Limits,
    start: usize,
    width: usize,
) -> (Result<Option<usize>, Error>, usize) {
    let names: Vec<_> = (0..128).map(|i| class(&format!("X{i}"))).collect();
    let seed: Vec<_> = names.iter().collect();
    let mut decls: Vec<_> = names
        .iter()
        .cloned()
        .map(|c| K::Declaration(Entity::Class(c)))
        .collect();
    let outsiders: Vec<_> = (0..width).map(|i| class(&format!("Outside{i}"))).collect();
    decls.extend(
        outsiders
            .iter()
            .cloned()
            .map(|c| K::Declaration(Entity::Class(c))),
    );
    let refs: Vec<_> = decls.iter().collect();
    let low = Saturation::new()
        .classify(&refs, None, &Limits::default())
        .unwrap()
        .taxonomy;
    let mut outside: Vec<_> = outsiders
        .iter()
        .map(|c| low.node_of(c).unwrap() as u32)
        .collect();
    outside.sort_unstable();
    let mut candidates = vec![Some(Vec::new()); low.nodes().len()];
    for c in &names {
        candidates[low.node_of(c).unwrap()] = Some(outside.clone());
    }
    scratch(|setup| {
        let rows = closure(&low, false, setup).unwrap().unwrap();
        let mark = setup.meter.mark();
        let mut kb = Kb::read(&refs[..names.len()], setup).unwrap().unwrap();
        let s = Scratch {
            meter: setup.meter,
            limits,
            work: Cell::new(start),
        };
        let result = rows_of(&mut kb, &seed, false, &low, &rows, Some(&candidates), &s);
        kb.mem.free(setup);
        let result = result.map(|answer| {
            answer.map(|(proved, tests)| {
                assert!(proved.is_empty());
                tests
            })
        });
        assert_eq!(setup.meter.mark(), mark);
        (result, s.work.get())
    })
}

#[test]
fn wide_candidate_scan_charges_work_even_without_search() {
    let limits = Limits::default();
    let (answer, spent) = outside_module_scan(&limits, 0, 32);
    assert_eq!(answer.unwrap(), Some(0));
    assert!(spent >= 128 + 128 * 128);
    let (answer, end) = outside_module_scan(&limits, ROW_WORK - 1024, 32);
    assert!(answer.unwrap().is_none());
    assert!(end >= ROW_WORK);
}

#[test]
fn sparse_candidate_scan_charges_visits_without_scanning_the_module_per_row() {
    let limits = Limits::default();
    let (answer, spent) = outside_module_scan(&limits, 0, 1);
    assert_eq!(answer.unwrap(), Some(0));
    // Atom mapping, subjects, candidate nodes and their class names.
    assert!((4 * 128..1024).contains(&spent));
    let (answer, end) = outside_module_scan(&limits, ROW_WORK - 256, 1);
    assert!(answer.unwrap().is_none());
    assert!(end >= ROW_WORK);
}

#[test]
fn wide_candidate_scan_observes_cancellation_without_search() {
    for width in [1, 32] {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let polls = Arc::new(AtomicUsize::new(0));
        let seen = polls.clone();
        let limits = Limits {
            cancelled: Some(Arc::new(move || seen.fetch_add(1, Ordering::Relaxed) == 8)),
            ..Limits::default()
        };
        let (answer, spent) = outside_module_scan(&limits, 0, width);
        assert!(matches!(answer, Err(Error::Cancelled)));
        assert_eq!(polls.load(Ordering::Relaxed), 9);
        assert!((128..=9 * 32).contains(&spent));
    }
}

#[test]
fn first_denial_aborts_reading_one_wide_axiom() {
    let ax = K::DisjointClasses(
        (0..4096)
            .map(|i| C::Class(class(&format!("X{i}"))))
            .collect(),
    );
    // Also fail after the first chunk has been admitted and populated.
    for cap in [0, CHUNK] {
        let denied = Cell::new(0usize);
        let admit = |bytes: usize| {
            if bytes > cap {
                denied.set(denied.get() + 1);
                return false;
            }
            true
        };
        let meter = Meter::new(Some(&admit));
        let limits = Limits::default();
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        assert!(matches!(Kb::read(&[&ax], &s), Err(Error::Memory { .. })));
        assert_eq!(meter.mark(), 0);
        assert_eq!(meter.peak(), cap);
        assert_eq!(denied.get(), 1);
    }
}

#[test]
fn cancellation_stops_inside_one_wide_entity_walk() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let ax = K::DisjointClasses(
        (0..4096)
            .map(|i| C::Class(class(&format!("X{i}"))))
            .collect(),
    );
    let polls = Arc::new(AtomicUsize::new(0));
    let seen = polls.clone();
    let limits = Limits {
        cancelled: Some(Arc::new(move || seen.fetch_add(1, Ordering::Relaxed) >= 1)),
        ..Limits::default()
    };
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    assert!(matches!(Kb::read(&[&ax], &s), Err(Error::Cancelled)));
    assert_eq!(meter.mark(), 0);
    assert_eq!(meter.peak(), CHUNK);
}

#[test]
fn property_and_individual_visitors_stop_at_the_first_refusal() {
    for text in [
        "DisjointObjectProperties(:r :s)",
        "DisjointDataProperties(:p :q)",
        "DifferentIndividuals(:i :j)",
    ] {
        let input = ontology(text);
        let refs: Vec<_> = input.iter().map(|a| &a.kind).collect();
        let denied = Cell::new(0usize);
        let refuse = |_: usize| {
            denied.set(denied.get() + 1);
            false
        };
        let meter = Meter::new(Some(&refuse));
        let limits = Limits::default();
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        assert!(
            matches!(Kb::read(&refs, &s), Err(Error::Memory { .. })),
            "{text}"
        );
        assert_eq!(denied.get(), 1, "{text}");
        assert_eq!(meter.mark(), 0);
    }
}

#[test]
fn cached_models_preserve_required_candidates_after_refutations() {
    let decls = ontology(
        "Declaration(Class(:A)) Declaration(Class(:B)) Declaration(Class(:C))
         Declaration(Class(:D)) Declaration(Class(:E)) Declaration(Class(:F))",
    );
    let refs: Vec<_> = decls.iter().map(|a| &a.kind).collect();
    let low = Saturation::new()
        .classify(&refs, None, &Limits::default())
        .unwrap()
        .taxonomy;
    let input = ontology(
        "SubClassOf(:A :D) SubClassOf(:D ObjectUnionOf(:B :C))
         SubClassOf(:D :E) SubClassOf(:D :F)",
    );
    let module: Vec<_> = input.iter().map(|a| &a.kind).collect();
    let a = class("A");
    let d = class("D");
    let mut candidates = vec![Some(Vec::new()); low.nodes().len()];
    for c in [&a, &d] {
        let mut extra: Vec<_> = ["B", "C", "D", "E", "F"]
            .iter()
            .map(|name| low.node_of(&class(name)).unwrap() as u32)
            .filter(|&n| n != low.node_of(c).unwrap() as u32)
            .collect();
        extra.sort_unstable();
        candidates[low.node_of(c).unwrap()] = Some(extra);
    }
    for upper in [None, Some(candidates.as_slice())] {
        scratch(|s| {
            let rows = closure(&low, false, s).unwrap().unwrap();
            let mark = s.meter.mark();
            let (proved, _) = settle(&module, &[&a, &d], false, &low, &rows, upper, s)
                .unwrap()
                .expect("all rows settled");
            let sub = |x: &str, y: &str| K::SubClassOf(C::Class(class(x)), C::Class(class(y)));
            for expected in [
                sub("A", "D"),
                sub("A", "E"),
                sub("A", "F"),
                sub("D", "E"),
                sub("D", "F"),
            ] {
                assert!(proved.contains(&expected), "{expected:?}");
            }
            assert_eq!(proved.len(), 5);
            assert_eq!(s.meter.mark(), mark + vec_bytes(&proved) + heap(&proved));
        });
    }
}

#[test]
fn settle_frees_meter_on_early_return_and_accounts_proved_once() {
    // Module proves `A ⊑ B`, while `C` is unsatisfiable; an inconsistent module with
    // `top = true` exits early with `Ok(None)`.
    let unsat_body = "
        Declaration(Class(:A)) Declaration(Class(:B))
        SubClassOf(owl:Thing :A)
        SubClassOf(:A :B)
        DisjointClasses(:A :B)
    ";
    let unsat_axioms = ontology(unsat_body);
    let unsat_rows: Vec<&K> = unsat_axioms.iter().map(|a| &a.kind).collect();
    let empty_tax = Saturation::new()
        .classify(&[], None, &Limits::default())
        .unwrap()
        .taxonomy;
    scratch(|s| {
        let rows = closure(&empty_tax, false, s).unwrap().unwrap();
        let mark = s.meter.live();
        assert!(
            settle(&unsat_rows, &[], true, &empty_tax, &rows, None, s)
                .unwrap()
                .is_none()
        );
        assert_eq!(s.meter.live(), mark);
    });

    // Normal settle proves `A ⊑ D` and leaves exactly `vec_bytes + heap` on the meter.
    let body = "
        SubClassOf(:A ObjectUnionOf(:B :C))
        SubClassOf(:B :D)
        SubClassOf(:C :D)
    ";
    let axioms = ontology(body);
    let mod_rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    let decls = ontology(
        "Declaration(Class(:A)) Declaration(Class(:B)) Declaration(Class(:C)) Declaration(Class(:D))",
    );
    let decl_rows: Vec<&K> = decls.iter().map(|a| &a.kind).collect();
    let low_tax = Saturation::new()
        .classify(&decl_rows, None, &Limits::default())
        .unwrap()
        .taxonomy;
    let a = class("A");
    let seed = [&a];
    scratch(|s| {
        let rows = closure(&low_tax, false, s).unwrap().unwrap();
        let mark = s.meter.live();
        let (proved, _) = settle(&mod_rows, &seed, false, &low_tax, &rows, None, s)
            .unwrap()
            .expect("settled");
        assert!(!proved.is_empty());
        assert_eq!(s.meter.live(), mark + vec_bytes(&proved) + heap(&proved));
    });
}

#[test]
fn sriq_datatypes_clash_and_entail() {
    let body = "
        FunctionalDataProperty(:val)
        SubClassOf(:Str DataSomeValuesFrom(:val xsd:string))
        SubClassOf(:Int DataSomeValuesFrom(:val xsd:integer))
        SubClassOf(:Both ObjectIntersectionOf(:Str :Int))
        SubClassOf(:OnlyInt DataAllValuesFrom(:val xsd:integer))
        SubClassOf(:StrOnlyInt ObjectIntersectionOf(:Str :OnlyInt))
        SubClassOf(:TrueVal DataHasValue(:val \"true\"^^xsd:boolean))
        SubClassOf(:FalseVal DataHasValue(:val \"false\"^^xsd:boolean))
        SubClassOf(:BothBool ObjectIntersectionOf(:TrueVal :FalseVal))
        SubClassOf(:Ok ObjectIntersectionOf(:Int :OnlyInt))
    ";
    assert_eq!(satisfiable(body, "Both"), Some(false));
    assert_eq!(satisfiable(body, "StrOnlyInt"), Some(false));
    assert_eq!(satisfiable(body, "BothBool"), Some(false));
    assert_eq!(satisfiable(body, "Ok"), Some(true));
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

const CLASSES: usize = 6;

/// A property for a restriction: `t` is transitive and stays out of number restrictions.
fn property(rng: &mut Rng, counted: bool) -> String {
    let names = if counted { 3 } else { 4 };
    let p = [":p", ":q", ":f", ":t"][rng.below(names)];
    if rng.chance(25) {
        format!("ObjectInverseOf({p})")
    } else {
        p.to_string()
    }
}

fn name(rng: &mut Rng) -> String {
    format!(":C{}", rng.below(CLASSES))
}

fn expression(rng: &mut Rng, depth: usize) -> String {
    if depth == 0 || rng.chance(30) {
        return if rng.chance(15) {
            format!("ObjectComplementOf({})", name(rng))
        } else {
            name(rng)
        };
    }
    let inner = |rng: &mut Rng| expression(rng, depth - 1);
    match rng.below(9) {
        0 => format!("ObjectIntersectionOf({} {})", inner(rng), inner(rng)),
        1 | 2 => format!("ObjectUnionOf({} {})", inner(rng), inner(rng)),
        3 | 4 => format!(
            "ObjectSomeValuesFrom({} {})",
            property(rng, false),
            inner(rng)
        ),
        5 | 6 => format!(
            "ObjectAllValuesFrom({} {})",
            property(rng, false),
            inner(rng)
        ),
        7 => format!(
            "ObjectMinCardinality({} {} {})",
            2 + rng.below(2),
            property(rng, true),
            inner(rng)
        ),
        _ => {
            let n = 1 + rng.below(2);
            let p = property(rng, true);
            match rng.below(3) {
                0 => format!("ObjectMaxCardinality({n} {p})"),
                1 => format!("ObjectMaxCardinality({n} {p} {})", inner(rng)),
                _ => format!("ObjectExactCardinality({n} {p} {})", inner(rng)),
            }
        }
    }
}

/// A small terminology of SHIQ in functional-style syntax.
fn terminology(seed: u64) -> String {
    use std::fmt::Write;
    let mut rng = Rng(seed.wrapping_mul(0x2545_F491_4F6C_DD1D) ^ 0x5851_F42D);
    let mut body = String::from("TransitiveObjectProperty(:t) ");
    for i in 0..CLASSES {
        write!(body, "Declaration(Class(:C{i})) ").unwrap();
    }
    if rng.chance(50) {
        body.push_str("SubObjectPropertyOf(:p :q) ");
    }
    if rng.chance(40) {
        body.push_str("InverseObjectProperties(:p :f) ");
    }
    if rng.chance(40) {
        body.push_str("FunctionalObjectProperty(:f) ");
    }
    if rng.chance(20) {
        body.push_str("InverseFunctionalObjectProperty(:q) ");
    }
    if rng.chance(30) {
        body.push_str("SubObjectPropertyOf(:q :t) ");
    }
    if rng.chance(20) {
        body.push_str("SymmetricObjectProperty(:q) ");
    }
    for _ in 0..4 + rng.below(6) {
        let left = match rng.below(10) {
            0 => format!(
                "ObjectIntersectionOf({} {})",
                name(&mut rng),
                name(&mut rng)
            ),
            1 => format!(
                "ObjectSomeValuesFrom({} {})",
                property(&mut rng, false),
                name(&mut rng)
            ),
            2 => format!(
                "ObjectAllValuesFrom({} {})",
                property(&mut rng, false),
                name(&mut rng)
            ),
            3 => expression(&mut rng, 1),
            _ => name(&mut rng),
        };
        let right = expression(&mut rng, 2);
        if rng.chance(15) {
            write!(body, "EquivalentClasses({left} {right}) ").unwrap();
        } else {
            write!(body, "SubClassOf({left} {right}) ").unwrap();
        }
    }
    if rng.chance(30) {
        write!(
            body,
            "DisjointClasses({} {}) ",
            name(&mut rng),
            name(&mut rng)
        )
        .unwrap();
    }
    if rng.chance(25) {
        write!(
            body,
            "ObjectPropertyDomain({} {}) ",
            property(&mut rng, false),
            expression(&mut rng, 1)
        )
        .unwrap();
    }
    if rng.chance(25) {
        write!(
            body,
            "ObjectPropertyRange({} {}) ",
            property(&mut rng, false),
            expression(&mut rng, 1)
        )
        .unwrap();
    }
    body
}

/// Every subsumption between two named classes of seeded terminologies agrees with a
/// complete run of the classifier.
#[test]
fn seeded_shiq_tests_match_the_classifier() {
    let seeds: u64 = std::env::var("SPARKLES_TABLEAU_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(400);
    let mut compared = 0usize;
    let mut held = 0usize;
    let mut over = 0usize;
    for seed in 0..seeds {
        let body = terminology(seed);
        let axioms = ontology(&body);
        let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        let reference = sat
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
        if !reference.complete {
            continue;
        }
        scratch(|s| {
            let mut kb = Kb::read(&rows, s).unwrap().expect("in the fragment");
            let mut work = 1 << 20;
            let mut atoms = Vec::new();
            for i in 0..CLASSES {
                let mut overlay = None;
                for j in 0..CLASSES {
                    if i == j {
                        continue;
                    }
                    let (sub, sup) = (class(&format!("C{i}")), class(&format!("C{j}")));
                    let a = kb.intern(Con::Atom(kb.atom_of[&sub]), s).unwrap();
                    let b = kb.intern(Con::Not(kb.atom_of[&sup]), s).unwrap();
                    let model = match test(&mut kb, &[a, b], &mut atoms, &mut work, &mut 0, s) {
                        Ok(Some(model)) => model,
                        Ok(None) | Err(Error::Memory { .. }) => {
                            over += 1;
                            return;
                        }
                        Err(e) => panic!("seed {seed}: {e:?}"),
                    };
                    if seed < 64 {
                        let mut allowance = 1 << 20;
                        let answer = run_test_from(
                            &mut kb,
                            &[a, b],
                            true,
                            None,
                            false,
                            &mut atoms,
                            None,
                            None,
                            None,
                            &mut allowance,
                            &mut 0,
                            s,
                            Some(&mut overlay),
                        )
                        .unwrap();
                        assert_eq!(
                            answer,
                            Some(model),
                            "overlay seed {seed}: C{i} ⊑ C{j} in {body}"
                        );
                    }
                    let expected = reference.taxonomy.is_subclass(&sub, &sup);
                    assert_eq!(!model, expected, "seed {seed}: C{i} ⊑ C{j} in {body}");
                    compared += 1;
                    held += usize::from(expected);
                }
            }
            kb.mem.free(s);
        });
    }
    if std::env::var_os("SPARKLES_TABLEAU_STATS").is_some() {
        eprintln!("seeds={seeds} compared={compared} held={held} over={over}");
    }
    if seeds >= 400 {
        assert!(compared >= 5000, "{compared}");
        assert!(held >= 500, "{held}");
        assert!(over <= 40, "{over}");
    }
}

/// A small terminology of SRIQ(D): reflexive, irreflexive, asymmetric and disjoint
/// properties, `ObjectHasSelf`, regular property chains and datatype restrictions.
fn sriq_d_terminology(seed: u64) -> String {
    use std::fmt::Write;
    let mut rng = Rng(seed.wrapping_mul(0x632B_E59B_D9B4_E019) ^ 0x517C_C1B7);
    let mut body = String::from(
        "Declaration(ObjectProperty(:p)) Declaration(ObjectProperty(:q)) \
         Declaration(ObjectProperty(:r)) Declaration(ObjectProperty(:s)) \
         Declaration(ObjectProperty(:t)) \
         Declaration(DataProperty(:d1)) Declaration(DataProperty(:d2)) ",
    );
    for i in 0..CLASSES {
        write!(body, "Declaration(Class(:C{i})) ").unwrap();
    }
    if rng.chance(40) {
        body.push_str("SubObjectPropertyOf(:p :q) ");
    }
    if rng.chance(45) {
        body.push_str("TransitiveObjectProperty(:t) ");
    }
    if rng.chance(55) {
        body.push_str("SubObjectPropertyOf(:t :q) ");
    }
    if rng.chance(35) {
        body.push_str("ReflexiveObjectProperty(:r) ");
    }
    if rng.chance(35) {
        body.push_str("IrreflexiveObjectProperty(:s) ");
    }
    if rng.chance(25) {
        body.push_str("AsymmetricObjectProperty(:p) ");
    }
    if rng.chance(25) {
        body.push_str("DisjointObjectProperties(:p :s) ");
    }
    if rng.chance(45) {
        body.push_str("SubObjectPropertyOf(ObjectPropertyChain(:p :q) :r) ");
    }
    if rng.chance(35) {
        body.push_str("SubObjectPropertyOf(ObjectPropertyChain(:q :r) :r) ");
    }
    if rng.chance(40) {
        body.push_str("FunctionalDataProperty(:d1) ");
    }
    if rng.chance(35) {
        body.push_str("SubDataPropertyOf(:d2 :d1) ");
    }
    let data_expr = |rng: &mut Rng| -> String {
        let dp = if rng.chance(60) { ":d1" } else { ":d2" };
        match rng.below(5) {
            0 => format!("DataSomeValuesFrom({dp} xsd:integer)"),
            1 => format!("DataSomeValuesFrom({dp} xsd:string)"),
            2 => format!("DataAllValuesFrom({dp} xsd:integer)"),
            3 => format!("DataHasValue({dp} \"true\"^^xsd:boolean)"),
            _ => format!("DataHasValue({dp} \"false\"^^xsd:boolean)"),
        }
    };
    let sriq_expr = |rng: &mut Rng| -> String {
        match rng.below(9) {
            0 => format!(
                "ObjectHasSelf({})",
                if rng.chance(50) { ":s" } else { ":p" }
            ),
            1 | 2 => data_expr(rng),
            3 => format!(
                "ObjectAllValuesFrom({} {})",
                [":p", ":q", ":r", ":s", ":t"][rng.below(5)],
                name(rng)
            ),
            4 => format!(
                "ObjectSomeValuesFrom({} {})",
                [":p", ":q", ":r", ":s", ":t"][rng.below(5)],
                name(rng)
            ),
            5 => format!("ObjectUnionOf({} {})", name(rng), name(rng)),
            6 => format!("ObjectIntersectionOf({} {})", name(rng), name(rng)),
            7 => format!(
                "ObjectMaxCardinality(1 {} {})",
                if rng.chance(50) { ":p" } else { ":s" },
                name(rng)
            ),
            _ => format!("ObjectComplementOf({})", name(rng)),
        }
    };
    for _ in 0..5 + rng.below(6) {
        let left = if rng.chance(20) {
            sriq_expr(&mut rng)
        } else {
            name(&mut rng)
        };
        let right = sriq_expr(&mut rng);
        if rng.chance(15) {
            write!(body, "EquivalentClasses({left} {right}) ").unwrap();
        } else {
            write!(body, "SubClassOf({left} {right}) ").unwrap();
        }
    }
    body
}

#[test]
fn seeded_sriq_d_tests_match_the_classifier() {
    let seeds: u64 = std::env::var("SPARKLES_TABLEAU_SRIQ_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(200);
    let mut compared = 0usize;
    let mut held = 0usize;
    let mut over = 0usize;
    for seed in 0..seeds {
        let body = sriq_d_terminology(seed);
        let axioms = ontology(&body);
        let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        let reference = sat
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
        if !reference.complete {
            continue;
        }
        scratch(|s| {
            let Some(mut kb) = Kb::read(&rows, s).unwrap() else {
                return;
            };
            let mut work = 1 << 20;
            let mut atoms = Vec::new();
            for i in 0..CLASSES {
                for j in 0..CLASSES {
                    if i == j {
                        continue;
                    }
                    let (sub, sup) = (class(&format!("C{i}")), class(&format!("C{j}")));
                    let a = kb.intern(Con::Atom(kb.atom_of[&sub]), s).unwrap();
                    let b = kb.intern(Con::Not(kb.atom_of[&sup]), s).unwrap();
                    let model = match test(&mut kb, &[a, b], &mut atoms, &mut work, &mut 0, s) {
                        Ok(Some(model)) => model,
                        Ok(None) | Err(Error::Memory { .. }) => {
                            over += 1;
                            kb.mem.free(s);
                            return;
                        }
                        Err(e) => panic!("seed {seed}: {e:?}"),
                    };
                    let expected = reference.taxonomy.is_subclass(&sub, &sup);
                    assert_eq!(!model, expected, "seed {seed}: C{i} ⊑ C{j} in {body}");
                    compared += 1;
                    held += usize::from(expected);
                }
            }
            kb.mem.free(s);
        });
    }
    if seeds >= 200 {
        assert!(compared >= 1500, "{compared}");
        assert!(held >= 150, "{held}");
        assert!(over <= 20, "{over}");
    }
}

fn consistent(body: &str) -> Option<bool> {
    let axioms = ontology(body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mut kb = Kb::read(&rows, s).unwrap()?;
        let mut work = WORK;
        let mut atoms = Vec::new();
        let res = test(&mut kb, &[], &mut atoms, &mut work, &mut 0, s).unwrap();
        kb.mem.free(s);
        res
    })
}

fn instance_of(body: &str, ind: &str, cls: &str) -> Option<bool> {
    let axioms = ontology(body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mut kb = Kb::read(&rows, s).unwrap()?;
        let ind_id = *kb
            .ind_of
            .get(&Individual::Named(NamedIndividual::new(format!(
                "urn:t:{ind}"
            ))))?;
        let atom = *kb.atom_of.get(&class(cls))?;
        let not_c = kb.intern(Con::Not(atom), s).unwrap();
        let mut work = WORK;
        let mut atoms = Vec::new();
        let sat = run_test(
            &mut kb,
            &[],
            false,
            Some((ind_id, not_c)),
            &mut atoms,
            None,
            None,
            &mut work,
            &mut 0,
            s,
        )
        .unwrap()?;
        kb.mem.free(s);
        Some(!sat)
    })
}

#[test]
fn sroiq_nominals_and_o_rule_merges() {
    let body = "SubClassOf(:A ObjectOneOf(:a :b))
        SubClassOf(:B ObjectHasValue(:r :a))
        SubClassOf(ObjectSomeValuesFrom(:r :P) :HasP)
        ClassAssertion(:P :a)
        ClassAssertion(:Q :b)
        DifferentIndividuals(:a :b)
        SubClassOf(:OnlyA ObjectIntersectionOf(:A ObjectComplementOf(:Q)))
        SubClassOf(:Both ObjectIntersectionOf(ObjectOneOf(:a) ObjectOneOf(:b)))
        SameIndividual(:c :a)
        SubClassOf(:FromC ObjectOneOf(:c))";
    assert_eq!(consistent(body), Some(true));
    assert_eq!(entails(body, "B", "HasP"), Some(true));
    assert_eq!(entails(body, "OnlyA", "P"), Some(true));
    assert_eq!(satisfiable(body, "Both"), Some(false));
    assert_eq!(entails(body, "FromC", "P"), Some(true));
    assert_eq!(instance_of(body, "c", "P"), Some(true));
    assert_eq!(instance_of(body, "b", "P"), Some(false));

    // o-rule merges two nodes carrying the same nominal and transfers labels back.
    let o_rule = "SubClassOf(:X ObjectIntersectionOf(
            ObjectSomeValuesFrom(:r ObjectIntersectionOf(ObjectOneOf(:a) :P))
            ObjectSomeValuesFrom(:s ObjectIntersectionOf(ObjectOneOf(:a) :Q))))
        SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:P :Q)) :Merged)";
    assert_eq!(entails(o_rule, "X", "Merged"), Some(true));

    // Self-contradictory DifferentIndividuals(a, a) is inconsistent.
    let self_diff = "DifferentIndividuals(:a :a) ClassAssertion(:A :a)";
    assert_eq!(consistent(self_diff), Some(false));
}

#[test]
fn sroiq_abox_positive_and_negative_assertions() {
    // NegativeObjectPropertyAssertion clashes through subproperties, inverses, and chains.
    let neg_obj_chain = "TransitiveObjectProperty(:part)
        SubObjectPropertyOf(:direct :part)
        ObjectPropertyAssertion(:direct :a :b)
        ObjectPropertyAssertion(:direct :b :c)
        NegativeObjectPropertyAssertion(:part :a :c)";
    assert_eq!(consistent(neg_obj_chain), Some(false));

    let neg_obj_inv = "InverseObjectProperties(:p :q)
        ObjectPropertyAssertion(:p :a :b)
        NegativeObjectPropertyAssertion(:q :b :a)";
    assert_eq!(consistent(neg_obj_inv), Some(false));

    // NegativeDataPropertyAssertion and FunctionalDataProperty clash after nominal merge.
    let neg_data = "DataPropertyAssertion(:age :a \"42\"^^xsd:integer)
        NegativeDataPropertyAssertion(:age :a \"42\"^^xsd:integer)";
    assert_eq!(consistent(neg_data), Some(false));

    let func_data_merge = "FunctionalDataProperty(:code)
        FunctionalObjectProperty(:has)
        DataPropertyAssertion(:code :a \"1\"^^xsd:string)
        DataPropertyAssertion(:code :b \"2\"^^xsd:string)
        ObjectPropertyAssertion(:has :x :a)
        ObjectPropertyAssertion(:has :x :b)";
    assert_eq!(consistent(func_data_merge), Some(false));

    // Anonymous individuals participate soundly in realization and consistency.
    let anon = "ClassAssertion(:A _:n1)
        ObjectPropertyAssertion(:r _:n1 :b)
        SubClassOf(:A ObjectAllValuesFrom(:r :B))
        ClassAssertion(:C :b)";
    assert_eq!(consistent(anon), Some(true));
    assert_eq!(instance_of(anon, "b", "B"), Some(true));
    assert_eq!(instance_of(anon, "b", "A"), Some(false));
}

#[test]
fn sroiq_nn_rule_termination_and_completeness() {
    // Classic NN-rule case: nominal :o has <=1 inv(r) and a blockable r-predecessor;
    // the NN-rule must generate a fresh nominal for the <=1 slot to terminate and
    // preserve completeness with nominals and inverses.
    let body = "InverseObjectProperties(:r :invR)
        ClassAssertion(ObjectMaxCardinality(1 :invR) :o)
        SubClassOf(:A ObjectSomeValuesFrom(:r ObjectOneOf(:o)))
        SubClassOf(:A ObjectSomeValuesFrom(:s :A))
        SubClassOf(:B ObjectIntersectionOf(:A :C))
        SubClassOf(:D ObjectIntersectionOf(:A ObjectComplementOf(:C)))
        SubClassOf(:Both ObjectIntersectionOf(ObjectSomeValuesFrom(:t :B) ObjectSomeValuesFrom(:t :D)))
        SubClassOf(:E ObjectSomeValuesFrom(:t :A))";
    assert_eq!(consistent(body), Some(true));
    // Two distinct A-elements (B and D) cannot both point via :r to :o under <=1 inv(r)!
    assert_eq!(satisfiable(body, "Both"), Some(false));
    assert_eq!(satisfiable(body, "E"), Some(true));

    // With <=2 inv(r), two distinct A-elements (B and D) ARE jointly satisfiable,
    // while three mutually disjoint A-elements are unsatisfiable.
    let body2 = "InverseObjectProperties(:r :invR)
        ClassAssertion(ObjectMaxCardinality(2 :invR) :o)
        SubClassOf(:A ObjectSomeValuesFrom(:r ObjectOneOf(:o)))
        DisjointClasses(:C1 :C2 :C3)
        SubClassOf(:A1 ObjectIntersectionOf(:A :C1))
        SubClassOf(:A2 ObjectIntersectionOf(:A :C2))
        SubClassOf(:A3 ObjectIntersectionOf(:A :C3))
        SubClassOf(:Two ObjectIntersectionOf(ObjectSomeValuesFrom(:t :A1) ObjectSomeValuesFrom(:t :A2)))
        SubClassOf(:Three ObjectIntersectionOf(
            ObjectSomeValuesFrom(:t :A1)
            ObjectSomeValuesFrom(:t :A2)
            ObjectSomeValuesFrom(:t :A3)))";
    assert_eq!(satisfiable(body2, "Two"), Some(true));
    assert_eq!(satisfiable(body2, "Three"), Some(false));
}

#[test]
fn sroiq_wide_disjoint_if_some_and_exact_cardinalities() {
    // Wide 24-class DisjointClasses (tests linear atom_disj_groups), exact-2/exact-8
    // cardinalities, and IfSome universal absorption over atoms and nominals.
    let mut body = String::from("DisjointClasses(");
    for i in 0..24 {
        body.push_str(&format!(":K{i} "));
    }
    body.push_str(
        ")
        SubClassOf(:E2 ObjectExactCardinality(2 :r :K0))
        SubClassOf(:E2Sub ObjectIntersectionOf(:E2 ObjectMaxCardinality(1 :r :K0)))
        SubClassOf(:E8 ObjectExactCardinality(8 :r :K1))
        SubClassOf(:E8Clash ObjectIntersectionOf(:E8 ObjectMaxCardinality(7 :r :K1)))
        EquivalentClasses(:OnlyK0 ObjectAllValuesFrom(:r :K0))
        SubClassOf(:HasK1 ObjectSomeValuesFrom(:r :K1))
        SubClassOf(:CheckDisj ObjectIntersectionOf(:OnlyK0 :HasK1))
        EquivalentClasses(:OnlyNom ObjectAllValuesFrom(:r ObjectOneOf(:n1)))
        DifferentIndividuals(:n1 :n2)
        SubClassOf(:HasN2 ObjectHasValue(:r :n2))
        SubClassOf(:CheckNom ObjectIntersectionOf(:OnlyNom :HasN2))",
    );
    assert_eq!(satisfiable(&body, "E2"), Some(true));
    assert_eq!(satisfiable(&body, "E2Sub"), Some(false));
    assert_eq!(satisfiable(&body, "E8"), Some(true));
    assert_eq!(satisfiable(&body, "E8Clash"), Some(false));
    assert_eq!(satisfiable(&body, "CheckDisj"), Some(false));
    assert_eq!(satisfiable(&body, "CheckNom"), Some(false));
}

#[test]
fn sroiq_settle_full_and_limits() {
    // Consistent SROIQ(D) ontology settled via settle_full (taxonomy + realization).
    let body = "SubClassOf(:A ObjectUnionOf(:B :C))
        SubClassOf(:B :D) SubClassOf(:C :D)
        ClassAssertion(:A :ind1)
        ObjectPropertyAssertion(:r :ind1 :ind2)
        SubClassOf(:D ObjectAllValuesFrom(:r :E))";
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
    let ind1 = NamedIndividual::new("urn:t:ind1");
    let ind2 = NamedIndividual::new("urn:t:ind2");
    let inds: Vec<&NamedIndividual> = vec![&ind1, &ind2];
    scratch(|s| {
        let mark = s.meter.mark();
        let low_rows = closure(&low.taxonomy, false, s).unwrap().unwrap();
        let low_types = super::super::types(&sat, &low.taxonomy, &inds, false, s)
            .unwrap()
            .unwrap();
        let ans = settle_full(
            &rows,
            &low.taxonomy,
            &low_rows,
            &inds,
            &low_types,
            None,
            None,
            s,
        )
        .unwrap()
        .expect("settle_full should succeed");
        assert!(matches!(ans, FullAnswer::Consistent(_, _)));
        drop(low_types);
        drop(low_rows);
        assert!(s.meter.mark() >= mark);
    });

    // Inconsistent ABox detected by settle_full.
    let bad = "DisjointClasses(:A :B) ClassAssertion(:A :x) ClassAssertion(:B :x)";
    let bad_axioms = ontology(bad);
    let bad_rows: Vec<&K> = bad_axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let low_rows = closure(&low.taxonomy, false, s).unwrap().unwrap();
        let x = NamedIndividual::new("urn:t:x");
        let ans = settle_full(
            &bad_rows,
            &low.taxonomy,
            &low_rows,
            &[&x],
            &[],
            None,
            None,
            s,
        )
        .unwrap()
        .expect("inconsistent");
        assert!(matches!(ans, FullAnswer::Inconsistent(_)));
    });

    // Tight memory limit declines cleanly without leaking metered bytes.
    let limits = Limits::default();
    let admit = |n: usize| n <= 512;
    let meter = Meter::new(Some(&admit));
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let mark = s.meter.mark();
    let res = Kb::read(&rows, &s);
    assert!(matches!(res, Err(Error::Memory { .. }) | Ok(None)));
    assert_eq!(s.meter.mark(), mark);
}

fn sroiq_d_ontology(seed: u64) -> String {
    use std::fmt::Write;
    let mut state = seed ^ 0x517c_c1b7_2722_0a95;
    let mut next = || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        state >> 32
    };
    const N_CLS: usize = 4;
    const N_IND: usize = 3;
    let mut body = String::new();
    for i in 0..N_CLS {
        write!(body, "Declaration(Class(:C{i})) ").unwrap();
    }
    for i in 0..N_IND {
        write!(body, "Declaration(NamedIndividual(:i{i})) ").unwrap();
    }
    if next().is_multiple_of(2) {
        body.push_str("InverseObjectProperties(:r0 :r1) ");
    }
    if next().is_multiple_of(3) {
        body.push_str("FunctionalObjectProperty(:r0) ");
    }
    if next().is_multiple_of(3) {
        body.push_str("DifferentIndividuals(:i0 :i1) ");
    }
    if next().is_multiple_of(5) {
        body.push_str("SameIndividual(:i1 :i2) ");
    }
    let expr = |next: &mut dyn FnMut() -> u64| -> String {
        let c = next() as usize % N_CLS;
        let d = next() as usize % N_CLS;
        let r = next() as usize % 2;
        let i = next() as usize % N_IND;
        let j = next() as usize % N_IND;
        match next() % 11 {
            0 => format!(":C{c}"),
            1 => format!("ObjectComplementOf(:C{c})"),
            2 => format!("ObjectUnionOf(:C{c} :C{d})"),
            3 => format!("ObjectIntersectionOf(:C{c} :C{d})"),
            4 => format!("ObjectSomeValuesFrom(:r{r} :C{c})"),
            5 => format!("ObjectAllValuesFrom(:r{r} :C{c})"),
            6 => format!("ObjectOneOf(:i{i})"),
            7 => format!("ObjectOneOf(:i{i} :i{j})"),
            8 => format!("ObjectHasValue(:r{r} :i{i})"),
            9 => format!("ObjectMaxCardinality(1 :r{r} :C{c})"),
            _ => format!("ObjectMinCardinality(2 :r{r} :C{c})"),
        }
    };
    let n_tbox = 3 + (next() as usize % 5);
    for _ in 0..n_tbox {
        let l = expr(&mut next);
        let r = expr(&mut next);
        write!(body, "SubClassOf({l} {r}) ").unwrap();
    }
    let n_abox = 2 + (next() as usize % 5);
    for _ in 0..n_abox {
        let i = next() as usize % N_IND;
        let j = next() as usize % N_IND;
        let r = next() as usize % 2;
        let c = next() as usize % N_CLS;
        match next() % 4 {
            0 => write!(body, "ClassAssertion(:C{c} :i{i}) ").unwrap(),
            1 => write!(body, "ObjectPropertyAssertion(:r{r} :i{i} :i{j}) ").unwrap(),
            2 => write!(body, "NegativeObjectPropertyAssertion(:r{r} :i{i} :i{j}) ").unwrap(),
            _ => {
                let e = expr(&mut next);
                write!(body, "ClassAssertion({e} :i{i}) ").unwrap();
            }
        }
    }
    body
}

#[test]
fn seeded_sroiq_d_tests_match_the_classifier() {
    let seeds: u64 = std::env::var("SPARKLES_TABLEAU_SROIQ_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(150);
    let mut compared_cons = 0usize;
    let mut compared_sub = 0usize;
    let mut compared_inst = 0usize;
    let mut over = 0usize;
    for seed in 0..seeds {
        let body = sroiq_d_ontology(seed);
        let axioms = ontology(&body);
        let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        let reference = sat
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
        if !reference.complete {
            continue;
        }
        let ref_consistent = reference.consistency == crate::classify::Consistency::Consistent;
        let ref_real = sat.realization();
        scratch(|s| {
            let Some(mut kb) = Kb::read(&rows, s).unwrap() else {
                return;
            };
            let mut work = 1 << 19;
            let mut atoms = Vec::new();
            let base_sat = match test(&mut kb, &[], &mut atoms, &mut work, &mut 0, s) {
                Ok(Some(v)) => v,
                Ok(None) | Err(Error::Memory { .. }) => {
                    over += 1;
                    kb.mem.free(s);
                    return;
                }
                Err(e) => panic!("seed {seed}: {e:?}"),
            };
            assert_eq!(
                base_sat, ref_consistent,
                "seed {seed}: consistency mismatch in {body}"
            );
            compared_cons += 1;
            if !base_sat {
                kb.mem.free(s);
                return;
            }
            for i in 0..4 {
                for j in 0..4 {
                    if i == j {
                        continue;
                    }
                    let (sub, sup) = (class(&format!("C{i}")), class(&format!("C{j}")));
                    let a = kb.intern(Con::Atom(kb.atom_of[&sub]), s).unwrap();
                    let b = kb.intern(Con::Not(kb.atom_of[&sup]), s).unwrap();
                    let model = match test(&mut kb, &[a, b], &mut atoms, &mut work, &mut 0, s) {
                        Ok(Some(m)) => m,
                        Ok(None) | Err(Error::Memory { .. }) => {
                            over += 1;
                            kb.mem.free(s);
                            return;
                        }
                        Err(e) => panic!("seed {seed}: {e:?}"),
                    };
                    let expected = reference.taxonomy.is_subclass(&sub, &sup);
                    assert_eq!(!model, expected, "seed {seed}: C{i} ⊑ C{j} in {body}");
                    compared_sub += 1;
                }
            }
            for idx in 0..3 {
                let ind = NamedIndividual::new(format!("urn:t:i{idx}"));
                let Some(&ind_id) = kb.ind_of.get(&Individual::Named(ind.clone())) else {
                    continue;
                };
                for c_idx in 0..4 {
                    let cls = class(&format!("C{c_idx}"));
                    let not_c = kb.intern(Con::Not(kb.atom_of[&cls]), s).unwrap();
                    let model = match run_test(
                        &mut kb,
                        &[],
                        false,
                        Some((ind_id, not_c)),
                        &mut atoms,
                        None,
                        None,
                        &mut work,
                        &mut 0,
                        s,
                    ) {
                        Ok(Some(m)) => m,
                        Ok(None) | Err(Error::Memory { .. }) => {
                            over += 1;
                            kb.mem.free(s);
                            return;
                        }
                        Err(e) => panic!("seed {seed}: {e:?}"),
                    };
                    let mut ref_expected = ref_real
                        .as_ref()
                        .and_then(|r| r.types.iter().find(|(n, _)| n == &ind))
                        .is_some_and(|(_, cs)| {
                            cs.iter().any(|t| reference.taxonomy.is_subclass(t, &cls))
                        });
                    if !model != ref_expected {
                        // Cross-check via refutation consistency in case the individual
                        // only appeared in ObjectOneOf without a positive ABox assertion.
                        let neg = K::ClassAssertion(
                            C::ObjectComplementOf(Box::new(C::Class(cls.clone()))),
                            Individual::Named(ind.clone()),
                        );
                        let mut probe_rows = rows.clone();
                        probe_rows.push(&neg);
                        let mut probe_sat = Saturation::new();
                        let probe = probe_sat
                            .classify(
                                &probe_rows,
                                None,
                                &Limits {
                                    bounds: false,
                                    threads: 1,
                                    ..Limits::default()
                                },
                            )
                            .unwrap();
                        if !probe.complete {
                            continue;
                        }
                        ref_expected =
                            probe.consistency == crate::classify::Consistency::Inconsistent;
                    }
                    assert_eq!(
                        !model, ref_expected,
                        "seed {seed}: C{c_idx}(i{idx}) in {body}"
                    );
                    compared_inst += 1;
                }
            }
            kb.mem.free(s);
        });
    }
    if seeds >= 150 {
        assert!(compared_cons >= 80, "{compared_cons}");
        assert!(compared_sub >= 400, "{compared_sub}");
        assert!(compared_inst >= 400, "{compared_inst}");
        assert!(over <= 25, "{over}");
    }
}

#[test]
fn global_singleton_nominal_does_not_panic_during_startup() {
    // P1-1: `owl:Thing ⊑ {a}` puts `Nom(a)` in `kb.global`; nominal roots must all be
    // allocated and indexed before global labels are applied.
    let single = "
        SubClassOf(owl:Thing ObjectOneOf(:a))
        ClassAssertion(:A :a)
        Declaration(Class(:B))
    ";
    assert_eq!(consistent(single), Some(true));
    assert_eq!(entails(single, "B", "A"), Some(true));

    let unsat = "
        SubClassOf(owl:Thing ObjectOneOf(:a))
        DifferentIndividuals(:a :b)
    ";
    assert_eq!(consistent(unsat), Some(false));

    // Global label naming a later nominal root (`:c` when `:a` and `:b` are indexed earlier).
    let later = "
        ClassAssertion(:A :a)
        ClassAssertion(:B :b)
        ClassAssertion(:C :c)
        SubClassOf(owl:Thing ObjectOneOf(:c))
    ";
    assert_eq!(consistent(later), Some(true));
    assert_eq!(instance_of(later, "a", "C"), Some(true));
    assert_eq!(entails(later, "A", "C"), Some(true));
}

#[test]
fn if_some_with_bottom_consequent_rejects_inconsistent_targets() {
    // P1-2: `IfSome` with bottom consequent must negate the target concept ID via `kb.not`,
    // covering atom, `owl:Thing` (`TOP`), and nominal targets.
    let atom_unsat = "
        SubClassOf(
            ObjectIntersectionOf(:A ObjectSomeValuesFrom(:r :B) ObjectSomeValuesFrom(:s :C))
            owl:Nothing
        )
        ClassAssertion(:A :a)
        ClassAssertion(:B :b)
        ClassAssertion(:C :c)
        ObjectPropertyAssertion(:r :a :b)
        ObjectPropertyAssertion(:s :a :c)
    ";
    assert_eq!(consistent(atom_unsat), Some(false));

    let atom_sat = "
        SubClassOf(
            ObjectIntersectionOf(:A ObjectSomeValuesFrom(:r :B) ObjectSomeValuesFrom(:s :C))
            owl:Nothing
        )
        ClassAssertion(:A :a)
        ClassAssertion(:B :b)
        Declaration(Class(:C))
        ObjectPropertyAssertion(:r :a :b)
        ObjectPropertyAssertion(:s :a :c)
    ";
    assert_eq!(consistent(atom_sat), Some(true));

    let top_unsat = "
        SubClassOf(
            ObjectIntersectionOf(:A ObjectSomeValuesFrom(:r :B) ObjectSomeValuesFrom(:s owl:Thing))
            owl:Nothing
        )
        ClassAssertion(:A :a)
        ClassAssertion(:B :b)
        ObjectPropertyAssertion(:r :a :b)
        ObjectPropertyAssertion(:s :a :c)
    ";
    assert_eq!(consistent(top_unsat), Some(false));

    let nom_unsat = "
        SubClassOf(
            ObjectIntersectionOf(:A ObjectSomeValuesFrom(:r :B) ObjectHasValue(:s :c))
            owl:Nothing
        )
        ClassAssertion(:A :a)
        ClassAssertion(:B :b)
        ObjectPropertyAssertion(:r :a :b)
        ObjectPropertyAssertion(:s :a :c)
    ";
    assert_eq!(consistent(nom_unsat), Some(false));

    let nom_sat = "
        SubClassOf(
            ObjectIntersectionOf(:A ObjectSomeValuesFrom(:r :B) ObjectHasValue(:s :c))
            owl:Nothing
        )
        ClassAssertion(:A :a)
        ClassAssertion(:B :b)
        DifferentIndividuals(:c :d)
        ObjectPropertyAssertion(:r :a :b)
        ObjectPropertyAssertion(:s :a :d)
    ";
    assert_eq!(consistent(nom_sat), Some(true));
}

#[test]
fn nested_guard_inside_universal_does_not_falsely_clash() {
    // P1-3: `∃r.A ⊓ ∃s.B ⊑ C` absorbs into `A ⊑ ∀r⁻.IfSome(s, B, C)` (or the symmetric
    // order). Both orders are satisfiable with separate `r` and `s` predecessors and `C` empty.
    for body in [
        "
            SubClassOf(
                ObjectIntersectionOf(ObjectSomeValuesFrom(:r :A) ObjectSomeValuesFrom(:s :B))
                :C
            )
            SubClassOf(:A ObjectSomeValuesFrom(ObjectInverseOf(:r) owl:Thing))
            SubClassOf(:B ObjectSomeValuesFrom(ObjectInverseOf(:s) owl:Thing))
            ClassAssertion(:A :x)
            ClassAssertion(:B :x)
        ",
        "
            SubClassOf(
                ObjectIntersectionOf(ObjectSomeValuesFrom(:s :B) ObjectSomeValuesFrom(:r :A))
                :C
            )
            SubClassOf(:A ObjectSomeValuesFrom(ObjectInverseOf(:r) owl:Thing))
            SubClassOf(:B ObjectSomeValuesFrom(ObjectInverseOf(:s) owl:Thing))
            ClassAssertion(:A :x)
            ClassAssertion(:B :x)
        ",
    ] {
        assert_eq!(consistent(body), Some(true), "body: {body}");
        assert_eq!(instance_of(body, "x", "C"), Some(false), "body: {body}");
        assert_eq!(entails(body, "A", "C"), Some(false), "body: {body}");
        assert_eq!(entails(body, "B", "C"), Some(false), "body: {body}");
    }
}

#[test]
fn model_cache_harvest_skips_indirectly_blocked_witness() {
    // P1-4: Late blocking indirectly blocks an `A` witness before it expands `∃u.U` for `D`.
    // `Start` creates two branches `x_p1` (`P ⊓ T`) and `x_p2` (`P ⊓ ∀s.Z`), which create
    // `s`-successors `x_k1` and `x_k2` (`K ⊓ Z`) and `t`-successors `w1` and `w2` (`A`).
    // When `w1` adds `j -> n`, `∃j⁻.A ⊑ ∀v⁻.T` adds `T` to `x_p2`, making `x_k2` directly
    // blocked by `x_k1` and `w2` indirectly blocked before `w2` expands `∃u.U` for `D`.
    // `ModelCache::harvest` must only harvest unblocked nodes so `A ⊑ D` is never pruned.
    let body = "
        Declaration(Class(:Start))
        Declaration(Class(:P))
        Declaration(Class(:K))
        Declaration(Class(:T))
        Declaration(Class(:Z))
        Declaration(Class(:A))
        Declaration(Class(:B))
        Declaration(Class(:U))
        Declaration(Class(:D))
        Declaration(NamedIndividual(:n))
        SubClassOf(:Start ObjectSomeValuesFrom(:e1 :P))
        SubClassOf(:Start ObjectAllValuesFrom(:e1 :T))
        SubClassOf(:Start ObjectSomeValuesFrom(:e2 :P))
        SubClassOf(:Start ObjectAllValuesFrom(:e2 ObjectAllValuesFrom(:s :Z)))
        SubClassOf(:P ObjectSomeValuesFrom(:s :K))
        SubClassOf(:P ObjectHasValue(:v :n))
        SubClassOf(:T ObjectAllValuesFrom(:s :Z))
        SubClassOf(:Z ObjectSomeValuesFrom(:t :A))
        SubClassOf(:A ObjectSomeValuesFrom(:j2 :B))
        SubClassOf(:B ObjectHasValue(:j :n))
        SubClassOf(
            ObjectSomeValuesFrom(ObjectInverseOf(:j) :B)
            ObjectAllValuesFrom(ObjectInverseOf(:v) :T)
        )
        SubClassOf(:A ObjectSomeValuesFrom(:u :U))
        SubClassOf(ObjectSomeValuesFrom(:u :U) :D)
    ";
    let axioms = ontology(body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    // Build a trivial lower bound where `A ⊑ D` is still open.
    let mut sat = Saturation::new();
    let low = sat
        .classify(
            &[
                &K::Declaration(Entity::Class(class("Start"))),
                &K::Declaration(Entity::Class(class("P"))),
                &K::Declaration(Entity::Class(class("K"))),
                &K::Declaration(Entity::Class(class("T"))),
                &K::Declaration(Entity::Class(class("Z"))),
                &K::Declaration(Entity::Class(class("A"))),
                &K::Declaration(Entity::Class(class("U"))),
                &K::Declaration(Entity::Class(class("D"))),
            ],
            None,
            &Limits::default(),
        )
        .unwrap();
    scratch(|s| {
        let low_rows = closure(&low.taxonomy, false, s).unwrap().unwrap();
        let seed_start = class("Start");
        let seed_a = class("A");
        let (proved, _) = settle(
            &rows,
            &[&seed_start, &seed_a],
            false,
            &low.taxonomy,
            &low_rows,
            None,
            s,
        )
        .unwrap()
        .expect("tableau should settle");
        let target = K::SubClassOf(C::Class(class("A")), C::Class(class("D")));
        assert!(
            proved.contains(&target),
            "A ⊑ D was pruned by model cache harvest: {proved:?}"
        );
        // Also verify directly that harvesting a model of `Start` triggers late blocking
        // (producing a blocked node with `A` and without `D`) yet `ModelCache::harvest`
        // skips that blocked witness.
        let mut kb = Kb::read(&rows, s).unwrap().unwrap();
        let start_atom = kb
            .intern(Con::Atom(kb.atom_of[&class("Start")]), s)
            .unwrap();
        let a_id = kb.atom_of[&class("A")];
        let d_id = kb.atom_of[&class("D")];
        let a_con = kb.intern(Con::Atom(a_id), s).unwrap();
        let d_con = kb.intern(Con::Atom(d_id), s).unwrap();
        let mut work = WORK;
        let mut search = Search::new(&mut kb, s, &mut work);
        assert_eq!(search.run(&[start_atom], true, None).unwrap(), Some(true));
        let blocked = search.blocking().expect("blocking should succeed");
        let has_blocked_incomplete = search.st.nodes.iter().enumerate().any(|(i, n)| {
            !n.pruned
                && n.merged_into == u32::MAX
                && blocked[i]
                && search.has(i as u32, a_con)
                && !search.has(i as u32, d_con)
        });
        let summary: Vec<_> = search
            .st
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| {
                (
                    i,
                    n.parent,
                    n.pruned,
                    n.is_nominal,
                    blocked[i],
                    search.has(i as u32, a_con),
                    search.has(i as u32, d_con),
                    n.label.len(),
                    n.links.len(),
                )
            })
            .collect();
        assert!(
            has_blocked_incomplete,
            "counterexample should produce an indirectly blocked A witness without D; nodes={summary:?}"
        );
        let mut cache = ModelCache::new();
        cache.harvest(&search, &blocked, s).unwrap();
        drop(search);
        for lbl in &cache.labels {
            if lbl.binary_search(&a_id).is_ok() {
                assert!(
                    lbl.binary_search(&d_id).is_ok(),
                    "harvested incomplete blocked witness with A but without D"
                );
            }
        }
        cache.free(s.meter);
        kb.mem.free(s);
    });
}

#[test]
fn high_degree_at_most_stays_bounded_and_respects_cancellation() {
    // P1-6: High-degree `≤2 r.⊤` with 1,000 `r`-neighbours must only inspect an `n+1 = 3`
    // witness subset rather than allocating `C(1000, 2)` pairs before admission/polling.
    use std::fmt::Write;
    let mut body = String::from(
        "Declaration(ObjectProperty(:r)) \
         ClassAssertion(ObjectMaxCardinality(2 :r owl:Thing) :hub) ",
    );
    for i in 0..1000 {
        write!(body, "ObjectPropertyAssertion(:r :hub :n{i}) ").unwrap();
    }
    let axioms = ontology(&body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    // Tight 8 MiB budget: collecting all ~500k pairs would spike far past this in `most`.
    let admit = |bytes: usize| bytes <= 8 * 1024 * 1024;
    let limits = Limits::default();
    let meter = Meter::new(Some(&admit));
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let mut kb = Kb::read(&rows, &s).unwrap().unwrap();
    let mut work = WORK;
    let mut atoms = Vec::new();
    let res = run_test(
        &mut kb,
        &[],
        false,
        None,
        &mut atoms,
        None,
        None,
        &mut work,
        &mut 0,
        &s,
    );
    // Either completes cleanly as consistent or stops cleanly within the step/memory cap
    // without panicking or leaking meter reservations.
    match res {
        Ok(Some(true)) | Ok(None) | Err(Error::Memory { .. }) => {}
        other => panic!("unexpected high-degree at-most outcome: {other:?}"),
    }
    kb.mem.free(&s);
    assert_eq!(meter.live(), 0);

    // Pre-cancelled run must abort immediately with `Error::Cancelled` and zero meter leak.
    let cancelled_limits = Limits {
        cancelled: Some(Arc::new(|| true)),
        ..Limits::default()
    };
    let meter2 = Meter::new(None);
    let s2 = Scratch {
        meter: &meter2,
        limits: &cancelled_limits,
        work: Cell::new(0),
    };
    if let Ok(Some(mut kb2)) = Kb::read(&rows, &s2) {
        let mut work2 = WORK;
        let err = run_test(
            &mut kb2,
            &[],
            false,
            None,
            &mut atoms,
            None,
            None,
            &mut work2,
            &mut 0,
            &s2,
        );
        kb2.mem.free(&s2);
        assert!(matches!(err, Err(Error::Cancelled)), "got {err:?}");
    }
    assert_eq!(meter2.live(), 0);
}

#[test]
fn failed_model_harvest_does_not_leak_search_reservation() {
    // P1-7: Refusing memory or cancelling during `ModelCache::harvest` after a satisfiable
    // search must still release `search.mem` cleanly via RAII (`Drop`).
    let body = "
        SubClassOf(:A :B)
        SubClassOf(:B ObjectSomeValuesFrom(:r :C))
        SubClassOf(:C :D)
    ";
    let axioms = ontology(body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();

    // Case 1: memory refusal during `harvest`'s `s.grow(add)` call.
    // First count how many `admit` calls happen during `run_test` without harvest.
    let grow_calls = Cell::new(0usize);
    let count_admit = |_bytes: usize| {
        grow_calls.set(grow_calls.get() + 1);
        true
    };
    let limits = Limits::default();
    let meter = Meter::new(Some(&count_admit));
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let mut kb = Kb::read(&rows, &s).unwrap().unwrap();
    let a = kb.intern(Con::Atom(kb.atom_of[&class("A")]), &s).unwrap();
    let before_calls = grow_calls.get();
    let mut atoms = Vec::new();
    let mut work = WORK;
    assert_eq!(
        run_test(
            &mut kb,
            &[a],
            true,
            None,
            &mut atoms,
            None,
            None,
            &mut work,
            &mut 0,
            &s
        )
        .unwrap(),
        Some(true)
    );
    let search_grows = grow_calls.get() - before_calls;
    kb.mem.free(&s);
    assert_eq!(meter.live(), 0);

    // Now fail on the very first `grow` inside `harvest` (right after `search_grows` + blocking).
    let calls2 = Cell::new(0usize);
    let fail_at = Cell::new(usize::MAX);
    let reject_harvest = |_bytes: usize| {
        let n = calls2.get() + 1;
        calls2.set(n);
        n < fail_at.get()
    };
    let meter2 = Meter::new(Some(&reject_harvest));
    let s2 = Scratch {
        meter: &meter2,
        limits: &limits,
        work: Cell::new(0),
    };
    let mut kb2 = Kb::read(&rows, &s2).unwrap().unwrap();
    let a2 = kb2
        .intern(Con::Atom(kb2.atom_of[&class("A")]), &s2)
        .unwrap();
    let mut cache = ModelCache::new();
    let before_live = meter2.live();
    // Allow `search_grows` plus any blocking reservation, then reject the next grow (harvest).
    fail_at.set(calls2.get() + search_grows + 1);
    let mut work2 = WORK;
    let res = run_test(
        &mut kb2,
        &[a2],
        true,
        None,
        &mut atoms,
        Some(&mut cache),
        None,
        &mut work2,
        &mut 0,
        &s2,
    );
    assert!(
        matches!(res, Err(Error::Memory { .. })),
        "expected memory refusal during harvest, got {res:?}"
    );
    cache.free(&meter2);
    assert_eq!(
        meter2.live(),
        before_live,
        "search reservation leaked on harvest memory error"
    );
    kb2.mem.free(&s2);
    assert_eq!(meter2.live(), 0);

    // Case 2: cancellation triggered once `harvest` starts polling.
    use std::sync::atomic::{AtomicBool, Ordering};
    let cancel_now = Arc::new(AtomicBool::new(false));
    let cancel_flag = Arc::clone(&cancel_now);
    let cancel_limits = Limits {
        cancelled: Some(Arc::new(move || cancel_flag.load(Ordering::Relaxed))),
        ..Limits::default()
    };
    let calls3 = Cell::new(0usize);
    let trigger_at = Cell::new(usize::MAX);
    let flip_cancel = |_bytes: usize| {
        let n = calls3.get() + 1;
        calls3.set(n);
        if n >= trigger_at.get() {
            cancel_now.store(true, Ordering::Relaxed);
        }
        true
    };
    let meter3 = Meter::new(Some(&flip_cancel));
    let s3 = Scratch {
        meter: &meter3,
        limits: &cancel_limits,
        work: Cell::new(0),
    };
    let mut kb3 = Kb::read(&rows, &s3).unwrap().unwrap();
    let a3 = kb3
        .intern(Con::Atom(kb3.atom_of[&class("A")]), &s3)
        .unwrap();
    let mut cache3 = ModelCache::new();
    let before_live3 = meter3.live();
    // Flip cancel on the last search/blocking allocation so `harvest` hits `poll` -> `Cancelled`.
    trigger_at.set(calls3.get() + search_grows);
    let mut work3 = WORK;
    let res3 = run_test(
        &mut kb3,
        &[a3],
        true,
        None,
        &mut atoms,
        Some(&mut cache3),
        None,
        &mut work3,
        &mut 0,
        &s3,
    );
    assert!(
        matches!(res3, Err(Error::Cancelled)),
        "expected cancellation during harvest, got {res3:?}"
    );
    cache3.free(&meter3);
    assert_eq!(
        meter3.live(),
        before_live3,
        "search reservation leaked on harvest cancellation"
    );
    kb3.mem.free(&s3);
    assert_eq!(meter3.live(), 0);
}

#[test]
fn prune_pure_polarity_memory_refusal_leaks_zero_bytes() {
    use std::fmt::Write;
    let mut body = String::from(
        "SubClassOf(:A ObjectUnionOf(:U1 :U2))
         SubClassOf(:U1 :Target)
         SubClassOf(:U2 :Target) ",
    );
    // Build >= 64 rows with chained definitions so Pass 0 (`def_conjuncts`, `safe_sup`,
    // `reach_of`, `seen`, `stack`) and polarity counting grow hash tables and vectors.
    for i in 0..80 {
        write!(
            body,
            "EquivalentClasses(:Def{i} ObjectIntersectionOf(:Mid{i} :Tag{i}))
             SubClassOf(:Mid{i} :Mid{})
             SubClassOf(:Def{i} :Mid{}) ",
            i + 1,
            i + 1
        )
        .unwrap();
    }
    let axioms = ontology(&body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    let mut sat = Saturation::new();
    let low = sat
        .classify(&rows[..3], None, &Limits::default())
        .unwrap()
        .taxonomy;
    let a_n = low.node_of(&class("A")).unwrap() as u32;
    let t_n = low.node_of(&class("Target")).unwrap() as u32;
    let pairs = [(a_n, vec![t_n])];
    let bq = BatchQueries {
        top_candidates: &[],
        class_pairs: &pairs,
        unsat_nodes: &[],
        ind_pairs: &[],
        is_bottom_module: false,
    };

    // Measure peak bytes for an unconstrained prune.
    let open = Meter::new(None);
    let s_open = Scratch {
        meter: &open,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let pruned = prune_pure_polarity(&rows, &bq, &low, &s_open)
        .unwrap()
        .expect("expected pure-polarity pruning to shrink module");
    open.free(pruned.2);
    assert_eq!(open.live(), 0);
    let peak = open.peak();
    assert!(peak > 4096, "expected substantial peak bytes, got {peak}");

    // Sweep tight caps below `peak` and confirm clean refusal with zero scratch leak.
    let mut refused = 0usize;
    for cap in [
        64,
        256,
        1024,
        peak / 4,
        peak / 2,
        (peak * 3) / 4,
        peak.saturating_sub(1),
    ] {
        let admit = move |bytes: usize| bytes <= cap;
        let meter = Meter::new(Some(&admit));
        let limits = Limits {
            max_memory: Some(cap),
            ..Limits::default()
        };
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        match prune_pure_polarity(&rows, &bq, &low, &s) {
            Err(ScanStop::Caller(Error::Memory { .. })) => {
                refused += 1;
                assert_eq!(
                    meter.live(),
                    0,
                    "prune_pure_polarity leaked scratch bytes at cap {cap}"
                );
            }
            Ok(Some((_, _, kept))) => {
                meter.free(kept);
                assert_eq!(meter.live(), 0);
            }
            Ok(None) => assert_eq!(meter.live(), 0),
            Err(other) => panic!("unexpected error at cap {cap}: {other:?}"),
        }
    }
    assert!(
        refused >= 4,
        "expected tight caps to trigger memory refusal"
    );
}

thread_local! {
    pub(super) static BATCH_STAGE: Cell<&'static str> = const { Cell::new("pruning") };
}

#[test]
fn settle_batch_cancellation_mid_batch_leaks_zero_meter_bytes() {
    use std::fmt::Write;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let mut body = String::from(
        "SubClassOf(:A ObjectUnionOf(:U1 :U2))
         SubClassOf(:U1 :Target1)
         SubClassOf(:U2 :Target1)
         SubClassOf(:B ObjectUnionOf(:V1 :V2))
         SubClassOf(:V1 :Target2)
         SubClassOf(:V2 :Target2)
         SubClassOf(:C :D) ",
    );
    // Pad past the 64-row threshold with redundant definitions so `settle_batch` enters
    // `prune_pure_polarity` (Pass 0 + polarity loop) before building the tableau KB.
    for i in 0..32 {
        write!(
            body,
            "EquivalentClasses(:DeadDef{i} ObjectIntersectionOf(:Mid{i} :Tag{i}))
             SubClassOf(:DeadDef{i} :Mid{i})
             SubClassOf(:Mid{i} :Mid{}) ",
            i + 1
        )
        .unwrap();
    }
    let axioms = ontology(&body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    assert!(
        rows.len() >= 64,
        "expected >= 64 rows to exercise pure-polarity pruning, got {}",
        rows.len()
    );
    let decls_only = "
        Declaration(Class(:A))
        Declaration(Class(:B))
        Declaration(Class(:U1))
        Declaration(Class(:U2))
        Declaration(Class(:V1))
        Declaration(Class(:V2))
        Declaration(Class(:Target1))
        Declaration(Class(:Target2))
        Declaration(Class(:C))
        Declaration(Class(:D))
    ";
    let decl_axioms = ontology(decls_only);
    let decl_rows: Vec<&K> = decl_axioms.iter().map(|a| &a.kind).collect();
    let mut sat = Saturation::new();
    let low = sat
        .classify(&decl_rows, None, &Limits::default())
        .unwrap()
        .taxonomy;
    let closed = closure(
        &low,
        false,
        &Scratch {
            meter: &Meter::new(None),
            limits: &Limits::default(),
            work: Cell::new(0),
        },
    )
    .unwrap()
    .unwrap();
    let a_n = low.node_of(&class("A")).unwrap() as u32;
    let b_n = low.node_of(&class("B")).unwrap() as u32;
    let t1_n = low.node_of(&class("Target1")).unwrap() as u32;
    let t2_n = low.node_of(&class("Target2")).unwrap() as u32;
    let pairs = [(a_n, vec![t1_n]), (b_n, vec![t2_n])];
    let bq = BatchQueries {
        top_candidates: &[],
        class_pairs: &pairs,
        unsat_nodes: &[],
        ind_pairs: &[],
        is_bottom_module: false,
    };

    // First verify unconstrained pruning fires and count how many polls pruning performs.
    let prune_polls = Arc::new(AtomicUsize::new(0));
    let pp = Arc::clone(&prune_polls);
    let count_limits = Limits {
        cancelled: Some(Arc::new(move || {
            pp.fetch_add(1, Ordering::Relaxed);
            false
        })),
        ..Limits::default()
    };
    let open_meter = Meter::new(None);
    let open_s = Scratch {
        meter: &open_meter,
        limits: &count_limits,
        work: Cell::new(0),
    };
    let pruned = prune_pure_polarity(&rows, &bq, &low, &open_s)
        .unwrap()
        .expect("expected >= 64-row module to prune");
    open_meter.free(pruned.2);
    assert_eq!(open_meter.live(), 0);
    let polls_during_prune = prune_polls.load(Ordering::Relaxed);
    assert!(
        polls_during_prune >= 4,
        "expected multiple 32-step polls inside prune_pure_polarity, got {polls_during_prune}"
    );

    // Arm cancellation at the first poll of each phase.
    for stage in ["pruning", "reader", "class pair"] {
        BATCH_STAGE.set("pruning");
        let cancel = Arc::new(AtomicBool::new(false));
        let observed = Arc::clone(&cancel);
        let limits = Limits {
            cancelled: Some(Arc::new(move || {
                if BATCH_STAGE.get() == stage {
                    observed.store(true, Ordering::Relaxed);
                }
                observed.load(Ordering::Relaxed)
            })),
            ..Limits::default()
        };
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let mut work = BATCH_WORK;
        let res = settle_batch(&rows, &bq, &low, &closed, &[], &mut work, &s);
        assert!(cancel.load(Ordering::Relaxed), "no poll during {stage}");
        assert!(
            matches!(res, Err(Error::Cancelled)),
            "expected Error::Cancelled during {stage}"
        );
        assert_eq!(
            meter.live(),
            0,
            "cancellation during {stage} must leak zero meter bytes"
        );
    }
}

#[test]
fn prune_pure_polarity_redundant_def_subclass_preserves_entailments() {
    // Build an ontology >= 64 axioms so `prune_pure_polarity` runs:
    // - `:DeadDef` has `EquivalentClasses(:DeadDef, :Base ⊓ ∃:r.:Filler)` PLUS redundant
    //   `SubClassOf(:DeadDef, :Base)` (should be dropped cleanly).
    // - `:LiveDef` has `EquivalentClasses(:LiveDef, :Base ⊓ ∃:r.:Trigger)` PLUS non-redundant
    //   `SubClassOf(:LiveDef, :PinnedSup)` (MUST NOT be dropped; `:Q <= :PinnedSup` holds!).
    let mut body = String::from(
        "
        Declaration(Class(:Filler))
        SubClassOf(:Base :Root)
        EquivalentClasses(:DeadDef ObjectIntersectionOf(:Base ObjectSomeValuesFrom(:r :Filler)))
        SubClassOf(:DeadDef :Base)
        SubClassOf(:DeadDef :Root)
        EquivalentClasses(:LiveDef ObjectIntersectionOf(:Base ObjectSomeValuesFrom(:r :Trigger)))
        SubClassOf(:LiveDef :Base)
        SubClassOf(:LiveDef :PinnedSup)
        SubClassOf(:Q :Base)
        SubClassOf(:Q ObjectSomeValuesFrom(:r :Trigger))
    ",
    );
    for i in 0..64 {
        body.push_str(&format!("SubClassOf(:Pad{i} :Root)\n"));
    }
    let axioms = ontology(&body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    let low_rows: Vec<&K> = axioms
        .iter()
        .filter(|a| !matches!(a.kind, K::EquivalentClasses(_)))
        .map(|a| &a.kind)
        .collect();
    let mut sat = Saturation::new();
    let low = sat
        .classify(&low_rows, None, &Limits::default())
        .unwrap()
        .taxonomy;
    let meter = Meter::new(None);
    let limits = Limits::default();
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let closed = closure(&low, false, &s).unwrap().unwrap();
    let q_n = low.node_of(&class("Q")).unwrap() as u32;
    let sup_n = low.node_of(&class("PinnedSup")).unwrap() as u32;
    let filler_n = low.node_of(&class("Filler")).unwrap() as u32;
    let pairs = [(q_n, vec![sup_n, filler_n])];
    let bq = BatchQueries {
        top_candidates: &[],
        class_pairs: &pairs,
        unsat_nodes: &[],
        ind_pairs: &[],
        is_bottom_module: false,
    };
    let mut work = BATCH_WORK;
    let res = settle_batch(&rows, &bq, &low, &closed, &[], &mut work, &s)
        .unwrap()
        .expect("settle_batch must succeed");
    assert!(
        res.proved.as_slice().iter().any(|ax| matches!(
            ax,
            K::SubClassOf(C::Class(a), C::Class(b))
                if a == &class("Q") && b == &class("PinnedSup")
        )),
        "Q <= PinnedSup must still be proved after polarity pruning; got {:?}",
        res.proved.as_slice()
    );
    assert!(
        !res.proved.as_slice().iter().any(|ax| matches!(
            ax,
            K::SubClassOf(C::Class(a), C::Class(b))
                if a == &class("Q") && b == &class("Filler")
        )),
        "Q <= Filler must NOT be proved"
    );
}

#[test]
fn nominal_lower_bound_is_not_retired_by_blocked_predecessor() {
    // P2-1: A nominal `:n` with `∃j⁻.A` whose only `j⁻`-neighbour becomes indirectly
    // blocked must still generate a safe `j⁻`-successor (detecting clashes on that successor).
    let body = "
        Declaration(Class(:Start))
        Declaration(Class(:P))
        Declaration(Class(:K))
        Declaration(Class(:T))
        Declaration(Class(:Z))
        Declaration(Class(:A))
        Declaration(Class(:Bad))
        Declaration(NamedIndividual(:n))
        SubClassOf(:Start ObjectSomeValuesFrom(:e ObjectIntersectionOf(:K :T :Z)))
        SubClassOf(:P ObjectSomeValuesFrom(:s :K))
        SubClassOf(:P ObjectHasValue(:v :n))
        SubClassOf(:K :P)
        SubClassOf(:T ObjectAllValuesFrom(:s :Z))
        SubClassOf(:Z ObjectSomeValuesFrom(:t :A))
        SubClassOf(:A ObjectHasValue(:j :n))
        SubClassOf(
            ObjectSomeValuesFrom(ObjectInverseOf(:j) :A)
            ObjectAllValuesFrom(ObjectInverseOf(:v) :T)
        )
        ClassAssertion(ObjectSomeValuesFrom(ObjectInverseOf(:j) :A) :n)
        ClassAssertion(ObjectAllValuesFrom(ObjectInverseOf(:j) :Bad) :n)
        DisjointClasses(:A :Bad)
    ";
    assert_eq!(consistent(body), Some(false));
}

#[test]
fn prune_pure_polarity_precharges_large_object_one_of_before_cloning() {
    use std::fmt::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut body = String::from(
        "Declaration(Class(:PinnedSrc))
         SubClassOf(:PinnedSrc :BigDef)
         EquivalentClasses(:BigDef ObjectOneOf(",
    );
    for i in 0..2048 {
        write!(body, ":ind{i} ").unwrap();
    }
    body.push_str("))");
    let axioms = ontology(&body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();

    let decls = ontology("Declaration(Class(:PinnedSrc))");
    let decl_rows: Vec<&K> = decls.iter().map(|a| &a.kind).collect();
    let mut sat = Saturation::new();
    let low = sat
        .classify(&decl_rows, None, &Limits::default())
        .unwrap()
        .taxonomy;
    let src_n = low.node_of(&class("PinnedSrc")).unwrap() as u32;
    let bq = BatchQueries {
        top_candidates: &[],
        class_pairs: &[],
        unsat_nodes: &[src_n],
        ind_pairs: &[],
        is_bottom_module: false,
    };

    // Unconstrained run verifies `:BigDef ≡ ObjectOneOf(...)` rewrites to a single
    // owned `SubClassOf(:BigDef, ObjectOneOf(...))` whose heap bytes dominate the cap.
    let open_meter = Meter::new(None);
    let open_s = Scratch {
        meter: &open_meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let (_, owned_subs, kept) = prune_pure_polarity(&rows, &bq, &low, &open_s)
        .unwrap()
        .expect("expected BigDef equivalence to rewrite into owned SubClassOf");
    assert_eq!(owned_subs.len(), 1);
    let oneof_bytes = match &owned_subs[0] {
        K::SubClassOf(C::Class(c), rhs @ C::ObjectOneOf(inds)) => {
            assert_eq!(c, &class("BigDef"));
            assert_eq!(inds.len(), 2048);
            dl_reduce::ce_retained_bytes(rhs)
        }
        other => panic!("expected rewritten SubClassOf(:BigDef, ObjectOneOf), got {other:?}"),
    };
    assert!(
        oneof_bytes > 32 * 1024,
        "expected large ObjectOneOf heap size, got {oneof_bytes}"
    );
    let full_peak = open_meter.peak();
    open_meter.free(kept);
    assert_eq!(open_meter.live(), 0);

    // Under a cap large enough for reference-only scratch but below `oneof_bytes`,
    // `prune_pure_polarity` must refuse at the pre-charge step BEFORE cloning `ObjectOneOf`
    // and leak zero scratch bytes.
    let mid_cap = oneof_bytes / 2;
    for cap in [mid_cap, full_peak.saturating_sub(1)] {
        let first_rejected = AtomicUsize::new(0);
        let max_admitted = AtomicUsize::new(0);
        let admit = |bytes: usize| {
            if bytes <= cap {
                max_admitted.fetch_max(bytes, Ordering::Relaxed);
                true
            } else {
                let _ =
                    first_rejected.compare_exchange(0, bytes, Ordering::Relaxed, Ordering::Relaxed);
                false
            }
        };
        let meter = Meter::new(Some(&admit));
        let limits = Limits {
            max_memory: Some(cap),
            ..Limits::default()
        };
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let res = prune_pure_polarity(&rows, &bq, &low, &s);
        assert!(
            matches!(res, Err(ScanStop::Caller(Error::Memory { .. }))),
            "expected memory refusal at cap {cap}, got {res:?}"
        );
        assert_eq!(
            meter.live(),
            0,
            "prune_pure_polarity leaked scratch bytes at cap {cap}"
        );
        assert!(max_admitted.load(Ordering::Relaxed) <= cap);
        assert!(
            first_rejected.load(Ordering::Relaxed) >= oneof_bytes,
            "expected refusal on pre-charge >= {oneof_bytes}, saw {}",
            first_rejected.load(Ordering::Relaxed)
        );
    }
}

fn wide_nfa_axioms() -> Vec<Axiom> {
    use std::fmt::Write;

    let mut body = String::from(
        "Declaration(Class(:A))
         Declaration(Class(:F))
         Declaration(ObjectProperty(:other))
         SubClassOf(:A ObjectAllValuesFrom(:r :F)) ",
    );
    for i in 0..72 {
        write!(
            body,
            "SubObjectPropertyOf(ObjectPropertyChain(:p{i} :q) :r) "
        )
        .unwrap();
    }
    ontology(&body)
}

#[test]
fn edge_propagation_charges_wide_role_scans() {
    let mut axioms = wide_nfa_axioms();
    for i in 0..72 {
        axioms.extend(ontology(&format!(
            "TransitiveObjectProperty(:t{i}) SubObjectPropertyOf(:t{i} :trans)"
        )));
    }
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mut kb = Kb::read(&rows, s).unwrap().unwrap();
        let r = 2 * kb.properties[&ObjectProperty::new("urn:t:r")];
        let other = 2 * kb.properties[&ObjectProperty::new("urn:t:other")];
        let trans = 2 * kb.properties[&ObjectProperty::new("urn:t:trans")];
        assert!(kb.trans_sub[trans as usize].len() >= 72);
        let start = kb.nfa_start[r as usize];
        let roles: Vec<_> = kb.nfa_trans[start as usize]
            .iter()
            .map(|&(t, _)| t)
            .filter(|&t| t != other)
            .collect();
        assert!(roles.len() >= 72);
        let f = kb.intern(Con::Atom(kb.atom_of[&class("F")]), s).unwrap();
        let nfa = kb.all_nfa(start, f, s).unwrap();
        let all = kb.all(other, f, s).unwrap();
        let trans_all = kb.all(trans, f, s).unwrap();
        assert_eq!(kb.nfa_start[other as usize], u32::MAX);
        let mut work = WORK;
        {
            let mut search = Search::new(&mut kb, s, &mut work);
            let from = search.alloc_node(u32::MAX, false, 0).unwrap();
            let to = search.alloc_node(from, false, 0).unwrap();
            // A mask must charge even when no label or guard uses any role.
            s.work.set(ROW_WORK - 32);
            assert!(matches!(
                search.propagate_edge_universals(from, to, &roles, false, 0),
                Err(Stop::Over)
            ));
            s.work.set(0);
            search.add(from, all, 0).unwrap();
            // A hit in the last slot exhausts work during exact membership.
            let mut late = roles;
            late.push(other);
            s.work.set(ROW_WORK - late.len() - 32);
            assert!(matches!(
                search.propagate_edge_universals(from, to, &late, false, 0),
                Err(Stop::Over)
            ));
            // No new superroles match. Every transitive subrole and NFA
            // transition still consumes a step, even on mask misses.
            s.work.set(0);
            search.add(from, trans_all, 0).unwrap();
            s.work.set(ROW_WORK - 32);
            assert!(matches!(
                search.propagate_edge_universals(from, to, &[], false, 0),
                Err(Stop::Over)
            ));
            s.work.set(0);
            let nfa_from = search.alloc_node(u32::MAX, false, 0).unwrap();
            search.add(nfa_from, nfa, 0).unwrap();
            s.work.set(ROW_WORK - 32);
            assert!(matches!(
                search.propagate_edge_universals(nfa_from, to, &[other], false, 0),
                Err(Stop::Over)
            ));
        }
        kb.mem.free(s);
        assert_eq!(s.meter.live(), 0);
    });
}

#[test]
fn can_subset_block_polls_every_32_nfa_transitions() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let axioms = wide_nfa_axioms();
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();

    let setup_meter = Meter::new(None);
    let setup_s = Scratch {
        meter: &setup_meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let mut kb = Kb::read(&rows, &setup_s)
        .unwrap()
        .expect("role-chain KB must be in fragment");
    let r_id = 2 * kb.properties[&ObjectProperty::new("urn:t:r")];
    let other_id = 2 * kb.properties[&ObjectProperty::new("urn:t:other")];
    let start = kb.nfa_start[r_id as usize];
    assert_ne!(start, u32::MAX, "role :r must have a chain NFA");
    assert!(
        kb.nfa_trans[start as usize].len() >= 72,
        "expected >= 72 transitions on NFA start state, got {}",
        kb.nfa_trans[start as usize].len()
    );
    let atom_a = kb
        .intern(Con::Atom(kb.atom_of[&class("A")]), &setup_s)
        .unwrap();
    let atom_f = kb
        .intern(Con::Atom(kb.atom_of[&class("F")]), &setup_s)
        .unwrap();
    let all_nfa = kb.intern(Con::AllNfa(start, atom_f), &setup_s).unwrap();

    // Helper that runs `can_subset_block(t, x)` where `L(x) = {A} ⊆ L(t) = {A, AllNfa(start, F)}`
    // and `x` is attached to root via `:other` (matching none of the 72 NFA transitions).
    let run_check = |kb: &mut Kb, limits: &Limits| -> Result<bool, Stop> {
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits,
            work: Cell::new(0),
        };
        let mut work = WORK;
        let out = {
            let mut search = Search::new(kb, &s, &mut work);
            let root = search.alloc_node(u32::MAX, false, 0)?;
            let t = search.alloc_node(root, false, 0)?;
            let x = search.alloc_node(root, false, 0)?;
            search.change(t, ENTRY)?.up.push((other_id, 0));
            search.change(x, ENTRY)?.up.push((other_id, 0));
            search.add(t, atom_a, 0)?;
            search.add(t, all_nfa, 0)?;
            search.add(x, atom_a, 0)?;
            search.can_subset_block(t, x)
        };
        assert_eq!(meter.live(), 0);
        out
    };

    // Unconstrained check must succeed and poll at least 3 times (once at `ti == 0`,
    // plus at transitions 32 and 64 inside `nfa_trans[start]`).
    let count = Arc::new(AtomicUsize::new(0));
    let c_cl = Arc::clone(&count);
    let count_limits = Limits {
        cancelled: Some(Arc::new(move || {
            c_cl.fetch_add(1, Ordering::Relaxed);
            false
        })),
        ..Limits::default()
    };
    let ok = match run_check(&mut kb, &count_limits) {
        Ok(v) => v,
        Err(_) => panic!("unconstrained can_subset_block must succeed"),
    };
    assert!(ok, "t must subset-block x when no NFA transition matches");
    let total_polls = count.load(Ordering::Relaxed);
    assert!(
        total_polls >= 3,
        "expected >= 3 polls across 72+ NFA transitions in can_subset_block, got {total_polls}"
    );

    // Cancelling after the first poll (which fires at `ti == 0`) must abort inside the
    // 32-step NFA transition loop with `Stop::Fail(Error::Cancelled)`.
    let cancel_polls = Arc::new(AtomicUsize::new(0));
    let cp_cl = Arc::clone(&cancel_polls);
    let cancel_limits = Limits {
        cancelled: Some(Arc::new(move || cp_cl.fetch_add(1, Ordering::Relaxed) >= 1)),
        ..Limits::default()
    };
    let res = run_check(&mut kb, &cancel_limits);
    assert!(
        matches!(res, Err(Stop::Fail(Error::Cancelled))),
        "expected Stop::Fail(Error::Cancelled) inside NFA transition scan"
    );

    kb.mem.free(&setup_s);
    assert_eq!(setup_meter.live(), 0);
}

fn batch_test_taxonomy() -> (Taxonomy, Closure, Vec<u32>) {
    let body = (0..65)
        .map(|i| format!("Declaration(Class(:C{i})) "))
        .collect::<String>();
    let axioms = ontology(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let low = Saturation::new()
        .classify(&rows, None, &Limits::default())
        .unwrap()
        .taxonomy;
    let closed = scratch(|s| closure(&low, false, s).unwrap().unwrap());
    let nodes = (0..65)
        .map(|i| low.node_of(&class(&format!("C{i}"))).unwrap() as u32)
        .collect();
    (low, closed, nodes)
}

#[test]
fn absent_subject_batch_charges_and_polls_inside_64_candidates() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (low, closed, nodes) = batch_test_taxonomy();
    let pairs = [(nodes[0], nodes[1..].to_vec())];
    let queries = BatchQueries {
        top_candidates: &[],
        class_pairs: &pairs,
        unsat_nodes: &[],
        ind_pairs: &[],
        is_bottom_module: false,
    };
    let polls = Arc::new(AtomicUsize::new(0));
    let limits = Limits {
        cancelled: Some(Arc::new(move || {
            BATCH_STAGE.get() == "class pair" && polls.fetch_add(1, Ordering::Relaxed) > 0
        })),
        ..Limits::default()
    };
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    BATCH_STAGE.set("reader");
    let mut work = BATCH_WORK;
    assert!(matches!(
        settle_batch(&[], &queries, &low, &closed, &[], &mut work, &s),
        Err(Error::Cancelled)
    ));
    assert_eq!(s.work.get(), 32);
    assert_eq!(meter.live(), 0);
    let s = Scratch {
        limits: &Limits::default(),
        work: Cell::new(ROW_WORK - 32),
        ..s
    };
    assert!(
        settle_batch(&[], &queries, &low, &closed, &[], &mut work, &s)
            .unwrap()
            .is_none()
    );
    assert_eq!(meter.live(), 0);
}

#[test]
fn consecutive_satisfiable_batches_release_all_result_scratch() {
    let (low, closed, nodes) = batch_test_taxonomy();
    scratch(|s| {
        let mut work = BATCH_WORK;
        for seeds in nodes[..32].chunks(16) {
            let queries = BatchQueries {
                top_candidates: &[],
                class_pairs: &[],
                unsat_nodes: seeds,
                ind_pairs: &[],
                is_bottom_module: true,
            };
            let result = settle_batch(&[], &queries, &low, &closed, &[], &mut work, s)
                .unwrap()
                .unwrap();
            assert!(result.complete && result.proved.as_slice().is_empty());
            assert_eq!(result.settled_unsat.len(), seeds.len());
            assert!(s.meter.live() >= std::mem::size_of_val(seeds));
            drop(result);
            assert_eq!(s.meter.live(), 0);
        }
    });
}

#[test]
fn batch_hierarchy_decisions_match_independent_singleton_refutations() {
    let body = "SubClassOf(:C0 ObjectUnionOf(:C1 :C2))
                SubClassOf(:C1 :C3) SubClassOf(:C2 :C3)
                SubClassOf(:C4 :C0) DisjointClasses(:C5 :C0)
                SubClassOf(:C6 ObjectIntersectionOf(:C4 :C5))";
    let axioms = ontology(body);
    let module: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (low, closed, nodes) = batch_test_taxonomy();
    let pairs: Vec<_> = (0..7)
        .map(|i| {
            (
                nodes[i],
                (0..7).filter(|&j| i != j).map(|j| nodes[j]).collect(),
            )
        })
        .collect();
    let queries = BatchQueries {
        top_candidates: &[],
        class_pairs: &pairs,
        unsat_nodes: &[],
        ind_pairs: &[],
        is_bottom_module: false,
    };
    scratch(|s| {
        let mut work = BATCH_WORK;
        let result = settle_batch(&module, &queries, &low, &closed, &[], &mut work, s)
            .unwrap()
            .unwrap();
        assert!(result.complete);
        assert!(result.proved_unsat.contains(&nodes[6]));
        let mut proofs = settlement::Proofs::new(s);
        proofs.record(result.proved.as_slice(), &low, s).unwrap();
        for i in 0..7 {
            for j in 0..7 {
                if i != j {
                    let actual = proofs.answers(nodes[i], nodes[j], &closed, s).unwrap();
                    let expected = entails(body, &format!("C{i}"), &format!("C{j}")).unwrap();
                    assert_eq!(actual, expected, "C{i} ⊑ C{j}");
                }
            }
        }
        drop(proofs);
        drop(result);
        assert_eq!(s.meter.live(), 0);
    });
}

#[test]
fn batch_transfers_only_the_live_proof_heap() {
    let (low, closed, nodes) = batch_test_taxonomy();
    let axioms = ontology("SubClassOf(:C0 :C1)");
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let queries = BatchQueries {
        top_candidates: &[],
        class_pairs: &[],
        unsat_nodes: &nodes[..1],
        ind_pairs: &[],
        is_bottom_module: true,
    };
    scratch(|s| {
        let mut work = BATCH_WORK;
        let mut proofs = Vec::new();
        {
            let result = settle_batch(&rows, &queries, &low, &closed, &[], &mut work, s)
                .unwrap()
                .unwrap();
            assert!(result.complete && !result.proved.as_slice().is_empty());
            result.proved.transfer_into(&mut proofs, s).unwrap();
        }
        assert_eq!(s.meter.live(), vec_bytes(&proofs) + heap(&proofs));
    });
}

thread_local! {
    pub(super) static SCAN_PHASE: Cell<Option<(&'static str, usize)>> = const { Cell::new(None) };
}

// Find the phase's entry charge on the cancellation run, then leave exactly
// 32 steps for it. Both stops must occur inside the scan and unwind its scratch.
fn check_scan_stops(phase: &'static str, run: impl Fn(&Scratch<'_>) -> Result<bool, Error>) {
    let meter = Meter::new(None);
    let limits = Limits {
        cancelled: Some(Arc::new(move || {
            SCAN_PHASE.get().is_some_and(|(p, _)| p == phase)
        })),
        ..Limits::default()
    };
    SCAN_PHASE.set(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    assert!(matches!(run(&s), Err(Error::Cancelled)), "{phase}");
    let (at, before) = SCAN_PHASE.take().unwrap();
    assert_eq!(at, phase);
    assert!((1..=32).contains(&(s.work.get() - before)), "{phase}");
    assert_eq!(meter.live(), 0);
    let s = Scratch {
        limits: &Limits::default(),
        work: Cell::new(ROW_WORK - before - 32),
        ..s
    };
    assert!(!run(&s).unwrap(), "{phase}");
    assert_eq!(SCAN_PHASE.take(), Some((phase, ROW_WORK - 32)));
    assert_eq!(s.work.get(), ROW_WORK + 1);
    assert_eq!(meter.live(), 0);
}

#[test]
fn full_cached_label_scans_charge_and_poll() {
    let (low, closed, nodes) = batch_test_taxonomy();
    // Every model label contains C0 and a different second class. The upper
    // candidate survives all intersections, so both scans reach 64 labels.
    let body = (1..=64)
        .map(|i| format!("ClassAssertion(:C0 :a{i}) ClassAssertion(:C{i} :a{i}) "))
        .collect::<String>();
    let axioms = ontology(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut extras = vec![None; low.nodes().len()];
    extras[closed.top as usize] = Some(vec![nodes[0]]);
    for (phase, cap) in [
        ("cache extras", Some(extras.as_slice())),
        ("cache seed", None),
    ] {
        check_scan_stops(phase, |s| {
            Ok(settle_full(&rows, &low, &closed, &[], &[], cap, None, s)?.is_some())
        });
    }
}

#[test]
fn nonempty_polarity_scans_charge_and_poll() {
    let (low, closed, nodes) = batch_test_taxonomy();
    let pairs = [(nodes[0], nodes[1..].to_vec())];
    let queries = BatchQueries {
        top_candidates: &[],
        class_pairs: &pairs,
        unsat_nodes: &[],
        ind_pairs: &[],
        is_bottom_module: false,
    };
    // Pin all the names so both fixed-point passes see the full module.
    let body = (1..=64)
        .map(|i| format!("SubClassOf(:C{i} :C0) "))
        .collect::<String>();
    let axioms = ontology(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    assert_eq!(rows.len(), 64);
    for phase in ["pin pairs", "heads", "bodies"] {
        check_scan_stops(phase, |s| {
            let mut work = BATCH_WORK;
            Ok(settle_batch(&rows, &queries, &low, &closed, &[], &mut work, s)?.is_some())
        });
    }
}

#[test]
fn lazy_blocking_preserves_a_dirty_suffix_and_removes_stale_blockers() {
    let axioms = ontology("Declaration(Class(:A)) Declaration(Class(:B))");
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mut kb = Kb::read(&rows, s).unwrap().unwrap();
        let a = kb.intern(Con::Atom(kb.atom_of[&class("A")]), s).unwrap();
        let b = kb.intern(Con::Atom(kb.atom_of[&class("B")]), s).unwrap();
        let mut work = WORK;
        let mut search = Search::new(&mut kb, s, &mut work);
        let root = search.node(u32::MAX).unwrap();
        let first = search.node(root).unwrap();
        let second = search.node(root).unwrap();
        let third = search.node(root).unwrap();
        let child = search.node(third).unwrap();
        search.add(first, a, 0).unwrap();
        search.add(second, b, 0).unwrap();
        search.add(third, b, 0).unwrap();
        assert!(!search.is_blocked(first).unwrap());
        assert_eq!(search.blocked_valid_len, first as usize + 1);
        assert!(search.is_blocked(child).unwrap());
        search.add(second, a, 0).unwrap();
        assert!(!search.is_blocked(first).unwrap());
        assert_eq!(search.blocked_dirty_from, second as usize);
        assert!(!search.is_blocked(second).unwrap());
        assert_eq!(search.blocked_valid_len, second as usize + 1);
        assert!(!search.is_blocked(third).unwrap());
        assert!(!search.is_blocked(child).unwrap());
        search.add(third, a, 0).unwrap();
        let full = search.blocking_map().unwrap();
        assert_eq!(full[third as usize], BlockState::Direct(second));
        assert_eq!(full[child as usize], BlockState::Indirect(second));
        assert_eq!(
            search.blocking().unwrap(),
            full.iter()
                .map(|b| *b != BlockState::Unblocked)
                .collect::<Vec<_>>()
        );
    });
}

#[test]
fn lazy_blocking_admits_each_retained_index_before_growth() {
    let axioms = ontology("Declaration(Class(:A)) Declaration(Class(:B))");
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    for refuse_at in 1..=5 {
        let room = Cell::new(usize::MAX);
        let admit = |n| n <= room.get();
        let meter = Meter::new(Some(&admit));
        let s = Scratch {
            meter: &meter,
            limits: &Limits::default(),
            work: Cell::new(0),
        };
        let mut kb = Kb::read(&rows, &s).unwrap().unwrap();
        let a = kb.intern(Con::Atom(kb.atom_of[&class("A")]), &s).unwrap();
        let b = kb.intern(Con::Atom(kb.atom_of[&class("B")]), &s).unwrap();
        let baseline = meter.live();
        let mut work = WORK;
        let mut search = Search::new(&mut kb, &s, &mut work);
        let root = search.node(u32::MAX).unwrap();
        let children = [
            search.node(root).unwrap(),
            search.node(root).unwrap(),
            search.node(root).unwrap(),
            search.node(root).unwrap(),
        ];
        search.add(children[1], a, 0).unwrap();
        search.add(children[2], b, 0).unwrap();
        search.add(children[3], a, 0).unwrap();
        search.add(children[3], b, 0).unwrap();
        assert!(!search.is_blocked(root).unwrap());
        let before_indexes = meter.live();
        for &x in &children[..refuse_at - 1] {
            assert!(!search.is_blocked(x).unwrap());
        }
        if refuse_at <= children.len() {
            room.set(meter.live());
            let result = search.is_blocked(children[refuse_at - 1]);
            assert!(
                matches!(result, Err(Stop::Fail(Error::Memory { .. }))),
                "extension {refuse_at} got {result:?}"
            );
        } else {
            let tables = search.blocked_seen.buckets.table_bytes()
                + search.blocked_by_atoms.buckets.table_bytes();
            let vectors: usize = search
                .blocked_seen
                .buckets
                .values()
                .chain(search.blocked_by_atoms.buckets.values())
                .map(vec_bytes)
                .sum();
            assert_eq!(meter.live(), before_indexes + tables + vectors);
            search.reset_blockers();
            assert_eq!(meter.live(), before_indexes);
        }
        drop(search);
        assert_eq!(meter.live(), baseline);
    }
}

#[test]
fn lazy_inverse_blocker_bucket_polls_with_counted_nominals() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let names = (0..32)
        .map(|i| format!(" Declaration(Class(:C{i}))"))
        .collect::<String>();
    let axioms = ontology(&format!("{names}
        InverseObjectProperties(:u :v)
        SubClassOf(:Sat ObjectIntersectionOf(ObjectMinCardinality(1000 :card :Atom) ObjectHasValue(:unit :a)))"));
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let remaining = Arc::new(AtomicUsize::new(usize::MAX));
    let polls = Arc::clone(&remaining);
    let limits = Limits {
        cancelled: Some(Arc::new(move || polls.fetch_sub(1, Ordering::Relaxed) == 1)),
        ..Limits::default()
    };
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let mut kb = Kb::read(&rows, &s).unwrap().unwrap();
    assert!(kb.counted.active && kb.counted.safe_forward_nominals);
    let role = kb
        .role(&ObjectPropertyExpression::Property(ObjectProperty::new(
            "urn:t:u",
        )))
        .unwrap();
    let back = kb.intern(Con::Most(1, inv(role), TOP), &s).unwrap();
    let mut work = WORK;
    let mut search = Search::new(&mut kb, &s, &mut work);
    search.start(&[], false, None).unwrap();
    let nominal = search.st.nom_node[0];
    let mut last = 0;
    for i in 0..=32 {
        let atom = search.kb.atom_of[&class(&format!("C{}", i.min(31)))];
        let c = search.kb.intern(Con::Atom(atom), &s).unwrap();
        let parent = search.node(nominal).unwrap();
        search.add(parent, c, 0).unwrap();
        last = search.node(parent).unwrap();
        search.link(last, role, 0).unwrap();
        search.add(last, back, 0).unwrap();
        if i < 32 {
            assert!(!search.is_blocked(last).unwrap());
        }
    }
    // The inverse maximum forces exact parent matching. All candidates have
    // the same label. Only the final candidate has the matching parent.
    let key = (
        search.st.nodes[last as usize].sig,
        search.st.nodes[last as usize].links_sig,
    );
    assert_eq!(search.blocked_seen.get(&key).unwrap().len(), 32);
    assert_eq!(
        search.blocking_map().unwrap()[last as usize],
        BlockState::Direct(last - 2)
    );
    *search.work = WORK;
    remaining.store(2, Ordering::Relaxed);
    assert!(matches!(
        search.is_blocked(last),
        Err(Stop::Fail(Error::Cancelled))
    ));
    remaining.store(usize::MAX, Ordering::Relaxed);
    assert!(search.is_blocked(last).unwrap());
}

#[test]
fn node_charge_must_still_fit_after_both_queues_grow() {
    scratch(|setup| {
        let mut kb = Kb::read(&[], setup).unwrap().unwrap();
        let admit = |n| n <= CHUNK;
        let meter = Meter::new(Some(&admit));
        let s = Scratch {
            meter: &meter,
            limits: setup.limits,
            work: Cell::new(0),
        };
        let mut work = WORK;
        let mut search = Search::new(&mut kb, &s, &mut work);
        // The node fits alone, as do the two new buffers together.
        search.mem.take(CHUNK - 2 * size_of::<Node>(), &s).unwrap();
        assert!(matches!(
            search.alloc_node(u32::MAX, false, 0),
            Err(Stop::Fail(Error::Memory { .. }))
        ));
        assert!(search.st.nodes.capacity() > 0 && search.node_stamp.capacity() > 0);
        assert!(search.st.nodes.is_empty() && search.node_stamp.is_empty());
        assert_eq!(search.mem.nodes.get(), 0);
        drop(search);
        assert_eq!(meter.live(), 0);
    });
}

#[test]
fn worker_candidate_and_model_buffers_release_partial_admission() {
    let cap = Cell::new(512);
    let admit = |n| n <= cap.get();
    let meter = Meter::new(Some(&admit));
    let s = Scratch {
        meter: &meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let rows = [vec![1; 16], vec![2; 512]];
    assert!(matches!(
        clone_candidates(&rows, &s),
        Err(Error::Memory { .. })
    ));
    assert_eq!(meter.live(), 0);
    cap.set(4096);
    let (copy, held) = clone_candidates(&rows, &s).unwrap();
    assert_eq!(copy, rows);
    assert!(meter.live() >= vec_bytes(&copy) + copy.iter().map(vec_bytes).sum::<usize>());
    drop((copy, held));
    assert_eq!(meter.live(), 0);
    // A meter retains its admitted high-water mark. Start a separate
    // admission for the cache so it cannot reuse the clone's peak.
    let meter = Meter::new(Some(&admit));
    let s = Scratch {
        meter: &meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let mut cache = ModelCache::with_atoms(32, &s).unwrap();
    cap.set(meter.live() + 128);
    assert!(matches!(
        cache.insert_label(1, &[0; 32][..], None, &s),
        Err(Error::Memory { .. })
    ));
    cache.free(&meter);
    assert_eq!(meter.live(), 0);
}

#[test]
fn negative_probe_freezes_only_a_completed_module_local_decision() {
    let (low, _, nodes) = batch_test_taxonomy();
    let mut candidates = vec![None; low.nodes().len()];
    let mut seed = Vec::new();
    for &n in &nodes[..32] {
        candidates[n as usize] = Some(vec![nodes[32]]);
        seed.push(&low.node(n as usize).classes[0]);
    }
    for (body, unsat) in [
        ("Declaration(Class(:C32))", false),
        ("SubClassOf(owl:Thing :C32)", true),
    ] {
        let axioms = ontology(body);
        let module: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        scratch(|s| {
            let mut kb = Kb::read(&module, s).unwrap().unwrap();
            let mut tests = 0;
            prepare_shared_negative(&mut kb, &seed, &low, &candidates, &mut 0, &mut tests, s)
                .unwrap();
            assert!(kb.shared_neg.is_none());
            let mut work = WORK;
            prepare_shared_negative(&mut kb, &seed, &low, &candidates, &mut work, &mut tests, s)
                .unwrap();
            assert_eq!(tests, 1);
            let workers = kb.workers(s).unwrap();
            let worker = workers.worker(s).unwrap();
            let (id, entry) = worker.shared_neg.as_deref().unwrap();
            assert_eq!(*id, worker.atom_of[&class("C32")]);
            assert_eq!(entry.is_none(), unsat);
            worker.free(s);
            drop(workers);
            kb.free(s);
            assert_eq!(s.meter.live(), 0);
        });
    }
}

#[test]
fn sat_without_summary_leaves_negative_candidate_for_exact_testing() {
    scratch(|s| {
        let mut cache = PseudoCache::new(s.meter);
        cache.insert_neg(1, true, None, s).unwrap();
        assert!(!cache.neg.contains_key(&1));
        assert_eq!(s.meter.live(), 0);
        cache.insert_neg(1, false, None, s).unwrap();
        assert!(matches!(cache.neg.get(&1), Some(None)));
        drop(cache);
        assert_eq!(s.meter.live(), 0);
    });
}

#[test]
fn label_filter_checks_collisions_and_survives_copy_on_write() {
    let axioms = ontology("Declaration(Class(:A)) Declaration(Class(:B))");
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mut kb = Kb::read(&rows, s).unwrap().unwrap();
        let a = kb.intern(Con::Atom(kb.atom_of[&class("A")]), s).unwrap();
        let b = kb.intern(Con::Atom(kb.atom_of[&class("B")]), s).unwrap();
        let mut work = WORK;
        let mut search = Search::new(&mut kb, s, &mut work);
        let root = search.node(u32::MAX).unwrap();
        search.add(root, a, 0).unwrap();
        let saved = Rc::clone(&search.st.nodes[root as usize]);
        search.add(root, b, 0).unwrap();
        assert_eq!(search.dep_of(root, a), Some(0));
        assert_eq!(search.dep_of(root, a + 64), None);
        assert_eq!(search.dep_of(root, b), Some(0));
        search.st.nodes[root as usize] = saved;
        assert_eq!(search.dep_of(root, b), None);
        assert_eq!(search.dep_of(root, a), Some(0));
    });
}

#[test]
fn mrv_and_snapshot_poll_inside_a_single_node() {
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = cancel.clone();
    let limits = Limits {
        cancelled: Some(Arc::new(move || flag.load(Ordering::Relaxed))),
        ..Limits::default()
    };
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let axioms = ontology("Declaration(Class(:A))");
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut kb = Kb::read(&rows, &s).unwrap().unwrap();
    let a = kb.intern(Con::Atom(kb.atom_of[&class("A")]), &s).unwrap();
    let disj = kb.intern(Con::Or(vec![a; 80].into()), &s).unwrap();
    let mut work = WORK;
    let mut search = Search::new(&mut kb, &s, &mut work);
    let root = search.node(u32::MAX).unwrap();
    search.add(root, disj, 0).unwrap();
    cancel.store(true, Ordering::Relaxed);
    s.work.set(0);
    assert!(matches!(
        search.peek_or_open_count(root, disj),
        Err(Stop::Fail(Error::Cancelled))
    ));
    assert_eq!(s.work.get(), 32);
    Rc::get_mut(&mut search.st.nodes[root as usize])
        .unwrap()
        .label
        .extend([(a, 1); 80]);
    assert!(matches!(
        clear_state_deps(&mut search.st, &s),
        Err(ScanStop::Caller(Error::Cancelled))
    ));
    assert_eq!(s.work.get(), 64);
}

#[test]
fn shard_regression_inherited_pairs_require_table_admission() {
    let (low, rows, nodes) = batch_test_taxonomy();
    let axioms = ontology("Declaration(Class(:C0)) Declaration(Class(:C1))");
    let module: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut extras = vec![None; low.nodes().len()];
    extras[nodes[0] as usize] = Some(vec![nodes[1]]);
    let prior = [(nodes[0], nodes[1])].into_iter().collect();
    // Allow the node map, label index, three u32 buffers and one output.
    // The worker must also hold its own set of inherited pairs.
    let ax = K::SubClassOf(C::Class(class("C0")), C::Class(class("C1")));
    let cap = 2 * (size_of::<u32>() + size_of::<Vec<u32>>())
        + 3 * 4 * size_of::<u32>()
        + 4 * size_of::<K>()
        + dl_reduce::axiom_retained_heap_bytes(&ax);
    scratch(|setup| {
        let mut kb = Kb::read(&module, setup).unwrap().unwrap();
        let admit = |n| n <= cap;
        let meter = Meter::new(Some(&admit));
        let s = Scratch {
            meter: &meter,
            limits: setup.limits,
            work: Cell::new(0),
        };
        let result = rows_of_shard(
            &mut kb,
            &[&class("C0")],
            false,
            None,
            &low,
            &rows,
            Some(&extras),
            &[],
            false,
            &FxHashSet::default(),
            &prior,
            &mut 0,
            false,
            &s,
        );
        assert!(matches!(result, Err(Error::Memory { .. })));
        assert_eq!(meter.live(), 0);
    });
}

#[test]
fn shard_regression_ancestor_checks_share_the_scan_counter() {
    let (low, mut rows, nodes) = batch_test_taxonomy();
    let start = rows.above.ids.len();
    rows.above.ids.extend_from_slice(&nodes[2..]);
    rows.above.ranges[nodes[0] as usize] = start..rows.above.ids.len();
    rows.above.ids[start..].sort_unstable();
    let axioms = ontology("Declaration(Class(:C0)) Declaration(Class(:C1))");
    let module: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut extras = vec![None; low.nodes().len()];
    extras[nodes[0] as usize] = Some(vec![nodes[1]]);
    for check_unsat in [true, false] {
        let prior_unsat = check_unsat.then_some(rows.bottom).into_iter().collect();
        let prior_sub = (!check_unsat)
            .then_some((rows.bottom, nodes[1]))
            .into_iter()
            .collect();
        scratch(|setup| {
            let mut kb = Kb::read(&module, setup).unwrap().unwrap();
            let before = setup.meter.mark();
            let polls = Arc::new(AtomicUsize::new(0));
            let limits = Limits {
                cancelled: Some(Arc::new(move || polls.fetch_add(1, Ordering::Relaxed) > 0)),
                ..Limits::default()
            };
            let s = Scratch {
                meter: setup.meter,
                limits: &limits,
                work: Cell::new(7),
            };
            let result = rows_of_shard(
                &mut kb,
                &[&class("C0")],
                false,
                None,
                &low,
                &rows,
                Some(&extras),
                &[],
                false,
                &prior_unsat,
                &prior_sub,
                &mut 0,
                false,
                &s,
            );
            assert!(matches!(result, Err(Error::Cancelled)));
            assert_eq!(s.work.get(), 32);
            assert_eq!(setup.meter.mark(), before);
        });
    }
}

#[test]
fn shard_regression_summary_refusal_releases_partial_buffers() {
    let cap = Cell::new(usize::MAX);
    let admit = |n| n <= cap.get();
    let meter = Meter::new(Some(&admit));
    let s = Scratch {
        meter: &meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let axioms = ontology("Declaration(Class(:A))");
    let module: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut kb = Kb::read(&module, &s).unwrap().unwrap();
    let a = kb.intern(Con::Atom(kb.atom_of[&class("A")]), &s).unwrap();
    let mut work = WORK;
    let mut search = Search::new(&mut kb, &s, &mut work);
    let root = search.node(u32::MAX).unwrap();
    Rc::get_mut(&mut search.st.nodes[root as usize])
        .unwrap()
        .label
        .extend([(a, 0); 80]);
    let before = meter.live();
    cap.set(meter.peak() + 32);
    assert!(matches!(
        search.extract_pseudo_model(root),
        Err(ScanStop::Caller(Error::Memory { .. }))
    ));
    assert_eq!(meter.live(), before);
    cap.set(usize::MAX);
    let pm = search.extract_pseudo_model(root).unwrap().unwrap();
    assert!(meter.live() > before);
    let mut cache = PseudoCache::new(&meter);
    cap.set(meter.peak());
    assert!(matches!(
        cache.insert_pos(a, pm, &s),
        Err(Error::Memory { .. })
    ));
    assert!(cache.pos.is_empty());
    assert_eq!(meter.live(), before);
    cap.set(usize::MAX);
    for _ in 0..2 {
        let pm = search.extract_pseudo_model(root).unwrap().unwrap();
        cache.insert_pos(a, pm, &s).unwrap();
    }
    assert!(meter.live() > before);
    drop(cache);
    assert_eq!(meter.live(), before);
}

#[test]
fn shard_regression_summary_comparison_polls_inside_sorted_lists() {
    scratch(|s| {
        let mut kb = Kb::read(&[], s).unwrap().unwrap();
        let mut work = WORK;
        let mut search = Search::new(&mut kb, s, &mut work);
        let root = search.node(u32::MAX).unwrap();
        let mut a = search.extract_pseudo_model(root).unwrap().unwrap();
        let mut b = search.extract_pseudo_model(root).unwrap().unwrap();
        a.summary.atoms = (0..64).collect();
        b.summary.nots = (64..128).collect();
        let limits = Limits {
            cancelled: Some(Arc::new(|| true)),
            ..Limits::default()
        };
        let scan = Scratch {
            meter: s.meter,
            limits: &limits,
            work: Cell::new(9),
        };
        assert!(matches!(
            pseudo_mergeable(&a, &b, search.kb, &scan),
            Err(ScanStop::Caller(Error::Cancelled))
        ));
        assert_eq!(scan.work.get(), 32);
        let scan = Scratch {
            limits: s.limits,
            work: Cell::new(ROW_WORK - 12),
            ..scan
        };
        assert!(matches!(
            pseudo_mergeable(&a, &b, search.kb, &scan),
            Err(ScanStop::Over)
        ));
        assert!(pseudo_mergeable(&a, &b, search.kb, s).unwrap());
        b.summary.nots[0] = 63;
        assert!(!pseudo_mergeable(&a, &b, search.kb, s).unwrap());
    });
}

#[test]
fn shard_regression_step_three_polls_inside_proved_rows() {
    let (low, closed, nodes) = batch_test_taxonomy();
    let body = (1..=64)
        .map(|i| format!("SubClassOf(:C0 :C{i}) "))
        .collect::<String>();
    let axioms = ontology(&body);
    let module: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut extras = vec![Some(Vec::new()); low.nodes().len()];
    let mut candidates = nodes[1..].to_vec();
    candidates.sort_unstable();
    extras[nodes[0] as usize] = Some(candidates);
    for worker in [true, false] {
        check_scan_stops("implication", |s| {
            let Some(mut kb) = Kb::read(&module, s)? else {
                return Ok(false);
            };
            let result = if worker {
                full_of_classes(
                    &mut kb,
                    &low,
                    &closed,
                    Some(&extras),
                    &[],
                    &[],
                    &AtomicUsize::new(0),
                    &mut { WORK },
                    s,
                )
            } else {
                full_of(
                    &mut kb,
                    &module,
                    &low,
                    &closed,
                    &[],
                    &[],
                    Some(&extras),
                    None,
                    &mut { WORK },
                    None,
                    s,
                )
            };
            kb.mem.free(s);
            Ok(result?.is_some())
        });
    }
}

#[test]
fn worker_payloads_move_under_the_existing_grant() {
    let ax = K::SubClassOf(C::Class(class(&"A".repeat(4096))), C::Class(class("B")));
    let heap = dl_reduce::axiom_retained_heap_bytes(&ax);
    assert!(heap >= 4096);
    let cap = heap + 4 * size_of::<K>();
    let accept = |n| n <= cap;
    let meter = Meter::new(Some(&accept));
    let s = Scratch {
        meter: &meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let mut outputs = Held::new(&meter);
    outputs.grow(heap, &s).unwrap();
    let mut dest = OwnedAxioms {
        meter: &meter,
        axioms: Vec::new(),
        heap: 0,
    };
    dest.push_worker(ax, &mut outputs, &s).unwrap();
    assert_eq!(outputs.bytes, 0);
    assert_eq!(meter.live(), heap + vec_bytes(&dest.axioms));
    drop(dest);
    assert_eq!(meter.live(), 0);

    let label = vec![0u32; 1024].into_boxed_slice();
    let bytes = size_of_val(label.as_ref());
    outputs.grow(bytes, &s).unwrap();
    let mut cache = ModelCache::new();
    cache
        .insert_label(1, label, Some(&mut outputs), &s)
        .unwrap();
    assert_eq!(outputs.bytes, 0);
    assert_eq!(cache.bytes, meter.live());
    cache.free(&meter);
    assert_eq!(meter.live(), 0);
}

#[test]
fn snapshot_copies_observe_work_refusal_across_short_vectors() {
    scratch(|s| {
        let axioms = ontology("Declaration(Class(:A))");
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let mut kb = Kb::read(&rows, s).unwrap().unwrap();
        let mut work = WORK;
        let mut search = Search::new(&mut kb, s, &mut work);
        let src = State {
            nom_node: vec![0; 20],
            dirty: vec![0; 20],
            ..State::default()
        };
        s.work.set(ROW_WORK - 31);
        assert!(matches!(search.init_from_state(&src), Err(Stop::Over)));
        assert_eq!(s.work.get(), ROW_WORK + 1);
        drop(search);
        kb.mem.free(s);
    });
}

#[test]
fn check_data_splits_independent_property_components() {
    let mut ofn = String::from("Declaration(Class(:A))\nDeclaration(Class(:B))\n");
    for i in 0..15 {
        ofn.push_str(&format!(
            "Declaration(DataProperty(:p{i}))\n\
             FunctionalDataProperty(:p{i})\n\
             SubClassOf(:A DataHasValue(:p{i} \"{i}\"^^xsd:integer))\n\
             SubClassOf(:B DataHasValue(:p{i} \"{i}\"^^xsd:integer))\n"
        ));
    }
    ofn.push_str("SubClassOf(:B DataHasValue(:p14 \"99\"^^xsd:integer))\n");
    scratch(|s| {
        let axioms = ontology(&ofn);
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let mut kb = Kb::read(&rows, s).unwrap().unwrap();
        let mut work = WORK;
        let mut tests = 0;
        let mut atoms = Vec::new();
        let a_id = kb.atom_of[&class("A")];
        let a_con = kb.intern(Con::Atom(a_id), s).unwrap();
        let a_sat = run_test(
            &mut kb,
            &[a_con],
            true,
            None,
            &mut atoms,
            None,
            None,
            &mut work,
            &mut tests,
            s,
        )
        .unwrap();
        assert_eq!(a_sat, Some(true));
        let b_id = kb.atom_of[&class("B")];
        let b_con = kb.intern(Con::Atom(b_id), s).unwrap();
        let b_sat = run_test(
            &mut kb,
            &[b_con],
            true,
            None,
            &mut atoms,
            None,
            None,
            &mut work,
            &mut tests,
            s,
        )
        .unwrap();
        assert_eq!(b_sat, Some(false));
        kb.mem.free(s);
    });
}

#[test]
fn data_component_scratch_is_admitted_and_scans_are_bounded() {
    let limit = Cell::new(1 << 28);
    let admit = |n| n <= limit.get();
    let meter = Meter::new(Some(&admit));
    let s = Scratch {
        meter: &meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let mut body = String::from(
        "SubClassOf(:A DataSomeValuesFrom(:p xsd:integer))
        SubDataPropertyOf(:p :q) DisjointDataProperties(:q :r) FunctionalDataProperty(:r)",
    );
    for i in 0..128 {
        body.push_str(&format!(" DisjointDataProperties(:u{i} :v{i})"));
    }
    let axioms = ontology(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut kb = Kb::read(&rows, &s).unwrap().unwrap();
    let a = kb
        .data_atoms
        .iter()
        .position(|a| matches!(a, DataAtom::AtLeast(..)))
        .unwrap();
    let k = kb.data_part[data_atom_prop(kb.data_atoms[a])];
    assert_eq!(kb.data_problems[k].props.len(), 3);
    assert_eq!(kb.data_problems[k].disjoint.len(), 1);
    let mut work = WORK;
    let mut search = Search::new(&mut kb, &s, &mut work);
    let before = meter.mark();
    limit.set(before);
    let atoms = [(a as u32, 0)];
    assert!(matches!(
        search.check_data_component(0, k, &atoms),
        Err(Stop::Fail(Error::Memory { .. }))
    ));
    assert_eq!(meter.mark(), before);
    limit.set(1 << 28);
    s.work.set(ROW_WORK - 1);
    assert!(matches!(
        search.check_data_component(0, k, &atoms),
        Err(Stop::Over)
    ));
    assert_eq!(meter.mark(), before);
    assert!(search.kb.data_cache.is_empty());
    s.work.set(0);
    search.check_data_component(0, k, &atoms).unwrap();
    assert!(s.work.get() < 10);
    assert_eq!(search.kb.data_problems[k].atoms.len(), 1);
    drop(search);
    kb.mem.free(&s);
}

#[test]
fn blocked_leasts_rewind_only_when_the_dirty_suffix_reaches_them() {
    scratch(|s| {
        let mut kb = Kb::read(&[], s).unwrap().unwrap();
        let mut work = WORK;
        let mut search = Search::new(&mut kb, s, &mut work);
        let root = search.node(u32::MAX).unwrap();
        let first = search.node(root).unwrap();
        let second = search.node(root).unwrap();
        let later = search.node(root).unwrap();
        search.ensure_blocking().unwrap();
        assert!(search.is_blocked(second).unwrap());
        search.first_blocked_least = 3;
        search.leasts_scan = 8;
        search.last_blocked_node = second;
        search.invalidate_blocking(later);
        assert_eq!(search.leasts_scan, 8);
        search.invalidate_blocking(first);
        assert_eq!(search.leasts_scan, 3);
        assert_eq!(search.first_blocked_least, usize::MAX);
    });
}

#[test]
fn harvest_reuses_named_atom_signatures_and_sees_label_growth() {
    let axioms = ontology("Declaration(Class(:A)) Declaration(Class(:B))");
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mut kb = Kb::read(&rows, s).unwrap().unwrap();
        let a = kb.atom_of[&class("A")];
        let b = kb.atom_of[&class("B")];
        let cb = kb.intern(Con::Atom(b), s).unwrap();
        let ca = kb.intern(Con::Atom(a), s).unwrap();
        let mut work = WORK;
        let mut search = Search::new(&mut kb, s, &mut work);
        let root = search.node(u32::MAX).unwrap();
        search.add(root, ca, 0).unwrap();
        let mut cache = ModelCache::new();
        cache.seed_from(&[Box::new([a])], s).unwrap();
        let before = s.work.get();
        cache.harvest(&search, &[false], s).unwrap();
        assert_eq!(s.work.get() - before, 1);
        assert_eq!(cache.labels.len(), 1);
        search.add(root, cb, 0).unwrap();
        cache.harvest(&search, &[false], s).unwrap();
        assert_eq!(cache.labels.len(), 2);
        assert_eq!(cache.labels[1].len(), 2);
        assert!(
            cache
                .seen
                .contains(&ModelCache::label_hash(&[a, b], s).unwrap())
        );
        cache.free(s.meter);
    });
}

#[test]
fn workers_share_only_compiled_tables_and_admit_private_extensions() {
    let axs = ontology("SubClassOf(:A ObjectSomeValuesFrom(:p :B)) SubClassOf(:B :C)");
    let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mut kb = Kb::read(&rows, s).unwrap().unwrap();
        let seed = kb.workers(s).unwrap();
        let mark = s.meter.mark();
        let mut a = seed.worker(s).unwrap();
        let mut b = seed.worker(s).unwrap();
        assert!(Arc::ptr_eq(&a.core, &b.core));
        assert!(Arc::ptr_eq(
            a.cons.base.as_ref().unwrap(),
            b.cons.base.as_ref().unwrap()
        ));
        let base = b.cons.len();
        let ca = a.intern(Con::Atom(a.atom_of[&class("A")]), s).unwrap();
        let ext = a.all_nfa(100, ca, s).unwrap();
        assert_eq!(ext as usize, base);
        assert_eq!(b.cons.len(), base);
        assert_eq!(b.all_nfa(101, ca, s).unwrap(), ext);
        assert!(a.cons[base] != b.cons[base]);
        let compiled = Arc::downgrade(&a.core);
        a.free(s);
        b.free(s);
        assert_eq!(compiled.strong_count(), 1);
        assert_eq!(s.meter.mark(), mark);
        let refuse = |_: usize| false;
        let meter = Meter::new(Some(&refuse));
        let tight = Scratch {
            meter: &meter,
            limits: s.limits,
            work: Cell::new(0),
        };
        assert!(matches!(seed.worker(&tight), Err(Error::Memory { .. })));
        assert_eq!(meter.mark(), 0);
        drop(seed);
        drop(compiled);
        kb.free(s);
        assert_eq!(s.meter.mark(), 0);
    })
}

#[test]
fn a_frozen_completion_gives_independent_workers_the_same_nominal_model() {
    let axs = ontology(
        "ClassAssertion(:A :i) SubClassOf(:A ObjectSomeValuesFrom(:p :B))
            SubClassOf(:C ObjectOneOf(:i)) DisjointClasses(:A :D)",
    );
    let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mut kb = Kb::read(&rows, s).unwrap().unwrap();
        let mut work = WORK;
        kb.ensure_complete_abox(&mut work, s).unwrap();
        let seed = kb.workers(s).unwrap();
        assert!(seed.snapshot.is_some());
        let mut a = seed.worker(s).unwrap();
        let b = seed.worker(s).unwrap();
        let (CompleteAboxState::Ready(first), CompleteAboxState::Ready(second)) =
            (&a.complete_abox, &b.complete_abox)
        else {
            panic!("completion was not restored")
        };
        assert!(!Rc::ptr_eq(&first._live, &second._live));
        assert!(!Rc::ptr_eq(&first.st.nodes[0], &second.st.nodes[0]));
        assert_eq!(first._live.get(), second._live.get());
        let c = a.intern(Con::Atom(a.atom_of[&class("C")]), s).unwrap();
        let d = a.intern(Con::Atom(a.atom_of[&class("D")]), s).unwrap();
        assert_eq!(
            test(&mut a, &[c, d], &mut Vec::new(), &mut work, &mut 0, s).unwrap(),
            Some(false)
        );
    });
}

#[test]
fn full_roots_visit_descendants_before_ancestors_and_keep_ties_stable() {
    let axioms = ontology("SubClassOf(:B :A) SubClassOf(:C :B) SubClassOf(:D :B)");
    let refs: Vec<_> = axioms.iter().map(|ax| &ax.kind).collect();
    let low = Saturation::new()
        .classify(&refs, None, &Limits::default())
        .unwrap()
        .taxonomy;
    scratch(|s| {
        let rows = closure(&low, false, s).unwrap().unwrap();
        let mut nodes = ["A", "C", "B", "D"]
            .map(|a| low.node_of(&class(a)).unwrap() as u32)
            .to_vec();
        nodes.push(u32::MAX);
        let mut ids = [0; 5];
        order_full_roots(&mut ids, &nodes, &rows, s.limits).unwrap();
        assert_eq!(ids, [1, 3, 2, 0, 4]);
    });
}

#[test]
fn intern_memory_refusal_keeps_dictionary_tables_aligned_for_retry() {
    let axs = ontology("Declaration(Class(:A)) Declaration(Class(:B))");
    let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mut kb = Kb::read(&rows, s).unwrap().unwrap();
        // Fill until `neg` is at capacity so the next intern must grow `neg`.
        let mut next_atom = 10_000u32;
        while kb.neg.len() < kb.neg.capacity() {
            kb.intern(Con::Atom(next_atom), s).unwrap();
            next_atom += 1;
        }
        // Exhaust the current reserve chunk so `reserve_one(&mut self.neg)` must ask the meter.
        let refuse = |_: usize| false;
        let zero = Meter::new(Some(&refuse));
        let tight = Scratch {
            meter: &zero,
            limits: s.limits,
            work: Cell::new(0),
        };
        kb.mem.used = kb.mem.reserved;
        let before = (kb.cons.len(), kb.neg.len(), kb.quals.len());
        let candidate = Con::Atom(next_atom);
        assert!(matches!(
            kb.intern(candidate.clone(), &tight),
            Err(Error::Memory { .. })
        ));
        assert_eq!((kb.cons.len(), kb.neg.len(), kb.quals.len()), before);
        assert!(kb.cons.lookup(&candidate).is_none());

        // Retry with headroom succeeds and `not()` does not panic out of bounds.
        let id = kb.intern(candidate, s).unwrap();
        let neg_id = kb.not(id, s).unwrap();
        assert_eq!(kb.neg[id as usize], neg_id);
        assert_eq!(kb.cons.len(), kb.neg.len());
        assert_eq!(kb.cons.len(), kb.quals.len());
        kb.free(s);
    });
}

#[test]
fn worker_local_concept_pool_growth_admits_vec_and_hashmap_rehash() {
    let axs = ontology("Declaration(Class(:A))");
    let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mut kb = Kb::read(&rows, s).unwrap().unwrap();
        let seed = kb.workers(s).unwrap();
        // Trigger multiple `cons.local.cons` Vec doublings and `cons.local.index` rehashes
        // in a worker under a tight meter cap; admission must fail before exceeding the cap.
        let cap_bytes = seed.bytes.saturating_add(512 * 1024);
        let allow = |bytes: usize| bytes <= cap_bytes;
        let bounded = Meter::new(Some(&allow));
        let bs = Scratch {
            meter: &bounded,
            limits: s.limits,
            work: Cell::new(0),
        };
        let mut worker = seed.worker(&bs).unwrap();
        let mut refused = false;
        for i in 0..20_000u32 {
            match worker.intern(Con::Atom(100_000 + i), &bs) {
                Ok(_) => {
                    assert_eq!(worker.cons.len(), worker.neg.len());
                    assert_eq!(worker.cons.len(), worker.quals.len());
                    assert!(bounded.mark() <= cap_bytes);
                }
                Err(Error::Memory { .. }) => {
                    refused = true;
                    assert_eq!(worker.cons.len(), worker.neg.len());
                    assert_eq!(worker.cons.len(), worker.quals.len());
                    break;
                }
                Err(e) => panic!("unexpected error: {e:?}"),
            }
        }
        assert!(refused, "worker concept pool should hit the bounded meter");
        worker.free(&bs);
        assert_eq!(bounded.mark(), 0);
        drop(seed);
        kb.free(s);
    });
}

#[test]
fn core_retry_keeps_only_the_same_unpruned_module_and_releases_it() {
    let axioms = ontology(
        "SubClassOf(:C0 ObjectUnionOf(:C1 :C2))
        SubClassOf(:C1 :C3) SubClassOf(:C2 :C3) ClassAssertion(:C0 :i)",
    );
    let module: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (low, closed, nodes) = batch_test_taxonomy();
    let pairs = [(nodes[0], vec![nodes[3]])];
    let q = BatchQueries {
        top_candidates: &[],
        class_pairs: &pairs,
        unsat_nodes: &[],
        ind_pairs: &[],
        is_bottom_module: false,
    };
    scratch(|s| {
        let mut attempts = BatchAttempts::new(&module, s);
        let mut work = 0;
        assert!(
            attempts
                .settle(&q, &low, &closed, &[], &mut work, true)
                .unwrap()
                .is_none()
        );
        assert!(attempts.kb.is_some());
        assert_eq!(s.meter.live(), attempts.held.bytes);
        assert!(s.meter.live() > 0);
        let mut work = BATCH_WORK;
        let retried = attempts
            .settle(&q, &low, &closed, &[], &mut work, false)
            .unwrap()
            .unwrap();
        assert!(attempts.kb.is_none());
        let mut work = BATCH_WORK;
        let fresh = settle_batch(&module, &q, &low, &closed, &[], &mut work, s)
            .unwrap()
            .unwrap();
        assert!(retried.complete && fresh.complete);
        assert_eq!(retried.proved.as_slice(), fresh.proved.as_slice());
        assert!(!retried.proved.as_slice().is_empty());
        drop((fresh, retried, attempts));
        assert_eq!(s.meter.live(), 0);
    });
}

#[test]
fn private_label_undo_interleaves_with_whole_node_snapshots() {
    let axioms = ontology("Declaration(Class(:A)) Declaration(Class(:B)) Declaration(Class(:C))");
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mut kb = Kb::read(&rows, s).unwrap().unwrap();
        let [a, b, c] =
            ["A", "B", "C"].map(|name| kb.intern(Con::Atom(kb.atom_of[&class(name)]), s).unwrap());
        let mut work = WORK;
        let mut search = Search::new(&mut kb, s, &mut work);
        let root = search.node(u32::MAX).unwrap();
        search.add(root, b, 0).unwrap();
        let before = &search.st.nodes[root as usize];
        let saved = (
            before.sig,
            before.atoms_sig,
            before.label_bits,
            before.bytes,
        );
        search
            .choose(vec![Alt::Add(root, a), Alt::Add(root, c)], 0)
            .unwrap();
        assert_eq!(search.node_trail.len(), 1);
        assert!(search.snapshots.is_empty());
        search.change(root, 0).unwrap().pruned = true;
        assert_eq!(search.snapshots.len(), 1);
        let choice = search.stack.pop().unwrap();
        search.undo_to(&choice);
        let after = &search.st.nodes[root as usize];
        assert_eq!(after.label, [(b, 0)]);
        assert_eq!(
            saved,
            (after.sig, after.atoms_sig, after.label_bits, after.bytes)
        );
        assert!(!after.pruned);
        assert!(search.snapshots.is_empty());
    });
}

#[test]
fn structural_trail_restores_links_and_children_across_a_snapshot() {
    let axioms = ontology("Declaration(Class(:A)) Declaration(Class(:B)) Declaration(Class(:C))");
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mut kb = Kb::read(&rows, s).unwrap().unwrap();
        let [a, b, c] =
            ["A", "B", "C"].map(|name| kb.intern(Con::Atom(kb.atom_of[&class(name)]), s).unwrap());
        let mut work = WORK;
        let mut search = Search::new(&mut kb, s, &mut work);
        let root = search.node(u32::MAX).unwrap();
        search.add(root, b, 0).unwrap();
        let child = search.node(root).unwrap();
        let old = search.change(root, ENTRY).unwrap();
        old.links.push((child, 7, 0));
        old.links_sig = mix_pair(child, 7);
        let bytes = old.bytes;
        search
            .choose(vec![Alt::Add(root, a), Alt::Add(root, c)], 0)
            .unwrap();
        search.node(root).unwrap();
        let n = search.insertion(root, 0, Edit::Link).unwrap();
        n.links.insert(0, (child, 3, 0));
        n.links_sig = n.links_sig.wrapping_add(mix_pair(child, 3));
        assert!(search.snapshots.is_empty());
        search.remove_link_entry(root, child, 7).unwrap();
        assert_eq!(search.snapshots.len(), 1);
        let choice = search.stack.pop().unwrap();
        search.undo_to(&choice);
        let node = &search.st.nodes[root as usize];
        assert_eq!(node.links, [(child, 7, 0)]);
        assert_eq!(node.links_sig, mix_pair(child, 7));
        assert_eq!(node.children, [child]);
        assert_eq!(node.label, [(b, 0)]);
        assert_eq!(node.bytes, bytes);
        assert_eq!(search.st.nodes.len(), 2);
    });
}

#[test]
fn sparse_upper_rows_include_each_equivalent_module_atom_once() {
    let body = (0..24)
        .map(|i| format!("Declaration(Class(:C{i})) "))
        .collect::<String>();
    let low_axioms = ontology(&format!("{body} EquivalentClasses(:C2 :C1 :Outside)"));
    let low_module: Vec<_> = low_axioms.iter().map(|a| &a.kind).collect();
    let low = Saturation::new()
        .classify(&low_module, None, &Limits::default())
        .unwrap()
        .taxonomy;
    let mine = low.node_of(&class("C0")).unwrap() as u32;
    let sup = low.node_of(&class("C1")).unwrap() as u32;
    assert_eq!(low.node_of(&class("C2")), Some(sup as usize));
    let mut extra = vec![None; low.nodes().len()];
    extra[mine as usize] = Some(vec![sup, sup]);
    let axioms = ontology(&body);
    let module: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let rows = closure(&low, false, s).unwrap().unwrap();
        let mut kb = Kb::read(&module, s).unwrap().unwrap();
        let prior = [(mine, sup)].into_iter().collect();
        let (out, tests, _) = rows_of_shard(
            &mut kb,
            &[&class("C0")],
            false,
            None,
            &low,
            &rows,
            Some(&extra),
            &[],
            false,
            &FxHashSet::default(),
            &prior,
            &mut 0,
            false,
            s,
        )
        .unwrap()
        .unwrap();
        assert_eq!(tests, 0);
        assert_eq!(out.len(), 2);
        for name in ["C1", "C2"] {
            assert!(out.contains(&K::SubClassOf(C::Class(class("C0")), C::Class(class(name)))));
        }
    });
}

#[test]
fn class_row_overlays_keep_choices_and_clashes_private() {
    let axioms = ontology(
        "SubClassOf(:A ObjectUnionOf(:B :C))
         SubClassOf(:A ObjectSomeValuesFrom(:r :D))
         SubClassOf(ObjectSomeValuesFrom(:r :D) :E)
         SubClassOf(:B :F) SubClassOf(:C :F)",
    );
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mut kb = Kb::read(&rows, s).unwrap().unwrap();
        let source = kb.intern(Con::Atom(kb.atom_of[&class("A")]), s).unwrap();
        let mut work = WORK;
        let mut overlay = None;
        let mut atoms = Vec::new();
        let mut tests = 0;
        for (target, expected) in [
            ("B", true),
            ("F", false),
            ("C", true),
            ("E", false),
            ("B", true),
        ] {
            let complement = kb.intern(Con::Not(kb.atom_of[&class(target)]), s).unwrap();
            let root = [source, complement];
            let actual = run_test_from(
                &mut kb,
                &root,
                true,
                None,
                false,
                &mut atoms,
                None,
                None,
                None,
                &mut work,
                &mut tests,
                s,
                Some(&mut overlay),
            )
            .unwrap();
            assert_eq!(actual, Some(expected), "{target}");
            assert!(overlay.is_some());
            assert_eq!(
                actual,
                test(&mut kb, &root, &mut atoms, &mut work, &mut tests, s).unwrap()
            );
        }
        let reserved = overlay.as_ref().unwrap()._ledger.reserved;
        let before = s.meter.live();
        drop(overlay);
        assert_eq!(s.meter.live(), before - reserved);
    });
}

#[test]
fn class_row_refusal_and_cancellation_release_the_original_ledger() {
    let axioms = ontology("SubClassOf(:A ObjectSomeValuesFrom(:r :D))");
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    let allow = Cell::new(true);
    let admit = |_| allow.get();
    let meter = Meter::new(Some(&admit));
    let limits = Limits::default();
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let mut kb = Kb::read(&rows, &s).unwrap().unwrap();
    let source = kb.intern(Con::Atom(kb.atom_of[&class("A")]), &s).unwrap();
    let slack = meter.peak() - meter.live();
    assert!(meter.grow(slack));
    let before = meter.live();
    allow.set(false);
    let mut work = WORK;
    assert!(
        ClassRow::prepare(&mut kb, source, &mut work, &s)
            .unwrap()
            .is_none()
    );
    assert_eq!(meter.live(), before);
    allow.set(true);
    let cancelled = Limits {
        cancelled: Some(std::sync::Arc::new(|| true)),
        ..Limits::default()
    };
    let stopped = Scratch {
        meter: &meter,
        limits: &cancelled,
        work: Cell::new(31),
    };
    assert!(matches!(
        ClassRow::prepare(&mut kb, source, &mut work, &stopped),
        Err(Error::Cancelled)
    ));
    assert_eq!(meter.live(), before);
    meter.free(slack);
    kb.mem.free(&s);
    assert_eq!(meter.live(), 0);
}
