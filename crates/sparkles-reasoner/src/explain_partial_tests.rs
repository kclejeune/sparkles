use super::*;

#[test]
fn geometry_session_honors_a_preexisting_cancellation() {
    let store = sparkles_core::store::Store::in_memory(Default::default());
    let extras = Extras {
        geo_default_geometry: true,
        ..Default::default()
    };
    let reasoner = QueryReasoner::new(Profile::Rdfs, &extras, crate::Inputs::default()).unwrap();
    let input = DemandInput {
        reasoner: &reasoner,
        snap: store.snapshot(),
        readable: None,
    };
    let opts = ExplainOptions {
        cancel: Some(Arc::new(AtomicBool::new(true))),
        ..Default::default()
    };
    let error = demand_session(&input, &opts, true)
        .err()
        .expect("cancel before constructing all defaults");
    assert!(
        error.chain().any(|e| matches!(
            e.downcast_ref::<sparkles_core::Error>(),
            Some(sparkles_core::Error::Cancelled)
        )),
        "{error:#}"
    );
}

#[test]
fn default_geometry_controls_interrupt_both_scans_and_output() {
    use sparkles_core::io::{RdfFormat, Source};
    let store = sparkles_core::store::Store::in_memory(Default::default());
    store
        .load(&[Source::from_bytes(
            br#"@prefix geo: <http://www.opengis.net/ont/geosparql#> .
            <urn:a> geo:hasGeometry <urn:g> . <urn:b> geo:hasGeometry <urn:g> .
            <urn:a> geo:hasDefaultGeometry <urn:g> ."#
                .to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let reasoner =
        QueryReasoner::new(Profile::Rdfs, &Extras::default(), crate::Inputs::default()).unwrap();
    let input = DemandInput {
        reasoner: &reasoner,
        snap: store.snapshot(),
        readable: None,
    };
    let mut session = demand_session(&input, &ExplainOptions::default(), true).unwrap();
    let base = session.graph_mut().unwrap().base_arc().unwrap();
    // Entry, two hasGeometry rows, one explicit-default row, two count rows,
    // and two output rows are deterministic regardless of hash iteration order.
    for stop_at in [2, 4, 7] {
        let mut calls = 0;
        let error = crate::default_geometries_controlled(
            &base,
            session.terms(),
            &Budget::unlimited(),
            || {
                calls += 1;
                if calls == stop_at {
                    Err(sparkles_core::Error::Cancelled.into())
                } else {
                    Ok(())
                }
            },
        )
        .expect_err("control interrupts geometry construction");
        assert_eq!(calls, stop_at);
        assert!(
            error
                .downcast_ref::<sparkles_core::Error>()
                .is_some_and(|e| matches!(e, sparkles_core::Error::Cancelled))
        );
    }
}

#[test]
fn proof_triple_admits_the_second_literal_while_the_first_is_live() {
    let store = sparkles_core::store::Store::in_memory(Default::default());
    let mut tx = store.write();
    let literal = tx
        .intern(&oxrdf::Literal::new_simple_literal("z".repeat(65_536)).into())
        .unwrap();
    let predicate = tx
        .intern(&oxrdf::NamedNode::new_unchecked("urn:p").into())
        .unwrap();
    tx.insert([predicate, predicate, literal, Id::DEFAULT_GRAPH])
        .unwrap();
    tx.commit().unwrap();
    assert_eq!(literal.tag(), Tag::Delta);
    let snap = store.snapshot();
    let terms = Terms::new(snap.clone());
    let rs = RuleSet {
        rules: &[],
        infos: &[],
        sources: &[],
        geo: None,
        relations: None,
    };
    let mut graph = Graph::with_capacity(0);
    let plans = Plans::new(&mut graph, &[]).unwrap();
    const LIMIT: usize = 96 * 1024;
    let budget = Budget::new(Some(LIMIT));
    let search = Search {
        snap: &snap,
        g: &graph,
        terms: &terms,
        rs: &rs,
        plans: &plans,
        inputs: &[],
        extra: &FxHashSet::default(),
        budget: &budget,
        opts: &ExplainOptions::default(),
        rounds: &[],
        abort: AtomicBool::new(false),
        facts: vec![[literal.0, predicate.0, literal.0]],
        index: FxHashMap::default(),
        leaf: Vec::new(),
        by_head: Vec::new(),
        insts: Vec::new(),
        premises: Vec::new(),
        binds: Vec::new(),
        visited: 0,
        depth: Vec::new(),
        via: Vec::new(),
        settlement: Settlement::new(&budget),
        held: Held::new(&budget),
        steps: Cell::new(0),
        full_schedule: None,
        _full_schedule_allocation: None,
    };
    let mut builder = Builder {
        s: &search,
        memory: Held::new(&budget),
        max_depth: 1,
        ids: FxHashMap::default(),
        next: 0,
    };
    let (result, peak) = crate::alloc_probe::peak_of(|| builder.triple(0));
    assert!(
        peak <= LIMIT,
        "proof allocated both 64 KiB literals before refusing (peak={peak})"
    );
    assert!(BudgetFailure::from_anyhow(&result.unwrap_err()).is_some());
    drop(builder);
    assert_eq!(budget.used(), 0);

    let mut builder = Builder {
        s: &search,
        memory: Held::new(&budget),
        max_depth: 1,
        ids: FxHashMap::default(),
        next: 0,
    };
    let (result, peak) = crate::alloc_probe::peak_of(|| {
        builder.builtin_call("", "print", &[&[Slot::Const(literal.0)]], ", ", &[])
    });
    assert!(
        peak <= LIMIT,
        "builtin allocated both the 64 KiB term and call before refusing (peak={peak})"
    );
    assert!(BudgetFailure::from_anyhow(&result.unwrap_err()).is_some());
}

#[test]
fn proof_leaf_classification_keeps_large_delta_object_within_budget() {
    let store = sparkles_core::store::Store::in_memory(Default::default());
    let mut tx = store.write();
    let subject = tx
        .intern(&oxrdf::NamedNode::new_unchecked("urn:s").into())
        .unwrap();
    let predicate = tx
        .intern(&oxrdf::NamedNode::new_unchecked("urn:p").into())
        .unwrap();
    let value = "z".repeat(65_536);
    let literal = tx
        .intern(&oxrdf::Literal::new_simple_literal(value.clone()).into())
        .unwrap();
    tx.insert([subject, predicate, literal, Id::DEFAULT_GRAPH])
        .unwrap();
    tx.commit().unwrap();
    assert_eq!(literal.tag(), Tag::Delta);
    let snap = store.snapshot();
    let terms = Terms::new(snap.clone());
    let rs = RuleSet {
        rules: &[],
        infos: &[],
        sources: &[],
        geo: None,
        relations: None,
    };
    let mut graph = Graph::with_capacity(0);
    let plans = Plans::new(&mut graph, &[]).unwrap();
    const LIMIT: usize = 96 * 1024;
    let budget = Budget::new(Some(LIMIT));
    let search = Search {
        snap: &snap,
        g: &graph,
        terms: &terms,
        rs: &rs,
        plans: &plans,
        inputs: &[Id::DEFAULT_GRAPH],
        extra: &FxHashSet::default(),
        budget: &budget,
        opts: &ExplainOptions::default(),
        rounds: &[],
        abort: AtomicBool::new(false),
        facts: vec![[subject.0, predicate.0, literal.0]],
        index: FxHashMap::default(),
        leaf: vec![Some(Leaf::Graph(Id::DEFAULT_GRAPH))],
        by_head: vec![Vec::new()],
        insts: Vec::new(),
        premises: Vec::new(),
        binds: Vec::new(),
        visited: 0,
        depth: vec![0],
        via: vec![NONE],
        settlement: Settlement::new(&budget),
        held: Held::new(&budget),
        steps: Cell::new(0),
        full_schedule: None,
        _full_schedule_allocation: None,
    };
    let mut builder = Builder {
        s: &search,
        memory: Held::new(&budget),
        max_depth: 1,
        ids: FxHashMap::default(),
        next: 0,
    };
    let (result, peak) = crate::alloc_probe::peak_of(|| builder.node(0, 0, None));
    let proof = result.expect("valid leaf with one 64 KiB delta literal fits in 96 KiB");
    assert!(
        peak <= LIMIT,
        "leaf classification copied the 64 KiB delta key while its literal was live (peak={peak})"
    );
    assert!(!proof.generalized);
    assert_eq!(proof.kind, DerivationKind::Asserted);
    assert_eq!(
        proof.triple[2],
        Term::Literal(oxrdf::Literal::new_simple_literal(value))
    );
    drop(proof);
    drop(builder);
    assert_eq!(budget.used(), 0);
}

#[test]
fn explanation_root_lookup_bounds_fsst_probes_and_polls_controls() {
    use sparkles_core::{
        builder::{BuildOptions, VocabCodec},
        io::{RdfFormat, Source},
        store::{Store, StoreOptions},
    };

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        &dir.path().join("db"),
        StoreOptions {
            build: BuildOptions {
                vocab_codec: Some(VocabCodec::Fsst),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    let long = "z".repeat(65_536);
    let mut data = format!(r#"@prefix ex: <http://ex.org/> . ex:s ex:p "a", "{long}""#);
    for i in 2..sparkles_core::vocab::FC_BLOCK {
        data.push_str(&format!(r#", "~filler{i}""#));
    }
    data.push_str(" .");
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    store.compact().unwrap();
    let snap = store.snapshot();
    assert!(snap.generation.vocab.is_fsst());
    assert_eq!(
        snap.generation.vocab.find(&sparkles_core::id::term_key(
            &oxrdf::Literal::new_simple_literal(&long).into()
        )),
        Ok(1)
    );

    let ex = |local: &str| {
        Term::NamedNode(oxrdf::NamedNode::new(format!("http://ex.org/{local}")).unwrap())
    };
    let lit = |s: &str| Term::Literal(oxrdf::Literal::new_simple_literal(s));
    // Use "0fresh" (sorts before uncompressed entry 0 "a") so compiling the rule
    // itself does not scan entry 1; only the tested root lookups do.
    let profile = Profile::Rules(
        "@prefix ex: <http://ex.org/> . \
             [derive: (?x ex:p ?y) -> (?x ex:q ?y)] \
             [fresh: (?x ex:p \"a\") -> (?x ex:derived \"0fresh\")]"
            .into(),
    );
    let extras = Extras::default();

    // Measure the budget used by materialized setup before root lookup, then leave 8 KiB.
    let setup_budget = Budget::unlimited();
    let base = Arc::new(Base::new(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap());
    let mut g = Graph::with_base(base);
    g.set_budget(&setup_budget).unwrap();
    let setup_terms = Terms::new_in(snap.clone(), &setup_budget).unwrap();
    let mut warnings = WorkingWarnings::new(&setup_budget);
    let parsed = crate::profile_rules(&profile, &extras).unwrap();
    let _compiled = engine::compile_info(&parsed, &setup_terms, &mut warnings, false).unwrap();
    let mat_limit = setup_budget.used() + 8192;

    let mat_input = ExplainInput {
        snap: snap.clone(),
        profile: &profile,
        extras: &extras,
        inputs: &[Id::DEFAULT_GRAPH],
        inferred: None,
    };
    // Entry 0 ("a") is uncompressed; measure baseline peak without scanning entry 1.
    let (_, mat_baseline) = crate::alloc_probe::peak_of(|| {
        explain(
            &mat_input,
            &[ex("s"), ex("p"), lit("a")],
            &ExplainOptions::default(),
        )
        .unwrap()
    });
    let mat_opts = ExplainOptions {
        max_memory: Some(mat_limit),
        ..Default::default()
    };
    // 1. Materialized strict reasoner route on absent short literal "b".
    let (res, peak) = crate::alloc_probe::peak_of(|| {
        explain(&mat_input, &[ex("s"), ex("p"), lit("b")], &mat_opts)
    });
    assert!(
        peak < mat_baseline + 16_384,
        "materialized root miss allocated 64 KiB FSST suffix (peak={peak}, baseline={mat_baseline})"
    );
    res.unwrap();
    // 2. Materialized strict reasoner route on present short filler sorting after 64 KiB literal.
    let (res, peak) = crate::alloc_probe::peak_of(|| {
        explain(&mat_input, &[ex("s"), ex("p"), lit("~filler2")], &mat_opts)
    });
    assert!(
        peak < mat_baseline + 16_384,
        "materialized root hit allocated 64 KiB FSST suffix (peak={peak}, baseline={mat_baseline})"
    );
    res.unwrap();

    // 3. A predicate without rules isolates demand and why-not root lookup
    // with 8 KiB left after session setup.
    let reasoner = QueryReasoner::new(profile.clone(), &extras, crate::Inputs::default()).unwrap();
    let demand_input = DemandInput {
        reasoner: &reasoner,
        snap: snap.clone(),
        readable: None,
    };
    let probe_session = demand_session(&demand_input, &ExplainOptions::default(), true).unwrap();
    let demand_limit = probe_session.budget().used() + 8192;
    drop(probe_session);
    let (_, demand_baseline) = crate::alloc_probe::peak_of(|| {
        explain_demand(
            &demand_input,
            &[ex("s"), ex("absent"), lit("a")],
            &ExplainOptions::default(),
        )
        .unwrap()
    });
    let demand_opts = ExplainOptions {
        max_memory: Some(demand_limit),
        ..Default::default()
    };
    let (res, peak) = crate::alloc_probe::peak_of(|| {
        explain_demand(
            &demand_input,
            &[ex("s"), ex("absent"), lit("b")],
            &demand_opts,
        )
    });
    assert!(
        peak < demand_baseline + 16_384,
        "demand root miss allocated 64 KiB FSST suffix (peak={peak}, baseline={demand_baseline})"
    );
    assert!(matches!(res.unwrap(), Explained::NotFound));
    let (res, peak) = crate::alloc_probe::peak_of(|| {
        explain_demand(
            &demand_input,
            &[ex("s"), ex("absent"), lit("~filler2")],
            &demand_opts,
        )
    });
    assert!(
        peak < demand_baseline + 16_384,
        "demand root hit allocated 64 KiB FSST suffix (peak={peak}, baseline={demand_baseline})"
    );
    assert!(matches!(res.unwrap(), Explained::NotFound));

    let whynot_opts = crate::whynot::WhyNotOptions {
        explain: demand_opts,
        ..Default::default()
    };
    let (res, peak) = crate::alloc_probe::peak_of(|| {
        crate::whynot::why_not(
            &demand_input,
            &[ex("s"), ex("absent"), lit("b")],
            &whynot_opts,
        )
    });
    assert!(
        peak < demand_baseline + 16_384,
        "why-not root miss allocated 64 KiB FSST suffix (peak={peak}, baseline={demand_baseline})"
    );
    res.unwrap();

    // Local-interning behavior on misses is preserved when budget allows.
    let found = explain_demand(
        &demand_input,
        &[ex("s"), ex("derived"), lit("0fresh")],
        &ExplainOptions::default(),
    )
    .unwrap();
    assert!(matches!(found, Explained::Found { .. }));
    let wn = crate::whynot::why_not(
        &demand_input,
        &[ex("s"), ex("q"), lit("b")],
        &crate::whynot::WhyNotOptions::default(),
    )
    .unwrap();
    assert!(!matches!(wn, crate::whynot::WhyNot::Entailed));

    // Leave 8 KiB for encoding and interning short probes. A 64 KiB probe
    // must still be refused before allocating its own key.
    let direct_probe = Budget::unlimited();
    let _direct_setup = Terms::new_in(snap.clone(), &direct_probe).unwrap();
    let direct_limit = direct_probe.used() + 8192;
    let direct_budget = Budget::new(Some(direct_limit));
    let direct_terms = Terms::new_in(snap.clone(), &direct_budget).unwrap();
    for term in [lit("b"), lit("~filler2")] {
        let (res, peak) =
            crate::alloc_probe::peak_of(|| direct_terms.try_id_for_controlled(&term, || Ok(())));
        assert!(
            peak <= 8192,
            "direct strict lookup for {term} allocated oversized FSST scratch (peak={peak})"
        );
        res.unwrap();
    }
    let long_term = lit(&long);
    let (refused, _, largest) = crate::alloc_probe::peak_and_largest_of(|| {
        direct_terms.try_id_for_controlled(&long_term, || Ok(()))
    });
    assert!(BudgetFailure::from_anyhow(&refused.unwrap_err()).is_some());
    assert!(largest <= 8192, "long probe allocated before admission");

    let mid_budget = Budget::unlimited();
    let mid_terms = Terms::new_in(snap.clone(), &mid_budget).unwrap();
    let polls = Cell::new(0usize);
    let (stopped, peak) = crate::alloc_probe::peak_of(|| {
        mid_terms.try_id_for_controlled(&lit("b"), || {
            let n = polls.get() + 1;
            polls.set(n);
            if n >= 8 {
                Err(anyhow::Error::new(sparkles_core::Error::Cancelled))
            } else {
                Ok(())
            }
        })
    });
    assert!(
        peak <= 8192,
        "mid-scan cancellation should stop before 64 KiB allocation (peak={peak})"
    );
    assert!(
        stopped
            .unwrap_err()
            .downcast_ref::<sparkles_core::Error>()
            .is_some_and(|e| matches!(e, sparkles_core::Error::Cancelled))
    );
    let expired_opts = ExplainOptions {
        deadline: Some(Instant::now() - std::time::Duration::from_secs(1)),
        ..Default::default()
    };
    assert!(
        explain(&mat_input, &[ex("s"), ex("p"), lit("b")], &expired_opts)
            .unwrap_err()
            .downcast_ref::<ExplainBudgetExceeded>()
            .is_some()
    );
    let cancel_opts = ExplainOptions {
        cancel: Some(Arc::new(AtomicBool::new(true))),
        ..Default::default()
    };
    assert!(
        explain(&mat_input, &[ex("s"), ex("p"), lit("b")], &cancel_opts)
            .unwrap_err()
            .downcast_ref::<sparkles_core::Error>()
            .is_some_and(|e| matches!(e, sparkles_core::Error::Cancelled))
    );
}

#[test]
fn explanation_rule_constant_lookup_bounds_fsst_probes_and_polls_controls() {
    use sparkles_core::{
        builder::{BuildOptions, VocabCodec},
        io::{RdfFormat, Source},
        store::{Store, StoreOptions},
    };

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        &dir.path().join("db"),
        StoreOptions {
            build: BuildOptions {
                vocab_codec: Some(VocabCodec::Fsst),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    let long = "z".repeat(65_536);
    let mut data = format!(r#"@prefix ex: <http://ex.org/> . ex:s ex:p "a", "{long}""#);
    for i in 2..sparkles_core::vocab::FC_BLOCK {
        data.push_str(&format!(r#", "~filler{i}""#));
    }
    data.push_str(" .");
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    store.compact().unwrap();
    let snap = store.snapshot();
    assert!(snap.generation.vocab.is_fsst());

    let ex = |local: &str| {
        Term::NamedNode(oxrdf::NamedNode::new(format!("http://ex.org/{local}")).unwrap())
    };
    let lit = |s: &str| Term::Literal(oxrdf::Literal::new_simple_literal(s));
    let extras = Extras::default();

    // Baseline rules use "a" (uncompressed entry 0) and "0fresh" (sorts before entry 0),
    // so baseline compilation never scans entry 1; target rules use "b", whose
    // three-byte literal probe shares the tag with "a" and reaches the 64 KiB entry 1.
    let jena_a = Profile::Rules(
        "@prefix ex: <http://ex.org/> . \
             [derive: (?x ex:p ?y) -> (?x ex:q ?y)] \
             [fresh: (?x ex:p \"a\") -> (?x ex:derived \"0fresh\")]"
            .into(),
    );
    let jena_b = Profile::Rules(
        "@prefix ex: <http://ex.org/> . \
             [derive: (?x ex:p ?y) -> (?x ex:q ?y)] \
             [fresh: (?x ex:p \"b\") -> (?x ex:derived \"0fresh\")]"
            .into(),
    );
    let prog_a = Profile::Rules(
        "@prefix ex: <http://ex.org/> . \
             [rel: (?x ex:p \"a\") -> r(?x)] \
             [out: r(?x) -> (?x ex:q \"a\")]"
            .into(),
    );
    let prog_b = Profile::Rules(
        "@prefix ex: <http://ex.org/> . \
             [rel: (?x ex:p \"b\") -> r(?x)] \
             [out: r(?x) -> (?x ex:q \"b\")]"
            .into(),
    );

    let setup_budget = Budget::unlimited();
    let base = Arc::new(Base::new(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap());
    let mut g = Graph::with_base(base);
    g.set_budget(&setup_budget).unwrap();
    let setup_terms = Terms::new_in(snap.clone(), &setup_budget).unwrap();
    let mut warnings = WorkingWarnings::new(&setup_budget);
    let parsed_a = crate::profile_rules(&jena_a, &extras).unwrap();
    let _compiled_a = engine::compile_info(&parsed_a, &setup_terms, &mut warnings, false).unwrap();
    let mat_limit = setup_budget.used() + 8192;

    let mat_a_input = ExplainInput {
        snap: snap.clone(),
        profile: &jena_a,
        extras: &extras,
        inputs: &[Id::DEFAULT_GRAPH],
        inferred: None,
    };
    let mat_b_input = ExplainInput {
        snap: snap.clone(),
        profile: &jena_b,
        extras: &extras,
        inputs: &[Id::DEFAULT_GRAPH],
        inferred: None,
    };
    let (_, mat_baseline) = crate::alloc_probe::peak_of(|| {
        explain(
            &mat_a_input,
            &[ex("s"), ex("p"), lit("a")],
            &ExplainOptions::default(),
        )
        .unwrap()
    });
    let mat_opts = ExplainOptions {
        max_memory: Some(mat_limit),
        ..Default::default()
    };
    for root_obj in [lit("b"), lit("a")] {
        let (res, peak, largest) = crate::alloc_probe::peak_and_largest_of(|| {
            explain(
                &mat_b_input,
                &[ex("s"), ex("p"), root_obj.clone()],
                &mat_opts,
            )
        });
        assert!(
            peak < mat_baseline + 16_384 && largest < 65_536,
            "materialized rule constant \"b\" with root {root_obj} allocated 64 KiB FSST suffix (peak={peak}, baseline={mat_baseline}, largest={largest})"
        );
        res.unwrap();
    }

    // Program rules (uses_program == true) in materialized program_search.
    let prog_a_input = ExplainInput {
        snap: snap.clone(),
        profile: &prog_a,
        extras: &extras,
        inputs: &[Id::DEFAULT_GRAPH],
        inferred: None,
    };
    let prog_b_input = ExplainInput {
        snap: snap.clone(),
        profile: &prog_b,
        extras: &extras,
        inputs: &[Id::DEFAULT_GRAPH],
        inferred: None,
    };
    let (_, prog_baseline) = crate::alloc_probe::peak_of(|| {
        explain(
            &prog_a_input,
            &[ex("s"), ex("p"), lit("a")],
            &ExplainOptions::default(),
        )
        .unwrap()
    });
    let prog_opts = ExplainOptions {
        max_memory: Some(mat_limit + 4096),
        ..Default::default()
    };
    for root_obj in [lit("b"), lit("a")] {
        let (res, peak, largest) = crate::alloc_probe::peak_and_largest_of(|| {
            explain(
                &prog_b_input,
                &[ex("s"), ex("p"), root_obj.clone()],
                &prog_opts,
            )
        });
        assert!(
            peak < prog_baseline + 16_384 && largest < 65_536,
            "program rule constant \"b\" with root {root_obj} allocated 64 KiB FSST suffix (peak={peak}, baseline={prog_baseline}, largest={largest})"
        );
        res.unwrap();
    }

    // Demand and why-not sessions compile rules before a root lookup whose
    // predicate has no applicable rules.
    let reasoner_a = QueryReasoner::new(jena_a.clone(), &extras, crate::Inputs::default()).unwrap();
    let demand_a_input = DemandInput {
        reasoner: &reasoner_a,
        snap: snap.clone(),
        readable: None,
    };
    let probe_session = demand_session(&demand_a_input, &ExplainOptions::default(), true).unwrap();
    let demand_limit = probe_session.budget().used() + 8192;
    drop(probe_session);
    let (_, demand_baseline) = crate::alloc_probe::peak_of(|| {
        explain_demand(
            &demand_a_input,
            &[ex("s"), ex("absent"), lit("a")],
            &ExplainOptions::default(),
        )
        .unwrap()
    });
    let reasoner_b = QueryReasoner::new(jena_b.clone(), &extras, crate::Inputs::default()).unwrap();
    let demand_b_input = DemandInput {
        reasoner: &reasoner_b,
        snap: snap.clone(),
        readable: None,
    };
    let demand_opts = ExplainOptions {
        max_memory: Some(demand_limit),
        ..Default::default()
    };
    for root_obj in [lit("b"), lit("a")] {
        let (res, peak, largest) = crate::alloc_probe::peak_and_largest_of(|| {
            explain_demand(
                &demand_b_input,
                &[ex("s"), ex("absent"), root_obj.clone()],
                &demand_opts,
            )
        });
        assert!(
            peak < demand_baseline + 16_384 && largest < 65_536,
            "demand rule constant \"b\" with root {root_obj} allocated 64 KiB FSST suffix (peak={peak}, baseline={demand_baseline}, largest={largest})"
        );
        res.unwrap();
    }

    let whynot_opts = crate::whynot::WhyNotOptions {
        explain: demand_opts.clone(),
        ..Default::default()
    };
    let (res, peak, largest) = crate::alloc_probe::peak_and_largest_of(|| {
        crate::whynot::why_not(
            &demand_b_input,
            &[ex("s"), ex("absent"), lit("b")],
            &whynot_opts,
        )
    });
    assert!(
        peak < demand_baseline + 16_384 && largest < 65_536,
        "why-not rule constant \"b\" allocated 64 KiB FSST suffix (peak={peak}, baseline={demand_baseline}, largest={largest})"
    );
    res.unwrap();

    // Demand program rules (uses_program == true) in Session::new -> program_rules.
    let reasoner_prog_a = QueryReasoner::new(prog_a, &extras, crate::Inputs::default()).unwrap();
    let demand_prog_a = DemandInput {
        reasoner: &reasoner_prog_a,
        snap: snap.clone(),
        readable: None,
    };
    let probe_prog = demand_session(&demand_prog_a, &ExplainOptions::default(), true).unwrap();
    let demand_prog_limit = probe_prog.budget().used() + 8192;
    drop(probe_prog);
    let (_, demand_prog_baseline) = crate::alloc_probe::peak_of(|| {
        explain_demand(
            &demand_prog_a,
            &[ex("s"), ex("absent"), lit("a")],
            &ExplainOptions::default(),
        )
        .unwrap()
    });
    let reasoner_prog_b =
        QueryReasoner::new(prog_b.clone(), &extras, crate::Inputs::default()).unwrap();
    let demand_prog_b = DemandInput {
        reasoner: &reasoner_prog_b,
        snap: snap.clone(),
        readable: None,
    };
    let demand_prog_opts = ExplainOptions {
        max_memory: Some(demand_prog_limit),
        ..Default::default()
    };
    let (res, peak, largest) = crate::alloc_probe::peak_and_largest_of(|| {
        explain_demand(
            &demand_prog_b,
            &[ex("s"), ex("absent"), lit("b")],
            &demand_prog_opts,
        )
    });
    assert!(
        peak < demand_prog_baseline + 16_384 && largest < 65_536,
        "demand program constant \"b\" allocated 64 KiB FSST suffix (peak={peak}, baseline={demand_prog_baseline}, largest={largest})"
    );
    res.unwrap();

    // A constant whose own key exceeds the remaining budget must still be
    // refused during compilation, before allocating the probe.
    let jena_long = Profile::Rules(format!(
        "@prefix ex: <http://ex.org/> . [long: (?x ex:p \"{long}\") -> (?x ex:q \"a\")]"
    ));
    let parsed_long = crate::profile_rules(&jena_long, &extras).unwrap();
    let tight_budget = Budget::new(Some(mat_limit));
    let tight_terms = Terms::new_in(snap.clone(), &tight_budget).unwrap();
    let mut tight_warnings = WorkingWarnings::new(&tight_budget);
    let (refused, _, largest) = crate::alloc_probe::peak_and_largest_of(|| {
        engine::compile_info_controlled(
            &parsed_long,
            &tight_terms,
            &mut tight_warnings,
            false,
            &mut || Ok(()),
        )
    });
    let err = refused.err().expect("long constant must exceed the budget");
    assert!(BudgetFailure::from_anyhow(&err).is_some(), "{err:#}");
    assert!(largest < 65_536, "long constant allocated before admission");

    // The explanation entry points still honor cancellation and expired deadlines.
    let cancel_opts = ExplainOptions {
        cancel: Some(Arc::new(AtomicBool::new(true))),
        ..Default::default()
    };
    let expired_opts = ExplainOptions {
        deadline: Some(Instant::now() - std::time::Duration::from_secs(1)),
        ..Default::default()
    };
    for (label, input, baseline) in [
        ("materialized", &mat_b_input, mat_baseline),
        ("program", &prog_b_input, prog_baseline),
    ] {
        let (res, peak) = crate::alloc_probe::peak_of(|| {
            explain(input, &[ex("s"), ex("p"), lit("a")], &cancel_opts)
        });
        assert!(
            peak < baseline + 16_384,
            "{label} cancel allocated 64 KiB FSST suffix (peak={peak}, baseline={baseline})"
        );
        assert!(
            res.unwrap_err()
                .downcast_ref::<sparkles_core::Error>()
                .is_some_and(|e| matches!(e, sparkles_core::Error::Cancelled))
        );

        let (res, peak) = crate::alloc_probe::peak_of(|| {
            explain(input, &[ex("s"), ex("p"), lit("a")], &expired_opts)
        });
        assert!(
            peak < baseline + 16_384,
            "{label} expired deadline allocated 64 KiB FSST suffix (peak={peak}, baseline={baseline})"
        );
        assert!(
            res.unwrap_err()
                .downcast_ref::<ExplainBudgetExceeded>()
                .is_some()
        );
    }

    // The Jena and program compilers also poll controls after compilation starts.
    let parsed_b = crate::profile_rules(&jena_b, &extras).unwrap();
    let parsed_prog_b = crate::profile_rules(&prog_b, &extras).unwrap();
    let mid_budget = Budget::unlimited();
    let mid_terms = Terms::new_in(snap.clone(), &mid_budget).unwrap();
    let mut mid_warnings = WorkingWarnings::new(&mid_budget);
    let polls = Cell::new(0usize);
    let (res, peak) = crate::alloc_probe::peak_of(|| {
        engine::compile_info_controlled(
            &parsed_b,
            &mid_terms,
            &mut mid_warnings,
            false,
            &mut || {
                let n = polls.get() + 1;
                polls.set(n);
                if n >= 16 {
                    Err(anyhow::Error::new(sparkles_core::Error::Cancelled))
                } else {
                    Ok(())
                }
            },
        )
    });
    assert!(
        peak <= 16_384,
        "mid-compile Jena cancellation allocated 64 KiB FSST suffix (peak={peak})"
    );
    assert!(
        res.err()
            .expect("mid-compile cancellation")
            .downcast_ref::<sparkles_core::Error>()
            .is_some_and(|e| matches!(e, sparkles_core::Error::Cancelled))
    );
    let polls = Cell::new(0usize);
    let (res, peak) = crate::alloc_probe::peak_of(|| {
        crate::engine::frontend::compile_controlled(
            &parsed_prog_b,
            &mid_terms,
            &mut mid_warnings,
            false,
            &mut || {
                let n = polls.get() + 1;
                polls.set(n);
                if n >= 16 {
                    Err(anyhow::Error::new(sparkles_core::Error::Cancelled))
                } else {
                    Ok(())
                }
            },
        )
    });
    assert!(
        peak <= 16_384,
        "mid-compile program cancellation allocated 64 KiB FSST suffix (peak={peak})"
    );
    assert!(
        res.err()
            .expect("mid-compile program cancellation")
            .downcast_ref::<sparkles_core::Error>()
            .is_some_and(|e| matches!(e, sparkles_core::Error::Cancelled))
    );

    // Controlled compilation preserves rule blank-node handling without interpreting
    // encoded response labels such as `spkrule_62` (hex for "b").
    let bnode_terms = Terms::new_in(snap.clone(), &Budget::unlimited()).unwrap();
    let plain_bnode = bnode_terms
        .try_id_for_rule_controlled(
            &Term::BlankNode(oxrdf::BlankNode::new_unchecked("b")),
            || Ok(()),
        )
        .unwrap();
    let encoded_like_bnode = bnode_terms
        .try_id_for_rule_controlled(
            &Term::BlankNode(oxrdf::BlankNode::new_unchecked("spkrule_62")),
            || Ok(()),
        )
        .unwrap();
    assert!(bnode_terms.is_rule_bnode(plain_bnode));
    assert!(bnode_terms.is_rule_bnode(encoded_like_bnode));
    assert_ne!(plain_bnode, encoded_like_bnode);
    // By contrast, general response-side lookup decodes `spkrule_62` back to `_:b`.
    let decoded_bnode = bnode_terms
        .try_id_for_controlled(
            &Term::BlankNode(oxrdf::BlankNode::new_unchecked("spkrule_62")),
            || Ok(()),
        )
        .unwrap();
    assert_eq!(decoded_bnode, plain_bnode);
}

#[test]
fn explanation_terms_init_avoids_fsst_literal_boundary_decode() {
    use sparkles_core::{
        builder::{BuildOptions, VocabCodec},
        io::{RdfFormat, Source},
        store::{Store, StoreOptions},
    };

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        &dir.path().join("db"),
        StoreOptions {
            build: BuildOptions {
                vocab_codec: Some(VocabCodec::Fsst),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    // Block 0 holds one short literal "a" at entry 0, immediately followed by a
    // compressible 64 KiB first IRI at entry 1 and short <http://b.org/...> fillers
    // filling the rest of block 0 so <http://ex.org/*> sits in block 1+.
    // Add enough <http://m.org/...> IRIs to cross vocabmerge::SAMPLE_EVERY (4096) so
    // the FSST IRI table (kind 1) is trained and compresses the 64 KiB IRI at entry 1.
    let long = "z".repeat(65_536);
    let mut data =
        format!(r#"@prefix ex: <http://ex.org/> . ex:s ex:p "a", <http://a.org/{long}>"#);
    for i in 2..sparkles_core::vocab::FC_BLOCK {
        data.push_str(&format!(", <http://b.org/f{i:02}>"));
    }
    let sample_z = "z".repeat(256);
    for i in 0..4112 {
        data.push_str(&format!(", <http://m.org/k{i:04}_{sample_z}>"));
    }
    data.push_str(" .");
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    store.compact().unwrap();
    let snap = store.snapshot();
    assert!(snap.generation.vocab.is_fsst());
    assert_eq!(snap.generation.vocab.first_triple(), 1);

    let ex = |local: &str| {
        Term::NamedNode(oxrdf::NamedNode::new(format!("http://ex.org/{local}")).unwrap())
    };
    let lit = |s: &str| Term::Literal(oxrdf::Literal::new_simple_literal(s));
    let extras = Extras::default();
    let jena = Profile::Rules(
        "@prefix ex: <http://ex.org/> . [derive: (?x ex:p ?y) -> (?x ex:q ?y)]".into(),
    );
    let prog = Profile::Rules(
        "@prefix ex: <http://ex.org/> . \
             [rel: (?x ex:p \"a\") -> r(?x)] \
             [out: r(?x) -> (?x ex:q \"a\")]"
            .into(),
    );

    let measure_fresh = |f: Box<dyn FnOnce() -> anyhow::Result<bool> + Send + '_>| {
        std::thread::scope(|scope| {
            scope
                .spawn(move || crate::alloc_probe::peak_and_largest_of(f))
                .join()
                .unwrap()
        })
    };

    let mat_jena_input = ExplainInput {
        snap: snap.clone(),
        profile: &jena,
        extras: &extras,
        inputs: &[Id::DEFAULT_GRAPH],
        inferred: None,
    };
    let (res, peak, largest) = measure_fresh(Box::new(|| {
        explain(
            &mat_jena_input,
            &[ex("s"), ex("p"), lit("a")],
            &ExplainOptions::default(),
        )
        .map(|_| true)
    }));
    assert!(res.is_ok(), "materialized Jena failed: {res:?}");
    assert!(
        largest < 65_536,
        "materialized Jena Terms init decoded 64 KiB boundary IRI (peak={peak}, largest={largest})"
    );

    let mat_prog_input = ExplainInput {
        snap: snap.clone(),
        profile: &prog,
        extras: &extras,
        inputs: &[Id::DEFAULT_GRAPH],
        inferred: None,
    };
    let (res, peak, largest) = measure_fresh(Box::new(|| {
        explain(
            &mat_prog_input,
            &[ex("s"), ex("p"), lit("a")],
            &ExplainOptions::default(),
        )
        .map(|_| true)
    }));
    assert!(res.is_ok(), "materialized program failed: {res:?}");
    assert!(
        largest < 65_536,
        "materialized program Terms init decoded 64 KiB boundary IRI (peak={peak}, largest={largest})"
    );

    let reasoner = QueryReasoner::new(jena, &extras, crate::Inputs::default()).unwrap();
    let demand_input = DemandInput {
        reasoner: &reasoner,
        snap: snap.clone(),
        readable: None,
    };
    let (res, peak, largest) = measure_fresh(Box::new(|| {
        explain_demand(
            &demand_input,
            &[ex("s"), ex("q"), lit("a")],
            &ExplainOptions::default(),
        )
        .map(|_| true)
    }));
    assert!(res.is_ok(), "demand explain failed: {res:?}");
    assert!(
        largest < 65_536,
        "demand Terms init decoded 64 KiB boundary IRI (peak={peak}, largest={largest})"
    );

    let (res, peak, largest) = measure_fresh(Box::new(|| {
        crate::whynot::why_not(
            &demand_input,
            &[ex("s"), ex("zabsent"), lit("a")],
            &crate::whynot::WhyNotOptions::default(),
        )
        .map(|_| true)
    }));
    assert!(res.is_ok(), "why-not failed: {res:?}");
    assert!(
        largest < 65_536,
        "why-not Terms init decoded 64 KiB boundary IRI (peak={peak}, largest={largest})"
    );
}

#[test]
fn explanation_imports_and_named_graph_admit_fsst_scratch() {
    use sparkles_core::{
        builder::{BuildOptions, VocabCodec},
        io::{RdfFormat, Source},
        store::{Store, StoreOptions},
    };

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        &dir.path().join("db"),
        StoreOptions {
            build: BuildOptions {
                vocab_codec: Some(VocabCodec::Fsst),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    let long = "z".repeat(65_536);
    let fc = sparkles_core::vocab::FC_BLOCK;
    // Zero literals so rank 0 is an IRI and the FSST IRI table trains directly.
    // Block 0: rdf:first/nil/rest/type + fillers so Terms::new_in_controlled succeeds
    //          without touching any 64 KiB block.
    // Block 1: owl:a, 64 KiB owl:b{long}, owl:imports + owl:j* fillers.
    // Block 2: short owl:r* fillers so owl:sameAs probes stay out of Block 1.
    // Block 3: x:a, 64 KiB x:b{long}, x:g (named input graph), x:imp (imported graph) + fillers.
    // Block 4+: z:* used by rules and target triple.
    let mut data = String::from(
        "@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .\n\
             @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
             @prefix x: <http://x.org/> .\n\
             @prefix z: <http://z.org/> .\n\
             {\n  z:s z:p z:o, rdf:first, rdf:nil, rdf:rest, rdf:type",
    );
    for i in 0..(fc - 4) {
        data.push_str(&format!(
            ", <http://www.w3.org/1999/02/22-rdf-syntax-ns#z{i:02}>"
        ));
    }
    data.push_str(&format!(", owl:a, <http://www.w3.org/2002/07/owl#b{long}>"));
    for i in 0..(fc - 3) {
        data.push_str(&format!(", <http://www.w3.org/2002/07/owl#j{i:02}>"));
    }
    for i in 0..fc {
        data.push_str(&format!(", <http://www.w3.org/2002/07/owl#r{i:02}>"));
    }
    data.push_str(&format!(", x:a, <http://x.org/b{long}>"));
    for i in 0..(fc - 4) {
        data.push_str(&format!(", <http://x.org/z{i:02}>"));
    }
    data.push_str(" .\n  z:s owl:imports x:imp .\n}\n");
    data.push_str("x:g { z:s z:p z:o . }\n");
    data.push_str("x:imp { z:s z:p z:o . }\n");
    store
        .load(&[Source::from_bytes(data.into_bytes(), RdfFormat::TriG, None)])
        .unwrap();
    store.compact().unwrap();
    let snap = store.snapshot();
    assert!(snap.generation.vocab.is_fsst());

    let z = |local: &str| {
        Term::NamedNode(oxrdf::NamedNode::new(format!("http://z.org/{local}")).unwrap())
    };
    let extras = Extras::default();
    let rules =
        Profile::Rules("@prefix z: <http://z.org/> . [derive: (?x z:p ?y) -> (?x z:q ?y)]".into());
    let named_inputs = crate::Inputs {
        data_graphs: vec![crate::inputs::GraphRef::Named("http://x.org/g".into())],
        imports: crate::inputs::ImportMode::None,
        ..Default::default()
    };
    let import_inputs = crate::Inputs {
        data_graphs: vec![crate::inputs::GraphRef::Default],
        imports: crate::inputs::ImportMode::Dataset,
        ..Default::default()
    };

    for (label, inputs) in [
        ("named-graph", named_inputs),
        ("owl-imports", import_inputs),
    ] {
        let reasoner = QueryReasoner::new(rules.clone(), &extras, inputs).unwrap();
        let input = DemandInput {
            reasoner: &reasoner,
            snap: snap.clone(),
            readable: None,
        };
        let opts = ExplainOptions {
            max_memory: Some(48 * 1024),
            ..Default::default()
        };
        let (res, peak, largest) = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    crate::alloc_probe::peak_and_largest_of(|| {
                        explain_demand(&input, &[z("s"), z("q"), z("o")], &opts)
                    })
                })
                .join()
                .unwrap()
        });
        assert!(
            largest < 65_536,
            "{label} demand decoded 64 KiB FSST suffix (peak={peak}, largest={largest})"
        );
        assert!(
            res.unwrap_err()
                .downcast_ref::<ExplainBudgetExceeded>()
                .is_some(),
            "{label} demand expected ExplainBudgetExceeded"
        );

        let wn_opts = crate::whynot::WhyNotOptions {
            explain: opts,
            ..Default::default()
        };
        let (res, peak, largest) = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    crate::alloc_probe::peak_and_largest_of(|| {
                        crate::whynot::why_not(&input, &[z("s"), z("q"), z("o")], &wn_opts)
                    })
                })
                .join()
                .unwrap()
        });
        assert!(
            largest < 65_536,
            "{label} why-not decoded 64 KiB FSST suffix (peak={peak}, largest={largest})"
        );
        assert!(
            res.unwrap_err()
                .downcast_ref::<ExplainBudgetExceeded>()
                .is_some(),
            "{label} why-not expected ExplainBudgetExceeded"
        );

        let cancel_opts = ExplainOptions {
            cancel: Some(Arc::new(AtomicBool::new(true))),
            ..Default::default()
        };
        let (res, peak, largest) = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    crate::alloc_probe::peak_and_largest_of(|| {
                        explain_demand(&input, &[z("s"), z("q"), z("o")], &cancel_opts)
                    })
                })
                .join()
                .unwrap()
        });
        assert!(
            largest < 65_536,
            "{label} cancel decoded 64 KiB FSST suffix (peak={peak}, largest={largest})"
        );
        assert!(
            res.unwrap_err()
                .downcast_ref::<sparkles_core::Error>()
                .is_some_and(|e| matches!(e, sparkles_core::Error::Cancelled)),
            "{label} expected Cancelled"
        );
    }

    // Empty readable input set: when access denies the sole configured default graph,
    // the session must skip the owl:imports vocabulary probe rather than triggering
    // the 64 KiB FSST block decode and refusing under the 48 KiB cap.
    let import_inputs = crate::Inputs {
        data_graphs: vec![crate::inputs::GraphRef::Default],
        imports: crate::inputs::ImportMode::Dataset,
        ..Default::default()
    };
    let reasoner = QueryReasoner::new(rules, &extras, import_inputs).unwrap();
    let denied = Arc::new(sparkles_core::access::GraphAccess::graphs(
        sparkles_core::access::Graphs::none(),
        sparkles_core::access::Graphs::none(),
    ));
    let denied_input = DemandInput {
        reasoner: &reasoner,
        snap: snap.clone(),
        readable: Some(denied),
    };
    let opts_48k = ExplainOptions {
        max_memory: Some(48 * 1024),
        ..Default::default()
    };
    let (session_res, peak, largest) = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                crate::alloc_probe::peak_and_largest_of(|| {
                    demand_session(&denied_input, &opts_48k, true).map(|_| ())
                })
            })
            .join()
            .unwrap()
    });
    assert!(
        largest < 65_536,
        "denied default graph session probed 64 KiB owl:imports FSST block (peak={peak}, largest={largest})"
    );
    assert!(
        session_res.is_ok(),
        "denied default graph session should succeed under 48 KiB cap without probing owl:imports, got {session_res:?}"
    );

    let opts_60k = ExplainOptions {
        max_memory: Some(60 * 1024),
        ..Default::default()
    };
    let (res, peak, largest) = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                crate::alloc_probe::peak_and_largest_of(|| {
                    explain_demand(&denied_input, &[z("s"), z("q"), z("o")], &opts_60k)
                })
            })
            .join()
            .unwrap()
    });
    assert!(
        largest < 65_536,
        "denied default graph demand probed 64 KiB owl:imports FSST block (peak={peak}, largest={largest})"
    );
    assert!(
        matches!(res, Ok(Explained::NotFound)),
        "denied default graph demand should return NotFound without probing owl:imports, got {res:?}"
    );

    let wn_opts = crate::whynot::WhyNotOptions {
        explain: opts_48k,
        ..Default::default()
    };
    let (res, peak, largest) = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                crate::alloc_probe::peak_and_largest_of(|| {
                    crate::whynot::why_not(
                        &denied_input,
                        &[z("s"), z("unrelated"), z("o")],
                        &wn_opts,
                    )
                })
            })
            .join()
            .unwrap()
    });
    assert!(
        largest < 65_536,
        "denied default graph why-not probed 64 KiB owl:imports FSST block (peak={peak}, largest={largest})"
    );
    assert!(
        matches!(res, Ok(crate::whynot::WhyNot::NotEntailed { .. })),
        "denied default graph why-not should return NotEntailed without probing owl:imports, got {res:?}"
    );
}

