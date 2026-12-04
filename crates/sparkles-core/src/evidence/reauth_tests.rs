use super::*;
use crate::store::{Store, StoreOptions};

#[test]
fn discover_records_charges_long_iris_to_preparation() {
    let store = Store::in_memory(StoreOptions::default());
    let g = NamedNode::new_unchecked("urn:ev:claims");
    let claim_class = NamedNode::new_unchecked(kind_iri(RecordKind::Claim));
    let mut t = store.write();
    let mut labels = std::collections::HashMap::new();
    for i in 0..40 {
        let long_iri = NamedNode::new_unchecked(format!("urn:long:{i}:{}", "a".repeat(2048)));
        let q = Quad::new(
            long_iri,
            rdf_type(),
            claim_class.clone(),
            GraphName::NamedNode(g.clone()),
        );
        let ids = t.encode_quad(&q, &mut labels).unwrap();
        t.insert(ids).unwrap();
    }
    t.commit().unwrap();
    let snap = store.snapshot();
    // A tight 16 KiB budget must reject 40 x 2 KiB IRIs during charged discovery.
    let tight = Preparation::new(Control::none(), 16 << 10).unwrap();
    let mut reads = Reads::new(&tight, &snap);
    let err = match discover_records(&mut reads, &g, MAX_REAUTHENTICATE) {
        Err(e) => e,
        Ok((found, _)) => {
            panic!("expected incomplete-evidence, got {} records", found.len())
        }
    };
    assert!(
        matches!(
            err,
            Error::Managed(ref m) if m.kind == ManagedErrorKind::IncompleteEvidence
        ),
        "got {err:?}"
    );
    // A generous budget succeeds and keeps its reservation alive.
    let roomy = Preparation::new(Control::none(), 4 << 20).unwrap();
    let mut reads = Reads::new(&roomy, &snap);
    let (found, held) = discover_records(&mut reads, &g, MAX_REAUTHENTICATE).unwrap();
    assert_eq!(found.len(), 40);
    assert!(held.bytes() >= 40 * 2048);
}

#[test]
fn scan_subject_pairs_keeps_reservation_alive_while_pairs_live() {
    let store = Store::in_memory(StoreOptions::default());
    let g = NamedNode::new_unchecked("urn:ev:claims");
    let s = NamedNode::new_unchecked("urn:ev:subject:pairs");
    let mut t = store.write();
    let mut labels = std::collections::HashMap::new();
    for i in 0..300 {
        let q = Quad::new(
            s.clone(),
            NamedNode::new_unchecked(format!("urn:p:{i}")),
            Literal::new_simple_literal(format!("v{i}")),
            GraphName::NamedNode(g.clone()),
        );
        let ids = t.encode_quad(&q, &mut labels).unwrap();
        t.insert(ids).unwrap();
    }
    t.commit().unwrap();
    let snap = store.snapshot();
    let prep = Preparation::new(Control::none(), 4 << 20).unwrap();
    let mut reads = Reads::new(&prep, &snap);
    let (pairs, held, more) =
        scan_subject_pairs(&mut reads, s.as_str(), g.as_str(), MAX_RECORD_TRIPLES).unwrap();
    assert!(!more);
    assert_eq!(pairs.len(), 300);
    assert!(
        held.bytes() >= (pairs.len() * std::mem::size_of::<(Id, Id)>()) as u64,
        "expected held bytes to cover live pairs vector, got {}",
        held.bytes()
    );
    let used_with_pairs = prep.inner_used();
    drop(pairs);
    drop(held);
    assert!(prep.inner_used() < used_with_pairs);
}

