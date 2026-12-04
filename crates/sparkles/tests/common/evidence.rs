//! Shared fixtures, builders, and operation wrappers for C25/C27/C29 evidence and
//! auth-commit integration tests.
#![allow(dead_code)]

use oxrdf::{Literal, NamedNode, Triple, vocab::xsd};
use sparkles::access::triples::{Caller, Limits, Protection, Rule, TripleRules};
use sparkles::access::{GraphAccess, GraphRule, Graphs, Preparation};
use sparkles::evidence::resolve::StoredFactRef;
use sparkles::evidence::{
    self, BoundaryInput, ClaimInput, ClaimKind, ConflictMode, DecisionInput, Disposition,
    EvidenceInput, EvidenceLinkInput, EvidenceRefInput, EvidenceRefTarget, EvidenceRelation,
    IdentityInput, IdentityRelation, MatchingPolicy, MethodRef, NormalizationInput,
    NormalizationStatus, PassageInput, Polarity, Policy, ProposeOptions, Proposed, RecordKey,
    RecordRef, RecordVersion, RenditionContent, RenditionInput, ReviewOptions, Reviewed, Settings,
    Sha256Digest, SourceContent, SourceRevisionInput, ValidityInput, WithdrawalInput, Withdrawn,
};
use sparkles::history::Retention;
use sparkles::managed::OwnerKind;
use sparkles::task::Control;
use sparkles::{Catalog, Dataset, Error};
use std::sync::Arc;
use uuid::Uuid;

pub const EV: &str = "urn:x-sparkles:evidence:";
pub const SOURCES: &str = "urn:ev:sources";
pub const CLAIMS: &str = "urn:ev:claims";
pub const DECISIONS: &str = "urn:ev:decisions";
pub const SUPPORTS: &str = "urn:ev:supports";
pub const OUTPUT: &str = "urn:ev:accepted";
pub const IDENTITIES: &str = "urn:ev:identities";
pub const IDENTITY: &str = "urn:ev:identity";
pub const MAPS: &str = "urn:ev:maps";
pub const MAP: &str = "urn:ev:map";
const VT_GREGORIAN: &str = "urn:x-sparkles:valid-time:Gregorian";
pub const PROV_USED: &str = "http://www.w3.org/ns/prov#used";

/// A record IRI paired with its content digest.
pub type Target = (NamedNode, Sha256Digest);

#[track_caller]
pub fn iri(s: &str) -> NamedNode {
    NamedNode::new(s).unwrap()
}

#[track_caller]
pub fn key(s: &str) -> RecordKey {
    RecordKey::new(s).unwrap()
}

#[track_caller]
pub fn local(s: &str) -> RecordRef {
    RecordRef::Local(key(s))
}

#[track_caller]
pub fn sha(text: &str) -> Sha256Digest {
    sha_bytes(text.as_bytes())
}

#[track_caller]
pub fn sha_bytes(bytes: &[u8]) -> Sha256Digest {
    Sha256Digest::of_bytes(bytes, &Control::none()).unwrap()
}

pub fn method(m: &str) -> MethodRef {
    method_v(m, "1")
}

pub fn method_v(m: &str, version: &str) -> MethodRef {
    MethodRef {
        method: iri(m),
        version: key(version),
    }
}

pub fn affected() -> Triple {
    Triple::new(iri("urn:release"), iri("urn:affectedBy"), iri("urn:cve"))
}

pub fn affected_cve(cve: &str) -> Triple {
    Triple::new(
        iri("urn:release"),
        iri("urn:affectedBy"),
        iri(&format!("urn:{cve}")),
    )
}

pub fn prep(limit: u64) -> Preparation {
    Preparation::new(Control::none(), limit).unwrap()
}

pub fn prep_64m() -> Preparation {
    prep(64 << 20)
}

/// Extract `Error::code()` as a `String`, panicking if `r` succeeded.
#[track_caller]
pub fn err_code<T: std::fmt::Debug>(r: sparkles::Result<T>) -> String {
    match r {
        Err(e) => e.code().to_string(),
        Ok(v) => panic!("expected error, got Ok({v:?})"),
    }
}