#[test]
fn demand_vocab_classification_avoids_delta_literal_copies() {
    let store = sparkles_core::store::Store::in_memory(Default::default());
    let long = "z".repeat(65_536);
    let update = format!(
        "INSERT DATA {{ <http://ex.org/other> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> \"{long}\" }}"
    );
    sparkles_core::sparql::update::update(&store, &update, &Default::default()).unwrap();
    let snap = store.snapshot();
    let long_term = Term::Literal(oxrdf::Literal::new_simple_literal(long.clone()));
    assert_eq!(
        snap.lookup_term(&long_term).unwrap().tag(),
        Tag::Delta,
        "fixture requires long literal in delta vocabulary"
    );

    let ex = |local: &str| {
        Term::NamedNode(oxrdf::NamedNode::new(format!("http://ex.org/{local}")).unwrap())
    };
    let extras = Extras::default();
    let base_rules = Profile::Rules(
        "@prefix ex: <http://ex.org/> . \
             @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> . \
             [r: (?x rdf:type \"a\") -> (?x ex:q ex:o)]"
            .into(),
    );
    let target_rules = Profile::Rules(format!(
        "@prefix ex: <http://ex.org/> . \
             @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> . \
             [r: (?x rdf:type \"{long}\") -> (?x ex:q ex:o)]"
    ));

    let base_reasoner = QueryReasoner::new(base_rules, &extras, crate::Inputs::default()).unwrap();
    let base_input = DemandInput {
        reasoner: &base_reasoner,
        snap: snap.clone(),
        readable: None,
    };
    let probe = demand_session(&base_input, &ExplainOptions::default(), true).unwrap();
    let base_used = probe.budget().used();
    drop(probe);

    // Cap fits the single 64 KiB encoded compilation probe plus session overhead,
    // while excluding two simultaneous 64 KiB owned copies (delta key + lexical String).
    let cap = base_used + 80 * 1024;
    assert!(cap < base_used + 2 * 65_536);

    let target_reasoner =
        QueryReasoner::new(target_rules, &extras, crate::Inputs::default()).unwrap();
    let target_input = DemandInput {
        reasoner: &target_reasoner,
        snap: snap.clone(),
        readable: None,
    };
    let opts = ExplainOptions {
        max_memory: Some(cap),
        ..Default::default()
    };

    // Direct derive_ids check after Session::new drops its compilation probe:
    // demand::Vocab::of must allocate zero 64 KiB copies of the delta literal.
    let mut session = demand_session(&target_input, &opts, true).unwrap();
    let target_ids = [
        session.terms().try_id_for(&ex("s")).unwrap(),
        session.terms().try_id_for(&ex("q")).unwrap(),
        session.terms().try_id_for(&ex("o")).unwrap(),
    ];
    let (res, peak, largest) = crate::alloc_probe::peak_and_largest_of(|| {
        session.derive_ids(&[[
            Some(target_ids[0]),
            Some(target_ids[1]),
            Some(target_ids[2]),
        ]])
    });
    assert!(res.is_ok(), "derive_ids failed: {res:?}");
    assert!(
        largest < 32_768 && peak < 65_536,
        "derive_ids copied delta literal during Vocab::of (peak={peak}, largest={largest})"
    );
    drop(session);

    let (res, peak, largest) = crate::alloc_probe::peak_and_largest_of(|| {
        explain_demand(&target_input, &[ex("s"), ex("q"), ex("o")], &opts)
    });
    assert!(res.is_ok(), "explain_demand failed: {res:?}");
    assert!(
        peak < base_used + 112 * 1024,
        "explain_demand spiked to two live copies of delta literal (peak={peak}, cap={cap}, largest={largest})"
    );

    let wn_opts = crate::whynot::WhyNotOptions {
        explain: opts,
        ..Default::default()
    };
    let (res, peak, largest) = crate::alloc_probe::peak_and_largest_of(|| {
        crate::whynot::why_not(
            &target_input,
            &[ex("s"), ex("unrelated"), ex("o")],
            &wn_opts,
        )
    });
    assert!(res.is_ok(), "why_not failed: {res:?}");
    assert!(
        peak < base_used + 112 * 1024,
        "why_not spiked to two live copies of delta literal (peak={peak}, cap={cap}, largest={largest})"
    );

    // Verify demand::Vocab::of_controlled polls live controls without copying delta keys.
    let parsed = crate::profile_rules(
        &Profile::Rules(format!(
            "@prefix ex: <http://ex.org/> . \
             @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> . \
             [r: (?x rdf:type \"{long}\") -> (?x ex:q ex:o)]"
        )),
        &extras,
    )
    .unwrap();
    let ctrl_budget = Budget::unlimited();
    let ctrl_terms = Terms::new_in(snap.clone(), &ctrl_budget).unwrap();
    let mut ctrl_warnings = WorkingWarnings::new(&ctrl_budget);
    let compiled = engine::compile_info(&parsed, &ctrl_terms, &mut ctrl_warnings, false).unwrap();
    let polls = Cell::new(0usize);
    let (cancelled, peak, largest) = crate::alloc_probe::peak_and_largest_of(|| {
        crate::demand::Vocab::of_controlled(compiled.rules(), &ctrl_terms, || {
            let n = polls.get() + 1;
            polls.set(n);
            if n >= 2 {
                Err(anyhow::Error::new(sparkles_core::Error::Cancelled))
            } else {
                Ok(())
            }
        })
    });
    assert!(
        largest < 16_384 && peak < 16_384,
        "Vocab::of_controlled allocated on delta literal before cancel (peak={peak}, largest={largest})"
    );
    assert!(
        cancelled
            .err()
            .expect("expected cancellation")
            .downcast_ref::<sparkles_core::Error>()
            .is_some_and(|e| matches!(e, sparkles_core::Error::Cancelled))
    );
}

