use super::{
    AssessmentInput, BlankAnchor, ClaimInput, Confidence, ConfidenceFacets, EvidenceInput,
    GraphIdentity, IdentityInput, IdentityRelation, MethodRef, RecordKind, Sha256Digest,
    canonical::FrameHash,
    model::{BoundaryInput, NormalizationInput, NormalizationStatus, ValidityInput},
    primitives::validate_iri,
};
use crate::{
    AsEvidenceRefTarget, AsRecordRef, AsRenditionContent, AsSourceContent, ControlCheck,
    DefaultPrimitives, Error, EvidenceRefTargetView, Primitives, RecordRefView,
    RenditionContentView, Result, SourceContentView,
};
use oxrdf::{Literal, NamedOrBlankNode, Term, Triple, vocab::xsd};
use oxsdatatypes::{DateTime, TimezoneOffset};
use std::collections::BTreeMap;

/// The declared default bounds, independent of lower HTTP or host memory limits.
pub const MAX_CLAIMS: usize = 1_000;
pub const MAX_LINKS: usize = 10_000;
/// The most identity proposals one batch holds.
pub const MAX_IDENTITIES: usize = 1_000;
/// The fewest and most entities one identity proposal names.
pub const MIN_IDENTITY_ENTITIES: usize = 2;
pub const MAX_IDENTITY_ENTITIES: usize = 64;
/// The most records one assessment names as its inputs.
pub const MAX_ASSESSMENT_INPUTS: usize = 64;
/// The record kinds an assessment may name as an input.
pub const ASSESSMENT_INPUT_KINDS: &[RecordKind] = &[
    RecordKind::Claim,
    RecordKind::Assessment,
    RecordKind::IdentityProposal,
    RecordKind::SourceRevision,
    RecordKind::ReviewDecision,
    RecordKind::AcceptanceSupport,
    RecordKind::ResolutionMap,
];

/// Work that a typed runtime resolver must complete before publishing any record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolutionRequirement {
    ExistingRecord {
        record: oxrdf::NamedNode,
        expected_kinds: Vec<RecordKind>,
    },
    StoredFact {
        reference_key: String,
    },
    StructuredValue {
        reference_key: String,
    },
    RetainedPassage {
        passage_key: String,
    },
    PassageIdentity {
        passage_key: String,
    },
    PassageReferenceIdentity {
        reference_key: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedContent<P: Primitives = DefaultPrimitives> {
    pub digest: P::Digest,
    pub retained: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NormalizedSourceTime {
    pub original: Literal,
    pub utc: Literal,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NormalizedSourceTimes {
    pub published_at: Option<NormalizedSourceTime>,
    pub reported_available_at: Option<NormalizedSourceTime>,
}

/// Borrowed input cannot be changed while this preparation result is retained.
/// Its requirements are unverified data. No receipt, owner or caller authority exists here.
pub struct PreparedInput<'a, P: Primitives = DefaultPrimitives> {
    input: &'a EvidenceInput<P>,
    body_digest: P::Digest,
    content: BTreeMap<String, PreparedContent<P>>,
    times: BTreeMap<String, NormalizedSourceTimes>,
    requirements: Vec<ResolutionRequirement>,
    assessment_times: BTreeMap<String, NormalizedSourceTime>,
}

impl<'a, P: Primitives> PreparedInput<'a, P> {
    pub fn input(&self) -> &'a EvidenceInput<P> {
        self.input
    }
    pub fn body_digest(&self) -> P::Digest {
        self.body_digest
    }
    pub fn content(&self) -> &BTreeMap<String, PreparedContent<P>> {
        &self.content
    }
    pub fn normalized_times(&self) -> &BTreeMap<String, NormalizedSourceTimes> {
        &self.times
    }
    pub fn requirements(&self) -> &[ResolutionRequirement] {
        &self.requirements
    }
    pub fn assessment_times(&self) -> &BTreeMap<String, NormalizedSourceTime> {
        &self.assessment_times
    }
}

/// Validate the candidate's local structure and hash its versioned data encoding.
/// Existing records, snapshots and structured values still require runtime resolution.
pub fn prepare_input<'a>(
    input: &'a EvidenceInput,
    control: &dyn ControlCheck,
) -> Result<PreparedInput<'a>> {
    prepare_input_with(input, control)
}