/// Extract `Error::Managed(m).code` as a `&'static str`, panicking otherwise.
#[track_caller]
pub fn managed_code<T: std::fmt::Debug>(r: sparkles::Result<T>) -> &'static str {
    match r {
        Err(Error::Managed(m)) => m.code,
        other => panic!("expected managed error, got {other:?}"),
    }
}

/// Extract the error display message, panicking if `r` succeeded.
#[track_caller]
pub fn err_message<T: std::fmt::Debug>(r: sparkles::Result<T>) -> String {
    match r {
        Err(e) => e.to_string(),
        Ok(v) => panic!("expected error, got Ok({v:?})"),
    }
}

// ---------------------------------------------------------------------------
// Graph & triple-level access helpers
// ---------------------------------------------------------------------------

pub fn all() -> Option<Arc<GraphAccess>> {
    Some(Arc::new(GraphAccess::all()))
}

pub fn read_only(graphs: &[&str]) -> Arc<GraphAccess> {
    Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new(graphs.iter().copied(), &[])),
        Graphs::none(),
    ))
}

pub fn read_only_opt(graphs: &[&str]) -> Option<Arc<GraphAccess>> {
    Some(read_only(graphs))
}

pub fn read_graphs_write_all(graphs: &[&str]) -> Option<Arc<GraphAccess>> {
    Some(Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new(graphs.iter().copied(), &[])),
        Graphs::All,
    )))
}

pub fn read_all_write_graphs(graphs: &[&str]) -> Option<Arc<GraphAccess>> {
    Some(Arc::new(GraphAccess::graphs(
        Graphs::All,
        Graphs::Only(GraphRule::new(graphs.iter().copied(), &[])),
    )))
}

pub fn rw_graphs_arc(read: &[&str], write: &[&str]) -> Arc<GraphAccess> {
    Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new(read.iter().copied(), &[])),
        Graphs::Only(GraphRule::new(write.iter().copied(), &[])),
    ))
}

/// Build a `Rule` protecting `predicates` (optionally scoped to `graphs` and/or a SPARQL
/// `pattern`) with the given `read` and `write` exemptions.
pub fn predicate_rule(
    name: &str,
    predicates: &[&str],
    graphs: Option<&[&str]>,
    pattern: Option<String>,
    read: Graphs,
    write: Graphs,
) -> Rule {
    Rule {
        protection: Arc::new(Protection {
            name: name.into(),
            predicates: Some(predicates.iter().map(|p| (*p).to_string()).collect()),
            classes: None,
            subclasses: false,
            graphs: graphs.map(|gs| Graphs::Only(GraphRule::new(gs.iter().copied(), &[]))),
            pattern,
            prefixes: Default::default(),
            hide_inferences: false,
        }),
        read,
        write,
    }
}

/// Build a `Rule` protecting `classes` (optionally scoped to `graphs`) with `read`/`write`
/// exemptions.
pub fn class_rule(
    name: &str,
    classes: &[&str],
    graphs: Option<&[&str]>,
    read: Graphs,
    write: Graphs,
) -> Rule {
    Rule {
        protection: Arc::new(Protection {
            name: name.into(),
            predicates: None,
            classes: Some(classes.iter().map(|c| (*c).to_string()).collect()),
            subclasses: false,
            graphs: graphs.map(|gs| Graphs::Only(GraphRule::new(gs.iter().copied(), &[]))),
            pattern: None,
            prefixes: Default::default(),
            hide_inferences: false,
        }),
        read,
        write,
    }
}

/// Build a `GraphAccess` that hides `predicates` in `graphs` with the given graph-level
/// `read`/`write` permissions and triple-rule `limits`.
pub fn mask_predicates_in(
    name: &str,
    predicates: &[&str],
    graphs: Option<&[&str]>,
    read: Graphs,
    write: Graphs,
    limits: Limits,
) -> Arc<GraphAccess> {
    Arc::new(GraphAccess::with_triples(
        read,
        write,
        TripleRules {
            rules: vec![predicate_rule(
                name,
                predicates,
                graphs,
                None,
                Graphs::none(),
                Graphs::none(),
            )],
            caller: Caller::default(),
            limits,
        },
    ))
}