#[test]
fn explanation_owl_imports_retains_decode_credit_across_long_delta_iris() {
    let ex = |local: &str| {
        Term::NamedNode(oxrdf::NamedNode::new(format!("http://ex.org/{local}")).unwrap())
    };
    let long = "z".repeat(65_536);
    let imp1 = format!("http://imp.org/one_{long}");
    let imp2 = format!("http://imp.org/two_{long}");
    let imp3 = format!("http://imp.org/three_{long}");
    let owl_imports = crate::inputs::OWL_IMPORTS;

    let extras = Extras::default();
    let rules = Profile::Rules(
        "@prefix ex: <http://ex.org/> . [derive: (?x ex:p ?y) -> (?x ex:q ?y)]".into(),
    );
    let inputs = crate::Inputs {
        data_graphs: vec![crate::inputs::GraphRef::Default],
        imports: crate::inputs::ImportMode::Dataset,
        ..Default::default()
    };
    let reasoner = QueryReasoner::new(rules, &extras, inputs).unwrap();

    // Baseline session memory without long owl:imports IRIs.
    let base_store = sparkles_core::store::Store::in_memory(Default::default());
    sparkles_core::sparql::update::update(
        &base_store,
        "INSERT DATA { <http://ex.org/s> <http://ex.org/p> <http://ex.org/o> }",
        &Default::default(),
    )
    .unwrap();
    let base_input = DemandInput {
        reasoner: &reasoner,
        snap: base_store.snapshot(),
        readable: None,
    };
    let probe = demand_session(&base_input, &ExplainOptions::default(), true).unwrap();
    let base_used = probe.budget().used();
    drop(probe);

    // Headroom fits one 64 KiB decoded import name, strictly below two simultaneous 64 KiB names.
    let cap = base_used + 96 * 1024;
    assert!(cap < base_used + 2 * 65_536);
    let opts = ExplainOptions {
        max_memory: Some(cap),
        ..Default::default()
    };

    // 1. Three distinct long delta owl:imports IRIs that do not resolve to graphs:
    //    credit must stay with each live decoded name and its retained warning so the
    //    cap refuses before accumulating multiple 64 KiB strings in memory.
    let unresolved_store = sparkles_core::store::Store::in_memory(Default::default());
    sparkles_core::sparql::update::update(
        &unresolved_store,
        &format!(
            "INSERT DATA {{ \
                    <http://ex.org/ont> <{owl_imports}> <{imp1}>, <{imp2}>, <{imp3}> . \
                    <http://ex.org/s> <http://ex.org/p> <http://ex.org/o> . \
                }}"
        ),
        &Default::default(),
    )
    .unwrap();
    let unresolved_snap = unresolved_store.snapshot();
    for iri in [&imp1, &imp2, &imp3] {
        assert_eq!(unresolved_snap.lookup_iri(iri).unwrap().tag(), Tag::Delta);
    }
    let unresolved_input = DemandInput {
        reasoner: &reasoner,
        snap: unresolved_snap,
        readable: None,
    };

    let (res, peak, largest) = crate::alloc_probe::peak_and_largest_of(|| {
        explain_demand(&unresolved_input, &[ex("s"), ex("q"), ex("o")], &opts)
    });
    assert!(
        res.unwrap_err()
            .downcast_ref::<ExplainBudgetExceeded>()
            .is_some(),
        "unresolved long delta imports expected ExplainBudgetExceeded"
    );
    assert!(
        peak < base_used + 112 * 1024,
        "unresolved long delta imports exceeded single-name headroom (peak={peak}, cap={cap}, largest={largest})"
    );

    let wn_opts = crate::whynot::WhyNotOptions {
        explain: opts.clone(),
        ..Default::default()
    };
    let (res, peak, largest) = crate::alloc_probe::peak_and_largest_of(|| {
        crate::whynot::why_not(&unresolved_input, &[ex("s"), ex("q"), ex("o")], &wn_opts)
    });
    assert!(
        res.unwrap_err()
            .downcast_ref::<ExplainBudgetExceeded>()
            .is_some(),
        "unresolved long delta imports why-not expected ExplainBudgetExceeded"
    );
    assert!(
        peak < base_used + 112 * 1024,
        "unresolved long delta imports why-not exceeded single-name headroom (peak={peak}, cap={cap}, largest={largest})"
    );

    // 2. Three distinct long delta owl:imports IRIs that DO resolve to existing graphs:
    //    processing each decoded name incrementally while holding its credit keeps peak
    //    within single-name headroom and derives the triple from the 3rd imported graph.
    let resolved_store = sparkles_core::store::Store::in_memory(Default::default());
    sparkles_core::sparql::update::update(
        &resolved_store,
        &format!(
            "INSERT DATA {{ \
                    <http://ex.org/ont> <{owl_imports}> <{imp1}>, <{imp2}>, <{imp3}> . \
                    GRAPH <{imp1}> {{ <http://ex.org/a1> <http://ex.org/r> <http://ex.org/b1> }} \
                    GRAPH <{imp2}> {{ <http://ex.org/a2> <http://ex.org/r> <http://ex.org/b2> }} \
                    GRAPH <{imp3}> {{ <http://ex.org/s> <http://ex.org/p> <http://ex.org/o> }} \
                }}"
        ),
        &Default::default(),
    )
    .unwrap();
    let resolved_input = DemandInput {
        reasoner: &reasoner,
        snap: resolved_store.snapshot(),
        readable: None,
    };
    let (res, peak, largest) = crate::alloc_probe::peak_and_largest_of(|| {
        explain_demand(&resolved_input, &[ex("s"), ex("q"), ex("o")], &opts)
    });
    assert!(
        matches!(res, Ok(Explained::Found { ref trees, .. }) if !trees.is_empty()),
        "resolved long delta imports should derive from 3rd graph, got {res:?}"
    );
    assert!(
        peak < base_used + 112 * 1024,
        "resolved long delta imports held multiple 64 KiB names live at once (peak={peak}, cap={cap}, largest={largest})"
    );
}

