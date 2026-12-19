//! Evidence input models, deterministic preparation, and store-backed resolution and
//! publication.
//!
//! Pure data models, canonical hashing, preparation, settings, JSON selection, and
//! record/receipt encoding live in [`sparkles_evidence`] and are exposed here with
//! [`crate::Error`] and [`crate::task::Control`] signatures. Runtime resolution,
//! re-authentication, and store reads live in `resolve`, `reauth`, and `write`.

pub mod reauth;
pub mod resolve;
pub mod temporal;
pub mod write;

pub use sparkles_evidence::{
    ASSESSMENT_INPUT_KINDS, BlankAnchor, BoundaryInput, ClaimKind, ConflictMode, EvidenceRelation,
    FoldChoice, GraphIdentity, IdentityRelation, JSON_LEXICAL_UTF8_V1, JSON_LEXICAL_UTF8_VERSION,
    MAX_ASSESSMENT_INPUTS, MAX_CLAIMS, MAX_IDENTITIES, MAX_IDENTITY_ENTITIES, MAX_LINKS,
    MAX_POLICIES, MAX_POLICY_NAME_BYTES, MAX_POLICY_SCOPE, MAX_SETTINGS_BYTES,
    MAX_SETTINGS_GRAPH_IRI_BYTES, MAX_SETTINGS_GRAPHS, MIN_IDENTITY_ENTITIES, MatchingPolicy,
    NormalizationInput, NormalizationStatus, NormalizedSourceTime, NormalizedSourceTimes, Polarity,
    Policy, RecordKind, ResolutionRequirement, Scope, SourceMetadata, SourceTimes, StoredFactRef,
    ValidityInput,
};

use crate::{Error, Result, task::Control};
use oxrdf::{NamedNode, Term};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt, str::FromStr};
use uuid::Uuid;

/// Binds [`sparkles_evidence`] generic data models to `sparkles-core`'s concrete
/// primitive, error, and control types without duplicating model definitions or
/// cloning input payloads.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct CorePrimitives;

impl sparkles_evidence::Primitives for CorePrimitives {
    type Error = Error;
    type Control<'a> = &'a Control;
    type Version = RecordVersion;
    type Digest = Sha256Digest;
    type Key = RecordKey;
    type RecordRef = RecordRef;
    type SourceContent = SourceContent;
    type RenditionContent = RenditionContent;
    type EvidenceRefTarget = EvidenceRefTarget;
}

/// Version of the managed record encoding, independent of RDF resource revisions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub enum RecordVersion {
    V1,
}

impl TryFrom<u32> for RecordVersion {
    type Error = Error;
    fn try_from(version: u32) -> Result<Self> {
        sparkles_evidence::RecordVersion::try_from(version)?;
        Ok(Self::V1)
    }
}

impl From<RecordVersion> for u32 {
    fn from(_: RecordVersion) -> Self {
        1
    }
}

/// A full lowercase SHA-256 digest of one explicitly identified byte encoding.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Sha256Digest(sparkles_evidence::Sha256Digest);

impl Sha256Digest {
    #[inline]
    pub(crate) const fn from_digest_bytes(bytes: [u8; 32]) -> Self {
        Self(sparkles_evidence::Sha256Digest::from_digest_bytes(bytes))
    }

    #[inline]
    pub(crate) const fn from_evidence(inner: sparkles_evidence::Sha256Digest) -> Self {
        Self(inner)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) const fn to_evidence(self) -> sparkles_evidence::Sha256Digest {
        self.0
    }

    pub fn of_bytes(bytes: &[u8], control: &Control) -> Result<Self> {
        Ok(Self(sparkles_evidence::Sha256Digest::of_bytes(
            bytes, control,
        )?))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        self.0.as_bytes()
    }
}

impl AsRef<[u8; 32]> for Sha256Digest {
    #[inline]
    fn as_ref(&self) -> &[u8; 32] {
        self.0.as_bytes()
    }
}

impl From<[u8; 32]> for Sha256Digest {
    #[inline]
    fn from(bytes: [u8; 32]) -> Self {
        Self(sparkles_evidence::Sha256Digest::from_digest_bytes(bytes))
    }
}

impl FromStr for Sha256Digest {
    type Err = Error;
    fn from_str(value: &str) -> Result<Self> {
        Ok(Self(value.parse()?))
    }
}

impl TryFrom<String> for Sha256Digest {
    type Error = Error;
    fn try_from(value: String) -> Result<Self> {
        value.parse()
    }
}

