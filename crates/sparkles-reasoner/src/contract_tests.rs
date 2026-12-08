use super::*;

fn sample_epoch(
    dataset_id: uuid::Uuid,
    branch_id: uuid::Uuid,
    commit: u64,
    gen_uid: u64,
) -> DerivationEpoch {
    DerivationEpoch {
        dataset_id,
        branch_id,
        commit,
        generation_uid: gen_uid,
        dvocab_len: 0,
        union_default_graph: false,
    }
}

fn sample_state(
    dataset_id: uuid::Uuid,
    branch_id: uuid::Uuid,
    commit: u64,
    digest: u64,
    inputs: Vec<GraphRef>,
) -> DerivationStateId {
    DerivationStateId {
        epoch: sample_epoch(dataset_id, branch_id, commit, 1),
        program: ProgramIdentity {
            kind: DerivationKind::RuleMaterialization,
            profile: "rdfs".into(),
            program_digest: digest,
            provenance: ProvenanceMode::None,
            inputs,
            also_read: Vec::new(),
        },
        read_footprint: default_graph_footprint(),
    }
}

#[test]
fn state_compatibility_checks_every_invariant() {
    let ds1 = uuid::Uuid::new_v4();
    let ds2 = uuid::Uuid::new_v4();
    let br1 = uuid::Uuid::new_v4();
    let br2 = uuid::Uuid::new_v4();
    let base = sample_state(ds1, br1, 5, 42, vec![GraphRef::Default]);

    // Forward commit on same dataset & branch with identical program & inputs is compatible.
    let ok = sample_state(ds1, br1, 8, 42, vec![GraphRef::Default]);
    assert!(base.compatible_with(&ok).is_ok());
    assert!(ok.epoch.is_at_or_after(&base.epoch));
    assert!(ok.epoch.same_generation(&base.epoch));

    // Different dataset fails with DatasetMismatch.
    let diff_ds = sample_state(ds2, br1, 8, 42, vec![GraphRef::Default]);
    assert_eq!(
        base.compatible_with(&diff_ds),
        Err(FallbackReason::DatasetMismatch)
    );

    // Sibling branch sharing dataset_id fails with DatasetMismatch and is not comparable.
    let sibling = sample_state(ds1, br2, 8, 42, vec![GraphRef::Default]);
    assert_eq!(
        base.compatible_with(&sibling),
        Err(FallbackReason::DatasetMismatch)
    );
    assert!(!sibling.epoch.is_at_or_after(&base.epoch));
    assert!(!sibling.epoch.same_generation(&base.epoch));

    // Backwards commit fails with EpochMovedBackwards.
    let back = sample_state(ds1, br1, 3, 42, vec![GraphRef::Default]);
    assert_eq!(
        base.compatible_with(&back),
        Err(FallbackReason::EpochMovedBackwards { since: 5, head: 3 })
    );

    // Digest, profile, or provenance change fails with ProgramChanged.
    let diff_prog = sample_state(ds1, br1, 8, 99, vec![GraphRef::Default]);
    assert_eq!(
        base.compatible_with(&diff_prog),
        Err(FallbackReason::ProgramChanged)
    );
    let mut diff_prov = sample_state(ds1, br1, 8, 42, vec![GraphRef::Default]);
    diff_prov.program.provenance = ProvenanceMode::BoundedWitnesses { max_witnesses: 4 };
    assert_eq!(
        base.compatible_with(&diff_prov),
        Err(FallbackReason::ProgramChanged)
    );

    // Input graph or union_default_graph change fails with InputsChanged.
    let diff_in = sample_state(
        ds1,
        br1,
        8,
        42,
        vec![GraphRef::Default, GraphRef::Named("http://ex.org/g".into())],
    );
    assert_eq!(
        base.compatible_with(&diff_in),
        Err(FallbackReason::InputsChanged)
    );
    let mut diff_union = sample_state(ds1, br1, 8, 42, vec![GraphRef::Default]);
    diff_union.epoch.union_default_graph = true;
    assert_eq!(
        base.compatible_with(&diff_union),
        Err(FallbackReason::InputsChanged)
    );
}

#[test]
fn fallback_reason_codes_and_legacy_display_strings_match() {
    assert_eq!(
        FallbackReason::ProgramChanged.to_string(),
        "the rules changed since the previous run"
    );
    assert_eq!(FallbackReason::ProgramChanged.code(), "program-changed");
    assert_eq!(
        FallbackReason::InputsChanged.to_string(),
        "the input graphs changed since the previous run"
    );
    assert_eq!(
        FallbackReason::LargeDeletionRatio {
            removed: 700,
            explicit: 12000,
            max_ratio_denom: 20,
        }
        .to_string(),
        "700 of 12000 explicit triples were removed, more than a full run handles faster"
    );
    assert!(
        FallbackReason::VisitBoundExceeded {
            visited: 11,
            limit: 10,
            estimated: false,
        }
        .to_string()
        .starts_with("the deletion visited more than 10 rule instances")
    );
    assert!(
        FallbackReason::VisitBoundExceeded {
            visited: 11,
            limit: 10,
            estimated: true,
        }
        .to_string()
        .starts_with("the deletion is estimated to visit 11 rule instances")
    );
    assert!(
        FallbackReason::MemoryBoundExceeded {
            held_bytes: 100,
            limit_bytes: 0
        }
        .to_string()
        .contains("held more than 0 bytes")
    );
}

#[test]
fn triple_set_parity_bounds_samples_and_flags_mismatches() {
    let ds = uuid::Uuid::new_v4();
    let epoch = sample_epoch(ds, ds, 1, 1);
    let kept: BTreeSet<String> = ["a", "b", "extra1", "extra2", "extra3"]
        .into_iter()
        .map(String::from)
        .collect();
    let reference: BTreeSet<String> = ["a", "b", "missing1", "missing2"]
        .into_iter()
        .map(String::from)
        .collect();

    let rep = verify_triple_set_parity(
        &kept,
        &reference,
        kept.len() as u64,
        epoch,
        BudgetReport::default(),
        2,
        None,
    );
    assert!(rep.checked);
    assert!(!rep.passed);
    let m = rep.mismatch.as_ref().expect("mismatch");
    assert_eq!(m.extra_count, 3);
    assert_eq!(m.extra_in_maintained.len(), 2);
    assert_eq!(m.missing_count, 2);
    assert_eq!(m.missing_from_maintained.len(), 2);
    assert!(!m.count_mismatch);

    // Exact match with wrong reported count still fails parity.
    let count_bad = verify_triple_set_parity(
        &reference,
        &reference,
        999,
        epoch,
        BudgetReport::default(),
        4,
        None,
    );
    assert!(!count_bad.passed);
    assert!(
        count_bad
            .mismatch
            .as_ref()
            .expect("mismatch")
            .count_mismatch
    );

    // Exact match with accurate count passes cleanly.
    let good = verify_triple_set_parity(
        &reference,
        &reference,
        reference.len() as u64,
        epoch,
        BudgetReport::default(),
        4,
        None,
    );
    assert!(good.passed);
    assert!(good.mismatch.is_none());
}

