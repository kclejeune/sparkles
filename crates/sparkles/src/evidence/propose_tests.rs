use super::*;
use sparkles_core::evidence::{MethodRef, RecordKey, RecordVersion, prepare_input};
use std::sync::atomic::{AtomicUsize, Ordering};

fn iri(s: &str) -> NamedNode {
    NamedNode::new(s).unwrap()
}

fn key(s: &str) -> RecordKey {
    RecordKey::new(s).unwrap()
}

fn btree_total_charge<K, V>(n: usize) -> u64 {
    if n == 0 {
        return 0;
    }
    btree_insert_charge::<K, V>(true)
        .saturating_add(((n - 1) as u64).saturating_mul(btree_insert_charge::<K, V>(false)))
}

#[test]
fn admitted_containers_charge_exact_singleton_capacity_before_insert_and_release_on_drop() {
    let admit = |e: Error| e;
    let prep = Preparation::new(Control::none(), 64 * 1024).unwrap();
    let baseline = prep.available_bytes();
    let context_bytes = 64 * 1024 - baseline;
    let digest = Sha256Digest::of_bytes(b"1", &Control::none()).unwrap();
    let slot = std::mem::size_of::<ProposedStructured<'_>>() as u64;

    // Singleton AdmittedVec allocates exact capacity 1 and charges its exact bytes.
    {
        let mut vec: AdmittedVec<ProposedStructured<'_>> = AdmittedVec::new(&prep, &admit).unwrap();
        vec.push(
            &prep,
            ProposedStructured {
                key: "s0",
                pointer: "/a",
                value_digest: digest,
            },
            &admit,
        )
        .unwrap();
        assert_eq!(vec.values.capacity(), 1);
        assert_eq!(baseline - prep.available_bytes(), slot);
        // Second push grows capacity 1 -> 2 and settles to 2 slots after dropping old.
        vec.push(
            &prep,
            ProposedStructured {
                key: "s1",
                pointer: "/b",
                value_digest: digest,
            },
            &admit,
        )
        .unwrap();
        assert_eq!(vec.values.capacity(), 2);
        assert_eq!(baseline - prep.available_bytes(), slot * 2);
    }
    assert_eq!(prep.available_bytes(), baseline);

    // Vector growth must admit old + new capacity (1 + 2 = 3 slots) simultaneously:
    // refuse when the new 2-slot buffer fits inside the allowance by itself (3*slot - 1)
    // but old + new exceeds it, and succeed with 1 extra byte (3*slot).
    {
        let tight_peak = Preparation::new(Control::none(), context_bytes + slot * 3 - 1).unwrap();
        let mut vec: AdmittedVec<ProposedStructured<'_>> =
            AdmittedVec::new(&tight_peak, &admit).unwrap();
        vec.push(
            &tight_peak,
            ProposedStructured {
                key: "p0",
                pointer: "/a",
                value_digest: digest,
            },
            &admit,
        )
        .unwrap();
        assert_eq!(vec.values.capacity(), 1);
        let before_refusal = tight_peak.available_bytes();
        assert!(matches!(
            vec.push(
                &tight_peak,
                ProposedStructured {
                    key: "p1",
                    pointer: "/b",
                    value_digest: digest,
                },
                &admit,
            ),
            Err(Error::BudgetExceeded(_))
        ));
        assert_eq!(vec.len(), 1);
        assert_eq!(vec.values.capacity(), 1);
        assert_eq!(tight_peak.available_bytes(), before_refusal);
    }
    {
        let exact_peak = Preparation::new(Control::none(), context_bytes + slot * 3).unwrap();
        let exact_baseline = exact_peak.available_bytes();
        {
            let mut vec: AdmittedVec<ProposedStructured<'_>> =
                AdmittedVec::new(&exact_peak, &admit).unwrap();
            vec.push(
                &exact_peak,
                ProposedStructured {
                    key: "p0",
                    pointer: "/a",
                    value_digest: digest,
                },
                &admit,
            )
            .unwrap();
            vec.push(
                &exact_peak,
                ProposedStructured {
                    key: "p1",
                    pointer: "/b",
                    value_digest: digest,
                },
                &admit,
            )
            .unwrap();
            assert_eq!(vec.len(), 2);
            assert_eq!(vec.values.capacity(), 2);
            assert_eq!(exact_baseline - exact_peak.available_bytes(), slot * 2);
        }
        assert_eq!(exact_peak.available_bytes(), exact_baseline);
    }

    // AdmittedSet and AdmittedMap refuse before inserting when budget is too small.
    let tiny = Preparation::new(Control::none(), context_bytes + 64).unwrap();
    let mut set: AdmittedSet<&str> = AdmittedSet::new(&tiny, &admit).unwrap();
    assert!(matches!(
        set.insert("first", &admit),
        Err(Error::BudgetExceeded(_))
    ));
    assert!(set.values.is_empty());

    let mut map: AdmittedMap<&str, usize> = AdmittedMap::new(&tiny, &admit).unwrap();
    assert!(matches!(
        map.insert("first", 0, &admit),
        Err(Error::BudgetExceeded(_))
    ));
    assert!(map.values.is_empty());
}