/// A caller with full graph access whose view hides `predicate` in `graph`.
pub fn mask_predicate(predicate: &str, graph: &str) -> Option<Arc<GraphAccess>> {
    Some(mask_predicates_in(
        "masked",
        &[predicate],
        Some(&[graph]),
        Graphs::All,
        Graphs::All,
        Limits::default(),
    ))
}

/// A caller with full graph access whose view hides `predicate` in `graph` under custom limits.
pub fn mask_predicate_with_limits(
    predicate: &str,
    graph: &str,
    limits: Limits,
) -> Option<Arc<GraphAccess>> {
    Some(mask_predicates_in(
        "masked",
        &[predicate],
        Some(&[graph]),
        Graphs::All,
        Graphs::All,
        limits,
    ))
}

// ---------------------------------------------------------------------------
// Dataset, catalog, and settings setup helpers
// ---------------------------------------------------------------------------

pub fn memory_with_history() -> Dataset {
    let ds = Dataset::memory();
    ds.store()
        .activate_memory_configuration_history(&prep_64m())
        .unwrap();
    ds
}

pub fn memory_with_history_and_retention(keep_commits: u64) -> Dataset {
    let ds = Dataset::memory();
    ds.store()
        .set_retention(Retention {
            keep_commits: Some(keep_commits),
            ..Default::default()
        })
        .unwrap();
    ds.store()
        .activate_memory_configuration_history(&prep_64m())
        .unwrap();
    ds
}

pub fn persistent_with_history(settings: Option<&Settings>) -> (tempfile::TempDir, Dataset) {
    let dir = tempfile::tempdir().unwrap();
    {
        let ds = Dataset::open(dir.path()).unwrap();
        if let Some(s) = settings {
            evidence::configure(&ds, s, &Control::none()).unwrap();
        }
    }
    sparkles::migrate::activate_configuration_history(dir.path(), false, &prep_64m()).unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    (dir, ds)
}

pub fn configured_memory(settings: &Settings) -> Dataset {
    let ds = Dataset::memory();
    evidence::configure(&ds, settings, &Control::none()).unwrap();
    ds
}

pub fn configured_memory_with_history(settings: &Settings) -> Dataset {
    let ds = memory_with_history();
    evidence::configure(&ds, settings, &Control::none()).unwrap();
    ds
}

pub fn catalog_pair(first: &str, second: &str) -> (tempfile::TempDir, Catalog, Dataset, Dataset) {
    let dir = tempfile::tempdir().unwrap();
    let catalog = Catalog::open(dir.path(), Default::default()).unwrap();
    let a = catalog.create(first, &Default::default()).unwrap();
    let b = catalog.create(second, &Default::default()).unwrap();
    (dir, catalog, a, b)
}

pub fn policy(
    version: u32,
    admitted_kinds: Vec<ClaimKind>,
    conflicts: ConflictMode,
    boundary: &[&str],
    decisions: &str,
    supports: &str,
    output: &str,
) -> Policy {
    Policy {
        version,
        admitted_kinds,
        required_scope: Vec::new(),
        conflicts,
        boundary: boundary.iter().map(|g| (*g).into()).collect(),
        decisions: decisions.into(),
        supports: supports.into(),
        output: output.into(),
    }
}

pub fn matching_policy(
    version: u32,
    boundary: &[&str],
    decisions: &str,
    maps: &str,
    output: &str,
) -> MatchingPolicy {
    MatchingPolicy {
        version,
        boundary: boundary.iter().map(|g| (*g).into()).collect(),
        decisions: decisions.into(),
        maps: maps.into(),
        output: output.into(),
    }
}