impl From<Sha256Digest> for String {
    fn from(value: Sha256Digest) -> Self {
        value.to_string()
    }
}

impl fmt::Display for Sha256Digest {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, out)
    }
}

impl fmt::Debug for Sha256Digest {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, out)
    }
}

/// An importer key, never a global identity derived only from proposition text.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RecordKey(sparkles_evidence::RecordKey);

impl RecordKey {
    pub const MAX_BYTES: usize = sparkles_evidence::RecordKey::MAX_BYTES;

    /// Validate a record key's UTF-8 byte length without allocating an owned copy.
    pub fn validate(value: &str) -> Result<()> {
        Ok(sparkles_evidence::RecordKey::validate(value)?)
    }

    pub fn new(value: impl Into<String>) -> Result<Self> {
        Ok(Self(sparkles_evidence::RecordKey::new(value)?))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl AsRef<str> for RecordKey {
    #[inline]
    fn as_ref(&self) -> &str {
        self.0.as_str()
    }
}

impl TryFrom<String> for RecordKey {
    type Error = Error;
    fn try_from(value: String) -> Result<Self> {
        Self::new(value)
    }
}

impl From<RecordKey> for String {
    fn from(value: RecordKey) -> Self {
        String::from(value.0)
    }
}

/// Identity inputs supplied by the trusted importer host, not authentication proof.
#[derive(Clone, Debug)]
pub struct IdentityNamespace(sparkles_evidence::IdentityNamespace);

impl IdentityNamespace {
    pub fn new(dataset: Uuid, importer: NamedNode) -> Result<Self> {
        Ok(Self(sparkles_evidence::IdentityNamespace::new(
            dataset, importer,
        )?))
    }

    /// UUID-v5 over a versioned, length-framed tuple. No field is a separator.
    /// Equal proposition text is deliberately absent from occurrence identity.
    pub fn record_id(
        &self,
        kind: RecordKind,
        revision_key: &RecordKey,
        occurrence_key: &RecordKey,
        control: &Control,
    ) -> Result<NamedNode> {
        Ok(self
            .0
            .record_id(kind, &revision_key.0, &occurrence_key.0, control)?)
    }
}

/// Complete effective settings of the evidence profile, as `evidence.json` holds them.
/// Unknown fields are refused even while disabled. The roles added after the first
/// two default to empty, so an object that names only `sourceRecords` and `proposals`
/// still reads. Canonical bytes always name every field.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    pub format: u32,
    pub profile: u32,
    pub enabled: bool,
    /// Graphs of source revisions, renditions and passages.
    #[serde(deserialize_with = "sparkles_evidence::settings::graphs")]
    pub source_records: Vec<String>,
    /// Graphs of claim occurrences, evidence references and evidence links.
    #[serde(deserialize_with = "sparkles_evidence::settings::graphs")]
    pub proposals: Vec<String>,
    /// Graphs of review decisions.
    #[serde(default, deserialize_with = "sparkles_evidence::settings::graphs")]
    pub decisions: Vec<String>,
    /// Graphs of acceptance supports, which own projected triples.
    #[serde(default, deserialize_with = "sparkles_evidence::settings::graphs")]
    pub supports: Vec<String>,
    /// Graphs of identity proposals and resolution maps.
    #[serde(default, deserialize_with = "sparkles_evidence::settings::graphs")]
    pub identity: Vec<String>,
    /// Dedicated graphs of accepted projections. A projection graph has no other role.
    #[serde(default, deserialize_with = "sparkles_evidence::settings::graphs")]
    pub projections: Vec<String>,
    /// Named review policies of claims and assessments.
    #[serde(default, deserialize_with = "sparkles_evidence::settings::policies")]
    pub policies: BTreeMap<String, Policy>,
    /// Named matching policies of identity proposals. Their names share one namespace
    /// and one bound with `policies`.
    #[serde(default, deserialize_with = "sparkles_evidence::settings::policies")]
    pub matching_policies: BTreeMap<String, MatchingPolicy>,
}

impl Default for Settings {
    fn default() -> Self {
        Self::from_evidence(sparkles_evidence::Settings::default())
    }
}

impl Settings {
    fn from_evidence(inner: sparkles_evidence::Settings) -> Self {
        Self {
            format: inner.format,
            profile: inner.profile,
            enabled: inner.enabled,
            source_records: inner.source_records,
            proposals: inner.proposals,
            decisions: inner.decisions,
            supports: inner.supports,
            identity: inner.identity,
            projections: inner.projections,
            policies: inner.policies,
            matching_policies: inner.matching_policies,
        }
    }

