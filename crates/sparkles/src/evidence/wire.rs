//! Shared inner JSON wire DTOs, field-validation conversions, and JSON response
//! builders for the C25 evidence HTTP endpoints (`sparkles-runtime`) and embedded
//! bindings (`sparkles::evidence::binding`).
//!
//! Outer request envelopes stay separate in each transport so that the HTTP
//! `deny_unknown_fields` boundary continues rejecting binding-only fields (`branch`,
//! `principal`, `author`), HTTP status/code distinctions (`invalid-reference` vs
//! `invalid-proposal`) are preserved, and binding deserialization keeps its
//! stage-specific decoded-byte limits and BigInt string tolerance.

use super::resolve::{
    BlankAnchor, GraphIdentity, RecordKind, RecordRequest, StoredFactRef, Verified,
};
use super::{
    BoundaryInput, Changed, ClaimKind, DecisionInput, Disposition, EntityResolution,
    EvidenceRelation, FoldChoice, MethodRef, NormalizationInput, NormalizationStatus, Polarity,
    Proposed, ProposedRecord, RecordKey, RecordRef, Reviewed, SettingsStatus, Sha256Digest,
    SourceHold, ValidityInput, WithdrawalInput, Withdrawn,
};
use crate::Result;
use crate::task::Control;
use oxrdf::{Literal, NamedNode, Term, Triple};
use serde::{Deserialize, Deserializer, de};
use serde_json::{Value as J, json};
use std::collections::{BTreeMap, HashMap};
use uuid::Uuid;

/// The most bytes of a request key.
pub const MAX_KEY_BYTES: usize = 256;
pub const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

/// Field-level validation error kind so HTTP can distinguish `400 invalid-reference`
/// from `400 invalid-proposal` while bindings map both to `Error::Invalid`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldErrorKind {
    Reference,
    Proposal,
}

/// Structured field validation error produced by shared wire parsers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldError {
    pub field: String,
    pub message: String,
    pub kind: FieldErrorKind,
}

impl FieldError {
    pub fn reference(field: impl Into<String>, message: impl std::fmt::Display) -> Self {
        Self {
            field: field.into(),
            message: message.to_string(),
            kind: FieldErrorKind::Reference,
        }
    }

    pub fn proposal(field: impl Into<String>, message: impl std::fmt::Display) -> Self {
        Self {
            field: field.into(),
            message: message.to_string(),
            kind: FieldErrorKind::Proposal,
        }
    }
}

impl From<FieldError> for crate::Error {
    fn from(e: FieldError) -> Self {
        crate::Error::invalid(format!("{}: {}", e.field, e.message))
    }
}

pub type FieldResult<T> = std::result::Result<T, FieldError>;

/// Unsigned 64-bit integer that accepts either a JSON integer or a decimal string
/// (for Node.js BigInt serialization in embedded bindings).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlexibleU64(pub u64);

impl From<FlexibleU64> for u64 {
    fn from(v: FlexibleU64) -> Self {
        v.0
    }
}

impl<'de> Deserialize<'de> for FlexibleU64 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        de_u64(deserializer).map(Self)
    }
}

/// Accept a JSON unsigned integer or a decimal string (for Node.js BigInt serialization).
pub fn de_u64<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<u64, D::Error> {
    struct Visitor;
    impl de::Visitor<'_> for Visitor {
        type Value = u64;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an unsigned integer")
        }
        fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<u64, E> {
            Ok(v)
        }
        fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<u64, E> {
            v.parse::<u64>()
                .map_err(|_| E::custom("expected an unsigned integer"))
        }
    }
    deserializer.deserialize_any(Visitor)
}

pub fn de_opt_u64<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<u64>, D::Error> {
    struct Visitor;
    impl de::Visitor<'_> for Visitor {
        type Value = Option<u64>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an optional unsigned integer")
        }
        fn visit_none<E: de::Error>(self) -> std::result::Result<Option<u64>, E> {
            Ok(None)
        }
        fn visit_unit<E: de::Error>(self) -> std::result::Result<Option<u64>, E> {
            Ok(None)
        }
        fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Option<u64>, E> {
            Ok(Some(v))
        }
        fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Option<u64>, E> {
            v.parse::<u64>()
                .map(Some)
                .map_err(|_| E::custom("expected an unsigned integer"))
        }
    }
    deserializer.deserialize_any(Visitor)
}

