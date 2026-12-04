use super::*;

/// The abstraction's index lists the facts with a wildcard predicate or class once,
/// not in every bucket, so that many buckets beside many wildcard facts stay linear
/// (spec F17, item 911), and an atom still meets every fact it can match.
#[test]
fn abstract_index_stays_linear_and_keeps_wildcard_candidates() {
    let rdf_type = 7;
    let n = 3000u64;
    let mut facts: Vec<[Option<u64>; 3]> = Vec::new();
    for i in 0..n {
        facts.push([Some(10_000 + i), Some(20_000 + i), None]);
        facts.push([Some(10_000 + i), None, Some(30_000)]);
        facts.push([None, Some(rdf_type), Some(40_000 + i)]);
    }
    facts.push([None, Some(rdf_type), None]);
    let ix = AbstractIndex::new(&facts, rdf_type);
    assert!(
        ix.entries() <= 4 * facts.len(),
        "{} entries for {} facts",
        ix.entries(),
        facts.len()
    );
    let wild = facts.len() - 1;
    let of = |p: Option<u64>, o: Option<u64>| ix.candidates(p, o).collect::<Vec<usize>>();
    // a predicate's own fact and every wildcard predicate
    let got = of(Some(20_005), None);
    assert_eq!(got.len(), 1 + n as usize);
    assert!(got.contains(&15) && got.contains(&16));
    // a class's own type, the type of a wildcard class and every wildcard predicate
    let got = of(Some(rdf_type), Some(40_005));
    assert_eq!(got.len(), 2 + n as usize);
    assert!(got.contains(&17) && got.contains(&wild) && got.contains(&1));
    // an unknown class reads every type and every wildcard predicate
    assert_eq!(of(Some(rdf_type), None).len(), 2 * n as usize + 1);
    // an unknown predicate reads every fact
    assert_eq!(of(None, None).len(), facts.len());
    // a predicate without facts reads the wildcard predicates
    assert_eq!(of(Some(99), None).len(), n as usize);
}

fn rule(predicate: Slot, object: Slot, body: Vec<(u64, Slot)>) -> CRule {
    CRule {
        name: "schema dependency fixture".into(),
        nvars: 2,
        atoms: body
            .into_iter()
            .map(|(p, o)| Atom {
                s: Slot::Var(0),
                p: Slot::Const(p),
                o,
            })
            .collect(),
        builtins: vec![],
        head: vec![CHead::Triple(Slot::Var(0), predicate, object)],
    }
}
fn vocabulary() -> Vocab {
    Vocab {
        schema: [30, 50, 51, 52].into_iter().collect(),
        meta: [100, 101].into_iter().collect(),
    }
}
#[test]
fn schema_completeness_implicit_list_fact_dependencies_remain_open() {
    for predicate in [Slot::Const(20), Slot::Var(1)] {
        let mut consumer = rule(Slot::Const(1), Slot::Const(100), vec![(11, Slot::Var(1))]);
        consumer.builtins.push(CBuiltin {
            origin: 0,
            kind: BuiltinKind::ListForAll,
            args: vec![Slot::Const(900), Slot::Const(901), predicate],
            inputs: vec![],
            outputs: vec![],
            regex: None,
        });
        let rules = vec![
            rule(Slot::Const(10), Slot::Var(1), vec![(9, Slot::Var(1))]),
            rule(Slot::Const(20), Slot::Var(1), vec![(10, Slot::Var(1))]),
            consumer,
        ];
        let budget = Budget::unlimited();
        let complete = complete_schema(
            &rules,
            &vocabulary(),
            1,
            30,
            &budget,
            &AtomicBool::new(false),
        )
        .unwrap()
        .unwrap();
        assert!(
            !complete.closed.classes.contains(&100),
            "implicit predicate {predicate:?}"
        );
        assert!(complete.closed.classes.contains(&101));
        drop(complete);
        assert_eq!(budget.used(), 0);
    }
}