#[doc(hidden)]
pub fn prepare_input_with<'a, P: Primitives>(
    input: &'a EvidenceInput<P>,
    control: &dyn ControlCheck,
) -> Result<PreparedInput<'a, P>> {
    control.check()?;
    if input.claims.len() > MAX_CLAIMS || input.links.len() > MAX_LINKS {
        return Err(Error::invalid(
            "evidence batch exceeds 1000 claims or 10000 links",
        ));
    }
    if input.identities.len() > MAX_IDENTITIES {
        return Err(Error::invalid(
            "evidence batch exceeds 1000 identity proposals",
        ));
    }
    let mut aliases = BTreeMap::new();
    let mut frame = FrameHash::new(b"sparkles-evidence-input-v1", control)?;
    macro_rules! register {
        ($records:expr, $kind:expr) => {
            for (index, record) in ($records).iter().enumerate() {
                control.check()?;
                // Meter every canonical header before allocating its lookup entry.
                frame.charge_content(record.key.as_ref().len().saturating_add(19))?;
                if aliases
                    .insert(record.key.as_ref(), LocalRecord { kind: $kind, index })
                    .is_some()
                {
                    return Err(Error::invalid("batch record aliases must be unique"));
                }
            }
        };
    }
    register!(&input.revisions, RecordKind::SourceRevision);
    register!(&input.renditions, RecordKind::Rendition);
    register!(&input.passages, RecordKind::Passage);
    register!(&input.references, RecordKind::EvidenceRef);
    register!(&input.claims, RecordKind::Claim);
    register!(&input.links, RecordKind::EvidenceLink);
    register!(&input.assessments, RecordKind::Assessment);
    register!(&input.identities, RecordKind::IdentityProposal);
    let mut preparation = Preparation {
        frame,
        aliases,
        requirements: Vec::new(),
        control,
    };
    let mut content = BTreeMap::new();
    let mut times = BTreeMap::new();
    for source in &input.revisions {
        preparation.start(RecordKind::SourceRevision, source.key.as_ref())?;
        preparation.node(&source.source)?;
        preparation.text(source.source_key.as_ref())?;
        preparation.optional_text(source.upstream_version.as_ref().map(AsRef::as_ref))?;
        let (digest, retained) = match source.content.view() {
            SourceContentView::Retained {
                bytes,
                expected_digest,
            } => {
                preparation.frame.charge_content(bytes.len())?;
                let actual = P::Digest::from(*Sha256Digest::of_bytes(bytes, control)?.as_bytes());
                expected_digest_matches(expected_digest, actual)?;
                preparation.number(1)?;
                preparation.optional_digest(expected_digest)?;
                (actual, true)
            }
            SourceContentView::MetadataOnly { digest } => {
                preparation.number(0)?;
                (digest, false)
            }
        };
        preparation.digest(digest)?;
        content.insert(
            source.key.as_ref().to_owned(),
            PreparedContent { digest, retained },
        );
        preparation.number(source.metadata.locators.len() as u64)?;
        for locator in &source.metadata.locators {
            preparation.node(locator)?;
        }
        preparation.number(source.metadata.reported_rights.len() as u64)?;
        for rights in &source.metadata.reported_rights {
            preparation.frame.term(rights)?;
        }
        let normalized = NormalizedSourceTimes {
            published_at: preparation.source_time(&source.times.published_at)?,
            reported_available_at: preparation.source_time(&source.times.reported_available_at)?,
        };
        times.insert(source.key.as_ref().to_owned(), normalized);
        preparation.number(source.lineage.upstream_revisions.len() as u64)?;
        for upstream in &source.lineage.upstream_revisions {
            preparation.reference(upstream, &[RecordKind::SourceRevision])?;
        }
        preparation.number(source.lineage.families.len() as u64)?;
        for family in &source.lineage.families {
            preparation.node(family)?;
        }
        // Framed only when present, under a tag no other field uses, so that a
        // revision without a predecessor keeps the payload digest it had before.
        if let Some(predecessor) = &source.was_revision_of {
            preparation.frame.field(41, &[1])?;
            preparation.reference(predecessor, &[RecordKind::SourceRevision])?;
        }
    }
    if input.revisions.iter().any(|r| r.was_revision_of.is_some()) {
        // 0 = unvisited, 1 = on current path, 2 = verified acyclic.
        let mut state = vec![0u8; input.revisions.len()];
        let mut path = Vec::new();
        for start in 0..input.revisions.len() {
            if state[start] != 0 {
                continue;
            }
            path.clear();
            let mut cur = start;
            loop {
                control.check()?;
                state[cur] = 1;
                path.push(cur);
                let Some(RecordRefView::Local(key)) = input.revisions[cur]
                    .was_revision_of
                    .as_ref()
                    .map(AsRecordRef::view)
                else {
                    break;
                };
                let next = preparation.local_index(key);
                if next == cur {
                    return Err(Error::invalid(
                        "revisions.wasRevisionOf: a source revision cannot revise itself",
                    ));
                }
                if state[next] == 1 {
                    return Err(Error::invalid(
                        "revisions.wasRevisionOf: the batch's source revisions revise each other in a cycle",
                    ));
                }
                if state[next] == 2 {
                    break;
                }
                cur = next;
            }
            for &node in &path {
                state[node] = 2;
            }
        }
    }
    for rendition in &input.renditions {
        preparation.start(RecordKind::Rendition, rendition.key.as_ref())?;
        preparation.reference(&rendition.revision, &[RecordKind::SourceRevision])?;
        preparation.text(rendition.occurrence_key.as_ref())?;
        preparation.method(&rendition.conversion)?;
        if rendition.media_type.is_empty() {
            return Err(Error::invalid("rendition media type is required"));
        }
        preparation.text(&rendition.media_type)?;
        preparation.optional_text(rendition.language.as_deref())?;
        let (digest, retained, kind) = match rendition.content.view() {
            RenditionContentView::NormalizedText(text) => {
                preparation.frame.charge_content(text.len())?;
                (
                    P::Digest::from(*Sha256Digest::of_bytes(text.as_bytes(), control)?.as_bytes()),
                    true,
                    1,
                )
            }
            RenditionContentView::RetainedBytes(bytes) => {
                preparation.frame.charge_content(bytes.len())?;
                (
                    P::Digest::from(*Sha256Digest::of_bytes(bytes, control)?.as_bytes()),
                    true,
                    2,
                )
            }
            RenditionContentView::MetadataOnly(digest) => (digest, false, 0),
        };
        expected_digest_matches(rendition.expected_digest, digest)?;
        preparation.number(kind)?;
        preparation.digest(digest)?;
        preparation.optional_digest(rendition.expected_digest)?;
        content.insert(
            rendition.key.as_ref().to_owned(),
            PreparedContent { digest, retained },
        );
    }
    let mut passage_groups: BTreeMap<usize, PassageGroup> = BTreeMap::new();
    for (passage_index, passage) in input.passages.iter().enumerate() {
        preparation.start(RecordKind::Passage, passage.key.as_ref())?;
        preparation.reference(&passage.revision, &[RecordKind::SourceRevision])?;
        preparation.reference(&passage.rendition, &[RecordKind::Rendition])?;
        preparation.text(passage.occurrence_key.as_ref())?;
        if passage.start >= passage.end {
            return Err(Error::invalid("span-mismatch: passage must be nonempty"));
        }
        preparation.number(passage.start)?;
        preparation.number(passage.end)?;
        preparation.digest(passage.text_digest)?;
        preparation.optional_text(passage.quote.as_deref())?;
        if let RecordRefView::Local(key) = passage.rendition.view() {
            let rendition_index = preparation.local_index(key);
            let rendition = &input.renditions[rendition_index];
            if rendition.revision != passage.revision {
                preparation
                    .requirements
                    .push(ResolutionRequirement::PassageIdentity {
                        passage_key: passage.key.as_ref().into(),
                    });
            }
            match rendition.content.view() {
                RenditionContentView::NormalizedText(_) => {
                    let group = passage_groups.entry(rendition_index).or_default();
                    group.passages.push(passage_index);
                    group.offsets.extend([passage.start, passage.end]);
                }
                _ => preparation
                    .requirements
                    .push(ResolutionRequirement::RetainedPassage {
                        passage_key: passage.key.as_ref().into(),
                    }),
            }
        } else {
            preparation
                .requirements
                .push(ResolutionRequirement::PassageIdentity {
                    passage_key: passage.key.as_ref().into(),
                });
            preparation
                .requirements
                .push(ResolutionRequirement::RetainedPassage {
                    passage_key: passage.key.as_ref().into(),
                });
        }
    }
    verify_local_passages(input, passage_groups, control)?;
    let mut structured_groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (reference_index, reference) in input.references.iter().enumerate() {
        preparation.start(RecordKind::EvidenceRef, reference.key.as_ref())?;
        preparation.text(reference.occurrence_key.as_ref())?;
        match reference.target.view() {
            EvidenceRefTargetView::StoredFact(fact) => {
                preparation.number(1)?;
                preparation.frame.field(30, fact.dataset.as_bytes())?;
                preparation.frame.field(31, fact.branch.as_bytes())?;
                preparation.number(fact.commit)?;
                match &fact.graph {
                    GraphIdentity::Default => preparation.number(0)?,
                    GraphIdentity::Named(graph) => {
                        preparation.number(1)?;
                        preparation.node(graph)?;
                    }
                }
                preparation.triple(&fact.expected)?;
                if has_blank(&fact.expected) && fact.anchor.is_none() {
                    return Err(Error::invalid(
                        "unanchored-evidence: blank-containing facts need a retained anchor",
                    ));
                }
                match &fact.anchor {
                    None => preparation.number(0)?,
                    Some(BlankAnchor::Reifier(node)) => {
                        preparation.number(1)?;
                        preparation.node(node)?;
                    }
                    Some(BlankAnchor::ImportMap(node)) => {
                        preparation.number(2)?;
                        preparation.node(node)?;
                    }
                }
                preparation
                    .requirements
                    .push(ResolutionRequirement::StoredFact {
                        reference_key: reference.key.as_ref().into(),
                    });
            }
            EvidenceRefTargetView::Passage {
                revision,
                rendition,
                passage,
            } => {
                preparation.number(2)?;
                preparation.reference(revision, &[RecordKind::SourceRevision])?;
                preparation.reference(rendition, &[RecordKind::Rendition])?;
                preparation.reference(passage, &[RecordKind::Passage])?;
                if let RecordRefView::Local(key) = passage.view() {
                    let selected = &input.passages[preparation.local_index(key)];
                    if &selected.revision != revision || &selected.rendition != rendition {
                        preparation.requirements.push(
                            ResolutionRequirement::PassageReferenceIdentity {
                                reference_key: reference.key.as_ref().into(),
                            },
                        );
                    }
                } else {
                    preparation.requirements.push(
                        ResolutionRequirement::PassageReferenceIdentity {
                            reference_key: reference.key.as_ref().into(),
                        },
                    );
                }
            }
            EvidenceRefTargetView::Structured {
                revision,
                pointer,
                method,
                value_digest,
            } => {
                preparation.number(3)?;
                preparation.reference(revision, &[RecordKind::SourceRevision])?;
                super::structured::validate_pointer(pointer, control)?;
                preparation.text(pointer)?;
                preparation.method(method)?;
                preparation.digest(value_digest)?;
                let verified = if method.method.as_str() == super::JSON_LEXICAL_UTF8_V1
                    && method.version.as_ref() == super::JSON_LEXICAL_UTF8_VERSION
                    && let RecordRefView::Local(key) = revision.view()
                    && matches!(
                        input.revisions[preparation.local_index(key)].content.view(),
                        SourceContentView::Retained { .. }
                    ) {
                    structured_groups
                        .entry(preparation.local_index(key))
                        .or_default()
                        .push(reference_index);
                    true
                } else {
                    false
                };
                if !verified {
                    preparation
                        .requirements
                        .push(ResolutionRequirement::StructuredValue {
                            reference_key: reference.key.as_ref().into(),
                        });
                }
            }
        }
    }
    verify_local_structured(input, structured_groups, control)?;
    for claim in &input.claims {
        preparation.claim(claim)?;
    }
    for link in &input.links {
        preparation.start(RecordKind::EvidenceLink, link.key.as_ref())?;
        preparation.text(link.occurrence_key.as_ref())?;
        preparation.reference(
            &link.target,
            &[
                RecordKind::Claim,
                RecordKind::Assessment,
                RecordKind::IdentityProposal,
            ],
        )?;
        preparation.reference(&link.evidence, &[RecordKind::EvidenceRef])?;
        preparation.text(match link.relation {
            super::EvidenceRelation::Supports => "supports",
            super::EvidenceRelation::Contradicts => "contradicts",
            super::EvidenceRelation::Mentions => "mentions",
        })?;
        preparation.node(&link.attributed_author)?;
    }
    let mut assessment_times = BTreeMap::new();
    for assessment in &input.assessments {
        preparation.assessment(assessment)?;
        assessment_times.insert(
            assessment.key.as_ref().to_owned(),
            normalize_time(&assessment.evaluated_at)?,
        );
    }
    for identity in &input.identities {
        preparation.identity(identity)?;
    }
    Ok(PreparedInput {
        input,
        body_digest: P::Digest::from(*preparation.frame.finish()?.as_bytes()),
        content,
        times,
        requirements: preparation.requirements,
        assessment_times,
    })
}

