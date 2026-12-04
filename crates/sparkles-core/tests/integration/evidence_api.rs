//! Downstream-style compile and smoke tests asserting that `sparkles_core::evidence`
//! preserves its concrete `sparkles_core::Result<...>` and `&Control` signatures.

use oxrdf::{Literal, NamedNode, Quad, Term, Triple};
use sparkles_core::evidence::{
    CanonicalSettings, Confidence, ConflictMode, EvidenceInput, IdentityNamespace, PreparedInput,
    RecordKey, RecordKind, RecordVersion, SelectedJsonValue, Settings, Sha256Digest,
    canonical_term_digest, prepare_input, review, select_json_lexical_utf8, write,
};
use sparkles_core::{Result, task::Control};
use std::str::FromStr;
use uuid::Uuid;

#[test]
#[allow(clippy::type_complexity)]
fn evidence_public_api_preserves_core_result_and_control_signatures() {
    // Leaf / config types
    let _settings_from_slice: fn(&[u8], &Control) -> Result<Settings> = Settings::from_slice;
    let _settings_validate: fn(&Settings, &Control) -> Result<()> = Settings::validate;
    let _settings_canonical: fn(&Settings, &Control) -> Result<CanonicalSettings> =
        Settings::canonical;

    let _ns_new: fn(Uuid, NamedNode) -> Result<IdentityNamespace> = IdentityNamespace::new;
    let _ns_record_id: fn(
        &IdentityNamespace,
        RecordKind,
        &RecordKey,
        &RecordKey,
        &Control,
    ) -> Result<NamedNode> = IdentityNamespace::record_id;

    let _digest_of_bytes: fn(&[u8], &Control) -> Result<Sha256Digest> = Sha256Digest::of_bytes;
    let _digest_from_str: fn(&str) -> Result<Sha256Digest> = Sha256Digest::from_str;
    let _digest_try_from: fn(String) -> Result<Sha256Digest> = Sha256Digest::try_from;

    let _key_new: fn(String) -> Result<RecordKey> = RecordKey::new;
    let _key_validate: fn(&str) -> Result<()> = RecordKey::validate;
    let _key_try_from: fn(String) -> Result<RecordKey> = RecordKey::try_from;

    let _version_try_from: fn(u32) -> Result<RecordVersion> = RecordVersion::try_from;

    let _confidence_validate: fn(&Confidence, bool) -> Result<()> = Confidence::validate;

    // Top-level functions
    let _canonical_term: fn(&Term, &Control) -> Result<Sha256Digest> = canonical_term_digest;
    let _prepare: for<'a> fn(&'a EvidenceInput, &Control) -> Result<PreparedInput<'a>> =
        prepare_input;
    let _select_json: for<'a> fn(&'a str, &str, &Control) -> Result<SelectedJsonValue<'a>> =
        select_json_lexical_utf8;

    // Write types and functions
    let _write_plan: for<'i, 'o> fn(
        &PreparedInput<'i>,
        Uuid,
        &Settings,
        &write::ProposalOptions<'o>,
        &Control,
    ) -> Result<write::Plan> = write::plan;
    let _write_digest: fn(RecordKind, &[Triple], &Control) -> Result<Sha256Digest> =
        write::record_digest;
    let _write_legacy_digest: fn(RecordKind, &[Triple], &Control) -> Result<Sha256Digest> =
        write::legacy_record_digest;
    let _planned_matches: fn(&write::PlannedRecord, Sha256Digest, &Control) -> Result<bool> =
        write::PlannedRecord::matches_recorded_digest;
    let _plan_quads: fn(
        &write::Plan,
        &write::Stamp,
        fn(&NamedNode) -> Option<Uuid>,
        Option<Uuid>,
        &[bool],
    ) -> Result<Vec<Quad>> = write::Plan::quads;

    // Review types and functions
    let _review_digest: fn(&str, u32, &[review::DecisionInput], &Control) -> Result<Sha256Digest> =
        review::review_payload_digest;
    let _withdrawal_digest: fn(&[review::WithdrawalInput], &Control) -> Result<Sha256Digest> =
        review::withdrawal_payload_digest;
    let _rebuild_map_digest: fn(&str, Option<u32>, &Control) -> Result<Sha256Digest> =
        review::rebuild_map_payload_digest;
    let _reconcile_digest: fn(&str, Option<u32>, &Control) -> Result<Sha256Digest> =
        review::reconcile_payload_digest;
    let _decision_record: fn(
        Uuid,
        &NamedNode,
        Uuid,
        &str,
        u32,
        &review::DecisionInput,
        Option<&str>,
        &NamedNode,
        &Control,
    ) -> Result<write::PlannedRecord> = review::decision_record;
    let _support_record: fn(
        Uuid,
        &NamedNode,
        &str,
        &NamedNode,
        &NamedNode,
        &str,
        &NamedNode,
        &Triple,
        &[NamedNode],
        &NamedNode,
        &Control,
    ) -> Result<write::PlannedRecord> = review::support_record;
    let _support_iri: fn(Uuid, &NamedNode, &NamedNode, &Control) -> Result<NamedNode> =
        review::support_iri;
    let _withdrawal_record: fn(
        Uuid,
        &NamedNode,
        Uuid,
        &review::WithdrawalInput,
        &NamedNode,
        &Control,
    ) -> Result<write::PlannedRecord> = review::withdrawal_record;
    let _projection_record: fn(
        Uuid,
        &str,
        u32,
        &NamedNode,
        ConflictMode,
        review::ProjectionNonces,
        &NamedNode,
        &Control,
    ) -> Result<write::PlannedRecord> = review::projection_record;
    let _projection_iri: fn(Uuid, &str, u32, &Control) -> Result<NamedNode> =
        review::projection_iri;
    let _reconciled_projection_iri: fn(
        Uuid,
        &str,
        u32,
        review::ProjectionNonces,
        Uuid,
        &Control,
    ) -> Result<NamedNode> = review::reconciled_projection_iri;
    let _reconciled_projection_record: fn(
        Uuid,
        &str,
        u32,
        &NamedNode,
        ConflictMode,
        review::ProjectionNonces,
        Uuid,
        &[NamedNode],
        &NamedNode,
        &Control,
    ) -> Result<write::PlannedRecord> = review::reconciled_projection_record;
    let _map_iri: fn(Uuid, &str, u64, &Control) -> Result<NamedNode> = review::map_iri;
    let _map_record: fn(
        Uuid,
        &review::MapRevision<'_>,
        &NamedNode,
        &Control,
    ) -> Result<write::PlannedRecord> = review::map_record;
    let _batch_quads: fn(
        &review::Batch,
        &write::Stamp,
        fn(&NamedNode) -> Option<Uuid>,
        &[bool],
    ) -> Result<Vec<Quad>> = review::Batch::quads;

    // Struct literal ergonomics without explicit type annotations on callers.
    let confidence = Confidence {
        scale: NamedNode::new_unchecked("urn:ordinal"),
        value: Literal::new_simple_literal("high"),
        evaluator: NamedNode::new_unchecked("urn:evaluator"),
        method: None,
    };
    confidence.validate(false).unwrap();
    let settings = Settings::default();
    let canonical = settings.canonical(&Control::none()).unwrap();
    assert_eq!(
        canonical.digest(),
        Sha256Digest::of_bytes(canonical.bytes(), &Control::none()).unwrap()
    );
}