#[test]
fn structured_reference_json_budget_exhaustion_classifies_as_incomplete_evidence() {
    let store = Store::in_memory(StoreOptions::default());
    let g = NamedNode::new_unchecked("urn:ev:claims");
    let rev = NamedNode::new_unchecked("urn:rev:big");
    let sref = NamedNode::new_unchecked("urn:sref:big");
    // Build a valid JSON object with many unique keys (~40 KiB) so base64 decoding
    // plus JSON key tracking exceeds a tight 80 KiB shared preparation allowance.
    let mut json = String::from("{");
    for i in 0..1200 {
        if i > 0 {
            json.push(',');
        }
        json.push_str(&format!("\"key_{i:04}_padding_padding\":{i}"));
    }
    json.push('}');
    let rev_digest = Sha256Digest::of_bytes(json.as_bytes(), &Control::none()).unwrap();
    let val_digest = Sha256Digest::of_bytes(b"0", &Control::none()).unwrap();
    let b64 = base64::engine::general_purpose::STANDARD.encode(json.as_bytes());
    let mut t = store.write();
    let mut labels = std::collections::HashMap::new();
    let gn = GraphName::NamedNode(g.clone());
    let quads = vec![
        Quad::new(
            rev.clone(),
            rdf_type(),
            NamedNode::new_unchecked(kind_iri(RecordKind::SourceRevision)),
            gn.clone(),
        ),
        Quad::new(
            rev.clone(),
            ev("contentDigest"),
            string(&rev_digest.to_string()),
            gn.clone(),
        ),
        Quad::new(
            rev.clone(),
            ev("retainedBytes"),
            Literal::new_typed_literal(b64, NamedNode::new_unchecked(XSD_BASE64)),
            gn.clone(),
        ),
        Quad::new(
            sref.clone(),
            rdf_type(),
            NamedNode::new_unchecked(kind_iri(RecordKind::EvidenceRef)),
            gn.clone(),
        ),
        Quad::new(
            sref.clone(),
            ev("jsonPointer"),
            string("/key_0000_padding_padding"),
            gn.clone(),
        ),
        Quad::new(
            sref.clone(),
            ev("valueDigest"),
            string(&val_digest.to_string()),
            gn.clone(),
        ),
        Quad::new(
            sref.clone(),
            ev("method"),
            NamedNode::new_unchecked(JSON_LEXICAL_UTF8_V1),
            gn.clone(),
        ),
        Quad::new(
            sref.clone(),
            ev("methodVersion"),
            string(JSON_LEXICAL_UTF8_VERSION),
            gn.clone(),
        ),
        Quad::new(sref.clone(), ev("sourceRevision"), rev.clone(), gn),
    ];
    for q in &quads {
        let ids = t.encode_quad(q, &mut labels).unwrap();
        t.insert(ids).unwrap();
    }
    t.commit().unwrap();
    let snap = store.snapshot();
    // Tight allowance: fits the base64 key + decoded JSON, then exhausts during JSON
    // key tracking under the shared Preparation -> must be `incomplete-evidence`,
    // never `immutable-record-conflict`.
    let tight = Preparation::new(Control::none(), 120 << 10).unwrap();
    let mut reads = Reads::new(&tight, &snap);
    let err = verify_structured_reference(&mut reads, &g, &sref, std::slice::from_ref(&g), "sref")
        .unwrap_err();
    match err {
        Error::Managed(m) => assert_eq!(m.code, "incomplete-evidence", "{m:?}"),
        other => panic!("expected incomplete-evidence, got {other:?}"),
    }
    // Generous allowance verifies cleanly.
    let roomy = Preparation::new(Control::none(), 8 << 20).unwrap();
    let mut reads = Reads::new(&roomy, &snap);
    verify_structured_reference(&mut reads, &g, &sref, std::slice::from_ref(&g), "sref").unwrap();
}

#[test]
fn absent_fragment_scans_do_not_grow_preparation_cache() {
    let store = Store::in_memory(StoreOptions::default());
    let g = NamedNode::new_unchecked("urn:ev:claims");
    let snap = store.snapshot();
    let prep = Preparation::new(Control::none(), 64 << 10).unwrap();
    let mut reads = Reads::new(&prep, &snap);
    // Scanning thousands of absent subject/fragment IRIs must not cache `None` in
    // `Reads::ids` or exhaust a 64 KiB budget.
    for i in 0..500 {
        for frag in FRAGMENTS {
            let sub = format!("urn:absent:record:{i:04}:{}#{frag}", "x".repeat(128));
            let (pairs, _held, more) =
                scan_subject_pairs(&mut reads, &sub, g.as_str(), 100).unwrap();
            assert!(pairs.is_empty());
            assert!(!more);
        }
    }
}