    pub(crate) fn as_evidence_ref(&self) -> sparkles_evidence::settings::SettingsRef<'_> {
        sparkles_evidence::settings::SettingsRef {
            format: self.format,
            profile: self.profile,
            enabled: self.enabled,
            source_records: &self.source_records,
            proposals: &self.proposals,
            decisions: &self.decisions,
            supports: &self.supports,
            identity: &self.identity,
            projections: &self.projections,
            policies: &self.policies,
            matching_policies: &self.matching_policies,
        }
    }

    /// Decode a complete effective object with a version preflight, preserving
    /// duplicate-field refusal rather than first collapsing it into a JSON map.
    pub fn from_slice(bytes: &[u8], control: &Control) -> Result<Self> {
        Ok(Self::from_evidence(
            sparkles_evidence::Settings::from_slice(bytes, control)?,
        ))
    }

    /// Validate syntax, roles and policies. Collision with another owner, branch
    /// origins, caller grants and admission are deliberately not proved here.
    pub fn validate(&self, control: &Control) -> Result<()> {
        Ok(self.as_evidence_ref().validate(control)?)
    }

    /// Every graph of every role, sorted and without duplicates: the graphs the
    /// profile manages while it is enabled.
    pub fn managed_graphs(&self) -> Vec<String> {
        self.as_evidence_ref().managed_graphs()
    }

    /// Version 1 uses sorted graph sets and lexically ordered JSON object keys.
    /// Every field is explicit, including disabled/empty settings. IRI lexical
    /// values are preserved; cross-role overlap does not duplicate ownership.
    pub fn canonical(&self, control: &Control) -> Result<CanonicalSettings> {
        Ok(CanonicalSettings(
            self.as_evidence_ref().canonical(control)?,
        ))
    }
}

/// Canonical settings data, never an authenticated configuration or owner token.
/// Private fields keep the exact bytes, JSON value and digest consistent.
#[derive(Clone, Debug)]
pub struct CanonicalSettings(sparkles_evidence::CanonicalSettings);

impl CanonicalSettings {
    pub fn value(&self) -> &serde_json::Value {
        self.0.value()
    }

    pub fn bytes(&self) -> &[u8] {
        self.0.bytes()
    }

    pub fn digest(&self) -> Sha256Digest {
        Sha256Digest::from_evidence(self.0.digest())
    }
}

/// A batch-local alias or an existing record that still needs typed resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordRef {
    Local(RecordKey),
    Existing(NamedNode),
}

impl sparkles_evidence::AsRecordRef for RecordRef {
    #[inline]
    fn view(&self) -> sparkles_evidence::RecordRefView<'_> {
        match self {
            RecordRef::Local(key) => sparkles_evidence::RecordRefView::Local(key.as_str()),
            RecordRef::Existing(iri) => sparkles_evidence::RecordRefView::Existing(iri),
        }
    }
}

/// Exact retained bytes or explicit metadata-only availability.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceContent {
    Retained {
        bytes: Vec<u8>,
        expected_digest: Option<Sha256Digest>,
    },
    MetadataOnly {
        digest: Sha256Digest,
    },
}

