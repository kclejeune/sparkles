use super::{
    ClaimKind, Confidence, EvidenceRelation, GraphIdentity, MethodRef, Polarity, RecordKey,
    Sha256Digest,
};
use crate::{
    AsEvidenceRefTarget, AsRecordRef, AsRenditionContent, AsSourceContent, DefaultPrimitives,
    EvidenceRefTargetView, Primitives, RecordRefView, RenditionContentView, SourceContentView,
};
use oxrdf::{Literal, NamedNode, Term, Triple};
use std::collections::BTreeMap;
use uuid::Uuid;

/// A batch-local alias or an existing record that still needs typed resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordRef {
    Local(RecordKey),
    Existing(NamedNode),
}

impl AsRecordRef for RecordRef {
    #[inline]
    fn view(&self) -> RecordRefView<'_> {
        match self {
            RecordRef::Local(key) => RecordRefView::Local(key.as_str()),
            RecordRef::Existing(iri) => RecordRefView::Existing(iri),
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

impl AsSourceContent<Sha256Digest> for SourceContent {
    #[inline]
    fn view(&self) -> SourceContentView<'_, Sha256Digest> {
        match self {
            SourceContent::Retained {
                bytes,
                expected_digest,
            } => SourceContentView::Retained {
                bytes,
                expected_digest: *expected_digest,
            },
            SourceContent::MetadataOnly { digest } => {
                SourceContentView::MetadataOnly { digest: *digest }
            }
        }
    }
}

/// Declared lineage never claims that missing origins are independent sources.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceLineage<P: Primitives = DefaultPrimitives> {
    pub upstream_revisions: Vec<P::RecordRef>,
    pub families: Vec<NamedNode>,
}

impl<P: Primitives> Default for SourceLineage<P> {
    fn default() -> Self {
        Self {
            upstream_revisions: Vec::new(),
            families: Vec::new(),
        }
    }
}

/// Locators and reported rights are data, not permission to fetch or retain content.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceMetadata {
    pub locators: Vec<NamedNode>,
    pub reported_rights: Vec<Term>,
}

/// Source-reported times. There is no caller-writable first-availability field.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceTimes {
    pub published_at: Option<Literal>,
    pub reported_available_at: Option<Literal>,
}

/// Native command data; authenticated creation fields are assigned separately.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceRevisionInput<P: Primitives = DefaultPrimitives> {
    pub version: P::Version,
    pub key: P::Key,
    pub source: NamedNode,
    pub source_key: P::Key,
    pub upstream_version: Option<P::Key>,
    pub content: P::SourceContent,
    pub metadata: SourceMetadata,
    pub times: SourceTimes,
    pub lineage: SourceLineage<P>,
    /// The predecessor source revision this revision supersedes, written as
    /// `prov:wasRevisionOf`. Framed only when present so that earlier record
    /// and payload digests stay unchanged.
    pub was_revision_of: Option<P::RecordRef>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenditionContent {
    NormalizedText(String),
    RetainedBytes(Vec<u8>),
    MetadataOnly(Sha256Digest),
}

impl AsRenditionContent<Sha256Digest> for RenditionContent {
    #[inline]
    fn view(&self) -> RenditionContentView<'_, Sha256Digest> {
        match self {
            RenditionContent::NormalizedText(text) => RenditionContentView::NormalizedText(text),
            RenditionContent::RetainedBytes(bytes) => RenditionContentView::RetainedBytes(bytes),
            RenditionContent::MetadataOnly(digest) => RenditionContentView::MetadataOnly(*digest),
        }
    }
}