fn measured_quad_vec_bytes(quads: &[Quad], capacity: usize) -> u64 {
    let mut total = (capacity * std::mem::size_of::<Quad>()) as u64;
    for q in quads {
        total += match &q.subject {
            NamedOrBlankNode::NamedNode(n) => n.as_str().len() as u64,
            NamedOrBlankNode::BlankNode(b) => b.as_str().len() as u64,
        };
        total += q.predicate.as_str().len() as u64;
        total += match &q.object {
            Term::NamedNode(n) => n.as_str().len() as u64,
            Term::BlankNode(b) => b.as_str().len() as u64,
            Term::Literal(l) => {
                l.value().len() as u64
                    + l.language().map_or(0, |s| s.len() as u64)
                    + if l.datatype().as_str() == XSD_STRING {
                        0
                    } else {
                        l.datatype().as_str().len() as u64
                    }
            }
            Term::Triple(_) => 0,
        };
        total += match &q.graph_name {
            GraphName::NamedNode(n) => n.as_str().len() as u64,
            GraphName::BlankNode(b) => b.as_str().len() as u64,
            GraphName::DefaultGraph => 0,
        };
    }
    total
}

#[test]
fn build_quads_charged_bounds_long_graph_iri_with_distinct_receipts_within_64mib() {
    let long_graph = NamedNode::new_unchecked(format!("urn:ev:claims:{}", "g".repeat(4082)));
    assert_eq!(long_graph.as_str().len(), 4096);
    let op_iri = NamedNode::new_unchecked(format!("urn:uuid:{}", Uuid::new_v4()));
    let principal = NamedNode::new_unchecked("urn:x-sparkles:principal:admin");
    let digest = Sha256Digest::of_bytes(b"payload", &Control::none()).unwrap();
    let current_nonce = Uuid::new_v4();
    let stamp = Stamp {
        dataset: Uuid::new_v4(),
        branch: Uuid::new_v4(),
        commit: 42,
        time_ms: 1_700_000_000_000,
    };

    // 2,800 renewed records with distinct stale receipts and a 4,096-byte graph IRI:
    // six output quads per record own 68.8+ MiB of graph IRI strings alone, so the
    // shared 64 MiB preparation allowance MUST refuse before allocating output quads.
    let verified: Vec<VerifiedCandidate> = (0..2800)
        .map(|i| VerifiedCandidate {
            iri: NamedNode::new_unchecked(format!("urn:ev:claim:{i:04}")),
            kind: RecordKind::Claim,
            digest,
            receipt: NamedNode::new_unchecked(format!("urn:uuid:{}", Uuid::new_v4())),
            record_nonce: Uuid::new_v4(),
            operation_nonce: Uuid::new_v4(),
            already_authenticated: false,
        })
        .collect();
    let prep_64m = Preparation::new(Control::none(), super::super::resolve::MEMORY_BYTES).unwrap();
    let err = match build_quads_charged(
        &prep_64m,
        "graph",
        &op_iri,
        &principal,
        digest,
        Some("idempotency-key-1"),
        &long_graph,
        current_nonce,
        &stamp,
        &verified,
    ) {
        Err(e) => e,
        Ok((d, i, _)) => panic!(
            "expected incomplete-evidence, got {} deletes and {} inserts",
            d.len(),
            i.len()
        ),
    };
    assert!(
        matches!(
            err,
            Error::Managed(ref m) if m.kind == ManagedErrorKind::IncompleteEvidence
        ),
        "expected incomplete-evidence for 2,800 distinct stale receipts x 4 KiB graph IRI, got {err:?}"
    );

    // On a smaller mixed batch (distinct stale receipts, shared receipt, and an
    // already-authenticated record), the charged reservation must strictly cover both
    // pre-sized output vectors and every owned term string inside them.
    let shared_receipt = NamedNode::new_unchecked(format!("urn:uuid:{}", Uuid::new_v4()));
    let shared_old_nonce = Uuid::new_v4();
    let mut small = verified[..20].to_vec();
    for i in 20..25 {
        small.push(VerifiedCandidate {
            iri: NamedNode::new_unchecked(format!("urn:ev:shared:{i:04}")),
            kind: RecordKind::Claim,
            digest,
            receipt: shared_receipt.clone(),
            record_nonce: shared_old_nonce,
            operation_nonce: shared_old_nonce,
            already_authenticated: false,
        });
    }
    small.push(VerifiedCandidate {
        iri: NamedNode::new_unchecked("urn:ev:already:0001"),
        kind: RecordKind::Claim,
        digest,
        receipt: NamedNode::new_unchecked(format!("urn:uuid:{}", Uuid::new_v4())),
        record_nonce: current_nonce,
        operation_nonce: current_nonce,
        already_authenticated: true,
    });
    let prep_roomy =
        Preparation::new(Control::none(), super::super::resolve::MEMORY_BYTES).unwrap();
    let (deletes, inserts, held) = build_quads_charged(
        &prep_roomy,
        "graph",
        &op_iri,
        &principal,
        digest,
        Some("idempotency-key-small"),
        &long_graph,
        current_nonce,
        &stamp,
        &small,
    )
    .unwrap();
    assert_eq!(deletes.len(), deletes.capacity());
    assert_eq!(inserts.len(), inserts.capacity());
    let actual_bytes = measured_quad_vec_bytes(&deletes, deletes.capacity())
        + measured_quad_vec_bytes(&inserts, inserts.capacity());
    assert!(
        held.bytes() >= actual_bytes,
        "charged {} bytes < actual {} bytes",
        held.bytes(),
        actual_bytes
    );
}