#[test]
fn singleton_structured_groups_and_long_input_errors_respect_preparation_budget() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let principal = iri("urn:agent:budget");
    let digest = Sha256Digest::of_bytes(b"1", &Control::none()).unwrap();
    let settings = Settings {
        enabled: true,
        source_records: vec!["urn:ev:sources".into()],
        proposals: vec!["urn:ev:claims".into()],
        ..Default::default()
    };
    let opts = ProposalOptions {
        principal: &principal,
        idempotency_key: None,
        source_graph: None,
        proposal_graph: None,
        identity_graph: None,
    };

    // 1. 64 singleton structured groups: compute the exact admitted classification
    //    cost (all 5 populated index/dedup maps + outer vectors + 64 inner singleton
    //    group vectors). Setting the allowance 1 byte below that total admits every
    //    index map, outer vector and the first 63 inner singleton groups, so the 64th
    //    inner singleton group allocation decides refusal (`incomplete-evidence` with
    //    zero store reads). Adding 1 byte completes classification and reaches Phase 1.
    const N: usize = 64;
    let refs: Vec<EvidenceRefInput> = (0..N)
        .map(|i| EvidenceRefInput {
            version: RecordVersion::V1,
            key: key(&format!("sr-{i}")),
            occurrence_key: key(&format!("sr-{i}")),
            target: EvidenceRefTarget::Structured {
                revision: RecordRef::Existing(iri(&format!("urn:rev:singleton-{i}"))),
                pointer: "/x".into(),
                method: MethodRef {
                    method: iri(JSON_LEXICAL_UTF8_V1),
                    version: key(JSON_LEXICAL_UTF8_VERSION),
                },
                value_digest: digest,
            },
        })
        .collect();
    let input = EvidenceInput {
        references: refs,
        ..Default::default()
    };
    let prepared = prepare_input(&input, &Control::none()).unwrap();
    let plan = write::plan(
        &prepared,
        ds.dataset_id(),
        &settings,
        &opts,
        &Control::none(),
    )
    .unwrap();
    let context_bytes = 64 * 1024
        - Preparation::new(Control::none(), 64 * 1024)
            .unwrap()
            .available_bytes();
    let index_and_outer_bytes = context_bytes
        + btree_total_charge::<&str, &NamedNode>(N)
        + btree_total_charge::<&str, &EvidenceRefInput>(N)
        + btree_total_charge::<(&NamedNode, u32), ()>(N)
        + (N as u64) * (std::mem::size_of::<GenericReq<'_>>() as u64)
        + btree_total_charge::<&NamedNode, SelectionRequirements>(N)
        + btree_total_charge::<&NamedNode, usize>(N)
        + (N as u64) * (std::mem::size_of::<StructuredGroup<'_>>() as u64);
    let inner_singleton_bytes = (N as u64) * (std::mem::size_of::<ProposedStructured<'_>>() as u64);
    let exact_classified_bytes = index_and_outer_bytes + inner_singleton_bytes;

    let reads = AtomicUsize::new(0);
    let err = verify_requirements_with_memory(
        VerifyRequirementsRequest {
            catalog: None,
            main: &ds,
            logical: &ds,
            input: &input,
            plan: &plan,
            requirements: prepared.requirements(),
            control: &Control::none(),
            if_head: None,
        },
        &mut |_, _| {
            reads.fetch_add(1, Ordering::Relaxed);
            None
        },
        exact_classified_bytes - 1,
    )
    .unwrap_err();
    assert_eq!(err.code(), "incomplete-evidence");
    assert_eq!(reads.load(Ordering::Relaxed), 0);

    // One more byte admits the 64th inner singleton group, releases the index maps,
    // and enters Phase 1 (invoking `read` once before refusing with unavailable).
    let exact_reads = AtomicUsize::new(0);
    let exact_err = verify_requirements_with_memory(
        VerifyRequirementsRequest {
            catalog: None,
            main: &ds,
            logical: &ds,
            input: &input,
            plan: &plan,
            requirements: prepared.requirements(),
            control: &Control::none(),
            if_head: None,
        },
        &mut |_, _| {
            exact_reads.fetch_add(1, Ordering::Relaxed);
            None
        },
        exact_classified_bytes,
    )
    .unwrap_err();
    assert_eq!(exact_err.code(), "evidence-unavailable");
    assert_eq!(exact_reads.load(Ordering::Relaxed), 1);

    // 2. Unsupported normalization method carrying a long method IRI fails
    //    immediately with the input-only error without buffering deferred errors
    //    or reading the store, even under a tight 4 KiB budget.
    let long_method = iri(&format!(
        "urn:example:unsupported-{}",
        "m".repeat(16 * 1024)
    ));
    let long_input = EvidenceInput {
        references: vec![EvidenceRefInput {
            version: RecordVersion::V1,
            key: key("long-unsup"),
            occurrence_key: key("long-unsup"),
            target: EvidenceRefTarget::Structured {
                revision: RecordRef::Existing(iri("urn:rev:missing")),
                pointer: "/x".into(),
                method: MethodRef {
                    method: long_method,
                    version: key("v1"),
                },
                value_digest: digest,
            },
        }],
        ..Default::default()
    };
    let long_prepared = prepare_input(&long_input, &Control::none()).unwrap();
    let long_plan = write::plan(
        &long_prepared,
        ds.dataset_id(),
        &settings,
        &opts,
        &Control::none(),
    )
    .unwrap();
    let long_reads = AtomicUsize::new(0);
    let long_err = verify_requirements_with_memory(
        VerifyRequirementsRequest {
            catalog: None,
            main: &ds,
            logical: &ds,
            input: &long_input,
            plan: &long_plan,
            requirements: long_prepared.requirements(),
            control: &Control::none(),
            if_head: None,
        },
        &mut |_, _| {
            long_reads.fetch_add(1, Ordering::Relaxed);
            Some(Arc::new(GraphAccess::all()))
        },
        4 * 1024,
    )
    .unwrap_err();
    assert_eq!(long_err.code(), "incomplete-evidence");
    assert!(long_err.to_string().contains("not supported by this build"));
    assert_eq!(long_reads.load(Ordering::Relaxed), 0);
}

fn insert_managed_quads(ds: &Dataset, quads: Vec<oxrdf::Quad>) {
    let store = ds.store();
    let cap = store
        .managed_writer(OwnerKind::Evidence, Uuid::new_v4())
        .unwrap();
    let mut txn = store
        .try_write_with(
            sparkles_core::commit::CommitKind::Transaction,
            Default::default(),
        )
        .unwrap();
    txn.set_managed(cap).unwrap();
    let mut labels = std::collections::HashMap::new();
    for q in &quads {
        let ids = txn.encode_quad(q, &mut labels).unwrap();
        txn.insert(ids).unwrap();
    }
    txn.commit().unwrap();
}

fn configure_test_evidence(ds: &Dataset) -> (Settings, Uuid) {
    let settings = Settings {
        enabled: true,
        source_records: vec!["urn:ev:sources".into()],
        proposals: vec!["urn:ev:claims".into()],
        ..Default::default()
    };
    crate::evidence::configure(ds, &settings, &Control::none()).unwrap();
    let capability = ds
        .store()
        .managed_writer(OwnerKind::Evidence, Uuid::new_v4())
        .unwrap();
    let nonce = capability
        .protection("urn:ev:sources")
        .expect("sources protection nonce");
    (settings, nonce)
}

fn run_verify(
    ds: &Dataset,
    settings: &Settings,
    input: &EvidenceInput,
    memory_bytes: u64,
) -> Result<()> {
    let principal = iri("urn:agent:r4-test");
    let opts = ProposalOptions {
        principal: &principal,
        idempotency_key: None,
        source_graph: None,
        proposal_graph: None,
        identity_graph: None,
    };
    let prepared = prepare_input(input, &Control::none()).unwrap();
    let plan = write::plan(
        &prepared,
        ds.dataset_id(),
        settings,
        &opts,
        &Control::none(),
    )
    .unwrap();
    verify_requirements_with_memory(
        VerifyRequirementsRequest {
            catalog: None,
            main: ds,
            logical: ds,
            input,
            plan: &plan,
            requirements: prepared.requirements(),
            control: &Control::none(),
            if_head: None,
        },
        &mut |_, _| Some(Arc::new(GraphAccess::all())),
        memory_bytes,
    )
}

#[test]
fn proposal_single_read_for_incompatible_kind_fallback_and_mixed_passages() {
    use base64::Engine as _;
    use oxrdf::{Literal, Term};
    use sparkles_core::evidence::resolve::{
        kind_iri, literal_read_counts, reset_literal_read_counts,
    };

    const EV: &str = "urn:x-sparkles:evidence:";
    const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
    const PROV_DERIVED: &str = "http://www.w3.org/ns/prov#wasDerivedFrom";
    const OA: &str = "http://www.w3.org/ns/oa#";
    const XSD_INTEGER: &str = "http://www.w3.org/2001/XMLSchema#integer";
    const XSD_BASE64: &str = "http://www.w3.org/2001/XMLSchema#base64Binary";

    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let (settings, nonce) = configure_test_evidence(&ds);
    let sg = oxrdf::GraphName::NamedNode(iri("urn:ev:sources"));
    let q = |s: &NamedNode, p: &str, o: Term| oxrdf::Quad::new(s.clone(), iri(p), o, sg.clone());
    let lit = |v: &str| Term::Literal(Literal::new_simple_literal(v));
    let int_lit =
        |n: u64| Term::Literal(Literal::new_typed_literal(n.to_string(), iri(XSD_INTEGER)));

    let op = iri("urn:op:r4-reads");
    let rev_ok = iri("urn:rev:r4-ok");
    let rend_ok = iri("urn:rend:r4-ok");
    let rend_bad_shape = iri("urn:rend:r4-bad-shape");
    let rend_bad_shape_2 = iri("urn:rend:r4-bad-shape-2");
    let pass_ok_1 = iri("urn:pass:r4-ok-1");
    let sel_1 = iri("urn:sel:r4-ok-1");
    let pass_ok_2 = iri("urn:pass:r4-ok-2");
    let sel_2 = iri("urn:sel:r4-ok-2");

    let json = r#"{"score":42}"#;
    let json_digest = Sha256Digest::of_bytes(json.as_bytes(), &Control::none()).unwrap();
    let val_digest = Sha256Digest::of_bytes(b"42", &Control::none()).unwrap();
    let json_b64 = base64::engine::general_purpose::STANDARD.encode(json.as_bytes());
    let text = "single proposal read check";
    let d_single = Sha256Digest::of_bytes(b"single", &Control::none()).unwrap();
    let d_proposal = Sha256Digest::of_bytes(b"proposal", &Control::none()).unwrap();
    let d_read = Sha256Digest::of_bytes(b"read", &Control::none()).unwrap();

    insert_managed_quads(
        &ds,
        vec![
            q(&op, RDF_TYPE, iri(&format!("{EV}Operation")).into()),
            q(
                &op,
                &format!("{EV}datasetId"),
                lit(&ds.dataset_id().to_string()),
            ),
            q(
                &op,
                &format!("{EV}branchId"),
                lit(&ds.store().branch_id().to_string()),
            ),
            q(&op, &format!("{EV}commit"), int_lit(1)),
            q(
                &op,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            // Valid SourceRevision
            q(
                &rev_ok,
                RDF_TYPE,
                iri(kind_iri(RecordKind::SourceRevision)).into(),
            ),
            q(
                &rev_ok,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ),
            q(
                &rev_ok,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(
                &rev_ok,
                &format!("{EV}contentDigest"),
                lit(&json_digest.to_string()),
            ),
            q(
                &rev_ok,
                &format!("{EV}retainedBytes"),
                Term::Literal(Literal::new_typed_literal(json_b64, iri(XSD_BASE64))),
            ),
            // Valid Rendition
            q(
                &rend_ok,
                RDF_TYPE,
                iri(kind_iri(RecordKind::Rendition)).into(),
            ),
            q(
                &rend_ok,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ),
            q(
                &rend_ok,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(&rend_ok, PROV_DERIVED, rev_ok.clone().into()),
            q(&rend_ok, &format!("{EV}normalizedText"), lit(text)),
            // Wrong-shape Rendition (Vocab IRI under ev:normalizedText)
            q(
                &rend_bad_shape,
                RDF_TYPE,
                iri(kind_iri(RecordKind::Rendition)).into(),
            ),
            q(
                &rend_bad_shape,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ),
            q(
                &rend_bad_shape,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(&rend_bad_shape, PROV_DERIVED, rev_ok.clone().into()),
            q(
                &rend_bad_shape,
                &format!("{EV}normalizedText"),
                iri("urn:not:simple-literal").into(),
            ),
            // Second wrong-shape Rendition (for ordering between compatible & incompatible probes)
            q(
                &rend_bad_shape_2,
                RDF_TYPE,
                iri(kind_iri(RecordKind::Rendition)).into(),
            ),
            q(
                &rend_bad_shape_2,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ),
            q(
                &rend_bad_shape_2,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(&rend_bad_shape_2, PROV_DERIVED, rev_ok.clone().into()),
            q(
                &rend_bad_shape_2,
                &format!("{EV}normalizedText"),
                iri("urn:not:simple-literal-2").into(),
            ),
            // Existing passage 1 on rend_ok
            q(
                &pass_ok_1,
                RDF_TYPE,
                iri(kind_iri(RecordKind::Passage)).into(),
            ),
            q(
                &pass_ok_1,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ),
            q(
                &pass_ok_1,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(
                &pass_ok_1,
                &format!("{EV}sourceRevision"),
                rev_ok.clone().into(),
            ),
            q(
                &pass_ok_1,
                &format!("{OA}hasSource"),
                rend_ok.clone().into(),
            ),
            q(
                &pass_ok_1,
                &format!("{OA}hasSelector"),
                sel_1.clone().into(),
            ),
            q(&sel_1, &format!("{OA}start"), int_lit(0)),
            q(&sel_1, &format!("{OA}end"), int_lit(6)),
            q(
                &pass_ok_1,
                &format!("{EV}textDigest"),
                lit(&d_single.to_string()),
            ),
            // Existing passage 2 on rend_ok
            q(
                &pass_ok_2,
                RDF_TYPE,
                iri(kind_iri(RecordKind::Passage)).into(),
            ),
            q(
                &pass_ok_2,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ),
            q(
                &pass_ok_2,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(
                &pass_ok_2,
                &format!("{EV}sourceRevision"),
                rev_ok.clone().into(),
            ),
            q(
                &pass_ok_2,
                &format!("{OA}hasSource"),
                rend_ok.clone().into(),
            ),
            q(
                &pass_ok_2,
                &format!("{OA}hasSelector"),
                sel_2.clone().into(),
            ),
            q(&sel_2, &format!("{OA}start"), int_lit(7)),
            q(&sel_2, &format!("{OA}end"), int_lit(15)),
            q(
                &pass_ok_2,
                &format!("{EV}textDigest"),
                lit(&d_proposal.to_string()),
            ),
        ],
    );
    ds.store().compact().unwrap();

    // 1. Compatible rendition probe (rev_ok, rend_ok) followed by incompatible
    //    (rend_ok, rend_ok): fallback reuses the exact shape already checked by the
    //    incompatible probe -> 1 simple literal read total (not 2).
    let compat_then_incompat = EvidenceInput {
        passages: vec![
            PassageInput {
                version: RecordVersion::V1,
                key: key("p1"),
                revision: RecordRef::Existing(rev_ok.clone()),
                rendition: RecordRef::Existing(rend_ok.clone()),
                occurrence_key: key("p1"),
                start: 0,
                end: 6,
                text_digest: d_single,
                quote: Some("single".into()),
            },
            PassageInput {
                version: RecordVersion::V1,
                key: key("p2"),
                revision: RecordRef::Existing(rend_ok.clone()),
                rendition: RecordRef::Existing(rend_ok.clone()),
                occurrence_key: key("p2"),
                start: 0,
                end: 6,
                text_digest: d_single,
                quote: Some("single".into()),
            },
        ],
        ..Default::default()
    };
    reset_literal_read_counts();
    let err = run_verify(&ds, &settings, &compat_then_incompat, MEMORY_BYTES).unwrap_err();
    assert_eq!(err.code(), "immutable-record-conflict");
    assert_eq!(literal_read_counts(), (1, 0));

    // 2a. Earlier compatible probe on wrong-shape rendition T, then wrong-shape
    //     rendition B, then incompatible (T, T): carries forward T's exact
    //     Unavailable outcome at T's earlier position before B without rereading T
    //     or reading B.
    let earlier_bad_shape = EvidenceInput {
        passages: vec![
            PassageInput {
                version: RecordVersion::V1,
                key: key("p-bad-1"),
                revision: RecordRef::Existing(rev_ok.clone()),
                rendition: RecordRef::Existing(rend_bad_shape.clone()),
                occurrence_key: key("p-bad-1"),
                start: 0,
                end: 6,
                text_digest: d_single,
                quote: None,
            },
            PassageInput {
                version: RecordVersion::V1,
                key: key("p-bad-mid"),
                revision: RecordRef::Existing(rev_ok.clone()),
                rendition: RecordRef::Existing(rend_bad_shape_2.clone()),
                occurrence_key: key("p-bad-mid"),
                start: 0,
                end: 6,
                text_digest: d_single,
                quote: None,
            },
            PassageInput {
                version: RecordVersion::V1,
                key: key("p-bad-2"),
                revision: RecordRef::Existing(rend_bad_shape.clone()),
                rendition: RecordRef::Existing(rend_bad_shape.clone()),
                occurrence_key: key("p-bad-2"),
                start: 0,
                end: 6,
                text_digest: d_single,
                quote: None,
            },
        ],
        ..Default::default()
    };
    reset_literal_read_counts();
    let err = run_verify(&ds, &settings, &earlier_bad_shape, MEMORY_BYTES).unwrap_err();
    assert_eq!(err.code(), "evidence-unavailable");
    assert!(err.to_string().contains(rend_bad_shape.as_str()));
    assert_eq!(literal_read_counts(), (1, 0));

    // 2b. Earlier compatible probe on valid rendition T, then wrong-shape rendition B,
    //     then incompatible (T, T): fallback skips rereading T (cached Valid) and
    //     reports B's earlier `evidence-unavailable` before T's kind conflict
    //     (2 reads total: 1 for T, 1 for B).
    let valid_then_bad_then_incompat = EvidenceInput {
        passages: vec![
            PassageInput {
                version: RecordVersion::V1,
                key: key("p-ok-first"),
                revision: RecordRef::Existing(rev_ok.clone()),
                rendition: RecordRef::Existing(rend_ok.clone()),
                occurrence_key: key("p-ok-first"),
                start: 0,
                end: 6,
                text_digest: d_single,
                quote: Some("single".into()),
            },
            PassageInput {
                version: RecordVersion::V1,
                key: key("p-bad-second"),
                revision: RecordRef::Existing(rev_ok.clone()),
                rendition: RecordRef::Existing(rend_bad_shape.clone()),
                occurrence_key: key("p-bad-second"),
                start: 0,
                end: 6,
                text_digest: d_single,
                quote: None,
            },
            PassageInput {
                version: RecordVersion::V1,
                key: key("p-ok-incompat"),
                revision: RecordRef::Existing(rend_ok.clone()),
                rendition: RecordRef::Existing(rend_ok.clone()),
                occurrence_key: key("p-ok-incompat"),
                start: 0,
                end: 6,
                text_digest: d_single,
                quote: Some("single".into()),
            },
        ],
        ..Default::default()
    };
    reset_literal_read_counts();
    let err = run_verify(&ds, &settings, &valid_then_bad_then_incompat, MEMORY_BYTES).unwrap_err();
    assert_eq!(err.code(), "evidence-unavailable");
    assert!(err.to_string().contains(rend_bad_shape.as_str()));
    assert_eq!(literal_read_counts(), (2, 0));

    // 3. Symmetric structured compatible probe followed by incompatible rendition probe:
    //    exactly 1 typed literal read total.
    let struct_then_incompat = EvidenceInput {
        references: vec![EvidenceRefInput {
            version: RecordVersion::V1,
            key: key("s-ok"),
            occurrence_key: key("s-ok"),
            target: EvidenceRefTarget::Structured {
                revision: RecordRef::Existing(rev_ok.clone()),
                pointer: "/score".into(),
                method: MethodRef {
                    method: iri(JSON_LEXICAL_UTF8_V1),
                    version: key(JSON_LEXICAL_UTF8_VERSION),
                },
                value_digest: val_digest,
            },
        }],
        passages: vec![PassageInput {
            version: RecordVersion::V1,
            key: key("p-rev-as-rend"),
            revision: RecordRef::Existing(rev_ok.clone()),
            rendition: RecordRef::Existing(rev_ok.clone()),
            occurrence_key: key("p-rev-as-rend"),
            start: 0,
            end: 6,
            text_digest: d_single,
            quote: None,
        }],
        ..Default::default()
    };
    reset_literal_read_counts();
    let err = run_verify(&ds, &settings, &struct_then_incompat, MEMORY_BYTES).unwrap_err();
    assert_eq!(err.code(), "immutable-record-conflict");
    assert_eq!(literal_read_counts(), (0, 1));

    // 4. Mixed successful proposal creating a new passage from `rend_ok` AND
    //    referencing two existing passages on `rend_ok`: shares one single
    //    `ev:normalizedText` read across both selection forms.
    let mixed_ok = EvidenceInput {
        passages: vec![PassageInput {
            version: RecordVersion::V1,
            key: key("p-new"),
            revision: RecordRef::Existing(rev_ok.clone()),
            rendition: RecordRef::Existing(rend_ok.clone()),
            occurrence_key: key("p-new"),
            start: 16,
            end: 20,
            text_digest: d_read,
            quote: Some("read".into()),
        }],
        references: vec![
            EvidenceRefInput {
                version: RecordVersion::V1,
                key: key("ref-existing-1"),
                occurrence_key: key("ref-existing-1"),
                target: EvidenceRefTarget::Passage {
                    revision: RecordRef::Existing(rev_ok.clone()),
                    rendition: RecordRef::Existing(rend_ok.clone()),
                    passage: RecordRef::Existing(pass_ok_1.clone()),
                },
            },
            EvidenceRefInput {
                version: RecordVersion::V1,
                key: key("ref-existing-2"),
                occurrence_key: key("ref-existing-2"),
                target: EvidenceRefTarget::Passage {
                    revision: RecordRef::Existing(rev_ok.clone()),
                    rendition: RecordRef::Existing(rend_ok.clone()),
                    passage: RecordRef::Existing(pass_ok_2.clone()),
                },
            },
        ],
        ..Default::default()
    };
    reset_literal_read_counts();
    run_verify(&ds, &settings, &mixed_ok, MEMORY_BYTES).unwrap();
    assert_eq!(literal_read_counts(), (1, 0));
}

#[test]
fn proposal_phase2_budget_and_mixed_batch_wrong_shape_fallback_parity() {
    use base64::Engine as _;
    use oxrdf::{Literal, Term};
    use sparkles_core::evidence::resolve::kind_iri;

    const EV: &str = "urn:x-sparkles:evidence:";
    const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
    const PROV_DERIVED: &str = "http://www.w3.org/ns/prov#wasDerivedFrom";
    const XSD_INTEGER: &str = "http://www.w3.org/2001/XMLSchema#integer";
    const XSD_BASE64: &str = "http://www.w3.org/2001/XMLSchema#base64Binary";

    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let (settings, nonce) = configure_test_evidence(&ds);
    let sg = oxrdf::GraphName::NamedNode(iri("urn:ev:sources"));
    let q = |s: &NamedNode, p: &str, o: Term| oxrdf::Quad::new(s.clone(), iri(p), o, sg.clone());
    let lit = |v: &str| Term::Literal(Literal::new_simple_literal(v));
    let int_lit =
        |n: u64| Term::Literal(Literal::new_typed_literal(n.to_string(), iri(XSD_INTEGER)));

    let op = iri("urn:op:r4-budget");
    let rev_big = iri("urn:rev:r4-big");
    let rev_other = iri("urn:rev:r4-other");
    let rev_bad = iri("urn:rev:r4-wrong-shape");
    let rev_missing = iri("urn:rev:r4-missing");
    let rend_ok = iri("urn:rend:r4-budget-ok");

    // 180 KiB JSON -> ~240 KiB base64 literal (< 256 KiB Vec capacity): leaves a
    // ~52 KiB window where the reconstructed vocab key fits during literal-shape
    // checking (128 + 256 = 384 KiB peak), while the 180 KiB decoded buffer cannot
    // fit simultaneously alongside the 256 KiB live key (256 + 180 = 436 KiB).
    let json = format!(r#"{{"score":1,"pad":"{}"}}"#, "x".repeat(180 * 1024));
    let json_digest = Sha256Digest::of_bytes(json.as_bytes(), &Control::none()).unwrap();
    let val_digest = Sha256Digest::of_bytes(b"1", &Control::none()).unwrap();
    let json_b64 = base64::engine::general_purpose::STANDARD.encode(json.as_bytes());
    let text = "Release 1.2";
    let d_text = Sha256Digest::of_bytes(text.as_bytes(), &Control::none()).unwrap();

    let mut quads = vec![
        q(&op, RDF_TYPE, iri(&format!("{EV}Operation")).into()),
        q(
            &op,
            &format!("{EV}datasetId"),
            lit(&ds.dataset_id().to_string()),
        ),
        q(
            &op,
            &format!("{EV}branchId"),
            lit(&ds.store().branch_id().to_string()),
        ),
        q(&op, &format!("{EV}commit"), int_lit(1)),
        q(
            &op,
            &format!("{EV}graphProtection"),
            lit(&nonce.to_string()),
        ),
        q(
            &rev_big,
            RDF_TYPE,
            iri(kind_iri(RecordKind::SourceRevision)).into(),
        ),
        q(
            &rev_big,
            &format!("{EV}availabilityReceipt"),
            op.clone().into(),
        ),
        q(
            &rev_big,
            &format!("{EV}graphProtection"),
            lit(&nonce.to_string()),
        ),
        q(
            &rev_big,
            &format!("{EV}contentDigest"),
            lit(&json_digest.to_string()),
        ),
        q(
            &rev_big,
            &format!("{EV}retainedBytes"),
            Term::Literal(Literal::new_typed_literal(json_b64, iri(XSD_BASE64))),
        ),
        q(
            &rev_other,
            RDF_TYPE,
            iri(kind_iri(RecordKind::SourceRevision)).into(),
        ),
        q(
            &rev_other,
            &format!("{EV}availabilityReceipt"),
            op.clone().into(),
        ),
        q(
            &rev_other,
            &format!("{EV}graphProtection"),
            lit(&nonce.to_string()),
        ),
        q(
            &rev_other,
            &format!("{EV}contentDigest"),
            lit(&json_digest.to_string()),
        ),
        q(
            &rev_bad,
            RDF_TYPE,
            iri(kind_iri(RecordKind::SourceRevision)).into(),
        ),
        q(
            &rev_bad,
            &format!("{EV}availabilityReceipt"),
            op.clone().into(),
        ),
        q(
            &rev_bad,
            &format!("{EV}graphProtection"),
            lit(&nonce.to_string()),
        ),
        q(
            &rev_bad,
            &format!("{EV}contentDigest"),
            lit(&json_digest.to_string()),
        ),
        q(
            &rev_bad,
            &format!("{EV}retainedBytes"),
            iri("urn:not:base64-value").into(),
        ),
        q(
            &rend_ok,
            RDF_TYPE,
            iri(kind_iri(RecordKind::Rendition)).into(),
        ),
        q(
            &rend_ok,
            &format!("{EV}availabilityReceipt"),
            op.clone().into(),
        ),
        q(
            &rend_ok,
            &format!("{EV}graphProtection"),
            lit(&nonce.to_string()),
        ),
        q(&rend_ok, PROV_DERIVED, rev_big.clone().into()),
        q(&rend_ok, &format!("{EV}normalizedText"), lit(text)),
    ];
    // Isolate `rev_big`'s large base64 literal into its own front-coded Vocab block
    // so IRI lookups do not scan past the 240 KiB literal.
    let pad_sub = iri("urn:pad:vocab-blocks");
    for i in 0..32u32 {
        quads.push(q(
            &pad_sub,
            &format!("{EV}padBefore"),
            lit(&format!("a{i:02}")),
        ));
        quads.push(q(
            &pad_sub,
            &format!("{EV}padAfter"),
            lit(&format!("z{i:02}")),
        ));
    }
    insert_managed_quads(&ds, quads);
    ds.store().compact().unwrap();

    let two_struct = |b: &NamedNode| EvidenceInput {
        references: vec![
            EvidenceRefInput {
                version: RecordVersion::V1,
                key: key("s-a"),
                occurrence_key: key("s-a"),
                target: EvidenceRefTarget::Structured {
                    revision: RecordRef::Existing(rev_big.clone()),
                    pointer: "/score".into(),
                    method: MethodRef {
                        method: iri(JSON_LEXICAL_UTF8_V1),
                        version: key(JSON_LEXICAL_UTF8_VERSION),
                    },
                    value_digest: val_digest,
                },
            },
            EvidenceRefInput {
                version: RecordVersion::V1,
                key: key("s-b"),
                occurrence_key: key("s-b"),
                target: EvidenceRefTarget::Structured {
                    revision: RecordRef::Existing(b.clone()),
                    pointer: "/score".into(),
                    method: MethodRef {
                        method: iri(JSON_LEXICAL_UTF8_V1),
                        version: key(JSON_LEXICAL_UTF8_VERSION),
                    },
                    value_digest: val_digest,
                },
            },
        ],
        ..Default::default()
    };

    let scrub = |e: &Error, target: &NamedNode| {
        (
            e.code().to_string(),
            e.to_string().replace(target.as_str(), "TARGET"),
        )
    };

    // Find a budget in [4 KiB, 512 KiB] where:
    // - `(rev_big, rev_big)` fails in Phase 2 decoding with `incomplete-evidence`
    //   naming `rev_big`, AND
    // - `(rev_big, rev_missing)` succeeds at `rev_big`'s literal-shape check and
    //   returns `evidence-unavailable` naming `rev_missing`.
    let valid_pair = two_struct(&rev_big);
    let absent_pair = two_struct(&rev_missing);
    let wrong_shape_pair = two_struct(&rev_bad);

    let mut decode_refusal_budget = None;
    let mut key_refusal_budget = None;
    for kib in (128u64..=768).step_by(8) {
        let cap = kib * 1024;
        let absent_res = run_verify(&ds, &settings, &absent_pair, cap);
        let valid_res = run_verify(&ds, &settings, &valid_pair, cap);
        if let (Err(a_err), Err(v_err)) = (&absent_res, &valid_res) {
            if a_err.code() == "incomplete-evidence"
                && a_err.to_string().contains(rev_big.as_str())
                && key_refusal_budget.is_none()
            {
                key_refusal_budget = Some(cap);
            }
            if a_err.code() == "evidence-unavailable"
                && a_err.to_string().contains(rev_missing.as_str())
                && v_err.code() == "incomplete-evidence"
                && v_err.to_string().contains(rev_big.as_str())
            {
                decode_refusal_budget = Some(cap);
                break;
            }
        }
    }
    let decode_budget = decode_refusal_budget
        .expect("expected a budget admitting A's shape check but refusing A's decode buffer");
    let key_budget =
        key_refusal_budget.expect("expected a tighter budget refusing A's vocab key itself");

    // 1. Under `decode_budget`, Phase 2 decode refusal on A must still check B's
    //    deferred literal shape and match absent B byte for byte.
    let absent_err = run_verify(&ds, &settings, &absent_pair, decode_budget).unwrap_err();
    let bad_shape_err = run_verify(&ds, &settings, &wrong_shape_pair, decode_budget).unwrap_err();
    assert_eq!(absent_err.code(), "evidence-unavailable");
    assert_eq!(
        scrub(&bad_shape_err, &rev_bad),
        scrub(&absent_err, &rev_missing)
    );

    // 2. Under `key_budget` where A's vocab key itself does not fit, both absent B
    //    and wrong-shape B return identical `incomplete-evidence` naming A.
    let absent_key_err = run_verify(&ds, &settings, &absent_pair, key_budget).unwrap_err();
    let bad_key_err = run_verify(&ds, &settings, &wrong_shape_pair, key_budget).unwrap_err();
    assert_eq!(absent_key_err.code(), "incomplete-evidence");
    assert_eq!(bad_key_err.code(), "incomplete-evidence");
    assert_eq!(bad_key_err.to_string(), absent_key_err.to_string());

    // 3. Mixed-batch Phase 2 fallback dispatch: an earlier proposed passage that
    //    fails with `span-mismatch` (mismatched quote) or `invalid` (wrong revision)
    //    still runs `check_deferred_literal_shapes` on a later wrong-shape target B
    //    and matches absent B byte for byte.
    let mixed_bad_quote = |b: &NamedNode| EvidenceInput {
        passages: vec![PassageInput {
            version: RecordVersion::V1,
            key: key("p-bad-quote"),
            revision: RecordRef::Existing(rev_big.clone()),
            rendition: RecordRef::Existing(rend_ok.clone()),
            occurrence_key: key("p-bad-quote"),
            start: 0,
            end: 11,
            text_digest: d_text,
            quote: Some("Wrong quote".into()),
        }],
        references: vec![EvidenceRefInput {
            version: RecordVersion::V1,
            key: key("s-after-quote"),
            occurrence_key: key("s-after-quote"),
            target: EvidenceRefTarget::Structured {
                revision: RecordRef::Existing(b.clone()),
                pointer: "/score".into(),
                method: MethodRef {
                    method: iri(JSON_LEXICAL_UTF8_V1),
                    version: key(JSON_LEXICAL_UTF8_VERSION),
                },
                value_digest: val_digest,
            },
        }],
        ..Default::default()
    };
    let quote_absent =
        run_verify(&ds, &settings, &mixed_bad_quote(&rev_missing), MEMORY_BYTES).unwrap_err();
    let quote_bad =
        run_verify(&ds, &settings, &mixed_bad_quote(&rev_bad), MEMORY_BYTES).unwrap_err();
    assert_eq!(quote_absent.code(), "evidence-unavailable");
    assert_eq!(
        scrub(&quote_bad, &rev_bad),
        scrub(&quote_absent, &rev_missing)
    );

    let mixed_bad_rev = |b: &NamedNode| EvidenceInput {
        passages: vec![PassageInput {
            version: RecordVersion::V1,
            key: key("p-bad-rev"),
            revision: RecordRef::Existing(rev_other.clone()),
            rendition: RecordRef::Existing(rend_ok.clone()),
            occurrence_key: key("p-bad-rev"),
            start: 0,
            end: 11,
            text_digest: d_text,
            quote: Some(text.into()),
        }],
        references: vec![EvidenceRefInput {
            version: RecordVersion::V1,
            key: key("s-after-rev"),
            occurrence_key: key("s-after-rev"),
            target: EvidenceRefTarget::Structured {
                revision: RecordRef::Existing(b.clone()),
                pointer: "/score".into(),
                method: MethodRef {
                    method: iri(JSON_LEXICAL_UTF8_V1),
                    version: key(JSON_LEXICAL_UTF8_VERSION),
                },
                value_digest: val_digest,
            },
        }],
        ..Default::default()
    };
    let rev_absent =
        run_verify(&ds, &settings, &mixed_bad_rev(&rev_missing), MEMORY_BYTES).unwrap_err();
    let rev_bad_err =
        run_verify(&ds, &settings, &mixed_bad_rev(&rev_bad), MEMORY_BYTES).unwrap_err();
    assert_eq!(rev_absent.code(), "evidence-unavailable");
    assert_eq!(
        scrub(&rev_bad_err, &rev_bad),
        scrub(&rev_absent, &rev_missing)
    );

    // 4. Phase 1 fallback dispatch: wrong-shape target B before missing target M
    //    returns `evidence-unavailable` naming B (not M).
    let bad_before_missing = EvidenceInput {
        references: vec![
            EvidenceRefInput {
                version: RecordVersion::V1,
                key: key("s-first-bad"),
                occurrence_key: key("s-first-bad"),
                target: EvidenceRefTarget::Structured {
                    revision: RecordRef::Existing(rev_bad.clone()),
                    pointer: "/score".into(),
                    method: MethodRef {
                        method: iri(JSON_LEXICAL_UTF8_V1),
                        version: key(JSON_LEXICAL_UTF8_VERSION),
                    },
                    value_digest: val_digest,
                },
            },
            EvidenceRefInput {
                version: RecordVersion::V1,
                key: key("s-second-missing"),
                occurrence_key: key("s-second-missing"),
                target: EvidenceRefTarget::Structured {
                    revision: RecordRef::Existing(rev_missing.clone()),
                    pointer: "/score".into(),
                    method: MethodRef {
                        method: iri(JSON_LEXICAL_UTF8_V1),
                        version: key(JSON_LEXICAL_UTF8_VERSION),
                    },
                    value_digest: val_digest,
                },
            },
        ],
        ..Default::default()
    };
    let err = run_verify(&ds, &settings, &bad_before_missing, MEMORY_BYTES).unwrap_err();
    assert_eq!(err.code(), "evidence-unavailable");
    assert!(err.to_string().contains(rev_bad.as_str()));
}

/// Proposal verification drains many deferred existing passages across multiple renditions
/// in ascending requirement order with one `ev:normalizedText` read per rendition, preserving
/// first-error precedence and tight memory-budget refusals.
#[test]
fn proposal_drain_handles_many_deferred_passages_with_one_scan_per_rendition_and_first_error() {
    use oxrdf::{Literal, Term};
    use sparkles_core::evidence::resolve::{
        kind_iri, literal_read_counts, reset_literal_read_counts,
    };

    const EV: &str = "urn:x-sparkles:evidence:";
    const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
    const PROV_DERIVED: &str = "http://www.w3.org/ns/prov#wasDerivedFrom";
    const OA: &str = "http://www.w3.org/ns/oa#";
    const XSD_INTEGER: &str = "http://www.w3.org/2001/XMLSchema#integer";

    let _dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(_dir.path()).unwrap();
    let (settings, nonce) = configure_test_evidence(&ds);
    let sg = oxrdf::GraphName::NamedNode(iri("urn:ev:sources"));
    let op = iri("urn:op:drain-many");
    let rev = iri("urn:rev:drain-many");
    let q =
        |sub: &NamedNode, p: &str, o: Term| oxrdf::Quad::new(sub.clone(), iri(p), o, sg.clone());
    let lit = |v: &str| Term::Literal(Literal::new_simple_literal(v));
    let int_lit =
        |n: u64| Term::Literal(Literal::new_typed_literal(n.to_string(), iri(XSD_INTEGER)));

    let mut quads = vec![
        q(&op, RDF_TYPE, iri(&format!("{EV}Operation")).into()),
        q(
            &op,
            &format!("{EV}datasetId"),
            lit(&ds.dataset_id().to_string()),
        ),
        q(
            &op,
            &format!("{EV}branchId"),
            lit(&ds.store().branch_id().to_string()),
        ),
        q(&op, &format!("{EV}commit"), int_lit(1)),
        q(
            &op,
            &format!("{EV}graphProtection"),
            lit(&nonce.to_string()),
        ),
        q(
            &rev,
            RDF_TYPE,
            iri(kind_iri(RecordKind::SourceRevision)).into(),
        ),
        q(&rev, &format!("{EV}availabilityReceipt"), op.clone().into()),
        q(
            &rev,
            &format!("{EV}graphProtection"),
            lit(&nonce.to_string()),
        ),
    ];

    const RENDITIONS: usize = 8;
    const PER_RENDITION: usize = 25;
    let mut rends = Vec::with_capacity(RENDITIONS);
    for r in 0..RENDITIONS {
        let rend = iri(&format!("urn:rend:drain:{r}"));
        let text = format!("rendition-{r:02}: body text payload");
        quads.push(q(
            &rend,
            RDF_TYPE,
            iri(kind_iri(RecordKind::Rendition)).into(),
        ));
        quads.push(q(
            &rend,
            &format!("{EV}availabilityReceipt"),
            op.clone().into(),
        ));
        quads.push(q(
            &rend,
            &format!("{EV}graphProtection"),
            lit(&nonce.to_string()),
        ));
        quads.push(q(&rend, PROV_DERIVED, rev.clone().into()));
        quads.push(q(&rend, &format!("{EV}normalizedText"), lit(&text)));
        rends.push(rend);
    }

    let ok_digest = Sha256Digest::of_bytes(b"body", &Control::none()).unwrap();
    let bad_digest = Sha256Digest::of_bytes(b"XXXX", &Control::none()).unwrap();
    let mut ok_passages = Vec::with_capacity(RENDITIONS * PER_RENDITION);
    for k in 0..PER_RENDITION {
        for (r, rend) in rends.iter().enumerate() {
            let pass = iri(&format!("urn:pass:drain:{r}:{k}"));
            let sel = iri(&format!("urn:pass:drain:{r}:{k}#sel"));
            quads.push(q(
                &pass,
                RDF_TYPE,
                iri(kind_iri(RecordKind::Passage)).into(),
            ));
            quads.push(q(
                &pass,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ));
            quads.push(q(
                &pass,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ));
            quads.push(q(&pass, &format!("{EV}sourceRevision"), rev.clone().into()));
            quads.push(q(&pass, &format!("{OA}hasSource"), rend.clone().into()));
            quads.push(q(&pass, &format!("{OA}hasSelector"), sel.clone().into()));
            quads.push(q(&sel, &format!("{OA}start"), int_lit(14)));
            quads.push(q(&sel, &format!("{OA}end"), int_lit(18)));
            quads.push(q(
                &pass,
                &format!("{EV}textDigest"),
                lit(&ok_digest.to_string()),
            ));
            ok_passages.push((pass, rend.clone()));
        }
    }

    // Two invalid existing passages on different renditions to test first-error ordering.
    let mut bad_passages = Vec::new();
    for (idx, r) in [(0usize, 2usize), (1usize, 5usize)] {
        let pass = iri(&format!("urn:pass:drain:bad:{idx}"));
        let sel = iri(&format!("urn:pass:drain:bad:{idx}#sel"));
        let rend = &rends[r];
        quads.push(q(
            &pass,
            RDF_TYPE,
            iri(kind_iri(RecordKind::Passage)).into(),
        ));
        quads.push(q(
            &pass,
            &format!("{EV}availabilityReceipt"),
            op.clone().into(),
        ));
        quads.push(q(
            &pass,
            &format!("{EV}graphProtection"),
            lit(&nonce.to_string()),
        ));
        quads.push(q(&pass, &format!("{EV}sourceRevision"), rev.clone().into()));
        quads.push(q(&pass, &format!("{OA}hasSource"), rend.clone().into()));
        quads.push(q(&pass, &format!("{OA}hasSelector"), sel.clone().into()));
        quads.push(q(&sel, &format!("{OA}start"), int_lit(14)));
        quads.push(q(&sel, &format!("{OA}end"), int_lit(18)));
        quads.push(q(
            &pass,
            &format!("{EV}textDigest"),
            lit(&bad_digest.to_string()),
        ));
        bad_passages.push((pass, rend.clone()));
    }

    insert_managed_quads(&ds, quads);
    ds.store().compact().unwrap();

    // 1. All 200 valid deferred passages across 8 renditions verify in 8 literal reads.
    let valid_input = EvidenceInput {
        references: ok_passages
            .iter()
            .enumerate()
            .map(|(i, (pass, rend))| EvidenceRefInput {
                version: RecordVersion::V1,
                key: key(&format!("ref-ok-{i}")),
                occurrence_key: key(&format!("ref-ok-{i}")),
                target: EvidenceRefTarget::Passage {
                    revision: RecordRef::Existing(rev.clone()),
                    rendition: RecordRef::Existing(rend.clone()),
                    passage: RecordRef::Existing(pass.clone()),
                },
            })
            .collect(),
        ..Default::default()
    };
    reset_literal_read_counts();
    run_verify(&ds, &settings, &valid_input, MEMORY_BYTES).unwrap();
    assert_eq!(literal_read_counts(), (RENDITIONS, 0));

    // 2. First-error ordering: bad_passages[1] listed before bad_passages[0] reports
    //    bad_passages[1] even though its rendition index is larger.
    let ordered_bad = EvidenceInput {
        references: vec![
            EvidenceRefInput {
                version: RecordVersion::V1,
                key: key("ref-good"),
                occurrence_key: key("ref-good"),
                target: EvidenceRefTarget::Passage {
                    revision: RecordRef::Existing(rev.clone()),
                    rendition: RecordRef::Existing(ok_passages[0].1.clone()),
                    passage: RecordRef::Existing(ok_passages[0].0.clone()),
                },
            },
            EvidenceRefInput {
                version: RecordVersion::V1,
                key: key("ref-bad-first"),
                occurrence_key: key("ref-bad-first"),
                target: EvidenceRefTarget::Passage {
                    revision: RecordRef::Existing(rev.clone()),
                    rendition: RecordRef::Existing(bad_passages[1].1.clone()),
                    passage: RecordRef::Existing(bad_passages[1].0.clone()),
                },
            },
            EvidenceRefInput {
                version: RecordVersion::V1,
                key: key("ref-bad-second"),
                occurrence_key: key("ref-bad-second"),
                target: EvidenceRefTarget::Passage {
                    revision: RecordRef::Existing(rev.clone()),
                    rendition: RecordRef::Existing(bad_passages[0].1.clone()),
                    passage: RecordRef::Existing(bad_passages[0].0.clone()),
                },
            },
        ],
        ..Default::default()
    };
    let err = run_verify(&ds, &settings, &ordered_bad, MEMORY_BYTES).unwrap_err();
    assert_eq!(err.code(), "span-mismatch");
    assert!(
        err.to_string().contains(bad_passages[1].0.as_str()),
        "expected first bad passage, got: {err}"
    );
}

#[test]
fn proposal_drain_cache_refusal_fallback_reports_later_resolved_span_error() {
    use oxrdf::{Literal, Term};
    use sparkles_core::evidence::resolve::{
        kind_iri, literal_read_counts, reset_literal_read_counts,
    };

    const EV: &str = "urn:x-sparkles:evidence:";
    const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
    const PROV_DERIVED: &str = "http://www.w3.org/ns/prov#wasDerivedFrom";
    const OA: &str = "http://www.w3.org/ns/oa#";
    const XSD_INTEGER: &str = "http://www.w3.org/2001/XMLSchema#integer";
    // 3,000 valid passages + 1 trailing passage = 3,001 total (9,003 ExistingRecord
    // requirements < MAX_REFERENCES = 10,000; below the 3,584 hashbrown rehash threshold
    // and 4,096 slot doubling threshold). With a 1,215-byte source graph IRI and 10-byte
    // passage IRIs, each promoted passage adds +86 net bytes (~261 KiB over 3,000
    // promotions), placing Phase 2 cache admission well above both Phase 1 probing and
    // the single rendition text scan.
    const VALID_COUNT: usize = 3_000;

    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let sg_iri = format!("urn:ev:sources:{}", "g".repeat(1200));
    let settings = Settings {
        enabled: true,
        source_records: vec![sg_iri.clone()],
        proposals: vec!["urn:ev:claims".into()],
        ..Default::default()
    };
    crate::evidence::configure(&ds, &settings, &Control::none()).unwrap();
    let capability = ds
        .store()
        .managed_writer(OwnerKind::Evidence, Uuid::new_v4())
        .unwrap();
    let nonce = capability
        .protection(&sg_iri)
        .expect("sources protection nonce");

    let sg = oxrdf::GraphName::NamedNode(iri(&sg_iri));
    let q = |s: &NamedNode, p: &str, o: Term| oxrdf::Quad::new(s.clone(), iri(p), o, sg.clone());
    let lit = |v: &str| Term::Literal(Literal::new_simple_literal(v));
    let int_lit =
        |n: u64| Term::Literal(Literal::new_typed_literal(n.to_string(), iri(XSD_INTEGER)));

    let op = iri("urn:op:fb");
    let rev = iri("urn:rev:fb");
    let other_rev = iri("urn:rev:fb2");
    let rend = iri("urn:rend:fb");
    let text = "fallback-span-body-text";
    let ok_digest = Sha256Digest::of_bytes(b"body", &Control::none()).unwrap();
    let bad_digest = Sha256Digest::of_bytes(b"XXXX", &Control::none()).unwrap();

    let mut quads = vec![
        q(&op, RDF_TYPE, iri(&format!("{EV}Operation")).into()),
        q(
            &op,
            &format!("{EV}datasetId"),
            lit(&ds.dataset_id().to_string()),
        ),
        q(
            &op,
            &format!("{EV}branchId"),
            lit(&ds.store().branch_id().to_string()),
        ),
        q(&op, &format!("{EV}commit"), int_lit(1)),
        q(
            &op,
            &format!("{EV}graphProtection"),
            lit(&nonce.to_string()),
        ),
        q(
            &rev,
            RDF_TYPE,
            iri(kind_iri(RecordKind::SourceRevision)).into(),
        ),
        q(&rev, &format!("{EV}availabilityReceipt"), op.clone().into()),
        q(
            &rev,
            &format!("{EV}graphProtection"),
            lit(&nonce.to_string()),
        ),
        q(
            &other_rev,
            RDF_TYPE,
            iri(kind_iri(RecordKind::SourceRevision)).into(),
        ),
        q(
            &other_rev,
            &format!("{EV}availabilityReceipt"),
            op.clone().into(),
        ),
        q(
            &other_rev,
            &format!("{EV}graphProtection"),
            lit(&nonce.to_string()),
        ),
        q(&rend, RDF_TYPE, iri(kind_iri(RecordKind::Rendition)).into()),
        q(
            &rend,
            &format!("{EV}availabilityReceipt"),
            op.clone().into(),
        ),
        q(
            &rend,
            &format!("{EV}graphProtection"),
            lit(&nonce.to_string()),
        ),
        q(&rend, PROV_DERIVED, rev.clone().into()),
        q(&rend, &format!("{EV}normalizedText"), lit(text)),
    ];

    let mut push_passage = |pass: &NamedNode, sel: &NamedNode, digest: &Sha256Digest| {
        quads.push(q(pass, RDF_TYPE, iri(kind_iri(RecordKind::Passage)).into()));
        quads.push(q(
            pass,
            &format!("{EV}availabilityReceipt"),
            op.clone().into(),
        ));
        quads.push(q(
            pass,
            &format!("{EV}graphProtection"),
            lit(&nonce.to_string()),
        ));
        quads.push(q(pass, &format!("{EV}sourceRevision"), rev.clone().into()));
        quads.push(q(pass, &format!("{OA}hasSource"), rend.clone().into()));
        quads.push(q(pass, &format!("{OA}hasSelector"), sel.clone().into()));
        quads.push(q(sel, &format!("{OA}start"), int_lit(14)));
        quads.push(q(sel, &format!("{OA}end"), int_lit(18)));
        quads.push(q(
            pass,
            &format!("{EV}textDigest"),
            lit(&digest.to_string()),
        ));
    };

    let mut valid_passages = Vec::with_capacity(VALID_COUNT);
    for i in 0..VALID_COUNT {
        let pass = iri(&format!("urn:p:{i:04}"));
        let sel = iri(&format!("urn:s:{i:04}"));
        push_passage(&pass, &sel, &ok_digest);
        valid_passages.push(pass);
    }
    let tail_valid = iri("urn:p:9998");
    let tail_bad = iri("urn:p:9999");
    push_passage(&tail_valid, &iri("urn:s:9998"), &ok_digest);
    push_passage(&tail_bad, &iri("urn:s:9999"), &bad_digest);

    insert_managed_quads(&ds, quads);
    ds.store().compact().unwrap();

    let make_ref = |k: &str, expected_rev: &NamedNode, pass: &NamedNode| EvidenceRefInput {
        version: RecordVersion::V1,
        key: key(k),
        occurrence_key: key(k),
        target: EvidenceRefTarget::Passage {
            revision: RecordRef::Existing(expected_rev.clone()),
            rendition: RecordRef::Existing(rend.clone()),
            passage: RecordRef::Existing(pass.clone()),
        },
    };

    // Point ref 0 at `other_rev` (valid existing SourceRevision, mismatched with passage 0's
    // `rev`). Once standalone drain completes all 895 cache promotions, the `PendingView`
    // drops (~150 KiB freed) and `verify_passage_reference` on ref 0 immediately returns
    // `"invalid"`. The transition from `"incomplete-evidence"` to `"invalid"` therefore
    // pinpoints the exact Phase 2 standalone cache-admission peak.
    let mut base_refs: Vec<EvidenceRefInput> = valid_passages
        .iter()
        .enumerate()
        .map(|(i, pass)| {
            make_ref(
                &format!("r{i:04}"),
                if i == 0 { &other_rev } else { &rev },
                pass,
            )
        })
        .collect();
    let mut control_refs = base_refs.clone();
    control_refs.push(make_ref("r9999", &rev, &tail_valid));
    let control_input = EvidenceInput {
        references: control_refs,
        ..Default::default()
    };

    let mut lo = 6 * 1024 * 1024u64;
    let mut hi = 16 * 1024 * 1024u64;
    let hi_err = run_verify(&ds, &settings, &control_input, hi).unwrap_err();
    assert_eq!(hi_err.code(), "invalid");
    assert!(
        hi_err.to_string().contains("another revision"),
        "expected verify_passage_reference mismatch at hi, got: {hi_err}"
    );
    while lo + 128 < hi {
        let mid = lo + (hi - lo) / 2;
        if run_verify(&ds, &settings, &control_input, mid)
            .unwrap_err()
            .code()
            == "invalid"
        {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let tight_cap = hi.saturating_sub(1024);

    reset_literal_read_counts();
    let valid_err = run_verify(&ds, &settings, &control_input, tight_cap).unwrap_err();
    assert_eq!(
        literal_read_counts(),
        (1, 0),
        "control run must finish Phase 1 and the single rendition scan before refusing cache admission"
    );
    assert_eq!(valid_err.code(), "incomplete-evidence");
    assert!(
        valid_err.to_string().contains("urn:p:")
            && !valid_err.to_string().contains(tail_valid.as_str()),
        "control run must fail Phase 2 cache admission on an earlier valid front (hi={hi}, tight={tight_cap}), got: {valid_err}"
    );

    // Test input: identical 3,580 valid fronts followed by a trailing passage with a bad
    // digest on the same rendition (same IRI lengths as control). Standalone drain hits
    // cache refusal on a valid front (with shape confirmed), and the terminal fallback
    // must advance past the retained valid fronts to report `tail_bad`'s `span-mismatch`.
    base_refs.push(make_ref("r9999", &rev, &tail_bad));
    let valid_then_bad_input = EvidenceInput {
        references: base_refs,
        ..Default::default()
    };

    reset_literal_read_counts();
    let fallback_err = run_verify(&ds, &settings, &valid_then_bad_input, tight_cap).unwrap_err();
    assert_eq!(literal_read_counts(), (1, 0));
    assert_eq!(
        fallback_err.code(),
        "span-mismatch",
        "terminal fallback must advance past cache-refused valid fronts to report the later span error (hi={hi}, tight={tight_cap}, ctrl={valid_err}), got: {fallback_err}"
    );
    assert!(
        fallback_err.to_string().contains(tail_bad.as_str()),
        "expected trailing bad passage in span error, got: {fallback_err}"
    );
}