/// Standard settings with `"main"` claim policy (`AdmitLabelled`) and `"people"` matching
/// policy over the canonical `urn:ev:*` graphs.
pub fn standard_settings(version: u32) -> Settings {
    Settings {
        enabled: true,
        source_records: vec![SOURCES.into()],
        proposals: vec![CLAIMS.into()],
        decisions: vec![DECISIONS.into()],
        supports: vec![SUPPORTS.into()],
        identity: vec![IDENTITIES.into(), MAPS.into()],
        projections: vec![OUTPUT.into(), MAP.into()],
        policies: [(
            "main".to_string(),
            policy(
                version,
                vec![ClaimKind::Reported],
                ConflictMode::AdmitLabelled,
                &[SOURCES, CLAIMS],
                DECISIONS,
                SUPPORTS,
                OUTPUT,
            ),
        )]
        .into_iter()
        .collect(),
        matching_policies: [(
            "people".to_string(),
            matching_policy(1, &[IDENTITIES], DECISIONS, MAPS, MAP),
        )]
        .into_iter()
        .collect(),
        ..Settings::default()
    }
}

/// Read the current evidence protection nonce for `graph`, if protected.
pub fn protection_nonce(ds: &Dataset, graph: &str) -> Option<Uuid> {
    ds.store().managed_graphs().unwrap().and_then(|reg| {
        reg.owners
            .get(&OwnerKind::Evidence)
            .and_then(|owner| owner.protections.get(graph).copied())
    })
}

/// Read the current evidence protection nonce for `graph`, panicking if absent.
#[track_caller]
pub fn require_protection_nonce(ds: &Dataset, graph: &str) -> Uuid {
    protection_nonce(ds, graph).unwrap_or_else(|| panic!("{graph} not protected by Evidence"))
}

// ---------------------------------------------------------------------------
// Evidence input builders
// ---------------------------------------------------------------------------

pub fn metadata_revision(
    rec_key: &str,
    source_iri: &str,
    source_key: &str,
    digest_text: &str,
) -> SourceRevisionInput {
    SourceRevisionInput {
        version: RecordVersion::V1,
        key: key(rec_key),
        source: iri(source_iri),
        source_key: key(source_key),
        upstream_version: None,
        content: SourceContent::MetadataOnly {
            digest: sha(digest_text),
        },
        metadata: Default::default(),
        times: Default::default(),
        lineage: Default::default(),
        was_revision_of: None,
    }
}

pub fn retained_revision(
    rec_key: &str,
    source_iri: &str,
    source_key: &str,
    bytes: Vec<u8>,
    expected_digest: Option<Sha256Digest>,
) -> SourceRevisionInput {
    SourceRevisionInput {
        version: RecordVersion::V1,
        key: key(rec_key),
        source: iri(source_iri),
        source_key: key(source_key),
        upstream_version: None,
        content: SourceContent::Retained {
            bytes,
            expected_digest,
        },
        metadata: Default::default(),
        times: Default::default(),
        lineage: Default::default(),
        was_revision_of: None,
    }
}

pub fn claim_input(
    rec_key: &str,
    occurrence: &str,
    rev_key: &str,
    proposition: Triple,
    polarity: Polarity,
    author: &str,
) -> ClaimInput {
    ClaimInput {
        version: RecordVersion::V1,
        key: key(rec_key),
        occurrence_key: key(occurrence),
        revision: local(rev_key),
        proposition,
        kind: ClaimKind::Reported,
        polarity,
        attributed_author: iri(author),
        scope: Default::default(),
        confidence: Default::default(),
        validity: None,
    }
}

pub fn validity_range(start: &str, end: &str) -> ValidityInput {
    ValidityInput {
        start: BoundaryInput::Known {
            earliest: Literal::new_typed_literal(start, xsd::DATE_TIME),
            latest: Literal::new_typed_literal(start, xsd::DATE_TIME),
            precision: iri("urn:x-sparkles:valid-time:Second"),
            source_value: start.into(),
        },
        end: BoundaryInput::Known {
            earliest: Literal::new_typed_literal(end, xsd::DATE_TIME),
            latest: Literal::new_typed_literal(end, xsd::DATE_TIME),
            precision: iri("urn:x-sparkles:valid-time:Second"),
            source_value: end.into(),
        },
        normalization: NormalizationInput {
            status: NormalizationStatus::Normalized,
            method: iri("https://example.org/norm"),
            method_version: "1".into(),
            calendar: iri(VT_GREGORIAN),
            timezone_policy: None,
            tzdb_version: None,
            fold_choice: None,
        },
    }
}

