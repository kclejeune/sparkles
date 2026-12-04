//! Evidence input models, deterministic preparation, and store-backed resolution and
//! publication.
//!
//! Pure data models, canonical hashing, preparation, settings, JSON selection, and
//! record/receipt encoding live in [`sparkles_evidence`] and are re-exported here for
//! full compatibility. Runtime resolution, re-authentication, and store reads live in
//! `resolve`, `reauth`, and `write`.

pub mod reauth;
pub mod resolve;
pub use sparkles_evidence::review;
pub mod write;

pub use sparkles_evidence::{
    ASSESSMENT_INPUT_KINDS, AssessmentInput, BlankAnchor, BoundaryInput, CanonicalSettings,
    ClaimInput, ClaimKind, Confidence, ConfidenceFacets, ConflictMode, EvidenceInput,
    EvidenceLinkInput, EvidenceRefInput, EvidenceRefTarget, EvidenceRelation, FoldChoice,
    GraphIdentity, IdentityInput, IdentityNamespace, IdentityRelation, JSON_LEXICAL_UTF8_V1,
    JSON_LEXICAL_UTF8_VERSION, MAX_ASSESSMENT_INPUTS, MAX_CLAIMS, MAX_IDENTITIES,
    MAX_IDENTITY_ENTITIES, MAX_LINKS, MAX_POLICIES, MAX_POLICY_NAME_BYTES, MAX_POLICY_SCOPE,
    MAX_SETTINGS_BYTES, MAX_SETTINGS_GRAPH_IRI_BYTES, MAX_SETTINGS_GRAPHS, MIN_IDENTITY_ENTITIES,
    MatchingPolicy, MethodRef, NormalizationInput, NormalizationStatus, NormalizedSourceTime,
    NormalizedSourceTimes, PassageInput, Polarity, Policy, PreparedContent, PreparedInput,
    RecordKey, RecordKind, RecordRef, RecordVersion, RenditionContent, RenditionInput,
    ResolutionRequirement, Scope, SelectedJsonValue, Settings, Sha256Digest, SourceContent,
    SourceLineage, SourceMetadata, SourceRevisionInput, SourceTimes, StoredFactRef, ValidityInput,
};

use crate::{Result, task::Control};
use oxrdf::Term;

/// Hash the exact RDF term encoding. This does not resolve or authenticate a fact.
/// Blank labels are scoped data and are not global entity identities or anchors.
pub fn canonical_term_digest(term: &Term, control: &Control) -> Result<Sha256Digest> {
    Ok(sparkles_evidence::canonical_term_digest(term, control)?)
}

/// Validate the candidate's local structure and hash its versioned data encoding.
/// Existing records, snapshots and structured values still require runtime resolution.
pub fn prepare_input<'a>(input: &'a EvidenceInput, control: &Control) -> Result<PreparedInput<'a>> {
    Ok(sparkles_evidence::prepare_input(input, control)?)
}

/// Resolve a strict RFC 6901 pointer without reserializing JSON or rounding numbers.
pub fn select_json_lexical_utf8<'a>(
    source: &'a str,
    pointer: &str,
    control: &Control,
) -> Result<SelectedJsonValue<'a>> {
    Ok(sparkles_evidence::select_json_lexical_utf8(
        source, pointer, control,
    )?)
}

pub(super) mod structured {
    use crate::access::{Preparation, Reservation};
    use crate::{Error, Result, task::Control};
    pub(super) use sparkles_evidence::SelectedJsonValue;
    pub(super) use sparkles_evidence::structured::MEMORY_LIMIT;

    struct PreparedReserve(Reservation);

    impl sparkles_evidence::MemoryReserve for PreparedReserve {
        fn add(&mut self, bytes: usize) -> sparkles_evidence::Result<()> {
            self.0.grow_by(bytes as u64).map_err(|e| match e {
                Error::BudgetExceeded(b) => {
                    sparkles_evidence::Error::BudgetExceeded(sparkles_evidence::Budget {
                        kind: sparkles_evidence::BudgetKind::Memory,
                        limit: b.limit,
                        requested: b.requested,
                    })
                }
                Error::Cancelled => sparkles_evidence::Error::Cancelled,
                Error::Timeout => sparkles_evidence::Error::Timeout,
                other => sparkles_evidence::Error::Invalid(other.to_string()),
            })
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
        Ok(
            sparkles_evidence::structured::select_json_lexical_utf8_with_reserve(
                source,
                pointer,
                preparation.control(),
                &mut reserve,
            )?,
        )
    }

    pub(super) fn select_json_lexical_utf8_batch_optional<'a>(
        source: &'a str,
        pointers: &[&str],
        memory_limit: usize,
        control: &Control,
    ) -> Result<Vec<Option<SelectedJsonValue<'a>>>> {
        Ok(
            sparkles_evidence::structured::select_json_lexical_utf8_batch_optional(
                source,
                pointers,
                memory_limit,
                control,
            )?,
        )
    }

    pub(super) fn validate_pointer(pointer: &str, control: &Control) -> Result<()> {
        Ok(sparkles_evidence::structured::validate_pointer(
            pointer, control,
        )?)
    }
}