#[test]
fn zset_verifier_rejects_cancelling_duplicates_and_missing_deletions() {
    let t = Triple::new(
        NamedNode::new_unchecked("http://ex.org/s"),
        NamedNode::new_unchecked("http://ex.org/p"),
        NamedNode::new_unchecked("http://ex.org/o"),
    );
    let empty = HashSet::new();
    let with_t: HashSet<Triple> = [t.clone()].into_iter().collect();

    // Cancelling duplicate [(t, +1), (t, -1)] must be rejected.
    let dup = verify_triple_zset_transition(&empty, &empty, &[(t.clone(), 1), (t.clone(), -1)]);
    assert!(dup.as_deref().is_some_and(|s| s.contains("duplicate")));

    // Deleting an absent triple must be rejected.
    let miss = verify_triple_zset_transition(&empty, &empty, &[(t.clone(), -1)]);
    assert!(miss.as_deref().is_some_and(|s| s.contains("absent")));

    // Valid single +1 transition passes.
    assert!(verify_triple_zset_transition(&empty, &with_t, &[(t, 1)]).is_none());
}

#[test]
fn rdf_graph_parity_handles_fresh_bnode_isomorphism_and_fixed_bnodes() {
    let ds = uuid::Uuid::new_v4();
    let epoch = sample_epoch(ds, ds, 1, 1);
    let p_gen = NamedNode::new_unchecked("http://ex.org/gen");
    let p_type = NamedNode::new_unchecked("http://www.w3.org/1999/02/22-rdf-syntax-ns#type");
    let s_a = NamedNode::new_unchecked("http://ex.org/a");
    let c_thing = NamedNode::new_unchecked("http://ex.org/Thing");
    let b_store = BlankNode::new_unchecked("b0");
    let b_local = BlankNode::new_unchecked("r0");

    let m_set: HashSet<Triple> = [
        Triple::new(s_a.clone(), p_gen.clone(), Term::BlankNode(b_store.clone())),
        Triple::new(b_store.clone(), p_type.clone(), c_thing.clone()),
    ]
    .into_iter()
    .collect();
    let r_set: HashSet<Triple> = [
        Triple::new(s_a.clone(), p_gen.clone(), Term::BlankNode(b_local.clone())),
        Triple::new(b_local.clone(), p_type.clone(), c_thing.clone()),
    ]
    .into_iter()
    .collect();

    // When neither b0 nor r0 is an input blank node, bijection b0 <-> r0 passes.
    let rep = verify_rdf_graph_parity(
        &m_set,
        &r_set,
        &HashSet::new(),
        2,
        epoch,
        BudgetReport::default(),
        8,
        None,
    );
    assert!(rep.passed, "{rep:?}");

    // When b0 IS a fixed input blank node, r0 cannot match b0 and parity fails.
    let fixed: HashSet<BlankNode> = [b_store].into_iter().collect();
    let bad = verify_rdf_graph_parity(
        &m_set,
        &r_set,
        &fixed,
        2,
        epoch,
        BudgetReport::default(),
        8,
        None,
    );
    assert!(!bad.passed);
}

#[test]
fn r4_p1_input_bnode_scan_skips_oversized_ground_and_nested_literals() {
    let store = Store::in_memory(StoreOptions::default());
    let big_payload = "Z".repeat(256 << 10);
    let bnode_id;
    {
        let mut txn = store.write();
        let mut labels = HashMap::new();
        let s = NamedOrBlankNode::NamedNode(NamedNode::new_unchecked("http://ex.org/s"));
        let p_big = NamedNode::new_unchecked("http://ex.org/big");
        let p_wrap = NamedNode::new_unchecked("http://ex.org/wrap");
        // 1. Unrelated ground literal (256 KiB).
        let q_big = Quad::new(
            s.clone(),
            p_big,
            Term::Literal(oxrdf::Literal::new_simple_literal(big_payload.clone())),
            GraphName::DefaultGraph,
        );
        let enc_big = txn.encode_quad(&q_big, &mut labels).unwrap();
        txn.insert(enc_big).unwrap();
        // 2. RDF 1.2 triple term combining a blank node subject with a 256 KiB literal object.
        let bn = BlankNode::new_unchecked("inner_bn");
        let inner = Triple::new(
            NamedOrBlankNode::BlankNode(bn),
            NamedNode::new_unchecked("http://ex.org/inner_p"),
            Term::Literal(oxrdf::Literal::new_simple_literal(big_payload)),
        );
        let q_wrap = Quad::new(
            s,
            p_wrap,
            Term::Triple(Box::new(inner)),
            GraphName::DefaultGraph,
        );
        let enc_wrap = txn.encode_quad(&q_wrap, &mut labels).unwrap();
        txn.insert(enc_wrap).unwrap();
        bnode_id = labels["inner_bn"];
        txn.commit().unwrap();
    }
    let snap = store.snapshot();
    let tight = Budget::new(Some(32 << 10));
    let (res, peak, largest) = crate::alloc_probe::peak_and_largest_of(|| {
        collect_input_bnodes_budgeted(
            &snap,
            &Inputs::default(),
            &Profile::RdfsSimple,
            Some(&tight),
        )
    });
    let (bnodes, _held) = res.expect("input bnode scan must succeed without decoding literals");
    let expected_bnode = sparkles_core::store::bnode_for(bnode_id);
    assert!(
        bnodes.contains(&expected_bnode),
        "expected nested blank node {expected_bnode} in {bnodes:?}"
    );
    assert!(
        largest < 64 << 10 && peak < 64 << 10,
        "input bnode scan must never allocate the 256 KiB ground/nested literals (peak={peak}, largest={largest})"
    );
}