fn abstract_fixture() -> (Terms, crate::graph::Graph, Closed) {
    let store =
        sparkles_core::store::Store::in_memory(sparkles_core::store::StoreOptions::default());
    let terms = Terms::new(store.snapshot());
    let graph = crate::graph::Graph::with_capacity(0);
    let closed = Closed {
        preds: FxHashSet::default(),
        classes: FxHashSet::default(),
        rdf_type: 1,
    };
    (terms, graph, closed)
}

fn declaration_rule() -> CRule {
    CRule {
        name: "property declaration".into(),
        nvars: 3,
        atoms: vec![Atom {
            s: Slot::Var(0),
            p: Slot::Var(1),
            o: Slot::Var(2),
        }],
        builtins: vec![],
        head: vec![CHead::Triple(
            Slot::Var(1),
            Slot::Const(1),
            Slot::Const(100),
        )],
    }
}

#[test]
fn schema_completeness_abstract_proves_covered_declarations() {
    let (terms, mut graph, mut closed) = abstract_fixture();
    graph.add_batch([[9, 10, 11], [10, 1, 100], [1, 1, 100]]);
    let rules = vec![declaration_rule()];
    let vocab = Vocab {
        schema: [50].into_iter().collect(),
        meta: [100].into_iter().collect(),
    };
    let budget = Budget::unlimited();
    refine_schema(
        &rules,
        &vocab,
        &terms,
        &graph,
        &mut closed,
        &budget,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(closed.preds, [50].into_iter().collect());
    assert_eq!(closed.classes, [100].into_iter().collect());
    assert_eq!(budget.used(), 0);
    let new = rule(Slot::Const(20), Slot::Var(1), vec![(10, Slot::Var(1))]);
    refine_schema(
        &[declaration_rule(), new],
        &vocab,
        &terms,
        &graph,
        &mut closed,
        &budget,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(closed.classes.is_empty());
    assert_eq!(closed.preds, [50].into_iter().collect());
}

#[test]
fn schema_completeness_abstract_keeps_unknown_and_equality_consequences_open() {
    let (terms, mut graph, mut closed) = abstract_fixture();
    graph.add([9, 10, 11]);
    let rules = vec![
        rule(Slot::Const(30), Slot::Var(1), vec![(10, Slot::Var(1))]),
        rule(Slot::Const(50), Slot::Var(1), vec![(30, Slot::Var(1))]),
    ];
    let budget = Budget::unlimited();
    refine_schema(
        &rules,
        &vocabulary(),
        &terms,
        &graph,
        &mut closed,
        &budget,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(!closed.preds.contains(&50));
    assert!(closed.preds.contains(&51));
    let rules = vec![rule(Slot::Var(1), Slot::Var(0), vec![(10, Slot::Var(1))])];
    refine_schema(
        &rules,
        &vocabulary(),
        &terms,
        &graph,
        &mut closed,
        &budget,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(closed.preds.is_empty());
    assert!(closed.classes.is_empty());
}

#[test]
fn schema_completeness_abstract_equal_uses_literal_values() {
    let (terms, graph, mut closed) = abstract_fixture();
    let integer = terms
        .id_for(&oxrdf::Term::Literal(oxrdf::Literal::new_typed_literal(
            "1",
            oxrdf::vocab::xsd::INTEGER,
        )))
        .unwrap();
    let decimal = terms
        .id_for(&oxrdf::Term::Literal(oxrdf::Literal::new_typed_literal(
            "1.0",
            oxrdf::vocab::xsd::DECIMAL,
        )))
        .unwrap();
    assert_ne!(integer, decimal);
    assert!(crate::builtins::same_value(&terms, integer, decimal));
    let mut producer = rule(Slot::Const(50), Slot::Const(21), vec![]);
    producer.builtins.push(CBuiltin {
        origin: 0,
        kind: BuiltinKind::Equal,
        args: vec![Slot::Const(integer), Slot::Const(decimal)],
        inputs: vec![],
        outputs: vec![],
        regex: None,
    });
    refine_schema(
        &[producer],
        &vocabulary(),
        &terms,
        &graph,
        &mut closed,
        &Budget::unlimited(),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(!closed.preds.contains(&50));
    assert!(closed.preds.contains(&51));
}

#[test]
fn schema_completeness_abstract_caps_cancel_and_memory_leave_no_partial_proof() {
    let (terms, mut graph, mut closed) = abstract_fixture();
    closed.preds.insert(50);
    // more distinct predicates than the abstraction's cap of facts
    graph.add_batch((1000..17_500).map(|p| [9, p, 11]));
    let budget = Budget::unlimited();
    refine_schema(
        &[],
        &vocabulary(),
        &terms,
        &graph,
        &mut closed,
        &budget,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(closed.preds, [50].into_iter().collect());
    assert!(closed.classes.is_empty());
    refine_schema(
        &[],
        &vocabulary(),
        &terms,
        &graph,
        &mut closed,
        &budget,
        &AtomicBool::new(true),
    )
    .unwrap();
    assert_eq!(closed.preds, [50].into_iter().collect());
    let small = Budget::new(Some(1));
    assert!(
        refine_schema(
            &[],
            &vocabulary(),
            &terms,
            &graph,
            &mut closed,
            &small,
            &AtomicBool::new(false)
        )
        .is_err()
    );
    assert_eq!(small.used(), 0);
    assert_eq!(budget.used(), 0);
}

#[test]
fn schema_completeness_keeps_unrelated_closed_relations() {
    let rules = vec![
        rule(Slot::Const(20), Slot::Var(1), vec![(10, Slot::Var(1))]),
        rule(Slot::Const(50), Slot::Var(1), vec![(20, Slot::Var(1))]),
        rule(Slot::Const(52), Slot::Var(1), vec![(50, Slot::Var(1))]),
        rule(Slot::Const(51), Slot::Var(1), vec![(11, Slot::Var(1))]),
        rule(Slot::Const(1), Slot::Const(100), vec![(20, Slot::Var(1))]),
        rule(Slot::Const(1), Slot::Const(101), vec![(11, Slot::Var(1))]),
    ];
    let budget = Budget::unlimited();
    let complete = complete_schema(
        &rules,
        &vocabulary(),
        1,
        30,
        &budget,
        &AtomicBool::new(false),
    )
    .unwrap()
    .unwrap();
    assert_eq!(complete.closed.preds, [30, 51].into_iter().collect());
    assert_eq!(complete.closed.classes, [101].into_iter().collect());
    assert!(budget.used() > 0);
    drop(complete);
    assert_eq!(budget.used(), 0);
}
#[test]
fn schema_completeness_propagates_equality_and_unknown_heads() {
    let mut rules = vec![
        rule(Slot::Const(30), Slot::Var(1), vec![(10, Slot::Var(1))]),
        rule(Slot::Const(50), Slot::Var(1), vec![(30, Slot::Var(1))]),
        rule(Slot::Const(51), Slot::Var(1), vec![(11, Slot::Var(1))]),
    ];
    let budget = Budget::unlimited();
    let complete = complete_schema(
        &rules,
        &vocabulary(),
        1,
        30,
        &budget,
        &AtomicBool::new(false),
    )
    .unwrap()
    .unwrap();
    assert_eq!(complete.closed.preds, [51, 52].into_iter().collect());
    drop(complete);
    rules.push(rule(
        Slot::Const(20),
        Slot::Var(1),
        vec![(10, Slot::Var(1))],
    ));
    rules.push(rule(Slot::Var(1), Slot::Var(0), vec![(20, Slot::Var(1))]));
    let complete = complete_schema(
        &rules,
        &vocabulary(),
        1,
        30,
        &budget,
        &AtomicBool::new(false),
    )
    .unwrap()
    .unwrap();
    assert!(complete.closed.preds.is_empty());
    assert!(complete.closed.classes.is_empty());
}
#[test]
fn schema_completeness_refuses_memory_and_observes_cancellation() {
    let rules = vec![rule(
        Slot::Const(50),
        Slot::Var(1),
        vec![(10, Slot::Var(1))],
    )];
    let budget = Budget::new(Some(1));
    assert!(
        complete_schema(
            &rules,
            &vocabulary(),
            1,
            30,
            &budget,
            &AtomicBool::new(false)
        )
        .is_err()
    );
    assert_eq!(budget.used(), 0);
    assert!(
        complete_schema(
            &rules,
            &vocabulary(),
            1,
            30,
            &budget,
            &AtomicBool::new(true)
        )
        .unwrap()
        .is_none()
    );
    assert_eq!(budget.used(), 0);
}

#[test]
fn compact_roots_charge_owned_maps_and_keep_internal_predicates_hidden() {
    let store = sparkles_core::store::Store::in_memory(Default::default());
    let terms = Terms::new(store.snapshot());
    let budget = Budget::new(Some(64 << 20));
    terms.set_budget(&budget).unwrap();
    let root = Key::new(false, KeyP::Free, false);
    let program = compact_roots(&terms, &[root, root]).unwrap();
    assert!(program._compact_allocation.is_some());
    assert!(program.stages[0].rules.is_empty());
    assert_eq!(program.stages[0].keys().count(), 1);
    let predicate = program.stages[0].magic(&root).unwrap();
    assert!(program.magic_preds.contains(&predicate));
    let before_drop = budget.used();
    drop(program);
    assert!(budget.used() < before_drop);
    let _occupied = Held::try_new(&budget, budget.available()).unwrap();
    assert!(compact_roots(&terms, &[root]).is_err());
}

struct FlatStats;

impl ConeStats for FlatStats {
    fn predicate(&self, p: u64) -> (f64, f64, f64) {
        // predicate 9 has 1,000 facts over 100 subjects and 10 objects; predicate 11
        // has 50 facts, one per subject and object
        match p {
            9 => (1000.0, 100.0, 10.0),
            11 => (50.0, 50.0, 50.0),
            _ => (0.0, 0.0, 0.0),
        }
    }
    fn totals(&self) -> (f64, f64, f64) {
        (1050.0, 100.0, 2.0)
    }
}

/// The cone estimate multiplies each rule's body by the facts its atoms match per
/// binding, follows the atoms that rules give once per adornment, and shrinks with
/// bound positions (spec F17 §4.3).
#[test]
fn cone_estimates_follow_the_statistics_and_the_bound_positions() {
    // (?x 9 ?y) -> (?x 10 ?y); (?x 10 ?y) -> (?x 20 ?y); (?x 20 ?y), (?x 11 ?z) -> (?x 30 ?z)
    let mut join = rule(
        Slot::Const(30),
        Slot::Var(2),
        vec![(20, Slot::Var(1)), (11, Slot::Var(2))],
    );
    join.nvars = 3;
    let rules = vec![
        rule(Slot::Const(10), Slot::Var(1), vec![(9, Slot::Var(1))]),
        rule(Slot::Const(20), Slot::Var(1), vec![(10, Slot::Var(1))]),
        join,
    ];
    let free = (Slot::Var(0), Slot::Const(30), Slot::Var(2));
    let all = estimate_cone(&rules, free, [false; 3], &FlatStats);
    // 1,000 facts of 10, as many of 20, and the join of 20 with 11: 1,000 × 1
    assert!((3000.0..3100.0).contains(&all), "{all}");
    let bound = estimate_cone(&rules, free, [true, false, false], &FlatStats);
    // per subject: 10 facts of 9, so 10 of 10 and 20, and 10 × 1 of the join
    assert!((30.0..31.0).contains(&bound), "{bound}");
    assert!(bound < all);
    let none = estimate_cone(
        &rules,
        (Slot::Var(0), Slot::Const(99), Slot::Var(2)),
        [false; 3],
        &FlatStats,
    );
    assert_eq!(none, 0.0);
    // a recursive rule is counted once per adornment and the walk ends
    let recursive = vec![
        rule(Slot::Const(10), Slot::Var(1), vec![(9, Slot::Var(1))]),
        rule(Slot::Const(10), Slot::Var(1), vec![(10, Slot::Var(1))]),
    ];
    let r = estimate_cone(
        &recursive,
        (Slot::Var(0), Slot::Const(10), Slot::Var(1)),
        [false; 3],
        &FlatStats,
    );
    assert!(r.is_finite() && r >= 1000.0, "{r}");
}