pub fn de_u32<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<u32, D::Error> {
    let v = de_u64(deserializer)?;
    u32::try_from(v).map_err(|_| de::Error::custom("integer out of u32 range"))
}

// ------------------------------------------------------------ inner wire DTOs ----

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HeldCommitJson<U = u64> {
    pub branch: Option<String>,
    pub branch_id: Option<Uuid>,
    pub commit: U,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResolveReferenceJson<U = u64> {
    pub key: String,
    pub stored_fact: Option<StoredFactJson<U>>,
    pub record: Option<RecordJson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StoredFactJson<U = u64> {
    pub dataset_id: Uuid,
    pub branch_id: Uuid,
    pub commit: U,
    /// the named graph's IRI; absent or `null` for the default graph
    pub graph: Option<String>,
    /// one N-Triples 1.2 triple without its final `.`
    pub triple: String,
    pub reifier: Option<String>,
    pub import_map: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecordJson {
    pub iri: String,
    #[serde(default)]
    pub kinds: Vec<String>,
    pub content_digest: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IdentityJson {
    pub key: String,
    pub occurrence_key: String,
    pub entities: Vec<String>,
    /// `possibleMatch` or `distinctEntities`
    pub relation: String,
    pub preferred_entity: Option<String>,
    pub author: String,
    pub method: Option<MethodJson>,
}

/// A record of the batch (`{"key"}`) or an existing record (`{"iri"}`).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RefJson {
    pub key: Option<String>,
    pub iri: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MethodJson {
    pub method: String,
    pub version: String,
}

/// Exactly one of the retained `text` (UTF-8), the retained `base64` bytes, or the
/// `digest` of content that is not retained.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContentJson {
    pub text: Option<String>,
    pub base64: Option<String>,
    pub digest: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RevisionJson {
    pub key: String,
    pub source: String,
    pub source_key: String,
    pub upstream_version: Option<String>,
    pub content: ContentJson,
    pub expected_digest: Option<String>,
    #[serde(default)]
    pub locators: Vec<String>,
    /// N-Triples terms
    #[serde(default)]
    pub reported_rights: Vec<String>,
    pub published_at: Option<String>,
    pub reported_available_at: Option<String>,
    #[serde(default)]
    pub upstream_revisions: Vec<RefJson>,
    #[serde(default)]
    pub families: Vec<String>,
    pub was_revision_of: Option<RefJson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RenditionJson {
    pub key: String,
    pub revision: RefJson,
    pub occurrence_key: String,
    pub conversion: MethodJson,
    pub media_type: String,
    pub language: Option<String>,
    pub content: ContentJson,
    pub expected_digest: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PassageJson<U = u64> {
    pub key: String,
    pub revision: RefJson,
    pub rendition: RefJson,
    pub occurrence_key: String,
    pub start: U,
    pub end: U,
    pub text_digest: String,
    pub quote: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvidenceRefJson<U = u64> {
    pub key: String,
    pub occurrence_key: String,
    /// the stored-fact form of `POST /{ds}/claims/resolve`
    pub stored_fact: Option<StoredFactJson<U>>,
    pub passage: Option<PassageRefJson>,
    pub structured: Option<StructuredJson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PassageRefJson {
    pub revision: RefJson,
    pub rendition: RefJson,
    pub passage: RefJson,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StructuredJson {
    pub revision: RefJson,
    pub pointer: String,
    pub method: MethodJson,
    pub value_digest: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConfidenceJson {
    pub scale: String,
    /// an N-Triples literal, or a decimal such as `0.8`
    pub value: String,
    pub evaluator: String,
    pub method: Option<MethodJson>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FacetsJson {
    pub source: Option<ConfidenceJson>,
    pub extraction: Option<ConfidenceJson>,
    pub analyst: Option<ConfidenceJson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClaimJson {
    pub key: String,
    pub occurrence_key: String,
    pub revision: RefJson,
    /// one N-Triples 1.2 triple without its final `.`
    pub proposition: String,
    pub kind: String,
    pub polarity: String,
    pub author: String,
    /// predicate IRI to N-Triples terms
    #[serde(default)]
    pub scope: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub confidence: FacetsJson,
    /// The C27 validity record (spec C27 §4.4).
    pub validity: Option<ValidityJson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ValidityJson {
    pub start: BoundaryJson,
    pub end: BoundaryJson,
    pub normalization: NormalizationJson,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BoundaryJson {
    /// `known`, `unknown` or `unbounded`
    pub kind: String,
    pub earliest: Option<String>,
    pub latest: Option<String>,
    pub precision: Option<String>,
    pub source_value: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NormalizationJson {
    pub status: String,
    pub method: String,
    pub method_version: String,
    pub calendar: String,
    pub timezone_policy: Option<String>,
    pub tzdb_version: Option<String>,
    /// `earlier` or `later`
    pub fold_choice: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LinkJson {
    pub key: String,
    pub occurrence_key: String,
    pub target: RefJson,
    pub evidence: RefJson,
    pub relation: String,
    pub author: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssessmentJson {
    pub key: String,
    pub occurrence_key: String,
    pub target: RefJson,
    /// an N-Triples term
    pub conclusion: String,
    pub method: MethodJson,
    pub configuration_digest: String,
    pub evaluated_at: String,
    pub evaluator: String,
    pub confidence: Option<ConfidenceJson>,
    #[serde(default)]
    pub scope: BTreeMap<String, Vec<String>>,
    /// the records the evaluation consumed
    #[serde(default)]
    pub inputs: Vec<RefJson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DecisionJson {
    pub key: String,
    pub target: String,
    pub target_digest: String,
    pub disposition: String,
    pub supersedes: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WithdrawalJson {
    pub key: String,
    pub target: String,
    pub target_digest: String,
}

// -------------------------------------------------------- shared conversions ----

pub fn named(field: impl Into<String>, value: &str) -> FieldResult<NamedNode> {
    NamedNode::new(value).map_err(|e| FieldError::reference(field, e))
}

pub fn key_of(field: impl Into<String>, key: &str) -> FieldResult<String> {
    if key.is_empty() || key.len() > MAX_KEY_BYTES {
        return Err(FieldError::reference(
            field,
            format!("a key has 1 to {MAX_KEY_BYTES} bytes"),
        ));
    }
    Ok(key.to_string())
}

pub fn record_key(field: impl Into<String>, value: &str) -> FieldResult<RecordKey> {
    let field = field.into();
    if value.len() > MAX_KEY_BYTES {
        return Err(FieldError::reference(
            field,
            format!("a key has 1 to {MAX_KEY_BYTES} bytes"),
        ));
    }
    RecordKey::new(value).map_err(|e| FieldError::reference(field, e))
}

pub fn digest(field: impl Into<String>, value: &str) -> FieldResult<Sha256Digest> {
    value.parse().map_err(|e| FieldError::reference(field, e))
}

/// The record kind named `name` (`SourceRevision`, `Claim`, …).
pub fn record_kind(name: &str) -> Option<RecordKind> {
    use RecordKind::*;
    [
        SourceRevision,
        Rendition,
        Passage,
        EvidenceRef,
        Claim,
        EvidenceLink,
        Assessment,
        Note,
        Decision,
        Task,
        ReviewDecision,
        IdentityProposal,
        AcceptanceSupport,
        Withdrawal,
        Projection,
    ]
    .into_iter()
    .find(|k| super::resolve::kind_iri(*k).strip_prefix("urn:x-sparkles:evidence:") == Some(name))
}

pub fn kind_name(kind: RecordKind) -> &'static str {
    let iri = super::resolve::kind_iri(kind);
    iri.strip_prefix("urn:x-sparkles:evidence:").unwrap_or(iri)
}

/// One N-Triples 1.2 triple, `<s> <p> <o>`, without its final dot.
pub fn parse_triple_with<F, D>(field: F, text: &str) -> FieldResult<Triple>
where
    F: FnOnce() -> D,
    D: std::fmt::Display,
{
    let line = format!("{text} .\n");
    let mut quads =
        oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::NTriples).for_slice(line.as_bytes());
    let quad = match quads.next() {
        Some(Ok(q)) => q,
        Some(Err(e)) => return Err(FieldError::reference(field().to_string(), e)),
        None => {
            return Err(FieldError::reference(
                field().to_string(),
                "expected one triple",
            ));
        }
    };
    if quads.next().is_some() {
        return Err(FieldError::reference(
            field().to_string(),
            "expected one triple",
        ));
    }
    Ok(Triple::new(quad.subject, quad.predicate, quad.object))
}

pub fn parse_triple(field: &str, text: &str) -> FieldResult<Triple> {
    parse_triple_with(|| field, text)
}

/// One N-Triples term.
pub fn parse_term_with<F, D>(field: F, text: &str) -> FieldResult<Term>
where
    F: FnOnce() -> D,
    D: std::fmt::Display,
{
    Ok(parse_triple_with(
        field,
        &format!("<urn:x-sparkles:s> <urn:x-sparkles:p> {text}"),
    )?
    .object)
}

pub fn parse_term(field: &str, text: &str) -> FieldResult<Term> {
    parse_term_with(|| field, text)
}

pub fn date_time(value: &str) -> Literal {
    Literal::new_typed_literal(value, NamedNode::new_unchecked(format!("{XSD}dateTime")))
}

pub fn reference(field: &str, r: &RefJson) -> FieldResult<RecordRef> {
    match (&r.key, &r.iri) {
        (Some(k), None) => Ok(RecordRef::Local(record_key(format!("{field}.key"), k)?)),
        (None, Some(i)) => Ok(RecordRef::Existing(named(format!("{field}.iri"), i)?)),
        _ => Err(FieldError::reference(
            field,
            "a record reference has exactly one of key and iri",
        )),
    }
}

pub fn method_ref(field: &str, m: &MethodJson) -> FieldResult<MethodRef> {
    Ok(MethodRef {
        method: named(format!("{field}.method"), &m.method)?,
        version: record_key(format!("{field}.version"), &m.version)?,
    })
}

pub fn parse_claim_kind(field: &str, value: &str) -> FieldResult<ClaimKind> {
    Ok(match value {
        "reported" => ClaimKind::Reported,
        "observation" => ClaimKind::Observation,
        "hypothesis" => ClaimKind::Hypothesis,
        "preference" => ClaimKind::Preference,
        _ => {
            return Err(FieldError::reference(
                field,
                "kind is reported, observation, hypothesis or preference",
            ));
        }
    })
}

pub fn parse_polarity(field: &str, value: &str) -> FieldResult<Polarity> {
    Ok(match value {
        "positive" => Polarity::Positive,
        "negative" => Polarity::Negative,
        "uncertain" => Polarity::Uncertain,
        _ => {
            return Err(FieldError::reference(
                field,
                "polarity is positive, negative or uncertain",
            ));
        }
    })
}

pub fn parse_relation(field: &str, value: &str) -> FieldResult<EvidenceRelation> {
    Ok(match value {
        "supports" => EvidenceRelation::Supports,
        "contradicts" => EvidenceRelation::Contradicts,
        "mentions" => EvidenceRelation::Mentions,
        _ => {
            return Err(FieldError::reference(
                field,
                "relation is supports, contradicts or mentions",
            ));
        }
    })
}

pub fn parse_normalization_status(at_n: &str, status: &str) -> FieldResult<NormalizationStatus> {
    match status {
        "normalized" => Ok(NormalizationStatus::Normalized),
        "unresolved" => Ok(NormalizationStatus::Unresolved),
        "unsupportedCalendar" => Ok(NormalizationStatus::UnsupportedCalendar),
        "unsupportedPrecision" => Ok(NormalizationStatus::UnsupportedPrecision),
        "indeterminateOrder" => Ok(NormalizationStatus::IndeterminateOrder),
        "nonexistentLocalTime" => Ok(NormalizationStatus::NonexistentLocalTime),
        _ => Err(FieldError::proposal(
            format!("{at_n}.status"),
            "status is normalized, unresolved, unsupportedCalendar, unsupportedPrecision, indeterminateOrder or nonexistentLocalTime",
        )),
    }
}

pub fn parse_fold_choice(at_n: &str, fold_choice: Option<&str>) -> FieldResult<Option<FoldChoice>> {
    match fold_choice {
        None => Ok(None),
        Some("earlier") => Ok(Some(FoldChoice::Earlier)),
        Some("later") => Ok(Some(FoldChoice::Later)),
        Some(_) => Err(FieldError::proposal(
            format!("{at_n}.foldChoice"),
            "foldChoice is earlier or later",
        )),
    }
}

pub fn parse_boundary(at: &str, b: &BoundaryJson) -> FieldResult<BoundaryInput> {
    let finite = b.earliest.is_some() || b.latest.is_some() || b.precision.is_some();
    Ok(match b.kind.as_str() {
        "known" => {
            let (Some(earliest), Some(latest), Some(precision), Some(source_value)) =
                (&b.earliest, &b.latest, &b.precision, &b.source_value)
            else {
                return Err(FieldError::proposal(
                    at,
                    "a known boundary has earliest, latest, precision and sourceValue",
                ));
            };
            BoundaryInput::Known {
                earliest: date_time(earliest),
                latest: date_time(latest),
                precision: named(format!("{at}.precision"), precision)?,
                source_value: source_value.clone(),
            }
        }
        "unknown" | "unbounded" if finite => {
            return Err(FieldError::proposal(
                at,
                "an unknown or unbounded boundary has no earliest, latest or precision",
            ));
        }
        "unknown" => BoundaryInput::Unknown {
            source_value: b.source_value.clone(),
        },
        "unbounded" => BoundaryInput::Unbounded {
            source_value: b.source_value.clone(),
        },
        _ => {
            return Err(FieldError::proposal(
                format!("{at}.kind"),
                "kind is known, unknown or unbounded",
            ));
        }
    })
}

pub fn parse_validity(at: &str, v: &ValidityJson) -> FieldResult<ValidityInput> {
    let n = &v.normalization;
    let at_n = format!("{at}.normalization");
    let status = parse_normalization_status(&at_n, &n.status)?;
    let fold_choice = parse_fold_choice(&at_n, n.fold_choice.as_deref())?;
    Ok(ValidityInput {
        start: parse_boundary(&format!("{at}.start"), &v.start)?,
        end: parse_boundary(&format!("{at}.end"), &v.end)?,
        normalization: NormalizationInput {
            status,
            method: named(format!("{at_n}.method"), &n.method)?,
            method_version: n.method_version.clone(),
            calendar: named(format!("{at_n}.calendar"), &n.calendar)?,
            timezone_policy: n.timezone_policy.clone(),
            tzdb_version: n.tzdb_version.clone(),
            fold_choice,
        },
    })
}

pub fn stored_fact_ref<U: Into<u64>>(at: &str, f: StoredFactJson<U>) -> FieldResult<StoredFactRef> {
    let graph = match &f.graph {
        None => GraphIdentity::Default,
        Some(g) => GraphIdentity::Named(named(format!("{at}.graph"), g)?),
    };
    let anchor = match (&f.reifier, &f.import_map) {
        (Some(_), Some(_)) => {
            return Err(FieldError::reference(
                at,
                "name a reifier or an import mapping, not both",
            ));
        }
        (Some(r), None) => Some(BlankAnchor::Reifier(named(format!("{at}.reifier"), r)?)),
        (None, Some(m)) => Some(BlankAnchor::ImportMap(named(format!("{at}.importMap"), m)?)),
        (None, None) => None,
    };
    Ok(StoredFactRef {
        dataset: f.dataset_id,
        branch: f.branch_id,
        commit: f.commit.into(),
        graph,
        expected: parse_triple(&format!("{at}.triple"), &f.triple)?,
        anchor,
    })
}

pub fn parse_record_request(at: &str, rec: &RecordJson) -> FieldResult<RecordRequest> {
    let mut kinds = Vec::new();
    for (j, k) in rec.kinds.iter().enumerate() {
        let kind = record_kind(k).ok_or_else(|| {
            FieldError::reference(
                format!("{at}.kinds[{j}]"),
                format!("unknown record kind {k}"),
            )
        })?;
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    let content_digest = rec
        .content_digest
        .as_deref()
        .map(|d| digest(format!("{at}.contentDigest"), d))
        .transpose()?;
    Ok(RecordRequest {
        iri: named(format!("{at}.iri"), &rec.iri)?,
        kinds,
        content_digest,
    })
}

pub fn parse_decision(at: &str, d: &DecisionJson) -> FieldResult<DecisionInput> {
    Ok(DecisionInput {
        key: key_of(format!("{at}.key"), &d.key)?,
        target: named(format!("{at}.target"), &d.target)?,
        target_digest: digest(format!("{at}.targetDigest"), &d.target_digest)?,
        disposition: Disposition::from_name(&d.disposition).ok_or_else(|| {
            FieldError::reference(
                format!("{at}.disposition"),
                "use accepted, rejected or needsEvidence",
            )
        })?,
        supersedes: d
            .supersedes
            .as_deref()
            .map(|s| named(format!("{at}.supersedes"), s))
            .transpose()?,
    })
}

pub fn parse_withdrawal(at: &str, w: &WithdrawalJson) -> FieldResult<WithdrawalInput> {
    Ok(WithdrawalInput {
        key: key_of(format!("{at}.key"), &w.key)?,
        target: named(format!("{at}.target"), &w.target)?,
        target_digest: digest(format!("{at}.targetDigest"), &w.target_digest)?,
    })
}

// --------------------------------------------------- shared response builders ----

pub fn settings_body(status: SettingsStatus) -> Result<J> {
    let settings = status.settings.canonical(&Control::none())?;
    Ok(json!({
        "settings": settings.value(),
        "digest": status.digest,
        "revision": status.revision,
        "managed": status.managed,
        "detached": status.detached,
    }))
}

pub fn hold_json(h: &SourceHold, names: &HashMap<Uuid, String>, for_dataset: Option<Uuid>) -> J {
    let mut out = json!({
        "id": h.id,
        "owner": h.owner.as_str(),
        "created": crate::commit::rfc3339_ms(h.created_ms),
        "commits": h.commits.iter().map(|c| json!({
            "branch": names.get(&c.branch_id),
            "branchId": c.branch_id,
            "commit": c.seq,
        })).collect::<Vec<_>>(),
    });
    if let Some(ds) = for_dataset {
        out["forDatasetId"] = json!(ds);
    }
    out
}

pub fn graph_json(graph: &GraphIdentity) -> J {
    match graph {
        GraphIdentity::Default => J::Null,
        GraphIdentity::Named(n) => J::String(n.as_str().to_string()),
    }
}

pub fn verified_json(key: &str, v: &Verified) -> J {
    match v {
        Verified::Fact(f) => json!({
            "key": key,
            "storedFact": {
                "datasetId": f.dataset,
                "branchId": f.branch,
                "commit": f.commit,
                "servedBy": f.served_by,
                "graph": graph_json(&f.graph),
                "reifier": f.reifier.as_ref().map(|r| r.as_str()),
            },
        }),
        Verified::Record(r) => json!({
            "key": key,
            "record": {
                "iri": r.iri.as_str(),
                "kind": kind_name(r.kind),
                "graph": r.graph.as_str(),
                "receipt": {
                    "iri": r.receipt.iri.as_str(),
                    "datasetId": r.receipt.dataset,
                    "branchId": r.receipt.branch,
                    "commit": r.receipt.commit,
                },
                "contentDigest": r.content_digest.map(|d| d.to_string()),
                "recordDigest": r.record_digest.map(|d| d.to_string()),
                "span": r.span.as_ref().map(|s| json!({
                    "rendition": s.rendition.as_str(),
                    "start": s.start,
                    "end": s.end,
                    "textDigest": s.text_digest.to_string(),
                })),
            },
        }),
    }
}

pub fn record_json(r: &ProposedRecord) -> J {
    json!({
        "key": r.key,
        "kind": kind_name(r.kind),
        "iri": r.iri.as_str(),
        "graph": r.graph.as_str(),
        "recordDigest": r.digest.to_string(),
        "existing": r.existing,
    })
}

pub fn preview_json(out: &mut J, preview: Option<&crate::preview::Preview>) {
    if let Some(preview) = preview {
        let commit = preview.receipt_commit();
        out["dryRun"] = json!({
            "wouldCommit": matches!(preview.outcome(), crate::preview::Outcome::Commit),
            "inserted": commit.inserted,
            "deleted": commit.deleted,
            "error": preview.error(),
        });
    }
}

pub fn changed_json(c: &Changed) -> J {
    let change = |v: &[super::ProjectionChange]| -> J {
        v.iter()
            .map(|c| json!({ "output": c.output.as_str(), "triple": c.triple.to_string() }))
            .collect::<Vec<_>>()
            .into()
    };
    let names = |v: &[NamedNode]| -> J {
        v.iter()
            .map(|n| J::from(n.as_str()))
            .collect::<Vec<_>>()
            .into()
    };
    let mut out = json!({
        "supportsAdded": names(&c.supports_added),
        "supportsEnded": names(&c.supports_ended),
        "inserted": change(&c.inserted),
        "removed": change(&c.removed),
    });
    if let Some(m) = &c.map {
        out["map"] = json!({
            "policy": m.policy.as_str(),
            "revision": m.revision.as_str(),
            "number": m.number,
            "previous": m.previous.as_ref().map(|p| p.as_str()),
            "decisionsAdded": names(&m.decisions_added),
            "decisionsEnded": names(&m.decisions_ended),
            "entities": names(&m.entities),
        });
    }
    out
}

pub fn propose_response_json(proposed: &Proposed) -> J {
    let mut out = json!({
        "operation": proposed.operation.as_str(),
        "committed": proposed.committed,
        "replayed": proposed.replayed,
        "commit": proposed.commit,
        "branchId": proposed.branch,
        "firstAvailableAt": proposed.first_available_at,
        "hold": proposed.hold,
        "records": proposed.records.iter().map(record_json).collect::<Vec<_>>(),
    });
    preview_json(&mut out, proposed.preview.as_deref());
    out
}

pub fn review_response_json(reviewed: &Reviewed) -> J {
    let mut out = json!({
        "operation": reviewed.operation.as_str(),
        "committed": reviewed.committed,
        "replayed": reviewed.replayed,
        "commit": reviewed.commit,
        "branchId": reviewed.branch,
        "decisions": reviewed.decisions.iter().map(|d| json!({
            "key": d.key,
            "iri": d.iri.as_str(),
            "target": d.target.as_str(),
            "disposition": d.disposition.name(),
            "supersedes": d.supersedes.as_ref().map(|s| s.as_str()),
            "support": d.support.as_ref().map(|s| s.as_str()),
            "notProjected": d.not_projected,
            "conflicts": d.conflicts.iter().map(|c| c.as_str()).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "changed": changed_json(&reviewed.changed),
        "mapRevision": reviewed.map_revision.as_ref().map(|m| m.as_str()),
    });
    preview_json(&mut out, reviewed.preview.as_deref());
    out
}

pub fn withdraw_response_json(withdrawn: &Withdrawn) -> J {
    let mut out = json!({
        "operation": withdrawn.operation.as_str(),
        "committed": withdrawn.committed,
        "replayed": withdrawn.replayed,
        "commit": withdrawn.commit,
        "branchId": withdrawn.branch,
        "withdrawals": withdrawn.withdrawals.iter().map(|w| json!({
            "key": w.key,
            "iri": w.iri.as_ref().map(|s| s.as_str()),
            "target": w.target.as_str(),
            "existing": w.existing,
        })).collect::<Vec<_>>(),
        "changed": changed_json(&withdrawn.changed),
    });
    preview_json(&mut out, withdrawn.preview.as_deref());
    out
}

pub fn resolved_entities_json(resolved: &EntityResolution) -> J {
    fn names(v: &[NamedNode]) -> Vec<&str> {
        v.iter().map(|n| n.as_str()).collect()
    }
    json!({
        "policy": resolved.policy.as_str(),
        "revision": resolved.revision.as_ref().map(|r| r.as_str()),
        "number": resolved.number,
        "commit": resolved.commit,
        "entities": resolved.entities.iter().map(|e| json!({
            "entity": e.entity.as_str(),
            "representative": e.representative.as_str(),
            "members": names(&e.members),
            "membersComplete": e.members_complete,
            "decisions": names(&e.decisions),
        })).collect::<Vec<_>>(),
    })
}