#[test]
fn r4_p1_pre_admission_refuses_before_decoding_oversized_terms() {
    let store = Store::in_memory(StoreOptions::default());
    let big_payload = "L".repeat(256 << 10);
    let inferred_g = GraphName::NamedNode(NamedNode::new_unchecked(INFERRED_GRAPH));
    let s_node = NamedOrBlankNode::NamedNode(NamedNode::new_unchecked("http://ex.org/s"));
    let p_in = NamedNode::new_unchecked("http://ex.org/p");
    let p_out = NamedNode::new_unchecked("http://ex.org/q");
    let big_lit = Term::Literal(oxrdf::Literal::new_simple_literal(big_payload));
    let inferred_ids: [Id; 3];
    {
        let mut txn = store.write();
        let mut labels = HashMap::new();
        let q_base = Quad::new(
            s_node.clone(),
            p_in.clone(),
            big_lit.clone(),
            GraphName::DefaultGraph,
        );
        let enc_base = txn.encode_quad(&q_base, &mut labels).unwrap();
        txn.insert(enc_base).unwrap();
        let q_inf = Quad::new(
            s_node.clone(),
            p_out.clone(),
            big_lit.clone(),
            inferred_g.clone(),
        );
        let enc_inf = txn.encode_quad(&q_inf, &mut labels).unwrap();
        inferred_ids = [enc_inf[0], enc_inf[1], enc_inf[2]];
        txn.insert(enc_inf).unwrap();
        txn.commit().unwrap();
    }
    let snap = store.snapshot();
    let rules_text = "@prefix ex: <http://ex.org/> . [r: (?x ex:p ?y) -> (?x ex:q ?y)]";
    let rules_profile = Profile::Rules(rules_text.to_string());

    // 1. Prior inferred-graph read (`read_inferred_triples_budgeted`).
    let b1 = Budget::new(Some(32 << 10));
    let (r1, _p1, l1) = crate::alloc_probe::peak_and_largest_of(|| {
        read_inferred_triples_budgeted(&snap, Some(&b1))
    });
    assert!(
        r1.unwrap_err()
            .downcast_ref::<crate::budget::MemoryExceeded>()
            .is_some()
    );
    assert!(
        l1 < 128 << 10,
        "read_inferred_triples_budgeted allocated oversized literal before admission (largest={l1})"
    );

    // 2. Staged inferred-graph read (`read_staged_inferred_triples_budgeted`), delta + bulk.
    {
        let mut txn = store.write();
        let g_id = txn.view().lookup_iri(INFERRED_GRAPH).unwrap();
        txn.insert_bulk(vec![[
            inferred_ids[0],
            inferred_ids[1],
            inferred_ids[2],
            g_id,
        ]])
        .unwrap();
        let b2 = Budget::new(Some(32 << 10));
        let (r2, _p2, l2) = crate::alloc_probe::peak_and_largest_of(|| {
            read_staged_inferred_triples_budgeted(&txn, Some(&b2))
        });
        assert!(
            r2.unwrap_err()
                .downcast_ref::<crate::budget::MemoryExceeded>()
                .is_some()
        );
        assert!(
            l2 < 128 << 10,
            "read_staged_inferred_triples_budgeted allocated oversized literal before admission (largest={l2})"
        );
    }

    // 3. Emitted Z-set ID validation (`validate_emitted_zset_in_txn`).
    let expected_triple = Triple::new(s_node, p_out, big_lit);
    let zset = vec![(inferred_ids, 1i64)];
    let expected = vec![(expected_triple, 1i64)];
    let b3 = Budget::new(Some(32 << 10));
    let (r3, _p3, l3) = crate::alloc_probe::peak_and_largest_of(|| {
        validate_emitted_zset_in_txn(&snap, &[], &zset, &expected, Some(&b3))
    });
    assert!(
        r3.unwrap_err()
            .downcast_ref::<crate::budget::MemoryExceeded>()
            .is_some()
    );
    assert!(
        l3 < 128 << 10,
        "validate_emitted_zset_in_txn allocated oversized literal before admission (largest={l3})"
    );

    // 4. Ordinary reference output (`infer_set_with_extras`).
    let b4 = Budget::new(Some(128 << 10));
    let opts4 = ReasonOptions {
        max_memory: Some(128 << 10),
        ..ReasonOptions::default()
    };
    let (r4, _p4, l4) = crate::alloc_probe::peak_and_largest_of(|| {
        crate::infer_set_with_extras(
            snap.clone(),
            &rules_profile,
            &Extras::default(),
            &opts4,
            &b4,
        )
    });
    assert!(
        r4.unwrap_err()
            .downcast_ref::<crate::budget::MemoryExceeded>()
            .is_some()
    );
    assert!(
        l4 < 192 << 10,
        "infer_set_with_extras allocated oversized literal before admission (largest={l4})"
    );

    // 5. Record output (`collect_derived_triples_held`).
    let mut rp = RuleProgramMaintainer::new(rules_text).unwrap();
    rp.maintain(&store, &MaintenanceRequest::default()).unwrap();
    let fp = rp.fixed_point().unwrap();
    let b5 = Budget::new(Some(32 << 10));
    let (r5, _p5, l5) = crate::alloc_probe::peak_and_largest_of(|| {
        collect_derived_triples_held(&snap, fp, Some(&b5))
    });
    assert!(
        r5.unwrap_err()
            .downcast_ref::<crate::budget::MemoryExceeded>()
            .is_some()
    );
    assert!(
        l5 < 128 << 10,
        "collect_derived_triples_held allocated oversized literal before admission (largest={l5})"
    );

    // 6. `prepare_changes` sizing pass (`Terms::term_decode_bytes_admitted` + `ct_held`).
    let terms = crate::terms::Terms::new(snap.clone());
    let b6 = Budget::new(Some(32 << 10));
    let (r6, _p6, l6) = crate::alloc_probe::peak_and_largest_of(|| {
        let (bytes, _scratch) = terms
            .term_decode_bytes_admitted(inferred_ids[2].0, &b6)?
            .expect("stored literal");
        let mut ct_held = Held::new(&b6);
        ct_held.try_grow(bytes)?;
        Ok::<_, anyhow::Error>(bytes)
    });
    assert!(
        r6.unwrap_err()
            .downcast_ref::<crate::budget::MemoryExceeded>()
            .is_some()
    );
    assert!(
        l6 < 128 << 10,
        "prepare_changes sizing allocated oversized literal before admission (largest={l6})"
    );
}

#[test]
fn r4_p1_record_program_resolution_admits_buffers_and_local_vocab_before_allocating() {
    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();
    let control = Control::none();
    let cx = RuleCx {
        new: snap.clone(),
        old: snap.clone(),
        added: &[],
        removed: &[],
        control: &control,
    };

    // 1. Coexisting resolved-pattern table and constant-ID vector during re-resolution:
    //    800 rules make the resolved + consts vectors > 100 KiB.
    let mut many_rules_text = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..800 {
        many_rules_text.push_str(&format!("[r{i}: (?x ex:p{i} ?y) -> (?x ex:q{i} ?y)]\n"));
    }
    let many_rules = crate::parse_rules(&many_rules_text).unwrap();
    let (mut prog, mut full_held) =
        RuleProgram::new_budgeted(&many_rules, &Budget::unlimited()).unwrap();
    prog.begin_budgeted(&cx, &mut full_held).unwrap();
    let settled = prog.heap_bytes();
    // Give room for the already-held program plus only 1 KiB — far below the coexisting
    // new resolved-pattern table and constant-ID vector.
    let tight_re = Budget::new(Some(settled + 1024));
    let mut re_held = Held::try_new(&tight_re, settled).unwrap();
    let (res_re, peak_re, largest_re) =
        crate::alloc_probe::peak_and_largest_of(|| prog.begin_budgeted(&cx, &mut re_held));
    assert!(
        res_re
            .unwrap_err()
            .downcast_ref::<crate::budget::MemoryExceeded>()
            .is_some()
    );
    assert!(
        largest_re < 32 << 10 && peak_re < 32 << 10,
        "re-resolution must refuse before allocating coexisting resolved/consts buffers (peak={peak_re}, largest={largest_re})"
    );

    // 2. Local-vocabulary growth for an unstored 256 KiB rule constant:
    let big_const = "K".repeat(256 << 10);
    let const_rule_text =
        format!("@prefix ex: <http://ex.org/> . [r: (?x ex:p ?y) -> (?x ex:q \"{big_const}\")]");
    let const_rules = crate::parse_rules(&const_rule_text).unwrap();
    let compile_bytes = RuleProgram::compile_bytes(&const_rules).unwrap();
    // Allow compilation + small resolution table, but NOT the 256 KiB local key buffer.
    let tight_local = Budget::new(Some(compile_bytes + (16 << 10)));
    let (mut local_prog, mut local_held) =
        RuleProgram::new_budgeted(&const_rules, &tight_local).unwrap();
    let (res_local, _peak_local, largest_local) =
        crate::alloc_probe::peak_and_largest_of(|| local_prog.begin_budgeted(&cx, &mut local_held));
    assert!(
        res_local
            .unwrap_err()
            .downcast_ref::<crate::budget::MemoryExceeded>()
            .is_some()
    );
    assert!(
        largest_local < 128 << 10,
        "local-vocabulary growth must refuse before allocating the 256 KiB encoded key (largest={largest_local})"
    );
}