impl sparkles_evidence::AsSourceContent<Sha256Digest> for SourceContent {
    #[inline]
    fn view(&self) -> sparkles_evidence::SourceContentView<'_, Sha256Digest> {
        match self {
            SourceContent::Retained {
                bytes,
                expected_digest,
            } => sparkles_evidence::SourceContentView::Retained {
                bytes,
                expected_digest: *expected_digest,
            },
            SourceContent::MetadataOnly { digest } => {
                sparkles_evidence::SourceContentView::MetadataOnly { digest: *digest }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenditionContent {
    NormalizedText(String),
    RetainedBytes(Vec<u8>),
    MetadataOnly(Sha256Digest),
}

impl sparkles_evidence::AsRenditionContent<Sha256Digest> for RenditionContent {
    #[inline]
    fn view(&self) -> sparkles_evidence::RenditionContentView<'_, Sha256Digest> {
        match self {
            RenditionContent::NormalizedText(text) => {
                sparkles_evidence::RenditionContentView::NormalizedText(text)
            }
            RenditionContent::RetainedBytes(bytes) => {
                sparkles_evidence::RenditionContentView::RetainedBytes(bytes)
            }
            RenditionContent::MetadataOnly(digest) => {
                sparkles_evidence::RenditionContentView::MetadataOnly(*digest)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EvidenceRefTarget {
    StoredFact(StoredFactRef),
    Passage {
        revision: RecordRef,
        rendition: RecordRef,
        passage: RecordRef,
    },
    Structured {
        revision: RecordRef,
        pointer: String,
        method: MethodRef,
        value_digest: Sha256Digest,
    },
}

impl sparkles_evidence::AsEvidenceRefTarget<CorePrimitives> for EvidenceRefTarget {
    #[inline]
    fn view(&self) -> sparkles_evidence::EvidenceRefTargetView<'_, CorePrimitives> {
        match self {
            EvidenceRefTarget::StoredFact(fact) => {
                sparkles_evidence::EvidenceRefTargetView::StoredFact(fact)
            }
            EvidenceRefTarget::Passage {
                revision,
                rendition,
                passage,
            } => sparkles_evidence::EvidenceRefTargetView::Passage {
                revision,
                rendition,
                passage,
            },
            EvidenceRefTarget::Structured {
                revision,
                pointer,
                method,
                value_digest,
            } => sparkles_evidence::EvidenceRefTargetView::Structured {
                revision,
                pointer,
                method,
                value_digest: *value_digest,
            },
        }
    }
}

pub type MethodRef = sparkles_evidence::MethodRef<CorePrimitives>;
pub type Confidence = sparkles_evidence::Confidence<CorePrimitives>;
pub type ConfidenceFacets = sparkles_evidence::ConfidenceFacets<CorePrimitives>;
pub type SourceLineage = sparkles_evidence::SourceLineage<CorePrimitives>;
pub type SourceRevisionInput = sparkles_evidence::SourceRevisionInput<CorePrimitives>;
pub type RenditionInput = sparkles_evidence::RenditionInput<CorePrimitives>;
pub type PassageInput = sparkles_evidence::PassageInput<CorePrimitives>;
pub type EvidenceRefInput = sparkles_evidence::EvidenceRefInput<CorePrimitives>;
pub type ClaimInput = sparkles_evidence::ClaimInput<CorePrimitives>;
pub type EvidenceLinkInput = sparkles_evidence::EvidenceLinkInput<CorePrimitives>;
pub type AssessmentInput = sparkles_evidence::AssessmentInput<CorePrimitives>;
pub type IdentityInput = sparkles_evidence::IdentityInput<CorePrimitives>;
pub type EvidenceInput = sparkles_evidence::EvidenceInput<CorePrimitives>;
pub type PreparedContent = sparkles_evidence::PreparedContent<CorePrimitives>;
pub type PreparedInput<'a> = sparkles_evidence::PreparedInput<'a, CorePrimitives>;
pub type SelectedJsonValue<'a> = sparkles_evidence::SelectedJsonValue<'a, CorePrimitives>;

/// Hash the exact RDF term encoding. This does not resolve or authenticate a fact.
/// Blank labels are scoped data and are not global entity identities or anchors.
pub fn canonical_term_digest(term: &Term, control: &Control) -> Result<Sha256Digest> {
    Ok(Sha256Digest::from_evidence(
        sparkles_evidence::canonical_term_digest(term, control)?,
    ))
}

/// Validate the candidate's local structure and hash its versioned data encoding.
/// Existing records, snapshots and structured values still require runtime resolution.
pub fn prepare_input<'a>(input: &'a EvidenceInput, control: &Control) -> Result<PreparedInput<'a>> {
    Ok(sparkles_evidence::prepare::prepare_input_with(
        input, control,
    )?)
}

/// Resolve a strict RFC 6901 pointer without reserializing JSON or rounding numbers.
pub fn select_json_lexical_utf8<'a>(
    source: &'a str,
    pointer: &str,
    control: &Control,
) -> Result<SelectedJsonValue<'a>> {
    Ok(sparkles_evidence::structured::select_json_lexical_utf8_as(
        source, pointer, control,
    )?)
}

/// Review decisions, acceptance supports, withdrawals, projections, and resolution maps
/// backed by [`sparkles_evidence::review`] with [`crate::Error`] and [`crate::task::Control`]
/// signatures.
pub mod review {
    use super::write::PlannedRecord;
    use super::{ConflictMode, CorePrimitives, Sha256Digest};
    use crate::{Result, task::Control};
    use oxrdf::{NamedNode, Triple};
    use uuid::Uuid;

