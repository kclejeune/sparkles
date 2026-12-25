//! Pure evidence input models, canonical hashing, deterministic preparation,
//! evidence profile settings, lexical JSON Pointer selection, and RDF record/receipt
//! encoding.
//!
//! These functions handle data only. They do not register a profile, obtain a managed
//! writer, authenticate an author, touch a store snapshot, or manufacture an
//! availability receipt.

#![forbid(unsafe_code)]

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

/// Borrowed view of a [`RecordRef`] for generic preparation and planning.
#[doc(hidden)]
pub enum RecordRefView<'a> {
    Local(&'a str),
    Existing(&'a oxrdf::NamedNode),
}

/// Borrowed view of a [`SourceContent`] for generic preparation and planning.
#[doc(hidden)]
pub enum SourceContentView<'a, D> {
    Retained {
        bytes: &'a [u8],
        expected_digest: Option<D>,
    },
    MetadataOnly {
        digest: D,
    },
}

/// Borrowed view of a [`RenditionContent`] for generic preparation and planning.
#[doc(hidden)]
pub enum RenditionContentView<'a, D> {
    NormalizedText(&'a str),
    RetainedBytes(&'a [u8]),
    MetadataOnly(D),
}

/// Borrowed view of an [`EvidenceRefTarget`] for generic preparation and planning.
#[doc(hidden)]
pub enum EvidenceRefTargetView<'a, P: Primitives> {
    StoredFact(&'a StoredFactRef),
    Passage {
        revision: &'a P::RecordRef,
        rendition: &'a P::RecordRef,
        passage: &'a P::RecordRef,
    },
    Structured {
        revision: &'a P::RecordRef,
        pointer: &'a str,
        method: &'a MethodRef<P>,
        value_digest: P::Digest,
    },
}

#[doc(hidden)]
pub trait AsRecordRef {
    fn view(&self) -> RecordRefView<'_>;
}

#[doc(hidden)]
pub trait AsSourceContent<D> {
    fn view(&self) -> SourceContentView<'_, D>;
}

#[doc(hidden)]
pub trait AsRenditionContent<D> {
    fn view(&self) -> RenditionContentView<'_, D>;
}

#[doc(hidden)]
pub trait AsEvidenceRefTarget<P: Primitives> {
    fn view(&self) -> EvidenceRefTargetView<'_, P>;
}

/// Primitive types and error/control bindings for evidence data models.
///
/// Standalone callers use [`DefaultPrimitives`]; embedding crates such as
/// `sparkles-core` supply their own newtypes, concrete enums, error type, and control
/// type so every public struct, enum, and method exposes the host crate's concrete
/// types without copying input payloads.
#[doc(hidden)]
pub trait Primitives:
    Clone + Copy + std::fmt::Debug + Default + PartialEq + Eq + std::hash::Hash + Sized
{
    type Error: From<Error>;
    type Control<'a>: ControlCheck;
    type Version: Copy + Eq + std::fmt::Debug + Into<u32>;
    type Digest: Copy
        + Eq
        + std::hash::Hash
        + std::fmt::Debug
        + std::fmt::Display
        + AsRef<[u8; 32]>
        + From<[u8; 32]>;
    type Key: Clone + Eq + std::hash::Hash + std::fmt::Debug + AsRef<str>;
    type RecordRef: Clone + PartialEq + Eq + std::fmt::Debug + AsRecordRef;
    type SourceContent: Clone + PartialEq + Eq + std::fmt::Debug + AsSourceContent<Self::Digest>;
    type RenditionContent: Clone
        + PartialEq
        + Eq
        + std::fmt::Debug
        + AsRenditionContent<Self::Digest>;
    type EvidenceRefTarget: Clone + PartialEq + Eq + std::fmt::Debug + AsEvidenceRefTarget<Self>;
}

/// Default [`Primitives`] using this crate's own primitive, error, and control types.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct DefaultPrimitives;

impl Primitives for DefaultPrimitives {
    type Error = Error;
    type Control<'a> = &'a dyn ControlCheck;
    type Version = RecordVersion;
    type Digest = Sha256Digest;
    type Key = RecordKey;
    type RecordRef = RecordRef;
    type SourceContent = SourceContent;
    type RenditionContent = RenditionContent;
    type EvidenceRefTarget = EvidenceRefTarget;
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