#[test]
fn r5_p1_emitted_change_delta_decode_stays_within_single_payload_and_admits_vocab_scratch() {
    let store = Store::in_memory(StoreOptions::default());
    let big_payload = "D".repeat(1 << 20);
    let s_node = NamedNode::new_unchecked("http://ex.org/s");
    let p_in = NamedNode::new_unchecked("http://ex.org/p");
    let p_out = NamedNode::new_unchecked("http://ex.org/q");
    let big_lit = Term::Literal(oxrdf::Literal::new_simple_literal(big_payload));

    // Seed the 1 MiB literal into the delta vocabulary (`Tag::Delta`) and `ex:q` as well.
    {
        let mut txn = store.write();
        let mut labels = std::collections::HashMap::new();
        let q1 = Quad::new(
            s_node.clone(),
            p_in.clone(),
            big_lit.clone(),
            GraphName::DefaultGraph,
        );
        let q2 = Quad::new(
            s_node.clone(),
            p_out.clone(),
            Term::NamedNode(NamedNode::new_unchecked("http://ex.org/seed")),
            GraphName::DefaultGraph,
        );
        let enc1 = txn.encode_quad(&q1, &mut labels).unwrap();
        let enc2 = txn.encode_quad(&q2, &mut labels).unwrap();
        txn.insert(enc1).unwrap();
        txn.insert(enc2).unwrap();
        txn.commit().unwrap();
    }

    let snap = store.snapshot();
    let s_id = snap.lookup_iri(s_node.as_str()).unwrap();
    let q_id = snap.lookup_iri(p_out.as_str()).unwrap();
    let lit_id = snap
        .lookup_key(&sparkles_core::id::term_key(&big_lit))
        .unwrap();
    assert_eq!(lit_id.tag(), Tag::Delta);

    // Part A: Real `prepare_changes` + `apply_changes` emission path for a 1 MiB
    // delta-vocabulary literal under a 1.5 MiB cap (admits one payload, excludes two).
    let derived = [s_id.0, q_id.0, lit_id.0];
    let mut g = crate::graph::Graph::default();
    g.try_add_batch(vec![derived]).unwrap();
    let closure =
        crate::incremental::Closure::new(g, crate::terms::Terms::new(snap.clone())).unwrap();
    let exec = crate::pool::Exec::admit(Some(1), None, None).unwrap();

    let cap = 1536 << 10; // 1.5 MiB: admits one 1 MiB payload, excludes two (2 MiB).
    let budget = Budget::new(Some(cap));
    let mut txn = store.write();
    let (res, peak, largest) = crate::alloc_probe::peak_and_largest_of(|| -> anyhow::Result<_> {
        let prepared = crate::prepare_changes(
            &exec,
            &txn,
            &snap,
            &closure,
            std::iter::once(&derived),
            &budget,
            usize::MAX,
            true,
            true,
        )?;
        crate::apply_changes(&mut txn, &snap, &closure, prepared)
    });
    let written = res.expect("borrowed delta decode must fit one 1 MiB payload under 1.5 MiB cap");
    assert!(
        budget.peak() <= cap,
        "budget peak ({}) exceeded 1.5 MiB cap ({cap})",
        budget.peak()
    );
    assert!(
        peak < cap && largest < cap,
        "real prepare_changes + apply_changes allocated >= 1.5 MiB (peak={peak}, largest={largest}); delta decode must not copy key into a second 1 MiB Vec"
    );
    let (decoded, _held) = written
        .change_triples
        .expect("captured decoded change triples");
    assert_eq!(decoded.len(), 1);
    assert_eq!(decoded[0].1, 1);
    assert_eq!(decoded[0].0.object, big_lit);
    drop(txn);

    // Part B: Base-vocabulary (`Tag::Vocab`) overlapping decode scratch is admitted in
    // `prepare_changes` while all output credit is live and BEFORE writer mutation.
    let vocab_store = Store::in_memory(StoreOptions::default());
    let v_lit = Term::Literal(oxrdf::Literal::new_simple_literal("V".repeat(256 << 10)));
    {
        let mut txn = vocab_store.write();
        let mut labels = std::collections::HashMap::new();
        let q1 = Quad::new(
            s_node.clone(),
            p_in.clone(),
            v_lit.clone(),
            GraphName::DefaultGraph,
        );
        let q2 = Quad::new(
            s_node.clone(),
            p_out.clone(),
            Term::NamedNode(NamedNode::new_unchecked("http://ex.org/seed")),
            GraphName::DefaultGraph,
        );
        let enc1 = txn.encode_quad(&q1, &mut labels).unwrap();
        let enc2 = txn.encode_quad(&q2, &mut labels).unwrap();
        txn.insert(enc1).unwrap();
        txn.insert(enc2).unwrap();
        txn.commit().unwrap();
    }
    vocab_store.compact().unwrap();
    let vsnap = vocab_store.snapshot();
    let vs_id = vsnap.lookup_iri(s_node.as_str()).unwrap();
    let vq_id = vsnap.lookup_iri(p_out.as_str()).unwrap();
    let vlit_id = vsnap
        .lookup_key(&sparkles_core::id::term_key(&v_lit))
        .unwrap();
    assert_eq!(vlit_id.tag(), Tag::Vocab);

    let vderived = [vs_id.0, vq_id.0, vlit_id.0];
    let mut vg = crate::graph::Graph::default();
    vg.try_add_batch(vec![vderived]).unwrap();
    let vclosure =
        crate::incremental::Closure::new(vg, crate::terms::Terms::new(vsnap.clone())).unwrap();
    // 384 KiB admits either the 256 KiB vocab scratch OR the 256 KiB output credit alone,
    // but excludes both overlapping (~512 KiB).
    let overlap_cap = Budget::new(Some(384 << 10));
    let vtxn = vocab_store.write();
    let err = crate::prepare_changes(
        &exec,
        &vtxn,
        &vsnap,
        &vclosure,
        std::iter::once(&vderived),
        &overlap_cap,
        usize::MAX,
        true,
        true,
    )
    .err()
    .expect("overlapping base-vocab scratch + output credit must refuse in prepare_changes");
    assert!(
        err.downcast_ref::<crate::budget::MemoryExceeded>()
            .is_some(),
        "expected MemoryExceeded, got: {err:#}"
    );
    assert!(
        !vtxn.is_dirty(),
        "prepare_changes refusal must leave writer transaction completely clean"
    );
}