    pub use sparkles_evidence::review::{
        BOUNDARY_PROTECTION, Disposition, INDEXED_PROJECTION, MAP_NONCE_PREDICATES, MAX_DECISIONS,
        MAX_EVIDENCE, MapNonces, MapRevision, NONCE_PREDICATES, POLICY_PREFIX, ProjectionNonces,
        boundary_protection, policy_iri, projection_index_quads, projection_output_index_iri,
        projection_policy_index_iri, projection_revision_index_iri,
    };

    pub type DecisionInput = sparkles_evidence::review::DecisionInput<CorePrimitives>;
    pub type WithdrawalInput = sparkles_evidence::review::WithdrawalInput<CorePrimitives>;
    pub type Batch = sparkles_evidence::review::Batch<CorePrimitives>;

    pub fn review_payload_digest(
        policy: &str,
        version: u32,
        decisions: &[DecisionInput],
        control: &Control,
    ) -> Result<Sha256Digest> {
        Ok(sparkles_evidence::review::review_payload_digest_with(
            policy, version, decisions, control,
        )?)
    }

    pub fn withdrawal_payload_digest(
        withdrawals: &[WithdrawalInput],
        control: &Control,
    ) -> Result<Sha256Digest> {
        Ok(sparkles_evidence::review::withdrawal_payload_digest_with(
            withdrawals,
            control,
        )?)
    }

    pub fn rebuild_map_payload_digest(
        policy: &str,
        version: Option<u32>,
        control: &Control,
    ) -> Result<Sha256Digest> {
        Ok(Sha256Digest::from_evidence(
            sparkles_evidence::review::rebuild_map_payload_digest(policy, version, control)?,
        ))
    }