/// A translation is another rendition with its own key and conversion method.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenditionInput<P: Primitives = DefaultPrimitives> {
    pub version: P::Version,
    pub key: P::Key,
    pub revision: P::RecordRef,
    pub occurrence_key: P::Key,
    pub conversion: MethodRef<P>,
    pub media_type: String,
    pub language: Option<String>,
    pub content: P::RenditionContent,
    pub expected_digest: Option<P::Digest>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PassageInput<P: Primitives = DefaultPrimitives> {
    pub version: P::Version,
    pub key: P::Key,
    pub revision: P::RecordRef,
    pub rendition: P::RecordRef,
    pub occurrence_key: P::Key,
    /// Half-open Unicode code point offsets, not UTF-8 byte offsets.
    pub start: u64,
    pub end: u64,
    pub text_digest: P::Digest,
    pub quote: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlankAnchor {
    Reifier(NamedNode),
    ImportMap(NamedNode),
}

/// Exact coordinates remain unresolved until the retained-view accessor checks them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredFactRef {
    pub dataset: Uuid,
    pub branch: Uuid,
    pub commit: u64,
    pub graph: GraphIdentity,
    pub expected: Triple,
    pub anchor: Option<BlankAnchor>,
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

impl AsEvidenceRefTarget<DefaultPrimitives> for EvidenceRefTarget {
    #[inline]
    fn view(&self) -> EvidenceRefTargetView<'_, DefaultPrimitives> {
        match self {
            EvidenceRefTarget::StoredFact(fact) => EvidenceRefTargetView::StoredFact(fact),
            EvidenceRefTarget::Passage {
                revision,
                rendition,
                passage,
            } => EvidenceRefTargetView::Passage {
                revision,
                rendition,
                passage,
            },
            EvidenceRefTarget::Structured {
                revision,
                pointer,
                method,
                value_digest,
            } => EvidenceRefTargetView::Structured {
                revision,
                pointer,
                method,
                value_digest: *value_digest,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvidenceRefInput<P: Primitives = DefaultPrimitives> {
    pub version: P::Version,
    pub key: P::Key,
    pub occurrence_key: P::Key,
    pub target: P::EvidenceRefTarget,
}

/// Domain scope stays distinct from structural profile and creation metadata.
pub type Scope = BTreeMap<String, Vec<Term>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfidenceFacets<P: Primitives = DefaultPrimitives> {
    pub source: Option<Confidence<P>>,
    pub extraction: Option<Confidence<P>>,
    pub analyst: Option<Confidence<P>>,
}

impl<P: Primitives> Default for ConfidenceFacets<P> {
    fn default() -> Self {
        Self {
            source: None,
            extraction: None,
            analyst: None,
        }
    }
}

/// One source-specific occurrence; proposition equality does not merge occurrences.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimInput<P: Primitives = DefaultPrimitives> {
    pub version: P::Version,
    pub key: P::Key,
    pub occurrence_key: P::Key,
    pub revision: P::RecordRef,
    pub proposition: Triple,
    pub kind: ClaimKind,
    pub polarity: Polarity,
    /// Attributed source author, never an authenticated operation principal.
    pub attributed_author: NamedNode,
    pub scope: Scope,
    pub confidence: ConfidenceFacets<P>,
    /// The C27 validity record of this occurrence, written with the claim (spec C27
    /// §4.4). `None` leaves its validity unknown.
    pub validity: Option<ValidityInput>,
}

/// A C27 validity interval: half-open, with its two boundaries and the description of
/// the normalization that interpreted the source time (spec C27 §2, §3 and §4.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidityInput {
    pub start: BoundaryInput,
    pub end: BoundaryInput,
    pub normalization: NormalizationInput,
}

/// One endpoint of a validity interval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoundaryInput {
    /// A known endpoint whose instant lies between `earliest` and `latest`, both
    /// inclusive `xsd:dateTime` values with an explicit offset.
    Known {
        earliest: Literal,
        latest: Literal,
        precision: NamedNode,
        source_value: String,
    },
    /// An endpoint the source leaves undetermined. It is not unbounded.
    Unknown { source_value: Option<String> },
    /// An explicitly open endpoint: negative infinity at the start, positive at the end.
    Unbounded { source_value: Option<String> },
}

/// The outcome of a source time's normalization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NormalizationStatus {
    Normalized,
    Unresolved,
    UnsupportedCalendar,
    UnsupportedPrecision,
    IndeterminateOrder,
    NonexistentLocalTime,
}

impl NormalizationStatus {
    /// The status's local name in the `vt:` namespace.
    pub fn local(self) -> &'static str {
        match self {
            Self::Normalized => "Normalized",
            Self::Unresolved => "Unresolved",
            Self::UnsupportedCalendar => "UnsupportedCalendar",
            Self::UnsupportedPrecision => "UnsupportedPrecision",
            Self::IndeterminateOrder => "IndeterminateOrder",
            Self::NonexistentLocalTime => "NonexistentLocalTime",
        }
    }
}

/// The choice made for an ambiguous local time in a daylight-saving fold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoldChoice {
    Earlier,
    Later,
}

