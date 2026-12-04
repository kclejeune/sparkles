//! Pure evidence input models, canonical hashing, deterministic preparation,
//! evidence profile settings, lexical JSON Pointer selection, and RDF record/receipt
//! encoding.
//!
//! These functions handle data only. They do not register a profile, obtain a managed
//! writer, authenticate an author, touch a store snapshot, or manufacture an
//! availability receipt.

pub mod canonical;
pub mod model;
pub mod prepare;
pub mod primitives;
pub mod review;
pub mod settings;
pub mod structured;
pub mod write;

#[cfg(test)]
mod tests;

pub use canonical::{IdentityNamespace, canonical_term_digest};
pub use model::{
    AssessmentInput, BlankAnchor, BoundaryInput, ClaimInput, ConfidenceFacets, EvidenceInput,
    EvidenceLinkInput, EvidenceRefInput, EvidenceRefTarget, FoldChoice, IdentityInput,
    IdentityRelation, NormalizationInput, NormalizationStatus, PassageInput, RecordRef,
    RenditionContent, RenditionInput, Scope, SourceContent, SourceLineage, SourceMetadata,
    SourceRevisionInput, SourceTimes, StoredFactRef, ValidityInput,
};
pub use prepare::{
    ASSESSMENT_INPUT_KINDS, MAX_ASSESSMENT_INPUTS, MAX_CLAIMS, MAX_IDENTITIES,
    MAX_IDENTITY_ENTITIES, MAX_LINKS, MIN_IDENTITY_ENTITIES, NormalizedSourceTime,
    NormalizedSourceTimes, PreparedContent, PreparedInput, ResolutionRequirement, prepare_input,
};
pub use primitives::{
    ClaimKind, Confidence, EvidenceRelation, GraphIdentity, MethodRef, Polarity, RecordKey,
    RecordKind, RecordVersion, Sha256Digest,
};
pub use settings::{
    CanonicalSettings, ConflictMode, MAX_POLICIES, MAX_POLICY_NAME_BYTES, MAX_POLICY_SCOPE,
    MAX_SETTINGS_BYTES, MAX_SETTINGS_GRAPH_IRI_BYTES, MAX_SETTINGS_GRAPHS, MatchingPolicy, Policy,
    Settings,
};
pub use structured::{
    JSON_LEXICAL_UTF8_V1, JSON_LEXICAL_UTF8_VERSION, MemoryReserve, SelectedJsonValue,
    select_json_lexical_utf8,
};

/// Which budget an evidence operation exceeded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BudgetKind {
    /// estimated bytes of intermediate structures alive at once
    Memory,
    /// bytes of an input or canonical frame
    DecompressedBytes,
}

/// Details of a budget refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub kind: BudgetKind,
    pub limit: u64,
    pub requested: u64,
}

impl std::fmt::Display for Budget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self.kind {
            BudgetKind::Memory => "memory",
            BudgetKind::DecompressedBytes => "decompressed-bytes",
        };
        write!(
            f,
            "{name} budget exceeded: requested {} bytes (limit {})",
            self.requested, self.limit
        )
    }
}

/// Errors produced by pure evidence validation, hashing, preparation, settings,
/// JSON selection, and record/receipt encoding.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("query timed out")]
    Timeout,
    #[error("query cancelled")]
    Cancelled,
    #[error("{0}")]
    BudgetExceeded(Budget),
    #[error("{0}")]
    Unsupported(String),
    #[error("{0}")]
    Invalid(String),
    /// A profile-level refusal (such as an disabled profile or unprotected graph),
    /// mapped to `ManagedErrorKind::UnsupportedProfile` by the engine.
    #[error("{0}")]
    UnsupportedProfile(String),
}

impl Error {
    #[cold]
    #[inline(never)]
    pub fn invalid(msg: impl Into<String>) -> Self {
        Error::Invalid(msg.into())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Cancellation and deadline hook polled during long evidence operations.
pub trait ControlCheck {
    fn check(&self) -> Result<()>;

    #[cfg(test)]
    fn test_cancel(&self) {}
}

/// A no-op [`ControlCheck`] for callers without cancellation or deadlines.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoControl;

impl ControlCheck for NoControl {
    #[inline]
    fn check(&self) -> Result<()> {
        Ok(())
    }
}

impl<T: ControlCheck + ?Sized> ControlCheck for &T {
    #[inline]
    fn check(&self) -> Result<()> {
        (**self).check()
    }

    #[cfg(test)]
    fn test_cancel(&self) {
        (**self).test_cancel();
    }
}

#[cfg(test)]
pub(crate) mod test_control {
    use crate::{ControlCheck, Error, Result};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    #[derive(Clone, Default)]
    pub(crate) struct Cancel(Arc<AtomicBool>);

    impl Cancel {
        pub(crate) fn cancel(&self) {
            self.0.store(true, Ordering::Relaxed);
        }

        pub(crate) fn is_cancelled(&self) -> bool {
            self.0.load(Ordering::Relaxed)
        }
    }

    #[derive(Clone, Default)]
    pub(crate) struct Control {
        pub(crate) cancel: Cancel,
        pub(crate) deadline: Option<Instant>,
    }

    impl Control {
        pub(crate) fn none() -> Self {
            Self::default()
        }
    }

    impl ControlCheck for Control {
        fn check(&self) -> Result<()> {
            if self.cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            match self.deadline {
                Some(d) if Instant::now() >= d => Err(Error::Timeout),
                _ => Ok(()),
            }
        }

        fn test_cancel(&self) {
            self.cancel.cancel();
        }
    }
}