#[test]
fn demand_debug_trace_avoids_unchecked_predicate_decode() {
    struct DemandDebugSubscriber;
    impl tracing::Subscriber for DemandDebugSubscriber {
        fn enabled(&self, meta: &tracing::Metadata<'_>) -> bool {
            meta.target() == "sparkles_reasoner::demand" && *meta.level() <= tracing::Level::DEBUG
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, _: &tracing::Event<'_>) {}
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    let store = sparkles_core::store::Store::in_memory(Default::default());
    let long = "z".repeat(65_536);
    let long_p = format!("http://ex.org/p_{long}");
    sparkles_core::sparql::update::update(
        &store,
        &format!(
            "INSERT DATA {{ \
                    <http://ex.org/s> <http://ex.org/p> <http://ex.org/o> . \
                    <http://ex.org/a> <{long_p}> <http://ex.org/b> . \
                }}"
        ),
        &Default::default(),
    )
    .unwrap();
    let snap = store.snapshot();
    assert_eq!(snap.lookup_iri(&long_p).unwrap().tag(), Tag::Delta);

    let ex = |local: &str| {
        Term::NamedNode(oxrdf::NamedNode::new(format!("http://ex.org/{local}")).unwrap())
    };
    let extras = Extras::default();
    let rules = Profile::Rules(format!(
        "@prefix ex: <http://ex.org/> . \
             [r1: (?x ex:p ?y) -> (?x <{long_p}> ?y)] \
             [r2: (?x <{long_p}> ?y) -> (?x ex:q ?y)]"
    ));
    let reasoner = QueryReasoner::new(rules, &extras, crate::Inputs::default()).unwrap();
    let input = DemandInput {
        reasoner: &reasoner,
        snap,
        readable: None,
    };
    let mut session = demand_session(&input, &ExplainOptions::default(), true).unwrap();
    let target_ids = [
        session.terms().try_id_for(&ex("s")).unwrap(),
        session.terms().try_id_for(&ex("q")).unwrap(),
        session.terms().try_id_for(&ex("o")).unwrap(),
    ];

    let (res, peak, largest) = tracing::subscriber::with_default(DemandDebugSubscriber, || {
        tracing::callsite::rebuild_interest_cache();
        crate::alloc_probe::peak_and_largest_of(|| {
            session.derive_ids(&[[
                Some(target_ids[0]),
                Some(target_ids[1]),
                Some(target_ids[2]),
            ]])
        })
    });
    assert!(res.is_ok(), "derive_ids with debug tracing failed: {res:?}");
    assert!(
        largest < 32_768 && peak < 65_536,
        "demand debug trace decoded 64 KiB delta predicate (peak={peak}, largest={largest})"
    );
}

#[test]
fn proof_decode_admits_nested_triple_allocations() {
    let store = sparkles_core::store::Store::in_memory(Default::default());
    let mut term: Term = oxrdf::NamedNode::new_unchecked("urn:o").into();
    let subject = oxrdf::NamedNode::new_unchecked("urn:subject-0123");
    let predicate = oxrdf::NamedNode::new_unchecked("urn:predica-0123");
    for _ in 0..sparkles_core::nesting::MAX_TRIPLE_TERMS {
        term = Term::Triple(Box::new(oxrdf::Triple::new(
            subject.clone(),
            predicate.clone(),
            term,
        )));
    }
    let key = sparkles_core::id::term_key(&term);
    let limit = key.len() * 2;
    let decoded_bytes = term_bytes(&term);
    // Keep the cap well above `anyhow::Error` backtrace capture under `RUST_BACKTRACE=1`
    // while still far below the decoded nested `Term` size.
    assert!(
        limit >= 16_384 && limit < decoded_bytes,
        "nested triple limit ({limit}) must exceed error backtrace overhead and stay below decoded size ({decoded_bytes})"
    );
    let terms = Terms::new(store.snapshot());
    let id = terms.id_for(&term).unwrap();
    let budget = Budget::new(Some(limit));
    let (result, peak) = crate::alloc_probe::peak_of(|| terms.term_admitted(id, &budget));
    assert!(
        peak <= limit,
        "decoded a nested triple over budget (peak={peak}, limit={limit})"
    );
    assert!(BudgetFailure::from_anyhow(&result.unwrap_err()).is_some());
    assert_eq!(budget.used(), 0);
    let (decoded, held) = terms.term_admitted(id, &Budget::unlimited()).unwrap();
    assert_eq!(decoded.as_ref(), Some(&term));
    assert_eq!(held.bytes(), decoded_bytes);
}

#[test]
fn partial_tree_after_expansion_has_depth_entries_for_new_premises() {
    let store = sparkles_core::store::Store::in_memory(Default::default());
    let snap = store.snapshot();
    let budget = Budget::unlimited();
    let terms = Terms::new(snap.clone());
    terms.set_budget(&budget).unwrap();
    let named = |local: &str| {
        Term::NamedNode(oxrdf::NamedNode::new(format!("http://ex.org/{local}")).unwrap())
    };
    let root = [
        terms.id_for(&named("a")).unwrap(),
        terms.id_for(&named("q")).unwrap(),
        terms.id_for(&named("b")).unwrap(),
    ];
    let premise = [root[0], terms.id_for(&named("p")).unwrap(), root[2]];
    let profile = Profile::Rules("[step: (<http://ex.org/a> <http://ex.org/p> <http://ex.org/b>) -> (<http://ex.org/a> <http://ex.org/q> <http://ex.org/b>)]".into());
    let compiled = engine::compile_info(
        &profile.rules().unwrap(),
        &terms,
        &mut WorkingWarnings::new(&budget),
        false,
    )
    .unwrap();
    let (rules, infos) = (compiled.rules(), compiled.infos());
    let sources = vec!["rules".into()];
    let rs = RuleSet {
        rules,
        infos,
        sources: &sources,
        geo: None,
        relations: None,
    };
    let mut g = Graph::with_capacity(0);
    let plans = Plans::new(&mut g, rules).unwrap();
    let extra = FxHashSet::from_iter([premise]);
    let opts = ExplainOptions::default();
    let mut search = Search {
        snap: &snap,
        g: &g,
        terms: &terms,
        rs: &rs,
        plans: &plans,
        inputs: &[],
        extra: &extra,
        budget: &budget,
        opts: &opts,
        rounds: &[],
        abort: AtomicBool::new(false),
        facts: Vec::new(),
        index: FxHashMap::default(),
        leaf: Vec::new(),
        by_head: Vec::new(),
        insts: Vec::new(),
        premises: Vec::new(),
        binds: Vec::new(),
        visited: 0,
        depth: Vec::new(),
        via: Vec::new(),
        settlement: Settlement::new(&budget),
        held: Held::new(&budget),
        steps: Cell::new(0),
        full_schedule: None,
        _full_schedule_allocation: None,
    };
    let (root, _) = search.fact(root).ok().expect("unlimited fact allocation");
    search
        .settle()
        .ok()
        .expect("unlimited proof-depth allocation");
    // The deadline can expire after this expansion and before the next settle.
    search
        .keep_one(root, 0, &[premise], &[], &mut Vec::new())
        .ok()
        .expect("unlimited rule instance");
    let mut builder = Builder {
        s: &search,
        memory: Held::new(&budget),
        max_depth: 32,
        ids: FxHashMap::default(),
        next: 0,
    };
    let tree = builder.partial(root, 0, &mut Vec::new()).unwrap();
    assert_eq!(tree.kind, DerivationKind::Derived);
    assert_eq!(tree.premises.len(), 1);
    assert_eq!(tree.premises[0].kind, DerivationKind::Asserted);
    assert!(tree.premises[0].missing);
}

fn with_settlement_search(run: impl FnOnce(Search<'_>)) {
    let store = sparkles_core::store::Store::in_memory(Default::default());
    let snap = store.snapshot();
    let terms = Terms::new(snap.clone());
    let mut graph = Graph::default();
    let plans = Plans::new(&mut graph, &[]).unwrap();
    let budget = Budget::new(Some(1 << 20));
    let s = Search {
        snap: &snap,
        g: &graph,
        terms: &terms,
        rs: &RuleSet {
            rules: &[],
            infos: &[],
            sources: &[],
            geo: None,
            relations: None,
        },
        plans: &plans,
        inputs: &[],
        extra: &FxHashSet::default(),
        budget: &budget,
        opts: &ExplainOptions::default(),
        rounds: &[],
        abort: AtomicBool::new(false),
        facts: Vec::new(),
        index: FxHashMap::default(),
        leaf: Vec::new(),
        by_head: Vec::new(),
        insts: Vec::new(),
        premises: Vec::new(),
        binds: Vec::new(),
        visited: 0,
        depth: Vec::new(),
        via: Vec::new(),
        settlement: Settlement::new(&budget),
        held: Held::new(&budget),
        steps: Cell::new(0),
        full_schedule: None,
        _full_schedule_allocation: None,
    };
    run(s);
}

#[test]
fn settlement_keeps_incidence_excludes_root_and_selects_late_shorter_proofs() {
    with_settlement_search(|mut s| {
        let fact = |n: u32| [10_000 + u64::from(n), 20_000, 30_000];
        s.fact(fact(0)).ok().unwrap();
        let mut next = Vec::new();
        for i in 0..100 {
            s.keep_one(i, i, &[fact(i + 1)], &[], &mut next)
                .ok()
                .unwrap();
            s.settle().ok().unwrap();
            assert_eq!(s.settlement.open.len(), i as usize + 1);
            assert_eq!(s.depth[0], NONE);
        }
        s.keep_one(100, 100, &[], &[], &mut next).ok().unwrap();
        s.settle().ok().unwrap();
        assert_eq!(s.depth[0], 101);
        let used = s.budget.used();
        s.settle().ok().unwrap();
        assert_eq!(s.budget.used(), used);
        assert_eq!(s.settlement.users.iter().map(Vec::len).sum::<usize>(), 100);
        s.keep_one(0, 101, &[fact(101)], &[], &mut next)
            .ok()
            .unwrap();
        s.keep_one(101, 102, &[fact(0)], &[], &mut next)
            .ok()
            .unwrap();
        s.keep_one(1, 103, &[], &[], &mut next).ok().unwrap();
        s.keep_one(1, 104, &[], &[], &mut next).ok().unwrap();
        s.minimum_depths().ok().unwrap();
        assert_eq!(s.depth[0], 2);
        assert_eq!(s.via[1], 103);
        assert_eq!(s.depth[101], NONE);
        assert_eq!(s.tops(None).ok().unwrap().0, vec![0]);
        assert_eq!(s.settlement.held.bytes(), 0);
        assert!(s.held.bytes() > 0);
        assert_eq!(s.budget.used(), s.held.reserved());
    });
}

#[test]
fn final_proof_ranking_honors_cancellation_after_the_scan_poll() {
    with_settlement_search(|mut s| {
        s.fact([10_000, 20_000, 30_000]).ok().unwrap();
        s.keep_one(0, 0, &[], &[], &mut Vec::new()).ok().unwrap();
        s.minimum_depths().ok().unwrap();
        // The only root instance passes its scan poll before ranking needs
        // its first reservation. A fresh parent makes that point deterministic.
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let parent = sparkles_budget::MemoryDomain::new().parent(
            move |_| {
                flag.store(true, Ordering::Relaxed);
                Ok(())
            },
            |_| {},
        );
        let budget = Budget::with_parent(None, Some(parent));
        let opts = ExplainOptions {
            cancel: Some(cancel.clone()),
            ..Default::default()
        };
        let s = Search {
            budget: &budget,
            opts: &opts,
            ..s
        };
        assert!(!cancel.load(Ordering::Relaxed));
        let Err(Stop::Error(error)) = s.tops(None) else {
            panic!("ranking should propagate cancellation");
        };
        assert!(matches!(
            error.downcast_ref::<sparkles_core::Error>(),
            Some(sparkles_core::Error::Cancelled)
        ));
        assert_eq!(budget.used(), 0);
    });
}

#[test]
fn settlement_refuses_agenda_growth_before_allocation() {
    let budget = Budget::new(Some(1));
    let mut state = Settlement::new(&budget);
    assert!(state.enqueue(1).is_err());
    assert_eq!(state.agenda.capacity(), 0);
    assert_eq!(budget.used(), 0);
}

#[test]
fn proof_search_releases_fact_and_instance_charges_on_refusal_and_drop() {
    for room in [
        FACT_BYTES,
        FACT_BYTES + 4 * (8 + size_of::<Vec<u32>>()) + INST_BYTES + 4,
        4096,
    ] {
        with_settlement_search(|s| {
            let budget = Budget::new(Some(room + 17));
            let _baseline = Held::try_new_exact(&budget, 17).unwrap();
            let before = budget.used();
            let mut search = Search {
                budget: &budget,
                settlement: Settlement::new(&budget),
                held: Held::new(&budget),
                steps: Cell::new(0),
                ..s
            };
            let result = search.fact([10, 11, 12]).and_then(|(root, _)| {
                assert!(room > FACT_BYTES);
                search.keep_one(root, 0, &[[10, 13, 12]], &[], &mut Vec::new())?;
                search.settle()
            });
            if room == 4096 {
                assert!(result.is_ok());
            } else {
                assert!(
                    matches!(result, Err(Stop::Error(ref e)) if BudgetFailure::from_anyhow(e).is_some())
                );
                assert_eq!(search.held.bytes() + search.settlement.held.bytes(), room);
            }
            drop(search);
            assert_eq!(budget.used(), before);
        });
    }
}

#[test]
fn proof_premise_refusal_precedes_the_copy_and_releases_scratch() {
    with_settlement_search(|s| {
        let budget = Budget::new(Some(512));
        let _baseline = Held::try_new_exact(&budget, 17).unwrap();
        let before = budget.used();
        let search = Search {
            budget: &budget,
            settlement: Settlement::new(&budget),
            held: Held::new(&budget),
            steps: Cell::new(0),
            ..s
        };
        let mut held = Held::new(&budget);
        let mut found = Vec::new();
        search
            .collect_instance(&[[1, 2, 3]], &[], &[1], &mut found, &mut held)
            .ok()
            .unwrap();
        let wide = vec![[1, 2, 3]; 16_384];
        let (result, peak) = crate::alloc_probe::peak_of(|| {
            search.collect_instance(&[], &wide, &[], &mut found, &mut held)
        });
        assert!(
            matches!(result, Err(Stop::Error(ref e)) if BudgetFailure::from_anyhow(e).is_some())
        );
        assert!(peak < std::mem::size_of_val(wide.as_slice()));
        assert_eq!(found.len(), 1);
        drop(found);
        drop(held);
        drop(search);
        assert_eq!(budget.used(), before);
    });
}

#[test]
fn wide_proof_bindings_admit_the_replacement_buffer_before_growth() {
    // The 513th binding needs a 1024-slot buffer while the old 512 slots are live.
    for cap in [8 << 10, 13 << 10] {
        with_settlement_search(|s| {
            let budget = Budget::new(Some(cap));
            let mut search = Search {
                budget: &budget,
                settlement: Settlement::new(&budget),
                held: Held::new(&budget),
                ..s
            };
            let (root, _) = search.fact([10, 11, 12]).ok().unwrap();
            let before = search.held.bytes();
            let values = [7; 513];
            let result = search.keep_one(root, 0, &[], &values, &mut Vec::new());
            if cap == 8 << 10 {
                assert!(
                    matches!(result, Err(Stop::Error(ref e)) if BudgetFailure::from_anyhow(e).is_some())
                );
                assert_eq!(search.binds.capacity(), 512);
                assert!(search.insts.is_empty());
                assert!(search.by_head[root as usize].is_empty());
            } else {
                assert!(result.is_ok());
                assert_eq!(search.binds, values);
                assert_eq!(search.binds.capacity(), 1024);
                assert_eq!(search.by_head[root as usize], [0]);
            }
            assert_eq!(
                search.held.bytes(),
                before + INST_BYTES + search.binds.capacity() * size_of::<u64>()
            );
            drop(search);
            assert_eq!(budget.used(), 0);
        });
    }
}

#[test]
fn cancellation_in_a_wide_binding_never_publishes_an_instance() {
    with_settlement_search(|mut s| {
        s.fact([10_000, 20_000, 30_000]).ok().unwrap();
        let opts = ExplainOptions {
            cancel: Some(Arc::new(AtomicBool::new(true))),
            ..Default::default()
        };
        let mut search = Search { opts: &opts, ..s };
        let mut held = Held::new(search.budget);
        let mut found = Vec::new();
        let values = [1; 512];
        assert!(matches!(
            search.collect_instance(&[], &[], &values, &mut found, &mut held),
            Err(Stop::Error(_))
        ));
        assert!(found.is_empty());
        assert_eq!(search.steps.get(), 32);
        assert!(matches!(
            search.keep_one(0, 0, &[], &values, &mut Vec::new()),
            Err(Stop::Error(_))
        ));
        assert_eq!(search.steps.get(), 64);
        assert!(search.insts.is_empty());
        assert!(search.by_head[0].is_empty());
    });
}

#[test]
fn proof_polling_spans_short_supports_and_wide_depth_reductions() {
    with_settlement_search(|mut s| {
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = ExplainOptions {
            cancel: Some(cancel.clone()),
            ..Default::default()
        };
        s.depth.push(0);
        let search = Search { opts: &opts, ..s };
        for _ in 0..31 {
            assert_eq!(search.premise_depth(&[0]).ok(), Some(0));
        }
        cancel.store(true, Ordering::Relaxed);
        assert!(matches!(
            search.premise_depth(&[0; 128]),
            Err(Stop::Error(_))
        ));
        assert_eq!(search.steps.get(), 32);
    });
}

#[test]
fn ranking_distinguishes_wide_supports_with_shared_prefixes() {
    with_settlement_search(|mut s| {
        let fact = |i: u32| [10_000 + u64::from(i), 20_000, 30_000];
        s.fact(fact(0)).ok().unwrap();
        let mut next = Vec::new();
        for i in 1..=10 {
            s.fact(fact(i)).ok().unwrap();
            s.keep_one(i, 1, &[], &[], &mut next).ok().unwrap();
        }
        let mut body: Vec<_> = (1..=9).map(fact).collect();
        s.keep_one(0, 2, &body, &[], &mut next).ok().unwrap();
        body.reverse();
        s.keep_one(0, 2, &body, &[], &mut next).ok().unwrap();
        body[0] = fact(10);
        s.keep_one(0, 2, &body, &[], &mut next).ok().unwrap();
        s.keep_one(0, 2, &body[1..], &[], &mut next).ok().unwrap();
        s.minimum_depths().ok().unwrap();
        let (mut ranked, _held) = s.tops(None).ok().unwrap();
        ranked.sort_unstable();
        assert_eq!(ranked, [10, 12, 13]);
    });
}

#[test]
fn recorded_key_propagates_a_later_graph_read_error() {
    let store = sparkles_core::store::Store::in_memory(Default::default());
    let terms = Terms::new(store.snapshot());
    let id = terms
        .id_for(&oxrdf::NamedNode::new_unchecked("urn:test").into())
        .unwrap();
    let resolve = |mut probe: fn(Id) -> anyhow::Result<bool>| {
        recorded_fact_key(
            &terms,
            [id; 3],
            [Id::DEFAULT_GRAPH, Id(id)].into_iter(),
            &mut probe,
            &Budget::unlimited(),
        )
    };
    assert!(resolve(|_| Ok(false)).unwrap().is_none());
    let err = resolve(|graph| {
        if graph == Id::DEFAULT_GRAPH {
            Ok(true)
        } else {
            anyhow::bail!("membership read failed")
        }
    })
    .unwrap_err();
    assert_eq!(err.to_string(), "membership read failed");
}
