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

/// Differential oracle: runs the original two-pass `visit_visible_graph` collection
/// for `refine_schema` and returns `(critical, schema_seen, facts_set)`.
fn oracle_collect_abstract(
    rules: &[CRule],
    vocab: &Vocab,
    terms: &Terms,
    graph: &crate::graph::Graph,
    rdf_type: u64,
    facts_cap: usize,
) -> (FxHashSet<u64>, FxHashSet<Triple>, FxHashSet<AbstractFact>) {
    let full = crate::specialize::closed(vocab, rdf_type);
    let mut critical = FxHashSet::default();
    let mut schema_seen = FxHashSet::default();
    for r in rules {
        for a in &r.atoms {
            for s in [a.s, a.p, a.o] {
                if let Slot::Const(c) = s {
                    critical.insert(c);
                }
            }
        }
        for h in &r.head {
            let (s, p, o) = head_slots(h);
            for s in [s, p, o] {
                if let Slot::Const(c) = s {
                    critical.insert(c);
                }
            }
        }
    }
    let cancel = AtomicBool::new(false);
    let ok1 = collect_pass1_full_scan(
        graph,
        &full,
        terms,
        facts_cap,
        &cancel,
        &mut critical,
        &mut schema_seen,
    )
    .unwrap();
    assert!(ok1, "oracle pass 1 unexpectedly hit cap");
    let mut facts = Vec::new();
    let mut seen = FxHashSet::default();
    let ok2 = collect_pass2_full_scan(
        graph, rdf_type, facts_cap, &cancel, &critical, &mut facts, &mut seen,
    )
    .unwrap();
    assert!(ok2, "oracle pass 2 unexpectedly hit cap");
    (critical, schema_seen, seen)
}

/// Runs the indexed Pass 1 + Pass 2 directly (bypassing the small-graph heuristic)
/// and returns `(critical, schema_seen, facts_set, outcome)`.
fn indexed_collect_abstract(
    rules: &[CRule],
    vocab: &Vocab,
    terms: &Terms,
    graph: &crate::graph::Graph,
    rdf_type: u64,
    facts_cap: usize,
    max_probes: usize,
) -> (
    FxHashSet<u64>,
    FxHashSet<Triple>,
    FxHashSet<AbstractFact>,
    PassOutcome,
) {
    let full = crate::specialize::closed(vocab, rdf_type);
    let mut critical = FxHashSet::default();
    let mut schema_seen = FxHashSet::default();
    for r in rules {
        for a in &r.atoms {
            for s in [a.s, a.p, a.o] {
                if let Slot::Const(c) = s {
                    critical.insert(c);
                }
            }
        }
        for h in &r.head {
            let (s, p, o) = head_slots(h);
            for s in [s, p, o] {
                if let Slot::Const(c) = s {
                    critical.insert(c);
                }
            }
        }
    }
    let cancel = AtomicBool::new(false);
    let p1 = collect_pass1_indexed(
        graph,
        vocab,
        &full,
        terms,
        rdf_type,
        facts_cap,
        &cancel,
        &mut critical,
        &mut schema_seen,
    )
    .unwrap();
    assert_eq!(p1, PassOutcome::Complete, "indexed pass 1 did not complete");
    let mut facts = Vec::new();
    let mut seen = FxHashSet::default();
    let outcome = collect_pass2_indexed(
        graph, vocab, terms, rdf_type, facts_cap, max_probes, &cancel, &critical, &mut facts,
        &mut seen,
    )
    .unwrap();
    (critical, schema_seen, seen, outcome)
}