#[test]
fn r5_p1_subnormal_inline_double_decode_and_reference_output_respect_tight_cap() {
    let store = Store::in_memory(StoreOptions::default());
    let subnormal = oxsdatatypes::Double::from(f64::from_bits(0x10));
    let lit = oxrdf::Literal::new_typed_literal(subnormal.to_string(), oxrdf::vocab::xsd::DOUBLE);
    assert!(
        lit.value().len() >= 320,
        "expected 325-byte subnormal decimal spelling, got {}",
        lit.value().len()
    );
    let term = Term::Literal(lit.clone());
    let id = sparkles_core::id::inline_id(&term).expect("f64::from_bits(0x10) must inline");
    assert_eq!(id.tag(), Tag::Double);

    let s_node = NamedNode::new_unchecked("http://ex.org/s");
    let p_in = NamedNode::new_unchecked("http://ex.org/p");
    let p_out = NamedNode::new_unchecked("http://ex.org/q");
    {
        let mut txn = store.write();
        let mut labels = std::collections::HashMap::new();
        let q = Quad::new(
            s_node.clone(),
            p_in.clone(),
            term.clone(),
            GraphName::DefaultGraph,
        );
        let enc = txn.encode_quad(&q, &mut labels).unwrap();
        assert_eq!(enc[2], id);
        txn.insert(enc).unwrap();
        txn.commit().unwrap();
    }
    let snap = store.snapshot();

    // 1. Snapshot decoder under a tight 512-byte cap refuses BEFORE allocating the
    //    528-byte formatting buffer, and succeeds under the proven 1024-byte peak bound.
    let tight = Budget::new(Some(512));
    let (r_snap_tight, p_snap_tight, l_snap_tight) =
        crate::alloc_probe::peak_and_largest_of(|| {
            decode_snapshot_term_admitted(&snap, id, Some(&tight))
        });
    assert!(
        r_snap_tight
            .unwrap_err()
            .downcast_ref::<crate::budget::MemoryExceeded>()
            .is_some()
    );
    assert!(
        p_snap_tight < 256 && l_snap_tight < 256,
        "snapshot decoder must refuse subnormal double before 528-byte formatting allocation (peak={p_snap_tight}, largest={l_snap_tight})"
    );

    let bound = Budget::new(Some(sparkles_core::id::INLINE_DOUBLE_DECODE_PEAK_BYTES));
    let (decoded_snap, held_snap) = decode_snapshot_term_admitted(&snap, id, Some(&bound)).unwrap();
    assert_eq!(decoded_snap, Some(term.clone()));
    drop(held_snap);

    // 2. `Terms::term_admitted` and `term_decode_bytes_admitted` refuse under 512 bytes
    //    and succeed under 1024 bytes without tripping `debug_assert!(live <= retained)`.
    let terms = crate::terms::Terms::new(snap.clone());
    let (r_term_tight, p_term_tight, l_term_tight) =
        crate::alloc_probe::peak_and_largest_of(|| terms.term_admitted(id.0, &tight));
    assert!(
        r_term_tight
            .unwrap_err()
            .downcast_ref::<crate::budget::MemoryExceeded>()
            .is_some()
    );
    assert!(
        p_term_tight < 256 && l_term_tight < 256,
        "Terms::term_admitted must refuse subnormal double before 528-byte formatting allocation (peak={p_term_tight}, largest={l_term_tight})"
    );

    let (decoded_term, _held_term) = terms.term_admitted(id.0, &bound).unwrap();
    assert_eq!(decoded_term, Some(term.clone()));
    let (sized_bytes, scratch_bytes) = terms
        .term_decode_bytes_admitted(id.0, &bound)
        .unwrap()
        .expect("inline double size");
    assert!(sized_bytes >= sparkles_core::id::INLINE_DOUBLE_DECODE_PEAK_BYTES);
    assert_eq!(scratch_bytes, 0);

    // 3. Ordinary reference output (`infer_with_exec` and `infer_set_with_exec`) renders
    //    the subnormal inline double without hitting the debug assertion, and refuses
    //    cleanly under a cap strictly below its measured peak.
    let profile = Profile::Rules(
        "@prefix ex: <http://ex.org/> . [r: (?x ex:p ?y) -> (?x ex:q ?y)]".to_string(),
    );
    let expected_triple = Triple::new(s_node, p_out, term);

    let probe_opts = ReasonOptions {
        max_memory: Some(256 << 10),
        ..ReasonOptions::default()
    };
    let (out_vec, rep_vec) =
        crate::infer_with_extras(snap.clone(), &profile, &Extras::default(), &probe_opts).unwrap();
    assert_eq!(out_vec, vec![expected_triple.clone()]);

    let tight_vec_opts = ReasonOptions {
        max_memory: Some((rep_vec.peak_bytes as usize).saturating_sub(256)),
        ..ReasonOptions::default()
    };
    let err_vec =
        crate::infer_with_extras(snap.clone(), &profile, &Extras::default(), &tight_vec_opts)
            .unwrap_err();
    assert!(
        err_vec
            .downcast_ref::<crate::budget::MemoryExceeded>()
            .is_some(),
        "infer_with_exec under tight cap must return MemoryExceeded, got: {err_vec:#}"
    );

    let set_budget = Budget::new(Some(256 << 10));
    let (out_set, _set_held, rep_set) = crate::infer_set_with_extras(
        snap.clone(),
        &profile,
        &Extras::default(),
        &probe_opts,
        &set_budget,
    )
    .unwrap();
    assert!(out_set.contains(&expected_triple));
    assert_eq!(out_set.len(), 1);

    let tight_set_cap = (rep_set.peak_bytes as usize).saturating_sub(256);
    let tight_set_budget = Budget::new(Some(tight_set_cap));
    let tight_set_opts = ReasonOptions {
        max_memory: Some(tight_set_cap),
        ..ReasonOptions::default()
    };
    let err_set = crate::infer_set_with_extras(
        snap,
        &profile,
        &Extras::default(),
        &tight_set_opts,
        &tight_set_budget,
    )
    .unwrap_err();
    assert!(
        err_set
            .downcast_ref::<crate::budget::MemoryExceeded>()
            .is_some(),
        "infer_set_with_exec under tight cap must return MemoryExceeded, got: {err_set:#}"
    );
}