pub fn jan_validity() -> ValidityInput {
    validity_range("2026-01-01T00:00:00Z", "2026-02-01T00:00:00Z")
}

pub fn claim_batch(
    source_key: &str,
    occurrence: &str,
    proposition: Triple,
    polarity: Polarity,
    author: &str,
    digest_text: &str,
    validity: Option<ValidityInput>,
) -> EvidenceInput {
    let mut claim = claim_input("claim", occurrence, "rev", proposition, polarity, author);
    claim.validity = validity;
    EvidenceInput {
        revisions: vec![metadata_revision(
            "rev",
            &format!("urn:source:{source_key}"),
            source_key,
            digest_text,
        )],
        claims: vec![claim],
        ..Default::default()
    }
}

pub fn decision(
    k: &str,
    target: &Target,
    disposition: Disposition,
    supersedes: Option<&NamedNode>,
) -> DecisionInput {
    DecisionInput {
        key: k.into(),
        target: target.0.clone(),
        target_digest: target.1,
        disposition,
        supersedes: supersedes.cloned(),
    }
}

pub fn withdrawal(k: &str, target: &Target) -> WithdrawalInput {
    WithdrawalInput {
        key: k.into(),
        target: target.0.clone(),
        target_digest: target.1,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn rendition_input(
    rec_key: &str,
    revision: RecordRef,
    occurrence: &str,
    method_iri: &str,
    media_type: &str,
    language: Option<&str>,
    content: RenditionContent,
) -> RenditionInput {
    RenditionInput {
        version: RecordVersion::V1,
        key: key(rec_key),
        revision,
        occurrence_key: key(occurrence),
        conversion: method(method_iri),
        media_type: media_type.into(),
        language: language.map(Into::into),
        content,
        expected_digest: None,
    }
}

pub fn rendition_text(
    rec_key: &str,
    rev_key: &str,
    occurrence: &str,
    method_iri: &str,
    text: &str,
) -> RenditionInput {
    rendition_input(
        rec_key,
        local(rev_key),
        occurrence,
        method_iri,
        "text/plain",
        Some("en"),
        RenditionContent::NormalizedText(text.into()),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn passage_input(
    rec_key: &str,
    revision: RecordRef,
    rendition: RecordRef,
    occurrence: &str,
    start: u64,
    end: u64,
    text_digest: Sha256Digest,
    quote: Option<String>,
) -> PassageInput {
    PassageInput {
        version: RecordVersion::V1,
        key: key(rec_key),
        revision,
        rendition,
        occurrence_key: key(occurrence),
        start,
        end,
        text_digest,
        quote,
    }
}

pub fn passage_span(
    rec_key: &str,
    rev_key: &str,
    rend_key: &str,
    occurrence: &str,
    start: u64,
    end: u64,
    quote: &str,
) -> PassageInput {
    passage_input(
        rec_key,
        local(rev_key),
        local(rend_key),
        occurrence,
        start,
        end,
        sha(quote),
        Some(quote.into()),
    )
}

pub fn evidence_ref_input(
    rec_key: &str,
    occurrence: &str,
    target: EvidenceRefTarget,
) -> EvidenceRefInput {
    EvidenceRefInput {
        version: RecordVersion::V1,
        key: key(rec_key),
        occurrence_key: key(occurrence),
        target,
    }
}

pub fn passage_ref(
    rec_key: &str,
    occurrence: &str,
    rev_key: &str,
    rend_key: &str,
    passage_key: &str,
) -> EvidenceRefInput {
    evidence_ref_input(
        rec_key,
        occurrence,
        EvidenceRefTarget::Passage {
            revision: local(rev_key),
            rendition: local(rend_key),
            passage: local(passage_key),
        },
    )
}

pub fn stored_fact_ref(rec_key: &str, occurrence: &str, fact: StoredFactRef) -> EvidenceRefInput {
    evidence_ref_input(rec_key, occurrence, EvidenceRefTarget::StoredFact(fact))
}

pub fn evidence_link(
    rec_key: &str,
    occurrence: &str,
    target: RecordRef,
    evidence_ref: RecordRef,
    relation: EvidenceRelation,
    author: &str,
) -> EvidenceLinkInput {
    EvidenceLinkInput {
        version: RecordVersion::V1,
        key: key(rec_key),
        occurrence_key: key(occurrence),
        target,
        evidence: evidence_ref,
        relation,
        attributed_author: iri(author),
    }
}

pub fn identity_input(
    rec_key: &str,
    occurrence: &str,
    entities: Vec<NamedNode>,
    relation: IdentityRelation,
    preferred: Option<NamedNode>,
    author: &str,
    method_ref: Option<MethodRef>,
) -> IdentityInput {
    IdentityInput {
        version: RecordVersion::V1,
        key: key(rec_key),
        occurrence_key: key(occurrence),
        entities,
        relation,
        preferred,
        attributed_author: iri(author),
        method: method_ref,
    }
}

// ---------------------------------------------------------------------------
// Proposed record lookups & operation wrappers
// ---------------------------------------------------------------------------

#[track_caller]
pub fn record_of(p: &Proposed, alias: &str) -> Target {
    let r = p
        .records
        .iter()
        .find(|r| r.key == alias)
        .unwrap_or_else(|| panic!("no record with key {alias:?} in proposal"));
    (r.iri.clone(), r.digest)
}

#[track_caller]
pub fn iri_of(p: &Proposed, alias: &str) -> NamedNode {
    record_of(p, alias).0
}

#[track_caller]
pub fn digest_of(p: &Proposed, alias: &str) -> Sha256Digest {
    record_of(p, alias).1
}

pub fn propose_all(
    ds: &Dataset,
    input: &EvidenceInput,
    opts: &ProposeOptions,
) -> sparkles::Result<Proposed> {
    evidence::propose(
        None,
        ds,
        ds,
        input,
        opts,
        &mut |_, _| all(),
        &Control::none(),
    )
}

pub fn propose_in_catalog(
    catalog: &Catalog,
    ds: &Dataset,
    input: &EvidenceInput,
    opts: &ProposeOptions,
) -> sparkles::Result<Proposed> {
    evidence::propose(
        Some(catalog),
        ds,
        ds,
        input,
        opts,
        &mut |_, _| all(),
        &Control::none(),
    )
}

pub fn review_at_head(
    ds: &Dataset,
    policy_name: &str,
    version: u32,
    decisions: &[DecisionInput],
    opts: &ReviewOptions,
    access: Option<Arc<GraphAccess>>,
) -> sparkles::Result<Reviewed> {
    let mut o = opts.clone();
    if o.if_head.is_none() {
        o.if_head = Some(ds.store().head_commit().seq);
    }
    evidence::review(
        None,
        ds,
        ds,
        policy_name,
        version,
        decisions,
        &o,
        &mut |_, _| access.clone(),
        &Control::none(),
    )
}

pub fn withdraw_one(
    ds: &Dataset,
    target: &Target,
    opts: &ReviewOptions,
) -> sparkles::Result<Withdrawn> {
    evidence::withdraw(
        ds,
        ds,
        &[withdrawal("w", target)],
        opts,
        &mut |_, _| all(),
        &Control::none(),
    )
}

pub fn count_class(ds: &Dataset, class: &str, graph: &str) -> usize {
    ds.select(&format!(
        "SELECT ?x WHERE {{ GRAPH <{graph}> {{ ?x a <{EV}{class}> }} }}"
    ))
    .unwrap()
    .len()
}