#[test]
fn build_quads_charged_index_reservation_covers_single_candidate_buffers() {
    let graph = NamedNode::new_unchecked("urn:ev:claims");
    let op_iri = NamedNode::new_unchecked(format!("urn:uuid:{}", Uuid::new_v4()));
    let principal = NamedNode::new_unchecked("urn:x-sparkles:principal:admin");
    let digest = Sha256Digest::of_bytes(b"payload", &Control::none()).unwrap();
    let current_nonce = Uuid::new_v4();
    let old_nonce = Uuid::new_v4();
    let stamp = Stamp {
        dataset: Uuid::new_v4(),
        branch: Uuid::new_v4(),
        commit: 7,
        time_ms: 1_700_000_000_000,
    };
    let base_used = Preparation::new(Control::none(), 1 << 20)
        .unwrap()
        .inner_used();

    // Case 1: n = 1 renewed candidate with 1 stale receipt.
    let one_stale = vec![VerifiedCandidate {
        iri: NamedNode::new_unchecked("urn:ev:claim:one-stale"),
        kind: RecordKind::Claim,
        digest,
        receipt: NamedNode::new_unchecked(format!("urn:uuid:{}", Uuid::new_v4())),
        record_nonce: old_nonce,
        operation_nonce: old_nonce,
        already_authenticated: false,
    }];
    let stale_index_bytes = estimate_quad_index_bytes(&one_stale, current_nonce);
    let stale_index = index_verified_receipts(&one_stale, current_nonce);
    assert_eq!(stale_index.informed_by.capacity(), 1);
    assert_eq!(stale_index.ops_to_update.capacity(), 1);
    assert_eq!(stale_index.informed_by.len(), 1);
    assert_eq!(stale_index.ops_to_update.len(), 1);
    let stale_backing = (stale_index.informed_by.capacity() * std::mem::size_of::<&NamedNode>()
        + stale_index.ops_to_update.capacity() * std::mem::size_of::<StaleReceiptEntry<'_>>())
        as u64;
    assert!(
        stale_index_bytes >= stale_backing + 2 * INDEX_VEC_ALLOC_OVERHEAD,
        "index charge {stale_index_bytes} < backing {stale_backing} + overhead"
    );
    let stale_output_bytes =
        estimate_quad_output_bytes(&op_iri, &principal, None, &graph, &one_stale, &stale_index);

    // One byte shy of the index charge must refuse before allocating either index buffer.
    let prep_short_index =
        Preparation::new(Control::none(), base_used + stale_index_bytes - 1).unwrap();
    let err = match build_quads_charged(
        &prep_short_index,
        "graph",
        &op_iri,
        &principal,
        digest,
        None,
        &graph,
        current_nonce,
        &stamp,
        &one_stale,
    ) {
        Err(e) => e,
        Ok(_) => panic!("expected incomplete-evidence when short of index reservation"),
    };
    assert!(
        matches!(
            err,
            Error::Managed(ref m) if m.kind == ManagedErrorKind::IncompleteEvidence
        ),
        "got {err:?}"
    );
    assert_eq!(prep_short_index.inner_used(), base_used);

    // Exact combined budget admits both index and output reservations cleanly.
    let prep_exact = Preparation::new(
        Control::none(),
        base_used + stale_index_bytes + stale_output_bytes,
    )
    .unwrap();
    let (deletes, inserts, held) = build_quads_charged(
        &prep_exact,
        "graph",
        &op_iri,
        &principal,
        digest,
        None,
        &graph,
        current_nonce,
        &stamp,
        &one_stale,
    )
    .unwrap();
    assert_eq!(held.bytes(), stale_index_bytes + stale_output_bytes);
    assert_eq!(deletes.len(), deletes.capacity());
    assert_eq!(inserts.len(), inserts.capacity());

    // Case 2: n = 1 renewed candidate whose receipt nonce is already current.
    let one_current_receipt = vec![VerifiedCandidate {
        iri: NamedNode::new_unchecked("urn:ev:claim:one-current-receipt"),
        kind: RecordKind::Claim,
        digest,
        receipt: NamedNode::new_unchecked(format!("urn:uuid:{}", Uuid::new_v4())),
        record_nonce: old_nonce,
        operation_nonce: current_nonce,
        already_authenticated: false,
    }];
    let cur_index_bytes = estimate_quad_index_bytes(&one_current_receipt, current_nonce);
    let cur_index = index_verified_receipts(&one_current_receipt, current_nonce);
    assert_eq!(cur_index.informed_by.capacity(), 1);
    assert_eq!(cur_index.ops_to_update.capacity(), 0);
    assert!(
        cur_index_bytes >= (std::mem::size_of::<&NamedNode>() as u64) + INDEX_VEC_ALLOC_OVERHEAD
    );
    let prep_short_cur =
        Preparation::new(Control::none(), base_used + cur_index_bytes - 1).unwrap();
    let err = match build_quads_charged(
        &prep_short_cur,
        "graph",
        &op_iri,
        &principal,
        digest,
        None,
        &graph,
        current_nonce,
        &stamp,
        &one_current_receipt,
    ) {
        Err(e) => e,
        Ok(_) => panic!("expected incomplete-evidence for single informed-receipt buffer"),
    };
    assert!(
        matches!(
            err,
            Error::Managed(ref m) if m.kind == ManagedErrorKind::IncompleteEvidence
        ),
        "got {err:?}"
    );

    // Case 3: n = 1 already-authenticated candidate allocates zero index buffers.
    let one_already = vec![VerifiedCandidate {
        iri: NamedNode::new_unchecked("urn:ev:claim:already"),
        kind: RecordKind::Claim,
        digest,
        receipt: NamedNode::new_unchecked(format!("urn:uuid:{}", Uuid::new_v4())),
        record_nonce: current_nonce,
        operation_nonce: current_nonce,
        already_authenticated: true,
    }];
    assert_eq!(estimate_quad_index_bytes(&one_already, current_nonce), 0);
    let already_index = index_verified_receipts(&one_already, current_nonce);
    assert_eq!(already_index.informed_by.capacity(), 0);
    assert_eq!(already_index.ops_to_update.capacity(), 0);

    // Case 4: Unsorted duplicate receipts sort ascending and keep first-seen nonces
    // in place without growing capacity.
    let r_a = NamedNode::new_unchecked("urn:receipt:a");
    let r_b = NamedNode::new_unchecked("urn:receipt:b");
    let first_b_nonce = Uuid::new_v4();
    let second_b_nonce = Uuid::new_v4();
    let multi = vec![
        VerifiedCandidate {
            iri: NamedNode::new_unchecked("urn:ev:claim:m1"),
            kind: RecordKind::Claim,
            digest,
            receipt: r_b.clone(),
            record_nonce: first_b_nonce,
            operation_nonce: first_b_nonce,
            already_authenticated: false,
        },
        VerifiedCandidate {
            iri: NamedNode::new_unchecked("urn:ev:claim:m2"),
            kind: RecordKind::Claim,
            digest,
            receipt: r_a.clone(),
            record_nonce: old_nonce,
            operation_nonce: old_nonce,
            already_authenticated: false,
        },
        VerifiedCandidate {
            iri: NamedNode::new_unchecked("urn:ev:claim:m3"),
            kind: RecordKind::Claim,
            digest,
            receipt: r_b.clone(),
            record_nonce: second_b_nonce,
            operation_nonce: second_b_nonce,
            already_authenticated: false,
        },
    ];
    let multi_index = index_verified_receipts(&multi, current_nonce);
    assert_eq!(multi_index.informed_by.capacity(), 3);
    assert_eq!(multi_index.ops_to_update.capacity(), 3);
    assert_eq!(multi_index.informed_by, vec![&r_a, &r_b]);
    assert_eq!(
        multi_index
            .ops_to_update
            .iter()
            .map(|(op, _, nonce)| (*op, *nonce))
            .collect::<Vec<_>>(),
        vec![(&r_a, old_nonce), (&r_b, first_b_nonce)]
    );
}