struct LocalRecord {
    kind: RecordKind,
    index: usize,
}

struct Preparation<'a> {
    frame: FrameHash<'a>,
    aliases: BTreeMap<&'a str, LocalRecord>,
    requirements: Vec<ResolutionRequirement>,
    control: &'a dyn ControlCheck,
}

impl Preparation<'_> {
    fn text(&mut self, value: &str) -> Result<()> {
        self.frame.field(10, value.as_bytes())
    }
    fn number(&mut self, value: u64) -> Result<()> {
        self.frame.field(11, &value.to_be_bytes())
    }
    fn digest<D: AsRef<[u8; 32]>>(&mut self, value: D) -> Result<()> {
        self.frame.field(12, value.as_ref())
    }
    fn node(&mut self, value: &oxrdf::NamedNode) -> Result<()> {
        validate_iri(value)?;
        self.frame.field(13, value.as_str().as_bytes())
    }
    fn optional_text(&mut self, value: Option<&str>) -> Result<()> {
        self.number(u64::from(value.is_some()))?;
        if let Some(value) = value {
            self.text(value)?;
        }
        Ok(())
    }
    fn optional_digest<D: AsRef<[u8; 32]>>(&mut self, value: Option<D>) -> Result<()> {
        self.number(u64::from(value.is_some()))?;
        if let Some(value) = value {
            self.digest(value)?;
        }
        Ok(())
    }
    fn start(&mut self, kind: RecordKind, alias: &str) -> Result<()> {
        self.control.check()?;
        self.frame.precharged_field(20, &[kind.tag()])?;
        self.frame.precharged_field(10, alias.as_bytes())
    }
    fn source_time(&mut self, time: &Option<Literal>) -> Result<Option<NormalizedSourceTime>> {
        self.number(u64::from(time.is_some()))?;
        match time {
            None => Ok(None),
            Some(time) => {
                self.frame.literal(time)?;
                Ok(Some(normalize_time(time)?))
            }
        }
    }

    fn method<P: Primitives>(&mut self, method: &MethodRef<P>) -> Result<()> {
        self.node(&method.method)?;
        self.text(method.version.as_ref())
    }
    fn triple(&mut self, triple: &Triple) -> Result<()> {
        self.frame.triple(triple)
    }

    fn local_index(&self, key: &str) -> usize {
        self.aliases
            .get(key)
            .expect("validated local reference")
            .index
    }

    fn reference<R: AsRecordRef>(&mut self, reference: &R, allowed: &[RecordKind]) -> Result<()> {
        match reference.view() {
            RecordRefView::Local(key) => {
                let record = self
                    .aliases
                    .get(key)
                    .ok_or_else(|| Error::invalid("unknown batch-local record alias"))?;
                if !allowed.contains(&record.kind) {
                    return Err(Error::invalid(
                        "batch-local reference has the wrong record kind",
                    ));
                }
                self.number(0)?;
                self.text(key)
            }
            RecordRefView::Existing(node) => {
                self.requirements
                    .push(ResolutionRequirement::ExistingRecord {
                        record: node.clone(),
                        expected_kinds: allowed.to_vec(),
                    });
                self.number(1)?;
                self.node(node)
            }
        }
    }

    fn scope(&mut self, scope: &super::Scope) -> Result<()> {
        self.number(scope.len() as u64)?;
        for (predicate, values) in scope {
            self.control.check()?;
            oxiri::Iri::parse(predicate.as_str())
                .map_err(|_| Error::invalid("invalid scope predicate"))?;
            if predicate.starts_with("urn:x-sparkles:evidence:")
                || predicate.starts_with("http://www.w3.org/ns/prov#")
                || [
                    "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
                    "http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies",
                ]
                .contains(&predicate.as_str())
            {
                return Err(Error::invalid(
                    "scope cannot replace structural or authenticated profile fields",
                ));
            }
            self.text(predicate)?;
            self.number(values.len() as u64)?;
            for value in values {
                self.frame.term(value)?;
            }
        }
        Ok(())
    }

    fn confidence<P: Primitives>(
        &mut self,
        value: Option<&Confidence<P>>,
        extraction: bool,
    ) -> Result<()> {
        self.number(u64::from(value.is_some()))?;
        if let Some(value) = value {
            self.frame.check_literal_capacity(&value.value)?;
            value.validate_inner(extraction)?;
            self.node(&value.scale)?;
            self.frame.literal(&value.value)?;
            self.node(&value.evaluator)?;
            self.number(u64::from(value.method.is_some()))?;
            if let Some(method) = &value.method {
                self.method(method)?;
            }
        }
        Ok(())
    }

    fn facets<P: Primitives>(&mut self, facets: &ConfidenceFacets<P>) -> Result<()> {
        self.confidence(facets.source.as_ref(), false)?;
        self.confidence(facets.extraction.as_ref(), true)?;
        self.confidence(facets.analyst.as_ref(), false)
    }

    fn claim<P: Primitives>(&mut self, claim: &ClaimInput<P>) -> Result<()> {
        self.start(RecordKind::Claim, claim.key.as_ref())?;
        self.text(claim.occurrence_key.as_ref())?;
        self.reference(&claim.revision, &[RecordKind::SourceRevision])?;
        self.triple(&claim.proposition)?;
        self.text(match claim.kind {
            super::ClaimKind::Reported => "reported",
            super::ClaimKind::Observation => "observation",
            super::ClaimKind::Hypothesis => "hypothesis",
            super::ClaimKind::Preference => "preference",
        })?;
        self.text(match claim.polarity {
            super::Polarity::Positive => "positive",
            super::Polarity::Negative => "negative",
            super::Polarity::Uncertain => "uncertain",
        })?;
        self.node(&claim.attributed_author)?;
        // A claim's validity enters only through its member (spec C27 §4.4). An
        // assessment's scope keeps the profile's other terms, such as `vt:expiresAt`.
        if claim.scope.keys().any(|p| p.starts_with(VALID_TIME)) {
            return Err(Error::invalid(
                "claim scope cannot name valid-time predicates; use the claim's validity",
            ));
        }
        self.scope(&claim.scope)?;
        self.facets(&claim.confidence)?;
        // Framed only when present, under a tag no other field uses, so that a claim
        // without validity keeps the payload digest it had before validity existed.
        match &claim.validity {
            Some(validity) => self.validity(validity),
            None => Ok(()),
        }
    }

    /// A validity record, refused where the version 1 shapes would refuse it (spec C27
    /// §4.4).
    fn validity(&mut self, validity: &ValidityInput) -> Result<()> {
        self.frame.field(40, &[1])?;
        let start = self.boundary("start", &validity.start)?;
        let end = self.boundary("end", &validity.end)?;
        if let (Some((_, latest_start)), Some((earliest_end, _))) = (start, end)
            && latest_start.partial_cmp(&earliest_end) != Some(std::cmp::Ordering::Less)
        {
            return Err(Error::invalid(
                "validity: temporal-indeterminate-order: the latest start must precede the earliest end",
            ));
        }
        self.normalization(&validity.normalization)
    }

    /// One boundary, and its parsed earliest and latest instants when it is known.
    fn boundary(&mut self, name: &str, b: &BoundaryInput) -> Result<Option<(DateTime, DateTime)>> {
        match b {
            BoundaryInput::Known {
                earliest,
                latest,
                precision,
                source_value,
            } => {
                self.text("known")?;
                self.frame.check_literal_capacity(earliest)?;
                self.frame.literal(earliest)?;
                self.frame.check_literal_capacity(latest)?;
                self.frame.literal(latest)?;
                self.node(precision)?;
                self.text(source_value)?;
                let e = validity_instant(name, earliest)?;
                let l = validity_instant(name, latest)?;
                if e.partial_cmp(&l) == Some(std::cmp::Ordering::Greater) {
                    return Err(Error::invalid(format!(
                        "validity.{name}: the earliest instant follows the latest"
                    )));
                }
                Ok(Some((e, l)))
            }
            BoundaryInput::Unknown { source_value } => {
                self.text("unknown")?;
                self.optional_text(source_value.as_deref())?;
                Ok(None)
            }
            BoundaryInput::Unbounded { source_value } => {
                self.text("unbounded")?;
                self.optional_text(source_value.as_deref())?;
                Ok(None)
            }
        }
    }

    fn normalization(&mut self, n: &NormalizationInput) -> Result<()> {
        self.text(n.status.local())?;
        self.node(&n.method)?;
        self.text(&n.method_version)?;
        self.node(&n.calendar)?;
        self.optional_text(n.timezone_policy.as_deref())?;
        self.optional_text(n.tzdb_version.as_deref())?;
        self.optional_text(n.fold_choice.map(|f| f.as_str()))?;
        for (field, value) in [
            ("methodVersion", Some(n.method_version.as_str())),
            ("timezonePolicy", n.timezone_policy.as_deref()),
            ("tzdbVersion", n.tzdb_version.as_deref()),
        ] {
            if value.is_some_and(str::is_empty) {
                return Err(Error::invalid(format!(
                    "validity.normalization.{field} cannot be empty"
                )));
            }
        }
        if n.status == NormalizationStatus::Normalized
            && n.calendar.as_str() != "urn:x-sparkles:valid-time:Gregorian"
        {
            return Err(Error::invalid(
                "validity.normalization: normalized version 1 values require the Gregorian calendar",
            ));
        }
        if n.fold_choice.is_some() && (n.timezone_policy.is_none() || n.tzdb_version.is_none()) {
            return Err(Error::invalid(
                "validity.normalization: a fold choice requires a timezone policy and a pinned database version",
            ));
        }
        Ok(())
    }

    fn identity<P: Primitives>(&mut self, identity: &IdentityInput<P>) -> Result<()> {
        let n = identity.entities.len();
        if !(MIN_IDENTITY_ENTITIES..=MAX_IDENTITY_ENTITIES).contains(&n) {
            return Err(Error::invalid(format!(
                "identities: a proposal names {MIN_IDENTITY_ENTITIES} to {MAX_IDENTITY_ENTITIES} entities"
            )));
        }
        let mut seen = std::collections::BTreeSet::new();
        if !identity.entities.iter().all(|e| seen.insert(e.as_str())) {
            return Err(Error::invalid(
                "identities: a proposal names an entity twice",
            ));
        }
        match (&identity.preferred, identity.relation) {
            (Some(p), IdentityRelation::PossibleMatch) if !seen.contains(p.as_str()) => {
                return Err(Error::invalid(
                    "identities: the preferred entity is not one of the proposal's entities",
                ));
            }
            (Some(_), IdentityRelation::DistinctEntities) => {
                return Err(Error::invalid(
                    "identities: only a possible match names a preferred entity",
                ));
            }
            _ => {}
        }
        self.start(RecordKind::IdentityProposal, identity.key.as_ref())?;
        self.text(identity.occurrence_key.as_ref())?;
        // the entities are a set, so their order is not part of the payload
        self.number(n as u64)?;
        for e in &seen {
            self.node(&oxrdf::NamedNode::new_unchecked(*e))?;
        }
        self.text(identity.relation.name())?;
        self.number(u64::from(identity.preferred.is_some()))?;
        if let Some(p) = &identity.preferred {
            self.node(p)?;
        }
        self.node(&identity.attributed_author)?;
        self.number(u64::from(identity.method.is_some()))?;
        if let Some(method) = &identity.method {
            self.method(method)?;
        }
        Ok(())
    }

    fn assessment<P: Primitives>(&mut self, assessment: &AssessmentInput<P>) -> Result<()> {
        self.start(RecordKind::Assessment, assessment.key.as_ref())?;
        self.text(assessment.occurrence_key.as_ref())?;
        self.reference(
            &assessment.target,
            &[
                RecordKind::Claim,
                RecordKind::Assessment,
                RecordKind::IdentityProposal,
            ],
        )?;
        self.frame.term(&assessment.conclusion)?;
        self.method(&assessment.method)?;
        self.digest(assessment.configuration_digest)?;
        self.frame.literal(&assessment.evaluated_at)?;
        self.node(&assessment.attributed_evaluator)?;
        self.confidence(assessment.confidence.as_ref(), false)?;
        self.scope(&assessment.scope)?;
        // Inputs are framed only when present, so an assessment without them keeps the
        // digest it had before they existed. The number field cannot be read as the
        // start of the next record.
        let inputs = &assessment.inputs;
        if inputs.len() > MAX_ASSESSMENT_INPUTS {
            return Err(Error::invalid(format!(
                "assessments.inputs: an assessment names at most {MAX_ASSESSMENT_INPUTS} inputs"
            )));
        }
        if (1..inputs.len()).any(|i| inputs[..i].contains(&inputs[i])) {
            return Err(Error::invalid(
                "assessments.inputs: an assessment names an input twice",
            ));
        }
        if !inputs.is_empty() {
            self.number(inputs.len() as u64)?;
            for input in inputs {
                self.reference(input, ASSESSMENT_INPUT_KINDS)?;
            }
        }
        Ok(())
    }
}