#[test]
fn r5_p1_record_program_settled_vocab_capacity_follow_on_and_alloc_free_compile_bytes() {
    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();
    let control = Control::none();
    let cx = RuleCx {
        new: snap.clone(),
        old: snap.clone(),
        added: &[],
        removed: &[],
        control: &control,
    };

    // 1. `term_approx_bytes` (even on nested RDF 1.2 triple terms) and
    //    `RuleProgram::compile_bytes` are strictly allocation-free.
    let inner = Triple::new(
        NamedNode::new_unchecked("http://ex.org/a"),
        NamedNode::new_unchecked("http://ex.org/b"),
        Term::Literal(oxrdf::Literal::new_simple_literal("nested")),
    );
    let nested_term = Term::Triple(Box::new(Triple::new(
        NamedNode::new_unchecked("http://ex.org/outer"),
        NamedNode::new_unchecked("http://ex.org/rel"),
        Term::Triple(Box::new(inner)),
    )));
    let (approx_sz, approx_peak, approx_largest) =
        crate::alloc_probe::peak_and_largest_of(|| term_approx_bytes(&nested_term));
    assert!(approx_sz > 0);
    assert_eq!(
        (approx_peak, approx_largest),
        (0, 0),
        "term_approx_bytes must not allocate"
    );

    // 230 distinct unstored constants cross 225 keys (keys cap=256, map cap=448).
    let mut many_const_rules = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..230usize {
        many_const_rules.push_str(&format!("[r{i}: (?x ex:p ?y) -> (?x ex:k{i} ?y)]\n"));
    }
    let parsed = crate::parse_rules(&many_const_rules).unwrap();
    let (compile_res, compile_peak, compile_largest) =
        crate::alloc_probe::peak_and_largest_of(|| RuleProgram::compile_bytes(&parsed));
    let compile_bytes = compile_res.unwrap();
    assert!(compile_bytes > 0);
    assert_eq!(
        (compile_peak, compile_largest),
        (0, 0),
        "RuleProgram::compile_bytes must be strictly allocation-free"
    );

    // 2. Physical-capacity regression just after local table growth (225+ distinct keys)
    //    and a follow-on admission while the grown table remains live.
    let unlimited = Budget::unlimited();
    let (mut prog, mut held) = RuleProgram::new_budgeted(&parsed, &unlimited).unwrap();
    prog.begin_budgeted(&cx, &mut held).unwrap();
    assert!(prog.terms_key_count() >= 225);
    assert_eq!(held.bytes(), prog.heap_bytes());
    assert!(
        prog.terms_table_bytes() >= 14_864,
        "settled local table credit ({}) must cover >= 14,864 physical bytes at 225+ keys",
        prog.terms_table_bytes()
    );

    let settled = prog.heap_bytes();
    // While the grown table remains live, a budget of `settled + 512` admits the settled
    // program (including its full grown Vec + HashMap capacities) and must refuse a
    // follow-on 1024-byte admission.
    let follow_budget = Budget::new(Some(settled + 512));
    let _live_prog = Held::try_new(&follow_budget, settled).unwrap();
    assert!(
        Held::try_new(&follow_budget, 1024).is_err(),
        "follow-on admission must not fit into undercharged headroom while grown table is live"
    );

    // 3. Canonical-literal formatting scratch admission BEFORE `id::inline_id` during
    //    `RuleProgram::begin_budgeted` for the subnormal `f64::from_bits(0x10)` double.
    let dbl_store = Store::in_memory(StoreOptions::default());
    {
        let mut txn = dbl_store.write();
        let mut labels = std::collections::HashMap::new();
        for p in ["http://ex.org/p", "http://ex.org/q"] {
            let q = Quad::new(
                NamedNode::new_unchecked("http://ex.org/seed"),
                NamedNode::new_unchecked(p),
                Term::NamedNode(NamedNode::new_unchecked("http://ex.org/v")),
                GraphName::DefaultGraph,
            );
            let enc = txn.encode_quad(&q, &mut labels).unwrap();
            txn.insert(enc).unwrap();
        }
        txn.commit().unwrap();
    }
    let dsnap = dbl_store.snapshot();
    let dcx = RuleCx {
        new: dsnap.clone(),
        old: dsnap.clone(),
        added: &[],
        removed: &[],
        control: &control,
    };
    let subnormal = oxsdatatypes::Double::from(f64::from_bits(0x10));
    let dbl_rule_text = format!(
        "@prefix ex: <http://ex.org/> . @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\
             [r: (?x ex:p ?y) -> (?x ex:q \"{}\"^^xsd:double)]",
        subnormal
    );
    let dbl_rules = crate::parse_rules(&dbl_rule_text).unwrap();
    let (mut probe_prog, _probe_held) =
        RuleProgram::new_budgeted(&dbl_rules, &Budget::unlimited()).unwrap();
    let before_resolve = probe_prog.heap_bytes();
    // Use a small finite cap (16 KiB -> 1-byte `Budget` step) so `probe_b.peak()` measures
    // exact byte-level resolution peak without the 16 KiB `MAX_STEP` slack of unlimited budgets.
    let probe_b = Budget::new(Some(16 << 10));
    let mut probe_h = Held::try_new(&probe_b, before_resolve).unwrap();
    probe_prog.begin_budgeted(&dcx, &mut probe_h).unwrap();
    let resolve_peak = probe_b.peak();

    // Build a fresh program with cap `resolve_peak - 512`: leaves room for resolution
    // buffers + stored IRI lookups, but strictly less than the 1024-byte inline-double
    // formatting scratch.
    let (mut dbl_prog, _dbl_held) =
        RuleProgram::new_budgeted(&dbl_rules, &Budget::unlimited()).unwrap();
    let tight_dbl = Budget::new(Some(resolve_peak.saturating_sub(512)));
    let mut tight_dbl_held = Held::try_new(&tight_dbl, dbl_prog.heap_bytes()).unwrap();
    let (res_dbl, peak_dbl, largest_dbl) = crate::alloc_probe::peak_and_largest_of(|| {
        dbl_prog.begin_budgeted(&dcx, &mut tight_dbl_held)
    });
    assert!(
        res_dbl
            .unwrap_err()
            .downcast_ref::<crate::budget::MemoryExceeded>()
            .is_some()
    );
    assert!(
        peak_dbl < 512 && largest_dbl < 512,
        "inline double constant must refuse before allocating the 528-byte formatting buffer (peak={peak_dbl}, largest={largest_dbl})"
    );
    // With the full `resolve_peak` budget, resolution succeeds cleanly.
    let exact_dbl = Budget::new(Some(resolve_peak));
    let mut exact_dbl_held = Held::try_new(&exact_dbl, dbl_prog.heap_bytes()).unwrap();
    dbl_prog
        .begin_budgeted(&dcx, &mut exact_dbl_held)
        .expect("inline double resolution fits at exact measured peak");
}