#[test]
fn refine_schema_indexed_matches_oracle_across_base_delta_hidden_lists_critical_and_derived() {
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap();

    // Base compacted data: schema, meta-classes, RDF lists, critical subject/object on
    // ordinary predicates, instance triples, and predicates/classes that will be deleted
    // in the delta.
    let nt = "\
<urn:Sub> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:Super> .\n\
<urn:DeletedSub> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:Super> .\n\
<urn:Sub> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://www.w3.org/2002/07/owl#Class> .\n\
<urn:L1> <http://www.w3.org/1999/02/22-rdf-syntax-ns#first> <urn:Elem1> .\n\
<urn:L1> <http://www.w3.org/1999/02/22-rdf-syntax-ns#rest> <urn:L2> .\n\
<urn:L2> <http://www.w3.org/1999/02/22-rdf-syntax-ns#first> <urn:Elem2> .\n\
<urn:L2> <http://www.w3.org/1999/02/22-rdf-syntax-ns#rest> <http://www.w3.org/1999/02/22-rdf-syntax-ns#nil> .\n\
<urn:i1> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:Sub> .\n\
<urn:i2> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:OnlyDeletedClass> .\n\
<urn:i1> <urn:ordP> <urn:i2> .\n\
<urn:i1> <urn:deletedPred> <urn:i2> .\n\
<urn:i1> <urn:hiddenPred> <urn:i2> .\n\
<urn:CritConst> <urn:ordWithCritSubj> <urn:i3> .\n\
<urn:i4> <urn:ordWithCritObj> <urn:CritConst> .\n\
<urn:CritConst> <urn:onlyCritPred> <urn:Sub> .\n\
<urn:i5> <urn:ordWithCritObj> <urn:i6> .\n\
";
    store
        .load(&[Source::from_bytes(
            nt.as_bytes().to_vec(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();

    // Delta mutations: delete a predicate completely, delete a class completely, delete a
    // schema triple, insert a brand-new predicate, a brand-new class, a new schema triple,
    // a new list link, and a new critical-object triple.
    {
        let mut txn = store.write();
        let mut labels = Default::default();
        let quad = |s: &str, p: &str, o: &str| {
            oxrdf::Quad::new(
                oxrdf::NamedNode::new_unchecked(s),
                oxrdf::NamedNode::new_unchecked(p),
                oxrdf::NamedNode::new_unchecked(o),
                oxrdf::GraphName::DefaultGraph,
            )
        };
        for q in [
            quad("urn:i1", "urn:deletedPred", "urn:i2"),
            quad(
                "urn:i2",
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
                "urn:OnlyDeletedClass",
            ),
            quad(
                "urn:DeletedSub",
                "http://www.w3.org/2000/01/rdf-schema#subClassOf",
                "urn:Super",
            ),
        ] {
            let enc = txn.encode_quad(&q, &mut labels).unwrap();
            txn.delete(enc).unwrap();
        }
        for q in [
            quad("urn:i7", "urn:deltaOnlyPred", "urn:i8"),
            quad(
                "urn:i7",
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
                "urn:DeltaOnlyClass",
            ),
            quad(
                "urn:DeltaSub",
                "http://www.w3.org/2000/01/rdf-schema#subClassOf",
                "urn:Super",
            ),
            quad(
                "urn:L3",
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#first",
                "urn:Elem3",
            ),
            quad("urn:i9", "urn:deltaCritObjPred", "urn:CritConst"),
        ] {
            let enc = txn.encode_quad(&q, &mut labels).unwrap();
            txn.insert(enc).unwrap();
        }
        txn.commit().unwrap();
    }

    let snap = store.snapshot();
    let id = |iri: &str| snap.lookup_iri(iri).unwrap().0;
    let rdf_type = id("http://www.w3.org/1999/02/22-rdf-syntax-ns#type");
    let sub_class_of = id("http://www.w3.org/2000/01/rdf-schema#subClassOf");
    let owl_class = id("http://www.w3.org/2002/07/owl#Class");
    let hidden_pred = id("urn:hiddenPred");
    let crit_const = id("urn:CritConst");
    let ord_p = id("urn:ordP");

    let terms = Terms::new(snap.clone());
    let base = Arc::new(crate::facts::Base::new(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap());
    let mut graph = crate::graph::Graph::with_base(base);

    // Hide one predicate.
    graph.set_hidden(Arc::new([hidden_pred].into_iter().collect()));

    // Add live derived rows AND a dead derived row that must be ignored.
    let derived_pred = id("urn:ordP");
    let live_derived = [id("urn:i9"), derived_pred, id("urn:DeltaSub")];
    let dead_derived = [id("urn:i9"), id("urn:deletedPred"), id("urn:i8")];
    graph.add_batch([live_derived, dead_derived]);
    assert!(graph.kill(&dead_derived).unwrap());

    let vocab = Vocab {
        schema: [sub_class_of].into_iter().collect(),
        meta: [owl_class].into_iter().collect(),
    };
    let rules = vec![
        CRule {
            name: "crit-const-rule".into(),
            nvars: 2,
            atoms: vec![Atom {
                s: Slot::Var(0),
                p: Slot::Const(ord_p),
                o: Slot::Const(crit_const),
            }],
            builtins: vec![],
            head: vec![CHead::Triple(
                Slot::Var(0),
                Slot::Const(sub_class_of),
                Slot::Var(1),
            )],
        },
        declaration_rule(),
    ];

    let (o_crit, o_schema, o_facts) =
        oracle_collect_abstract(&rules, &vocab, &terms, &graph, rdf_type, 1 << 14);
    let (i_crit, i_schema, i_facts, outcome) = indexed_collect_abstract(
        &rules,
        &vocab,
        &terms,
        &graph,
        rdf_type,
        1 << 14,
        MAX_INDEXED_PROBES,
    );
    assert_eq!(outcome, PassOutcome::Complete);
    assert_eq!(i_crit, o_crit);
    assert_eq!(i_schema, o_schema);
    assert_eq!(i_facts, o_facts);

    // Confirm deleted/hidden predicates and deleted classes are absent, while delta-only
    // ones are present.
    assert!(!i_facts.iter().any(|f| f[1] == Some(id("urn:deletedPred"))));
    assert!(!i_facts.iter().any(|f| f[1] == Some(hidden_pred)));
    assert!(
        !i_facts
            .iter()
            .any(|f| f[1] == Some(rdf_type) && f[2] == Some(id("urn:OnlyDeletedClass")))
    );
    assert!(
        i_facts
            .iter()
            .any(|f| f[1] == Some(id("urn:deltaOnlyPred")))
    );
    assert!(
        i_facts
            .iter()
            .any(|f| f[1] == Some(rdf_type) && f[2] == Some(id("urn:DeltaOnlyClass")))
    );
}

#[test]
fn refine_schema_indexed_matches_oracle_on_named_graph_subsets() {
    use sparkles_core::store::{Store, StoreOptions};

    let store = Store::in_memory(StoreOptions::default());
    {
        let mut txn = store.write();
        let mut labels = Default::default();
        let quad = |s: &str, p: &str, o: &str, g: Option<&str>| {
            oxrdf::Quad::new(
                oxrdf::NamedNode::new_unchecked(s),
                oxrdf::NamedNode::new_unchecked(p),
                oxrdf::NamedNode::new_unchecked(o),
                match g {
                    Some(iri) => oxrdf::GraphName::NamedNode(oxrdf::NamedNode::new_unchecked(iri)),
                    None => oxrdf::GraphName::DefaultGraph,
                },
            )
        };
        for q in [
            // Graph g1
            quad(
                "urn:C1",
                "http://www.w3.org/2000/01/rdf-schema#subClassOf",
                "urn:Base",
                Some("urn:g1"),
            ),
            quad(
                "urn:x1",
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
                "urn:C1",
                Some("urn:g1"),
            ),
            quad("urn:x1", "urn:p_g1", "urn:y1", Some("urn:g1")),
            quad("urn:x1", "urn:p_shared", "urn:C1", Some("urn:g1")),
            // Graph g2 (excluded in g1-only and g1+g3 views)
            quad(
                "urn:C2",
                "http://www.w3.org/2000/01/rdf-schema#subClassOf",
                "urn:Base",
                Some("urn:g2"),
            ),
            quad(
                "urn:x2",
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
                "urn:C2",
                Some("urn:g2"),
            ),
            quad("urn:x2", "urn:p_g2_only", "urn:y2", Some("urn:g2")),
            quad("urn:x2", "urn:p_g2_crit", "urn:C1", Some("urn:g2")),
            // Graph g3
            quad("urn:x1", "urn:p_shared", "urn:C1", Some("urn:g3")),
            quad("urn:x3", "urn:p_g3", "urn:y3", Some("urn:g3")),
            // Default graph
            quad("urn:d1", "urn:p_default", "urn:d2", None),
        ] {
            let enc = txn.encode_quad(&q, &mut labels).unwrap();
            txn.insert(enc).unwrap();
        }
        txn.commit().unwrap();
    }

    let snap = store.snapshot();
    let id = |iri: &str| snap.lookup_iri(iri).unwrap();
    let rdf_type = id("http://www.w3.org/1999/02/22-rdf-syntax-ns#type").0;
    let sub_class_of = id("http://www.w3.org/2000/01/rdf-schema#subClassOf").0;
    let terms = Terms::new(snap.clone());
    let vocab = Vocab {
        schema: [sub_class_of].into_iter().collect(),
        meta: FxHashSet::default(),
    };
    let rules = vec![declaration_rule()];

    for graphs in [
        vec![id("urn:g1")],
        vec![id("urn:g1"), id("urn:g3")],
        vec![Id::DEFAULT_GRAPH],
    ] {
        let base = Arc::new(crate::facts::Base::new(snap.clone(), &graphs).unwrap());
        let graph = crate::graph::Graph::with_base(base);
        let (o_crit, o_schema, o_facts) =
            oracle_collect_abstract(&rules, &vocab, &terms, &graph, rdf_type, 1 << 14);
        let (i_crit, i_schema, i_facts, outcome) = indexed_collect_abstract(
            &rules,
            &vocab,
            &terms,
            &graph,
            rdf_type,
            1 << 14,
            MAX_INDEXED_PROBES,
        );
        assert_eq!(outcome, PassOutcome::Complete);
        assert_eq!(i_crit, o_crit);
        assert_eq!(i_schema, o_schema);
        assert_eq!(i_facts, o_facts);
    }
}

#[test]
fn refine_schema_indexed_witness_cap_is_conservative_and_probe_cap_falls_back() {
    use sparkles_core::store::{Store, StoreOptions};

    let store = Store::in_memory(StoreOptions::default());
    {
        let mut txn = store.write();
        let mut labels = Default::default();
        let quad = |s: &str, p: &str, o: &str| {
            oxrdf::Quad::new(
                oxrdf::NamedNode::new_unchecked(s),
                oxrdf::NamedNode::new_unchecked(p),
                oxrdf::NamedNode::new_unchecked(o),
                oxrdf::GraphName::DefaultGraph,
            )
        };
        // > WITNESS_SCAN_LIMIT (64) triples of `urn:critOnlyPred` all having critical
        // object `urn:CritObj`, so Pass 2's witness check hits WITNESS_SCAN_LIMIT and
        // conservatively emits `[None, Some(urn:critOnlyPred), None]`.
        for i in 0..80u64 {
            let q = quad(&format!("urn:s{i}"), "urn:critOnlyPred", "urn:CritObj");
            let enc = txn.encode_quad(&q, &mut labels).unwrap();
            txn.insert(enc).unwrap();
        }
        // > WITNESS_SCAN_LIMIT (64) triples of `urn:lateWitnessPred` with critical object
        // `urn:CritObj`, followed by a non-critical witness after row 64.
        for i in 0..70u64 {
            let q = quad(
                &format!("urn:ls{i:03}"),
                "urn:lateWitnessPred",
                "urn:CritObj",
            );
            let enc = txn.encode_quad(&q, &mut labels).unwrap();
            txn.insert(enc).unwrap();
        }
        let late_q = quad("urn:z_late_subj", "urn:lateWitnessPred", "urn:z_late_obj");
        let enc = txn.encode_quad(&late_q, &mut labels).unwrap();
        txn.insert(enc).unwrap();
        // Plus a normal schema triple.
        let sq = quad(
            "urn:CritObj",
            "http://www.w3.org/2000/01/rdf-schema#subClassOf",
            "urn:Top",
        );
        let enc = txn.encode_quad(&sq, &mut labels).unwrap();
        txn.insert(enc).unwrap();
        txn.commit().unwrap();
    }

    let snap = store.snapshot();
    let id = |iri: &str| snap.lookup_iri(iri).unwrap().0;
    let terms = Terms::new(snap.clone());
    let rdf_type = terms
        .id_for(&oxrdf::Term::NamedNode(
            oxrdf::vocab::rdf::TYPE.into_owned(),
        ))
        .unwrap();
    let sub_class_of = id("http://www.w3.org/2000/01/rdf-schema#subClassOf");
    let crit_only_pred = id("urn:critOnlyPred");
    let late_witness_pred = id("urn:lateWitnessPred");
    let vocab = Vocab {
        schema: [sub_class_of].into_iter().collect(),
        meta: FxHashSet::default(),
    };
    let base = Arc::new(crate::facts::Base::new(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap());
    let graph = crate::graph::Graph::with_base(base);

    let (o_crit, o_schema, o_facts) =
        oracle_collect_abstract(&[], &vocab, &terms, &graph, rdf_type, 1 << 14);
    let (i_crit, i_schema, i_facts, outcome) = indexed_collect_abstract(
        &[],
        &vocab,
        &terms,
        &graph,
        rdf_type,
        1 << 14,
        MAX_INDEXED_PROBES,
    );
    assert_eq!(outcome, PassOutcome::Complete);
    assert_eq!(i_crit, o_crit);
    assert_eq!(i_schema, o_schema);
    // Soundness invariant: indexed facts MUST be a superset of oracle facts.
    assert!(
        o_facts.is_subset(&i_facts),
        "missing oracle facts: {:?}",
        o_facts.difference(&i_facts).collect::<Vec<_>>()
    );
    // Explicitly assert conservative wildcard emission on `urn:critOnlyPred` (which has
    // no non-critical witness in the oracle).
    assert!(!o_facts.contains(&[None, Some(crit_only_pred), None]));
    assert!(i_facts.contains(&[None, Some(crit_only_pred), None]));
    // Explicitly assert the late non-critical witness after row 64 is emitted by both.
    assert!(o_facts.contains(&[None, Some(late_witness_pred), None]));
    assert!(i_facts.contains(&[None, Some(late_witness_pred), None]));

    // Probe cap exceeded -> clean FallbackScan.
    let (_, _, _, fb_outcome) =
        indexed_collect_abstract(&[], &vocab, &terms, &graph, rdf_type, 1 << 14, 1);
    assert_eq!(fb_outcome, PassOutcome::FallbackScan);
}

#[test]
fn refine_schema_indexed_handles_local_ids_in_snapshot_overlay() {
    use sparkles_core::store::{Store, StoreOptions};

    let store = Store::in_memory(StoreOptions::default());
    {
        let mut txn = store.write();
        let mut labels = Default::default();
        let quad = |s: &str, p: &str, o: &str| {
            oxrdf::Quad::new(
                oxrdf::NamedNode::new_unchecked(s),
                oxrdf::NamedNode::new_unchecked(p),
                oxrdf::NamedNode::new_unchecked(o),
                oxrdf::GraphName::DefaultGraph,
            )
        };
        for q in [
            quad(
                "urn:list",
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#rest",
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#nil",
            ),
            quad("urn:s", "urn:p", "urn:o"),
            quad("urn:s", "urn:q", "urn:o"),
            quad(
                "urn:Sub",
                "http://www.w3.org/2000/01/rdf-schema#subClassOf",
                "urn:Super",
            ),
        ] {
            let enc = txn.encode_quad(&q, &mut labels).unwrap();
            txn.insert(enc).unwrap();
        }
        txn.commit().unwrap();
    }

    let base_snap = store.snapshot();
    let id = |iri: &str| base_snap.lookup_iri(iri).unwrap();
    let terms_base = Terms::new(base_snap.clone());
    let rdf_first = Id(terms_base.rdf_first);
    let local_val = Id::local(42);
    let overlay_quads = [
        [id("urn:list"), rdf_first, local_val, Id::DEFAULT_GRAPH],
        [id("urn:s"), id("urn:p"), local_val, Id::DEFAULT_GRAPH],
        [local_val, id("urn:q"), id("urn:o"), Id::DEFAULT_GRAPH],
    ];
    let snap = Arc::new(base_snap.with_overlay(&overlay_quads, false).unwrap());
    let terms = Terms::new(snap.clone());
    let rdf_type = terms
        .id_for(&oxrdf::Term::NamedNode(
            oxrdf::vocab::rdf::TYPE.into_owned(),
        ))
        .unwrap();
    let vocab = Vocab {
        schema: [id("http://www.w3.org/2000/01/rdf-schema#subClassOf").0]
            .into_iter()
            .collect(),
        meta: FxHashSet::default(),
    };
    let base = Arc::new(crate::facts::Base::new(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap());
    let graph = crate::graph::Graph::with_base(base);

    let (o_crit, o_schema, o_facts) =
        oracle_collect_abstract(&[], &vocab, &terms, &graph, rdf_type, 1 << 14);
    let (i_crit, i_schema, i_facts, outcome) = indexed_collect_abstract(
        &[],
        &vocab,
        &terms,
        &graph,
        rdf_type,
        1 << 14,
        MAX_INDEXED_PROBES,
    );
    assert_eq!(outcome, PassOutcome::Complete);
    assert!(i_crit.contains(&local_val.0));
    assert_eq!(i_crit, o_crit);
    assert_eq!(i_schema, o_schema);
    assert_eq!(i_facts, o_facts);
    assert!(i_facts.contains(&[None, Some(id("urn:p").0), Some(local_val.0)]));
    assert!(i_facts.contains(&[Some(local_val.0), Some(id("urn:q").0), None]));
}

#[test]
fn refine_schema_indexed_bounds_excluded_graph_raw_scans_and_honors_cancel() {
    use sparkles_core::store::{Store, StoreOptions};

    let store = Store::in_memory(StoreOptions::default());
    {
        let mut txn = store.write();
        let mut labels = Default::default();
        let quad = |s: &str, p: &str, o: &str, g: &str| {
            oxrdf::Quad::new(
                oxrdf::NamedNode::new_unchecked(s),
                oxrdf::NamedNode::new_unchecked(p),
                oxrdf::NamedNode::new_unchecked(o),
                oxrdf::GraphName::NamedNode(oxrdf::NamedNode::new_unchecked(g)),
            )
        };
        // Small target graphs g1 and g2 (5 triples each).
        for i in 0..5u64 {
            let q1 = quad(&format!("urn:gs{i}"), "urn:g1Pred", "urn:go", "urn:g1");
            let enc1 = txn.encode_quad(&q1, &mut labels).unwrap();
            txn.insert(enc1).unwrap();
            let q2 = quad(&format!("urn:gs{i}"), "urn:g2Pred", "urn:go", "urn:g2");
            let enc2 = txn.encode_quad(&q2, &mut labels).unwrap();
            txn.insert(enc2).unwrap();
        }
        // Large target graph g_large (5,000 triples > WITNESS_RAW_LIMIT = 4,096) so
        // `total_raw_limit` (5,000) exceeds `WITNESS_RAW_LIMIT` (4,096).
        for i in 0..5_000u64 {
            let q = quad(
                &format!("urn:ls{i}"),
                "urn:gLargePred",
                "urn:lo",
                "urn:g_large",
            );
            let enc = txn.encode_quad(&q, &mut labels).unwrap();
            txn.insert(enc).unwrap();
        }
        // Excluded graph with 6,000 triples on `urn:excludedOnlyPred`.
        for i in 0..6_000u64 {
            let q = quad(
                &format!("urn:ex{i}"),
                "urn:excludedOnlyPred",
                "urn:exo",
                "urn:g_excluded",
            );
            let enc = txn.encode_quad(&q, &mut labels).unwrap();
            txn.insert(enc).unwrap();
        }
        txn.commit().unwrap();
    }

    let snap = store.snapshot();
    let id = |iri: &str| snap.lookup_iri(iri).unwrap();
    let terms = Terms::new(snap.clone());
    let rdf_type = terms
        .id_for(&oxrdf::Term::NamedNode(
            oxrdf::vocab::rdf::TYPE.into_owned(),
        ))
        .unwrap();
    let vocab = Vocab {
        schema: FxHashSet::default(),
        meta: FxHashSet::default(),
    };
    let cancel = AtomicBool::new(false);

    // 1) Single-graph small subset hits total_raw_limit -> FallbackScan.
    let base_g1 = Arc::new(crate::facts::Base::new(snap.clone(), &[id("urn:g1")]).unwrap());
    let graph_g1 = crate::graph::Graph::with_base(base_g1);
    let mut facts = Vec::new();
    let mut seen = FxHashSet::default();
    let outcome = collect_pass2_indexed(
        &graph_g1,
        &vocab,
        &terms,
        rdf_type,
        1 << 14,
        MAX_INDEXED_PROBES,
        &cancel,
        &FxHashSet::default(),
        &mut facts,
        &mut seen,
    )
    .unwrap();
    assert_eq!(outcome, PassOutcome::FallbackScan);

    // 2) Multi-graph small subset [g1, g2] also hits total_raw_limit -> FallbackScan,
    // and per-graph GSPO full-scan fallback excludes g_excluded and g_large.
    let base_multi =
        Arc::new(crate::facts::Base::new(snap.clone(), &[id("urn:g1"), id("urn:g2")]).unwrap());
    let graph_multi = crate::graph::Graph::with_base(base_multi);
    let mut m_facts = Vec::new();
    let mut m_seen = FxHashSet::default();
    let m_outcome = collect_pass2_indexed(
        &graph_multi,
        &vocab,
        &terms,
        rdf_type,
        1 << 14,
        MAX_INDEXED_PROBES,
        &cancel,
        &FxHashSet::default(),
        &mut m_facts,
        &mut m_seen,
    )
    .unwrap();
    assert_eq!(m_outcome, PassOutcome::FallbackScan);
    m_facts.clear();
    m_seen.clear();
    assert!(
        collect_pass2_full_scan(
            &graph_multi,
            rdf_type,
            1 << 14,
            &cancel,
            &FxHashSet::default(),
            &mut m_facts,
            &mut m_seen,
        )
        .unwrap()
    );
    assert!(m_seen.contains(&[None, Some(id("urn:g1Pred").0), None]));
    assert!(m_seen.contains(&[None, Some(id("urn:g2Pred").0), None]));
    assert!(!m_seen.contains(&[None, Some(id("urn:excludedOnlyPred").0), None]));
    assert!(!m_seen.contains(&[None, Some(id("urn:gLargePred").0), None]));

    // 3) Per-witness raw-row cap (`WITNESS_RAW_LIMIT = 4096`) triggers BEFORE
    // `total_raw_limit` (5,000) on `g_large`: stops probing `urn:excludedOnlyPred` at
    // 4,096 raw rows and conservatively emits `[None, Some(excludedOnlyPred), None]`.
    let base_large = Arc::new(crate::facts::Base::new(snap.clone(), &[id("urn:g_large")]).unwrap());
    let graph_large = crate::graph::Graph::with_base(base_large);
    let mut l_facts = Vec::new();
    let mut l_seen = FxHashSet::default();
    let l_outcome = collect_pass2_indexed(
        &graph_large,
        &vocab,
        &terms,
        rdf_type,
        1 << 14,
        MAX_INDEXED_PROBES,
        &cancel,
        &FxHashSet::default(),
        &mut l_facts,
        &mut l_seen,
    )
    .unwrap();
    assert_eq!(l_outcome, PassOutcome::Complete);
    assert!(l_seen.contains(&[None, Some(id("urn:gLargePred").0), None]));
    assert!(l_seen.contains(&[None, Some(id("urn:excludedOnlyPred").0), None]));

    // 4) Cancellation aborts both indexed and GSPO full-scan paths cleanly.
    let cancelled = AtomicBool::new(true);
    let mut c_facts = Vec::new();
    let mut c_seen = FxHashSet::default();
    let c_outcome = collect_pass2_indexed(
        &graph_g1,
        &vocab,
        &terms,
        rdf_type,
        1 << 14,
        MAX_INDEXED_PROBES,
        &cancelled,
        &FxHashSet::default(),
        &mut c_facts,
        &mut c_seen,
    )
    .unwrap();
    assert_eq!(c_outcome, PassOutcome::Aborted);
    assert!(
        !collect_pass2_full_scan(
            &graph_multi,
            rdf_type,
            1 << 14,
            &cancelled,
            &FxHashSet::default(),
            &mut c_facts,
            &mut c_seen,
        )
        .unwrap()
    );
}

#[test]
fn refine_schema_keeps_schema_closed_under_individual_same_as_and_opens_on_predicate_or_class_same_as()
 {
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};

    let run = |ttl: &str| {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                format!(
                    "@prefix ex: <http://ex.org/> .
                     @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
                     @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
                     @prefix owl: <http://www.w3.org/2002/07/owl#> .
                     {ttl}"
                )
                .into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();
        let terms = Terms::new(snap.clone());
        let base = Arc::new(
            crate::facts::Base::new(snap.clone(), &[sparkles_core::id::Id::DEFAULT_GRAPH]).unwrap(),
        );
        let graph = crate::graph::Graph::with_base(base);
        let parsed =
            crate::profile_rules(&crate::Profile::OwlRl, &crate::Extras::default()).unwrap();
        let budget = Budget::new(None);
        let mut warnings = crate::WorkingWarnings::new(&budget);
        let compiled =
            crate::engine::frontend::compile(&parsed, &terms, &mut warnings, true).unwrap();
        let mut lowered = compiled.program.lower(&budget).unwrap();
        let mut held = crate::budget::Held::new(&budget);
        let (rules, _) =
            crate::explain::flat_rules(&compiled.program, &mut lowered, &mut held, &compiled.lines)
                .unwrap();
        let vocab = Vocab::of(&rules, &terms);
        let rdf_type = terms
            .id_for(&oxrdf::Term::NamedNode(
                oxrdf::vocab::rdf::TYPE.into_owned(),
            ))
            .unwrap();
        let same_as = terms
            .id_for(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                "http://www.w3.org/2002/07/owl#sameAs",
            )))
            .unwrap();
        let cancel = AtomicBool::new(false);
        let mut closed = complete_schema(&rules, &vocab, rdf_type, same_as, &budget, &cancel)
            .unwrap()
            .unwrap()
            .closed;
        refine_schema(
            &rules,
            &vocab,
            &terms,
            &graph,
            &mut closed,
            &budget,
            &cancel,
        )
        .unwrap();
        let id = |iri: &str| {
            terms
                .id_for(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                    iri,
                )))
                .unwrap()
        };
        (
            closed
                .preds
                .contains(&id("http://www.w3.org/2002/07/owl#propertyChainAxiom")),
            closed
                .classes
                .contains(&id("http://www.w3.org/2002/07/owl#FunctionalProperty")),
        )
    };

    // Ordinary individual equality cannot trigger `eq-rep-p` on predicates or equate classes
    // to OWL meta-classes, so schema predicates and meta-classes stay closed.
    assert_eq!(
        run("ex:a owl:sameAs ex:b . ex:a a ex:C . ex:a ex:p ex:b ."),
        (true, true)
    );
    // Equating an active predicate to `owl:propertyChainAxiom` (even transitively through an
    // ordinary term `ex:mid`) must leave `owl:propertyChainAxiom` open.
    assert!(
        !run(
            "ex:a ex:p ex:b . ex:p owl:sameAs ex:mid . ex:mid owl:sameAs owl:propertyChainAxiom ."
        )
        .0
    );
    // Equating an asserted class to `owl:FunctionalProperty` must leave it open.
    assert_eq!(
        run("ex:a a ex:C . ex:C owl:sameAs owl:FunctionalProperty ."),
        (true, false)
    );
    // Equating a list cell derives new `rdf:first`/`rdf:rest` facts, keeping schema open so
    // list-reading rules do not freeze incomplete lists during specialization.
    assert_eq!(
        run("ex:c owl:sameAs ex:l . ex:l rdf:first ex:x ; rdf:rest rdf:nil ."),
        (false, false)
    );
}