#[test]
fn evidence_enum_variants_are_directly_importable() {
    use sparkles_core::evidence::EvidenceRefTarget::{Passage, StoredFact, Structured};
    use sparkles_core::evidence::RecordRef::{Existing, Local};
    use sparkles_core::evidence::RenditionContent::{
        MetadataOnly as RenditionMetadataOnly, NormalizedText, RetainedBytes,
    };
    use sparkles_core::evidence::SourceContent::{MetadataOnly, Retained};
    use sparkles_core::evidence::write::ExistingRecord::{Absent, Many, Present};
    use sparkles_core::evidence::{GraphIdentity, MethodRef, StoredFactRef};

    let digest = Sha256Digest::of_bytes(b"payload", &Control::none()).unwrap();
    let iri = NamedNode::new_unchecked("urn:example:item");
    let local = Local(RecordKey::new("k1").unwrap());
    let existing = Existing(iri.clone());
    assert_ne!(local, existing);

    let _retained = Retained {
        bytes: b"payload".to_vec(),
        expected_digest: Some(digest),
    };
    let _meta = MetadataOnly { digest };

    let _norm = NormalizedText("hello".into());
    let _bytes = RetainedBytes(vec![1, 2, 3]);
    let _rend_meta = RenditionMetadataOnly(digest);

    let _passage = Passage {
        revision: local.clone(),
        rendition: existing.clone(),
        passage: local.clone(),
    };
    let _structured = Structured {
        revision: local,
        pointer: "/a".into(),
        method: MethodRef {
            method: iri.clone(),
            version: RecordKey::new("1").unwrap(),
        },
        value_digest: digest,
    };
    let _stored_fact = StoredFact(StoredFactRef {
        dataset: Uuid::nil(),
        branch: Uuid::nil(),
        commit: 1,
        graph: GraphIdentity::Default,
        expected: Triple::new(iri.clone(), iri.clone(), iri.clone()),
        anchor: None,
    });

    let _absent = Absent;
    let _many = Many;
    let _present = Present {
        graph: iri,
        digest: Some(digest),
        authenticated: true,
    };
}