#[test]
fn r6_p1_inline_double_shrunk_capacity_and_multi_triple_reference_output() {
    let _ = rayon::current_num_threads();
    let store = Store::in_memory(StoreOptions::default());
    let pos_subnormal = oxsdatatypes::Double::from(f64::from_bits(0x10));
    let neg_subnormal = oxsdatatypes::Double::from(-f64::from_bits(0x10));
    let pos_term = Term::Literal(oxrdf::Literal::new_typed_literal(
        pos_subnormal.to_string(),
        oxrdf::vocab::xsd::DOUBLE,
    ));
    let neg_term = Term::Literal(oxrdf::Literal::new_typed_literal(
        neg_subnormal.to_string(),
        oxrdf::vocab::xsd::DOUBLE,
    ));
    let pos_id = sparkles_core::id::inline_id(&pos_term).expect("f64::from_bits(0x10) must inline");
    let neg_id =
        sparkles_core::id::inline_id(&neg_term).expect("-f64::from_bits(0x10) must inline");
    assert_eq!(pos_id.tag(), Tag::Double);
    assert_eq!(neg_id.tag(), Tag::Double);

    let p_in = NamedNode::new_unchecked("http://ex.org/p");
    let subjects_per_sign = 64usize;
    {
        let mut txn = store.write();
        let mut labels = std::collections::HashMap::new();
        for i in 0..subjects_per_sign {
            for (prefix, term, expected_id) in
                [("pos", &pos_term, pos_id), ("neg", &neg_term, neg_id)]
            {
                let q = Quad::new(
                    NamedNode::new_unchecked(format!("http://ex.org/{prefix}_{i}")),
                    p_in.clone(),
                    term.clone(),
                    GraphName::DefaultGraph,
                );
                let enc = txn.encode_quad(&q, &mut labels).unwrap();
                assert_eq!(enc[2], expected_id);
                txn.insert(enc).unwrap();
            }
        }
        txn.commit().unwrap();
    }
    let snap = store.snapshot();
    let terms = crate::terms::Terms::new(snap.clone());

    // 1. Live-term + guard physical allocator probe for both positive and negative
    //    subnormal inline doubles across both `decode_snapshot_term_admitted` and
    //    `Terms::term_admitted`.
    let bound = Budget::new(Some(sparkles_core::id::INLINE_DOUBLE_DECODE_PEAK_BYTES));
    for (label, id, expected) in [
        ("positive subnormal", pos_id, &pos_term),
        ("negative subnormal", neg_id, &neg_term),
    ] {
        let before_snap = crate::alloc_probe::live_bytes();
        let ((decoded_snap, held_snap), peak_snap, _) =
            crate::alloc_probe::peak_and_largest_of(|| {
                decode_snapshot_term_admitted(&snap, id, Some(&bound)).unwrap()
            });
        let live_snap = (crate::alloc_probe::live_bytes() - before_snap).max(0) as usize;
        let charged_snap = held_snap.as_ref().unwrap().bytes();
        assert_eq!(decoded_snap.as_ref(), Some(expected));
        assert!(
            peak_snap <= sparkles_core::id::INLINE_DOUBLE_DECODE_PEAK_BYTES,
            "{label} snapshot decode peak ({peak_snap}) exceeded 1024 B bound"
        );
        assert!(
            live_snap <= charged_snap,
            "{label} snapshot decode retained {live_snap} live heap bytes while guard only holds {charged_snap} bytes"
        );
        drop((decoded_snap, held_snap));

        let before_term = crate::alloc_probe::live_bytes();
        let ((decoded_term, held_term), peak_term, _) =
            crate::alloc_probe::peak_and_largest_of(|| terms.term_admitted(id.0, &bound).unwrap());
        let live_term = (crate::alloc_probe::live_bytes() - before_term).max(0) as usize;
        let charged_term = held_term.bytes();
        assert_eq!(decoded_term.as_ref(), Some(expected));
        assert!(
            peak_term <= sparkles_core::id::INLINE_DOUBLE_DECODE_PEAK_BYTES,
            "{label} reasoner decode peak ({peak_term}) exceeded 1024 B bound"
        );
        assert!(
            live_term <= charged_term,
            "{label} reasoner decode retained {live_term} live heap bytes while guard only holds {charged_term} bytes"
        );
        drop((decoded_term, held_term));
    }

    // 2. Multi-triple reference output (`(?s ex:p ?o) -> (?s ex:q ?o)` over 128 distinct
    //    subjects with subnormal double objects) under a tight finite cap that would
    //    expose cumulative 203 B/triple undercharging (~26 KiB across 128 triples).
    let expected_triples = subjects_per_sign * 2;
    let profile = Profile::Rules(
        "@prefix ex: <http://ex.org/> . [r: (?s ex:p ?o) -> (?s ex:q ?o)]".to_string(),
    );
    let probe_opts = ReasonOptions {
        max_memory: Some(2 << 20),
        ..ReasonOptions::default()
    };

    // Calibrate `infer_set_with_extras` peak, then run under that exact tight cap and
    // probe live physical bytes while BOTH `out_set` and `set_held` remain live.
    let cal_budget = Budget::new(Some(2 << 20));
    let (cal_set, cal_held, cal_rep) = crate::infer_set_with_extras(
        snap.clone(),
        &profile,
        &Extras::default(),
        &probe_opts,
        &cal_budget,
    )
    .unwrap();
    assert_eq!(cal_set.len(), expected_triples);
    let tight_set_cap = cal_rep.peak_bytes as usize;
    drop((cal_set, cal_held, cal_rep));

    let tight_set_budget = Budget::new(Some(tight_set_cap));
    let tight_set_opts = ReasonOptions {
        max_memory: Some(tight_set_cap),
        ..ReasonOptions::default()
    };
    let before_set = crate::alloc_probe::live_bytes();
    let (out_set, set_held, rep_set) = crate::infer_set_with_extras(
        snap.clone(),
        &profile,
        &Extras::default(),
        &tight_set_opts,
        &tight_set_budget,
    )
    .unwrap();
    assert_eq!(out_set.len(), expected_triples);
    drop(rep_set);
    let live_set = (crate::alloc_probe::live_bytes() - before_set).max(0) as usize;
    assert!(
        live_set <= set_held.bytes(),
        "multi-triple reference set retained {live_set} physical bytes vs {} settled guard bytes",
        set_held.bytes()
    );
    let remaining_set = tight_set_budget.available();
    let follow_set = Held::try_new_exact(&tight_set_budget, remaining_set).unwrap();
    assert!(
        live_set + follow_set.bytes() <= tight_set_cap,
        "physical live set ({live_set}) + follow-on admission ({}) must not exceed cap ({tight_set_cap})",
        follow_set.bytes()
    );
    drop((follow_set, out_set, set_held));

    // Verify `infer_with_extras` vector output stays physically within its tight cap
    // and refuses cleanly just below its exact peak.
    let (_, cal_vec_rep) =
        crate::infer_with_extras(snap.clone(), &profile, &Extras::default(), &probe_opts).unwrap();
    let cal_vec_cap = cal_vec_rep.peak_bytes as usize;
    let tight_vec_ok_opts = ReasonOptions {
        max_memory: Some(cal_vec_cap),
        ..ReasonOptions::default()
    };
    let before_vec = crate::alloc_probe::live_bytes();
    let (out_vec, rep_vec) = crate::infer_with_extras(
        snap.clone(),
        &profile,
        &Extras::default(),
        &tight_vec_ok_opts,
    )
    .unwrap();
    assert_eq!(out_vec.len(), expected_triples);
    let vec_peak = rep_vec.peak_bytes as usize;
    drop(rep_vec);
    let live_vec = (crate::alloc_probe::live_bytes() - before_vec).max(0) as usize;
    assert!(
        live_vec <= vec_peak,
        "multi-triple reference vector retained {live_vec} physical bytes above reported peak {vec_peak}"
    );
    drop(out_vec);

    let tight_vec_opts = ReasonOptions {
        max_memory: Some(vec_peak.saturating_sub(256)),
        ..ReasonOptions::default()
    };
    let err_vec =
        crate::infer_with_extras(snap, &profile, &Extras::default(), &tight_vec_opts).unwrap_err();
    assert!(
        err_vec
            .downcast_ref::<crate::budget::MemoryExceeded>()
            .is_some(),
        "multi-triple infer_with_extras under tight cap must return MemoryExceeded, got: {err_vec:#}"
    );
}