    pub fn reconcile_payload_digest(
        policy: &str,
        version: Option<u32>,
        control: &Control,
    ) -> Result<Sha256Digest> {
        Ok(Sha256Digest::from_evidence(
            sparkles_evidence::review::reconcile_payload_digest(policy, version, control)?,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn decision_record(
        dataset: Uuid,
        principal: &NamedNode,
        operation: Uuid,
        policy: &str,
        version: u32,
        d: &DecisionInput,
        projection_note: Option<&str>,
        graph: &NamedNode,
        control: &Control,
    ) -> Result<PlannedRecord> {
        Ok(sparkles_evidence::review::decision_record_with(
            dataset,
            principal,
            operation,
            policy,
            version,
            d,
            projection_note,
            graph,
            control,
        )?)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn support_record(
        dataset: Uuid,
        principal: &NamedNode,
        key: &str,
        decision: &NamedNode,
        claim: &NamedNode,
        policy: &str,
        output: &NamedNode,
        triple: &Triple,
        conflicts: &[NamedNode],
        graph: &NamedNode,
        control: &Control,
    ) -> Result<PlannedRecord> {
        Ok(sparkles_evidence::review::support_record_with(
            dataset, principal, key, decision, claim, policy, output, triple, conflicts, graph,
            control,
        )?)
    }

    pub fn support_iri(
        dataset: Uuid,
        principal: &NamedNode,
        decision: &NamedNode,
        control: &Control,
    ) -> Result<NamedNode> {
        Ok(sparkles_evidence::review::support_iri(
            dataset, principal, decision, control,
        )?)
    }

    pub fn withdrawal_record(
        dataset: Uuid,
        principal: &NamedNode,
        operation: Uuid,
        w: &WithdrawalInput,
        graph: &NamedNode,
        control: &Control,
    ) -> Result<PlannedRecord> {
        Ok(sparkles_evidence::review::withdrawal_record_with(
            dataset, principal, operation, w, graph, control,
        )?)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn projection_record(
        dataset: Uuid,
        policy: &str,
        version: u32,
        output: &NamedNode,
        mode: ConflictMode,
        nonces: ProjectionNonces,
        graph: &NamedNode,
        control: &Control,
    ) -> Result<PlannedRecord> {
        Ok(sparkles_evidence::review::projection_record_with(
            dataset, policy, version, output, mode, nonces, graph, control,
        )?)
    }

    pub fn projection_iri(
        dataset: Uuid,
        policy: &str,
        version: u32,
        control: &Control,
    ) -> Result<NamedNode> {
        Ok(sparkles_evidence::review::projection_iri(
            dataset, policy, version, control,
        )?)
    }

    pub fn reconciled_projection_iri(
        dataset: Uuid,
        policy: &str,
        version: u32,
        nonces: ProjectionNonces,
        operation: Uuid,
        control: &Control,
    ) -> Result<NamedNode> {
        Ok(sparkles_evidence::review::reconciled_projection_iri(
            dataset, policy, version, nonces, operation, control,
        )?)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn reconciled_projection_record(
        dataset: Uuid,
        policy: &str,
        version: u32,
        output: &NamedNode,
        mode: ConflictMode,
        nonces: ProjectionNonces,
        operation: Uuid,
        supersedes: &[NamedNode],
        graph: &NamedNode,
        control: &Control,
    ) -> Result<PlannedRecord> {
        Ok(
            sparkles_evidence::review::reconciled_projection_record_with(
                dataset, policy, version, output, mode, nonces, operation, supersedes, graph,
                control,
            )?,
        )
    }

    pub fn map_iri(
        dataset: Uuid,
        policy: &str,
        number: u64,
        control: &Control,
    ) -> Result<NamedNode> {
        Ok(sparkles_evidence::review::map_iri(
            dataset, policy, number, control,
        )?)
    }

    pub fn map_record(
        dataset: Uuid,
        m: &MapRevision<'_>,
        graph: &NamedNode,
        control: &Control,
    ) -> Result<PlannedRecord> {
        Ok(sparkles_evidence::review::map_record_with(
            dataset, m, graph, control,
        )?)
    }
}

pub(super) mod structured {
    use super::{CorePrimitives, SelectedJsonValue};
    use crate::access::{Preparation, Reservation};
    use crate::{Error, Result, task::Control};
    pub(super) use sparkles_evidence::structured::MEMORY_LIMIT;

    struct PreparedReserve(Reservation);

    impl sparkles_evidence::MemoryReserve<Error> for PreparedReserve {
        fn add(&mut self, bytes: usize) -> Result<()> {
            self.0.grow_by(bytes as u64)
        }

        fn remove(&mut self, bytes: usize) {
            let next = self.0.bytes().saturating_sub(bytes as u64);
            self.0.release_to(next);
        }
    }

    pub(super) fn select_json_lexical_utf8_prepared<'a>(
        source: &'a str,
        pointer: &str,
        preparation: &Preparation,
    ) -> Result<SelectedJsonValue<'a>> {
        let mut reserve = PreparedReserve(preparation.reserve(0)?);
        sparkles_evidence::structured::select_json_lexical_utf8_with_reserve::<CorePrimitives, Error>(
            source,
            pointer,
            preparation.control(),
            &mut reserve,
        )
    }

    pub(super) fn select_json_lexical_utf8_batch_optional<'a>(
        source: &'a str,
        pointers: &[&str],
        memory_limit: usize,
        control: &Control,
    ) -> Result<Vec<Option<SelectedJsonValue<'a>>>> {
        Ok(
            sparkles_evidence::structured::select_json_lexical_utf8_batch_optional_as::<
                CorePrimitives,
            >(source, pointers, memory_limit, control)?,
        )
    }

    pub(super) fn validate_pointer(pointer: &str, control: &Control) -> Result<()> {
        Ok(sparkles_evidence::structured::validate_pointer(
            pointer, control,
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::structured::select_json_lexical_utf8_prepared;
    use crate::access::Preparation;
    use crate::sparql::pool::QueryPool;
    use crate::{Budget, BudgetKind, Error, task::Control};
    use std::sync::Arc;

    #[test]
    fn prepared_json_selection_preserves_server_memory_refusal() {
        // Pool cap is large enough for the preparation context and initial 0-byte
        // reservation, but smaller than the scratch growth needed during JSON
        // validation/selection, while the local preparation cap is generous.
        let pool = QueryPool::new(2048);
        let grant = Arc::new(pool.empty_grant());
        let preparation = Preparation::with_grant(Control::none(), 64 << 20, grant).unwrap();

        let err = select_json_lexical_utf8_prepared(r#"{"a": 1}"#, "/a", &preparation).unwrap_err();
        assert!(
            matches!(
                err,
                Error::BudgetExceeded(Budget {
                    kind: BudgetKind::ServerMemory,
                    ..
                })
            ),
            "expected BudgetKind::ServerMemory, got {err:?}"
        );
    }
}