fn expected_digest_matches<D: PartialEq>(expected: Option<D>, actual: D) -> Result<()> {
    if expected.is_some_and(|expected| expected != actual) {
        return Err(Error::invalid(
            "contentDigest does not match the retained bytes",
        ));
    }
    Ok(())
}

/// The C27 profile namespace, whose predicates only the validity member writes.
const VALID_TIME: &str = "urn:x-sparkles:valid-time:";

/// A validity instant: an `xsd:dateTime` with an explicit offset.
fn validity_instant(name: &str, value: &Literal) -> Result<DateTime> {
    if value.datatype() != xsd::DATE_TIME {
        return Err(Error::invalid(format!(
            "validity.{name}: an instant requires xsd:dateTime"
        )));
    }
    let parsed: DateTime = value.value().parse().map_err(|_| {
        Error::invalid(format!(
            "validity.{name}: an instant is invalid or outside the supported range"
        ))
    })?;
    if parsed.timezone_offset().is_none() {
        return Err(Error::invalid(format!(
            "validity.{name}: an instant requires an explicit offset"
        )));
    }
    Ok(parsed)
}

/// The UTC form of a validity instant that preparation accepted.
pub(super) fn validity_utc(value: &Literal) -> Result<Literal> {
    let parsed = validity_instant("instant", value)?;
    let utc = parsed
        .adjust(Some(TimezoneOffset::UTC))
        .ok_or_else(|| Error::invalid("validity: UTC conversion is outside the supported range"))?;
    Ok(Literal::new_typed_literal(utc.to_string(), xsd::DATE_TIME))
}