#[test]
fn r6_p1_cloned_one_key_rule_program_and_live_guard_follow_on() {
    let control = Control::none();

    // 1. Cloned 1-key `RuleProgram`: resolve at `snap1` (where `ex:p` is stored and only
    //    `ex:c0` is local -> 1 local key), clone (`keys.capacity() == 1`), then resolve at
    //    empty `snap2` where `ex:p` becomes the 2nd local key (`Vec` grows 1 -> 4).
    let store1 = Store::in_memory(StoreOptions::default());
    {
        let mut txn = store1.write();
        let mut labels = std::collections::HashMap::new();
        let q = Quad::new(
            NamedNode::new_unchecked("http://ex.org/seed"),
            NamedNode::new_unchecked("http://ex.org/p"),
            Term::NamedNode(NamedNode::new_unchecked("http://ex.org/v")),
            GraphName::DefaultGraph,
        );
        let enc = txn.encode_quad(&q, &mut labels).unwrap();
        txn.insert(enc).unwrap();
        txn.commit().unwrap();
    }
    let snap1 = store1.snapshot();
    let cx1 = RuleCx {
        new: snap1.clone(),
        old: snap1.clone(),
        added: &[],
        removed: &[],
        control: &control,
    };
    let one_key_rules =
        crate::parse_rules("@prefix ex: <http://ex.org/> . [r: (?x ex:p ?y) -> (?x ex:c0 ?y)]")
            .unwrap();
    let (mut base_prog, mut base_held) =
        RuleProgram::new_budgeted(&one_key_rules, &Budget::unlimited()).unwrap();
    base_prog.begin_budgeted(&cx1, &mut base_held).unwrap();
    assert_eq!(base_prog.terms_key_count(), 1);

    let store2 = Store::in_memory(StoreOptions::default());
    let snap2 = store2.snapshot();
    let cx2 = RuleCx {
        new: snap2.clone(),
        old: snap2.clone(),
        added: &[],
        removed: &[],
        control: &control,
    };

    // Calibrate exact peak on a 16 KiB budget (1-byte `Budget` step).
    let mut probe_cloned = base_prog.clone();
    let probe_b = Budget::new(Some(16 << 10));
    let mut probe_h = Held::try_new(&probe_b, probe_cloned.heap_bytes()).unwrap();
    probe_cloned.begin_budgeted(&cx2, &mut probe_h).unwrap();
    assert_eq!(probe_cloned.terms_key_count(), 2);
    let exact_peak = probe_b.peak();

    // A cap of `exact_peak - 8` covers 1 -> 2 (+16 B) plus 8 B, but NOT 1 -> 4 (+32 B),
    // so `begin_budgeted` must refuse cleanly BEFORE mutating `cloned.terms`.
    let mut cloned = base_prog.clone();
    let tight_b = Budget::new(Some(exact_peak.saturating_sub(8)));
    let mut tight_h = Held::try_new(&tight_b, cloned.heap_bytes()).unwrap();
    let res = cloned.begin_budgeted(&cx2, &mut tight_h);
    assert!(
        res.unwrap_err()
            .downcast_ref::<crate::budget::MemoryExceeded>()
            .is_some(),
        "cloned 1-key RuleProgram must refuse when budget covers 1 -> 2 but not 1 -> 4"
    );
    assert_eq!(
        cloned.terms_key_count(),
        1,
        "cloned 1-key RuleProgram must not mutate local vocabulary on refusal"
    );

    let exact_b = Budget::new(Some(exact_peak));
    let mut exact_h = Held::try_new(&exact_b, cloned.heap_bytes()).unwrap();
    cloned
        .begin_budgeted(&cx2, &mut exact_h)
        .expect("cloned 1-key RuleProgram succeeds when full 1 -> 4 peak is available");
    assert_eq!(cloned.terms_key_count(), 2);
    assert_eq!(exact_h.bytes(), cloned.heap_bytes());

    // 2. Follow-on allocation against the ORIGINAL live 230-key `RuleProgram` guard on
    //    the same finite budget.
    let mut many_const_rules = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..230usize {
        many_const_rules.push_str(&format!("[r{i}: (?x ex:p ?y) -> (?x ex:k{i} ?y)]\n"));
    }
    let parsed = crate::parse_rules(&many_const_rules).unwrap();

    let cal_b = Budget::new(Some(512 << 10));
    let (mut cal_prog, mut cal_held) = RuleProgram::new_budgeted(&parsed, &cal_b).unwrap();
    cal_prog.begin_budgeted(&cx2, &mut cal_held).unwrap();
    let cap = cal_b.peak();
    drop((cal_prog, cal_held));

    let live_budget = Budget::new(Some(cap));
    let before_prog = crate::alloc_probe::live_bytes();
    let (mut prog, mut held) = RuleProgram::new_budgeted(&parsed, &live_budget).unwrap();
    prog.begin_budgeted(&cx2, &mut held).unwrap();
    let physical_prog = (crate::alloc_probe::live_bytes() - before_prog).max(0) as usize;

    assert!(prog.terms_key_count() >= 225);
    assert!(prog.terms_table_bytes() >= 14_864);
    assert_eq!(held.bytes(), prog.heap_bytes());
    assert!(
        physical_prog <= held.bytes(),
        "live 230-key RuleProgram physical heap ({physical_prog}) must not exceed its live guard ({})",
        held.bytes()
    );

    let avail = live_budget.available();
    assert!(
        Held::try_new(&live_budget, avail + 64).is_err(),
        "follow-on allocation past remaining headroom on the original live RuleProgram budget must fail"
    );
    let follow = Held::try_new_exact(&live_budget, avail).unwrap();
    assert!(
        physical_prog + follow.bytes() <= cap,
        "physical RuleProgram heap ({physical_prog}) + follow-on admission ({}) must fit within cap ({cap})",
        follow.bytes()
    );
    drop((follow, prog, held));
    assert_eq!(live_budget.used(), 0);
}

/// `canonicalValue` decodes its literal under the run's budget and admits the scratch of
/// its canonicalization before allocating any of it, so a stored literal larger than the
/// run's memory is refused without a copy of it, and decides its value under an ample
/// budget (item 518).
#[test]
fn canonical_value_refuses_a_large_literal_before_decoding_it() {
    let store = Store::in_memory(StoreOptions::default());
    let size = 1 << 20;
    let lit = oxrdf::Literal::new_typed_literal(
        format!("1.{}", "0".repeat(size)),
        oxrdf::vocab::xsd::DECIMAL,
    );
    let id = {
        let mut txn = store.write();
        let mut labels = std::collections::HashMap::new();
        let q = Quad::new(
            NamedNode::new_unchecked("http://ex.org/s"),
            NamedNode::new_unchecked("http://ex.org/p"),
            Term::Literal(lit),
            GraphName::DefaultGraph,
        );
        let enc = txn.encode_quad(&q, &mut labels).unwrap();
        txn.insert(enc).unwrap();
        txn.commit().unwrap();
        enc[2]
    };
    let snap = store.snapshot();
    let terms = crate::terms::Terms::new(snap.clone());
    terms.set_budget(&Budget::new(Some(size / 2))).unwrap();
    let (refused, peak, largest) =
        crate::alloc_probe::peak_and_largest_of(|| crate::builtins::canonical_id(&terms, id.0));
    assert!(refused.is_err(), "{refused:?}");
    assert!(
        peak < size / 4 && largest < size / 4,
        "the literal must be refused before it is decoded (peak={peak}, largest={largest})"
    );
    let terms = crate::terms::Terms::new(snap);
    let c = crate::builtins::canonical_id(&terms, id.0)
        .unwrap()
        .expect("a canonical integer");
    assert_eq!(
        terms.term(c),
        Some(Term::Literal(oxrdf::Literal::from(1i64)))
    );
}