impl FoldChoice {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Earlier => "earlier",
            Self::Later => "later",
        }
    }
}

/// The run that interpreted a source time, recorded with each validity record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NormalizationInput {
    pub status: NormalizationStatus,
    pub method: NamedNode,
    pub method_version: String,
    pub calendar: NamedNode,
    pub timezone_policy: Option<String>,
    pub tzdb_version: Option<String>,
    pub fold_choice: Option<FoldChoice>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvidenceLinkInput<P: Primitives = DefaultPrimitives> {
    pub version: P::Version,
    pub key: P::Key,
    pub occurrence_key: P::Key,
    pub target: P::RecordRef,
    pub evidence: P::RecordRef,
    pub relation: EvidenceRelation,
    pub attributed_author: NamedNode,
}

/// Immutable evaluation data. A declaration of a method is not review or admission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssessmentInput<P: Primitives = DefaultPrimitives> {
    pub version: P::Version,
    pub key: P::Key,
    pub occurrence_key: P::Key,
    pub target: P::RecordRef,
    pub conclusion: Term,
    pub method: MethodRef<P>,
    pub configuration_digest: P::Digest,
    pub evaluated_at: Literal,
    pub attributed_evaluator: NamedNode,
    pub confidence: Option<Confidence<P>>,
    pub scope: Scope,
    /// The records the evaluation consumed, written as `prov:used`. A dependent of a
    /// changed record is found through them.
    pub inputs: Vec<P::RecordRef>,
}

/// The relation an identity proposal proposes between its entities.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IdentityRelation {
    /// The entities may denote one thing. Acceptance never asserts `owl:sameAs`.
    PossibleMatch,
    /// The entities denote different things.
    DistinctEntities,
}

impl IdentityRelation {
    /// The relation's local name in the profile vocabulary.
    pub fn local(self) -> &'static str {
        match self {
            IdentityRelation::PossibleMatch => "PossibleMatch",
            IdentityRelation::DistinctEntities => "DistinctEntities",
        }
    }

    /// The request name, `possibleMatch` or `distinctEntities`.
    pub fn name(self) -> &'static str {
        match self {
            IdentityRelation::PossibleMatch => "possibleMatch",
            IdentityRelation::DistinctEntities => "distinctEntities",
        }
    }

    pub fn from_name(name: &str) -> Option<IdentityRelation> {
        [
            IdentityRelation::PossibleMatch,
            IdentityRelation::DistinctEntities,
        ]
        .into_iter()
        .find(|r| r.name() == name)
    }
}

/// A proposed correspondence or separation of exact entity identifiers (spec C25 §6).
/// It asserts no identity. A review under a matching policy decides it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityInput<P: Primitives = DefaultPrimitives> {
    pub version: P::Version,
    pub key: P::Key,
    pub occurrence_key: P::Key,
    /// Two to 64 distinct entity IRIs, in any order.
    pub entities: Vec<NamedNode>,
    pub relation: IdentityRelation,
    /// The entity a match prefers as the stable identity of its cluster, one of
    /// `entities`. Only a `PossibleMatch` names one.
    pub preferred: Option<NamedNode>,
    /// The attributed proposer, never an authenticated operation principal.
    pub attributed_author: NamedNode,
    /// The matching method that produced the proposal, when one did.
    pub method: Option<MethodRef<P>>,
}

/// A complete preparation input. It cannot carry an actor, receipt or owner token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvidenceInput<P: Primitives = DefaultPrimitives> {
    pub revisions: Vec<SourceRevisionInput<P>>,
    pub renditions: Vec<RenditionInput<P>>,
    pub passages: Vec<PassageInput<P>>,
    pub references: Vec<EvidenceRefInput<P>>,
    pub claims: Vec<ClaimInput<P>>,
    pub links: Vec<EvidenceLinkInput<P>>,
    pub assessments: Vec<AssessmentInput<P>>,
    /// Identity proposals, written to an identity graph.
    pub identities: Vec<IdentityInput<P>>,
}

impl<P: Primitives> Default for EvidenceInput<P> {
    fn default() -> Self {
        Self {
            revisions: Vec::new(),
            renditions: Vec::new(),
            passages: Vec::new(),
            references: Vec::new(),
            claims: Vec::new(),
            links: Vec::new(),
            assessments: Vec::new(),
            identities: Vec::new(),
        }
    }
}