fn normalize_time(value: &Literal) -> Result<NormalizedSourceTime> {
    if value.datatype() != xsd::DATE_TIME {
        return Err(Error::invalid("source timestamp requires xsd:dateTime"));
    }
    let parsed: DateTime = value
        .value()
        .trim_matches([' ', '\t', '\r', '\n'])
        .parse()
        .map_err(|_| {
            Error::invalid("source timestamp is invalid or outside supported precision/range")
        })?;
    if parsed.timezone_offset().is_none() {
        return Err(Error::invalid(
            "source timestamp requires an explicit timezone",
        ));
    }
    let utc = parsed.adjust(Some(TimezoneOffset::UTC)).ok_or_else(|| {
        Error::invalid("source timestamp UTC conversion is outside supported range")
    })?;
    Ok(NormalizedSourceTime {
        original: value.clone(),
        utc: Literal::new_typed_literal(utc.to_string(), xsd::DATE_TIME),
    })
}

#[cfg(test)]
std::thread_local! {
    pub(super) static PASSAGE_CHARACTER_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn verify_local_structured<P: Primitives>(
    input: &EvidenceInput<P>,
    groups: BTreeMap<usize, Vec<usize>>,
    control: &dyn ControlCheck,
) -> Result<()> {
    for (revision, references) in groups {
        control.check()?;
        let SourceContentView::Retained { bytes, .. } = input.revisions[revision].content.view()
        else {
            unreachable!("only retained local revisions are grouped");
        };
        let json = std::str::from_utf8(bytes)
            .map_err(|_| Error::invalid("span-mismatch: JSON reference requires retained UTF-8"))?;
        let pointers: Vec<_> = references
            .iter()
            .map(|index| {
                let EvidenceRefTargetView::Structured { pointer, .. } =
                    input.references[*index].target.view()
                else {
                    unreachable!("only structured references are grouped");
                };
                pointer
            })
            .collect();
        let selected = super::structured::select_json_lexical_utf8_batch(json, &pointers, control)?;
        for (index, selected) in references.into_iter().zip(selected) {
            control.check()?;
            let EvidenceRefTargetView::Structured { value_digest, .. } =
                input.references[index].target.view()
            else {
                unreachable!("only structured references are grouped");
            };
            if selected.digest.as_bytes() != value_digest.as_ref() {
                return Err(Error::invalid(
                    "span-mismatch: JSON selected-value digest differs",
                ));
            }
        }
    }
    Ok(())
}

#[derive(Default)]
struct PassageGroup {
    passages: Vec<usize>,
    offsets: Vec<u64>,
}

fn verify_local_passages<P: Primitives>(
    input: &EvidenceInput<P>,
    groups: BTreeMap<usize, PassageGroup>,
    control: &dyn ControlCheck,
) -> Result<()> {
    for (rendition, mut group) in groups {
        control.check()?;
        let RenditionContentView::NormalizedText(text) = input.renditions[rendition].content.view()
        else {
            unreachable!("only normalized local renditions are grouped");
        };
        group.offsets.sort_unstable();
        group.offsets.dedup();
        let positions = locate_boundaries(text, &group.offsets, control)?;
        let mut digests = BTreeMap::new();
        for index in group.passages {
            control.check()?;
            let passage = &input.passages[index];
            let start = positions[group
                .offsets
                .binary_search(&passage.start)
                .expect("start was grouped")];
            let end = positions[group
                .offsets
                .binary_search(&passage.end)
                .expect("end was grouped")];
            let selected = &text[start..end];
            let digest = match digests.entry((start, end)) {
                std::collections::btree_map::Entry::Occupied(entry) => *entry.get(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    *entry.insert(Sha256Digest::of_bytes(selected.as_bytes(), control)?)
                }
            };
            if passage
                .quote
                .as_deref()
                .is_some_and(|quote| quote != selected)
                || digest.as_bytes() != passage.text_digest.as_ref()
            {
                return Err(Error::invalid(
                    "span-mismatch: quote or text digest does not match",
                ));
            }
        }
    }
    Ok(())
}

#[doc(hidden)]
pub fn locate_boundaries(
    text: &str,
    offsets: &[u64],
    control: &dyn ControlCheck,
) -> Result<Vec<usize>> {
    let mut positions = Vec::with_capacity(offsets.len());
    let mut count = 0u64;
    for (byte, _) in text.char_indices() {
        #[cfg(test)]
        PASSAGE_CHARACTER_VISITS.with(|visits| visits.set(visits.get() + 1));
        if count.is_multiple_of(16_384) {
            control.check()?;
        }
        if offsets.get(positions.len()) == Some(&count) {
            positions.push(byte);
            if positions.len() == offsets.len() {
                return Ok(positions);
            }
        }
        count += 1;
    }
    if offsets.get(positions.len()) == Some(&count) {
        positions.push(text.len());
    }
    if positions.len() != offsets.len() {
        return Err(Error::invalid(
            "span-mismatch: selector exceeds normalized text",
        ));
    }
    control.check()?;
    Ok(positions)
}

#[doc(hidden)]
pub fn has_blank(triple: &Triple) -> bool {
    if matches!(triple.subject, NamedOrBlankNode::BlankNode(_)) {
        return true;
    }
    let mut term = &triple.object;
    loop {
        match term {
            Term::BlankNode(_) => return true,
            Term::Triple(inner) => {
                if matches!(inner.subject, NamedOrBlankNode::BlankNode(_)) {
                    return true;
                }
                term = &inner.object;
            }
            _ => return false,
        }
    }
}
