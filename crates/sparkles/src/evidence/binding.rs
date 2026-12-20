//! Shared JSON request/response helpers for the Python, Node.js and JVM evidence
//! bindings (spec C25, roadmap item 509).
//!
//! Request and response shapes follow the camelCase contract of the HTTP and MCP
//! evidence operations so all three bindings validate and format records identically.

use super::resolve::{
    BlankAnchor, GraphIdentity, MAX_REFERENCES, RecordRequest, Reference, Resolution, StoredFactRef,
};
use super::wire::{
    self, AssessmentJson, BoundaryJson, ClaimJson, ConfidenceJson, ContentJson, DecisionJson,
    EvidenceRefJson, FlexibleU64, HeldCommitJson, IdentityJson, LinkJson, MAX_KEY_BYTES,
    MethodJson, PassageJson, RefJson, RenditionJson, ResolveReferenceJson, RevisionJson,
    StoredFactJson, ValidityJson, WithdrawalJson, XSD, de_opt_u64, de_u32, de_u64,
};
use super::{
    AssessmentInput, BoundaryInput, ClaimInput, ClaimKind, Confidence, ConfidenceFacets,
    EvidenceInput, EvidenceLinkInput, EvidenceRefInput, EvidenceRefTarget, IdentityInput,
    IdentityRelation, MAX_ASSESSMENT_INPUTS, MAX_BATCH_CLAIMS, MAX_CHANGED, MAX_CLAIMS,
    MAX_COMMITS, MAX_DECISIONS, MAX_IDENTITIES, MAX_IDENTITY_ENTITIES, MAX_LINKS, MAX_RESOLVE,
    NormalizationInput, PassageInput, Polarity, ProposeOptions, RecordKey, RecordVersion,
    RenditionContent, RenditionInput, ReviewOptions, Scope, Sha256Digest, SourceContent,
    SourceLineage, SourceMetadata, SourceRevisionInput, SourceTimes, ValidityInput,
};
use crate::access::GraphAccess;
use crate::task::Control;
use crate::{Dataset, Error, Result};
use oxrdf::{Literal, NamedNode, Term, Triple};
use serde::Deserialize;
use serde_json::{Value as J, json};
use sparkles_core::error::{Budget, BudgetKind};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use uuid::Uuid;

mod temporal;
pub use temporal::project_validity_bytes;

/// The principal IRI recorded when an embedded binding caller does not pass one.
pub const DEFAULT_PRINCIPAL: &str = "urn:x-sparkles:principal:local";

/// The most bytes a raw evidence settings payload holds (spec C25 §8).
pub const MAX_SETTINGS_BYTES: usize = sparkles_core::evidence::MAX_SETTINGS_BYTES;
/// The most bytes a raw hold request payload holds.
pub const MAX_HOLD_BYTES: usize = 4 << 20;
/// The most bytes a raw resolution request payload holds (spec C25 §8).
pub const MAX_RESOLVE_BYTES: usize = 16 << 20;
/// The most bytes a raw proposal request payload holds (16 MiB decoded + JSON/base64 framing).
pub const MAX_CLAIMS_BYTES: usize = 24 << 20;
/// The most bytes a raw review or withdrawal request payload holds (spec C25 §8).
pub const MAX_REVIEW_BYTES: usize = 4 << 20;

/// The most holds returned in one page.
const MAX_PAGE: usize = 1000;

fn budget_exceeded(limit: usize, requested: usize) -> Error {
    Error::BudgetExceeded(Budget {
        kind: BudgetKind::DecompressedBytes,
        limit: limit as u64,
        requested: requested as u64,
    })
}

/// Refuse raw request payloads that exceed the C25 §8 transport byte cap before parsing.
pub fn check_raw_bytes(bytes: &[u8], limit: usize) -> Result<()> {
    if bytes.len() > limit {
        return Err(budget_exceeded(limit, bytes.len()));
    }
    Ok(())
}

fn require_main(dataset: &Dataset) -> Result<()> {
    if dataset.store().is_branch() {
        return Err(Error::invalid(
            "evidence operations run on the main dataset; pass branch to target a branch",
        ));
    }
    Ok(())
}

fn base64_decoded_len_bound(s: &str) -> usize {
    let b = s.as_bytes();
    let pad = b.iter().rev().take(2).take_while(|&&c| c == b'=').count();
    (b.len() / 4)
        .saturating_mul(3)
        .saturating_add(b.len() % 4)
        .saturating_sub(pad)
}

fn bad(field: impl std::fmt::Display, why: impl std::fmt::Display) -> Error {
    Error::invalid(format!("{field}: {why}"))
}

fn named(field: &str, value: &str) -> Result<NamedNode> {
    Ok(wire::named(field, value)?)
}

fn key_of(field: &str, key: &str) -> Result<String> {
    Ok(wire::key_of(field, key)?)
}

fn record_key(field: &str, value: &str) -> Result<RecordKey> {
    Ok(wire::record_key(field, value)?)
}

fn digest(field: &str, value: &str) -> Result<Sha256Digest> {
    Ok(wire::digest(field, value)?)
}

/// Resolve the logical dataset (`main` or a named branch) for an evidence operation.
pub fn logical_dataset(main: &Dataset, branch: Option<&str>) -> Result<Dataset> {
    require_main(main)?;
    match branch {
        None | Some(crate::branch::MAIN) => Ok(main.clone()),
        Some(name) => main.branch(name),
    }
}

/// Resolve the logical branch store (`main` or a named branch) for a read-only
/// evidence operation without constructing a `Dataset` wrapper or taking any writer
/// lock.
fn logical_store<'a>(
    main: &'a Dataset,
    branch: Option<&str>,
) -> Result<crate::store::BranchStore<'a>> {
    require_main(main)?;
    match branch {
        None | Some(crate::branch::MAIN) => Ok(crate::store::BranchStore::Main(main.store())),
        Some(name) => {
            // Confirm the main dataset handle is still open without taking writer locks.
            main.branch(crate::branch::MAIN)?;
            main.store().branch(name)
        }
    }
}

fn all_read(_ds: &Dataset, _branch: &str) -> Option<Arc<GraphAccess>> {
    Some(Arc::new(GraphAccess::all()))
}

// ------------------------------------------------------------------ settings ----

/// Read the dataset's evidence settings and current graph protection state.
pub fn settings(dataset: &Dataset) -> Result<J> {
    require_main(dataset)?;
    wire::settings_body(super::settings(dataset)?)
}

/// Parse and record complete evidence settings, protecting the graphs of their roles.
pub fn configure(dataset: &Dataset, bytes: &[u8], control: &Control) -> Result<J> {
    control.check()?;
    require_main(dataset)?;
    check_raw_bytes(bytes, MAX_SETTINGS_BYTES)?;
    let parsed = super::parse_settings(bytes, control)?;
    wire::settings_body(super::configure(dataset, &parsed, control)?)
}

/// Stop protecting one evidence role graph so ordinary writes can change it.
pub fn detach(dataset: &Dataset, graph: &str) -> Result<J> {
    require_main(dataset)?;
    wire::settings_body(super::detach(dataset, graph)?)
}

// --------------------------------------------------------------------- holds ----

fn branch_names(store: &crate::store::Store) -> HashMap<Uuid, String> {
    store.listed_branch_names()
}

fn branch_id(store: &crate::store::Store, name: &str) -> Result<Uuid> {
    if name == crate::branch::MAIN {
        return Ok(store.owner_dataset_id());
    }
    store.branch_id_of(name)
}

/// List durable evidence holds, optionally filtered by branch and paginated by id.
pub fn holds(
    dataset: &Dataset,
    on_branch: Option<&str>,
    after: Option<&str>,
    limit: Option<usize>,
) -> Result<J> {
    require_main(dataset)?;
    let limit = limit.unwrap_or(MAX_PAGE);
    if limit == 0 || limit > MAX_PAGE {
        return Err(Error::invalid(format!(
            "limit must be between 1 and {MAX_PAGE}"
        )));
    }
    let after = after
        .map(|s| {
            s.parse::<Uuid>()
                .map_err(|_| bad("after", format!("not a hold id: {s}")))
        })
        .transpose()?;
    let store = dataset.store();
    let names = branch_names(store);
    let branch = on_branch.map(|b| branch_id(store, b)).transpose()?;
    let all = super::holds(dataset)?;
    let held: usize = all.iter().map(|h| h.commits.len()).sum();
    let mut page: Vec<J> = Vec::new();
    let mut next = None;
    for h in all.iter().filter(|h| {
        after.is_none_or(|a| h.id > a)
            && branch.is_none_or(|b| h.commits.iter().any(|c| c.branch_id == b))
    }) {
        if page.len() == limit {
            next = page.last().map(|p: &J| p["id"].clone());
            break;
        }
        page.push(wire::hold_json(h, &names, None));
    }
    Ok(json!({
        "holds": page,
        "next": next,
        "heldCommits": held,
        "maxCommits": MAX_COMMITS,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AcquireHoldJson {
    id: Option<Uuid>,
    commits: Vec<HeldCommitJson<FlexibleU64>>,
}

fn acquire_hold_req(dataset: &Dataset, req: AcquireHoldJson) -> Result<J> {
    if req.commits.is_empty() {
        return Err(Error::invalid("a hold names at least one commit"));
    }
    if req.commits.len() > MAX_COMMITS {
        return Err(Error::invalid(format!(
            "a hold names at most {MAX_COMMITS} commits"
        )));
    }
    let store = dataset.store();
    let mut commits = Vec::with_capacity(req.commits.len());
    for c in &req.commits {
        let bid = match (&c.branch, c.branch_id) {
            (Some(b), None) => branch_id(store, b)?,
            (None, Some(id)) => id,
            (None, None) => branch_id(store, crate::branch::MAIN)?,
            (Some(_), Some(_)) => {
                return Err(Error::invalid(
                    "a held commit names its branch by branch or branchId, not both",
                ));
            }
        };
        commits.push(super::CommitRef {
            branch_id: bid,
            seq: c.commit.0,
        });
    }
    let id = req.id.unwrap_or_else(Uuid::new_v4);
    let acquired = super::acquire_hold(dataset, id, &commits)?;
    let names = branch_names(store);
    Ok(json!({
        "created": acquired.created,
        "hold": wire::hold_json(&acquired.hold, &names, None),
    }))
}

/// Acquire a durable evidence hold from a raw UTF-8 JSON request payload.
pub fn acquire_hold_bytes(dataset: &Dataset, bytes: &[u8]) -> Result<J> {
    require_main(dataset)?;
    check_raw_bytes(bytes, MAX_HOLD_BYTES)?;
    let req: AcquireHoldJson = serde_json::from_slice(bytes)
        .map_err(|e| Error::invalid(format!("invalid hold request: {e}")))?;
    acquire_hold_req(dataset, req)
}

/// Release an evidence hold by UUID, returning whether it existed.
pub fn release_hold(dataset: &Dataset, id: &str) -> Result<bool> {
    require_main(dataset)?;
    let id: Uuid = id
        .parse()
        .map_err(|_| Error::invalid(format!("not a hold id: {id}")))?;
    super::release_hold(dataset, id)
}

// ---------------------------------------------------------------- resolution ----

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResolveRequestJson {
    branch: Option<String>,
    references: Vec<ResolveReferenceJson<FlexibleU64>>,
}

fn parse_triple(field: &str, text: &str) -> Result<Triple> {
    Ok(wire::parse_triple(field, text)?)
}

fn parse_term_with<F, D>(field: F, text: &str) -> Result<Term>
where
    F: FnOnce() -> D,
    D: std::fmt::Display,
{
    Ok(wire::parse_term_with(field, text)?)
}

fn stored_fact_ref_with(
    at: &str,
    f: StoredFactJson<FlexibleU64>,
    mut decoded_bytes: Option<&mut usize>,
    control: &Control,
) -> Result<StoredFactRef> {
    control.check()?;
    let graph = match &f.graph {
        None => GraphIdentity::Default,
        Some(g) => {
            if let Some(bytes) = decoded_bytes.as_deref_mut() {
                charge_decoded(bytes, g.len())?;
            }
            GraphIdentity::Named(named(&format!("{at}.graph"), g)?)
        }
    };
    let anchor = match (&f.reifier, &f.import_map) {
        (Some(_), Some(_)) => {
            return Err(bad(at, "name a reifier or an import mapping, not both"));
        }
        (Some(r), None) => {
            if let Some(bytes) = decoded_bytes.as_deref_mut() {
                charge_decoded(bytes, r.len())?;
            }
            Some(BlankAnchor::Reifier(named(&format!("{at}.reifier"), r)?))
        }
        (None, Some(m)) => {
            if let Some(bytes) = decoded_bytes.as_deref_mut() {
                charge_decoded(bytes, m.len())?;
            }
            Some(BlankAnchor::ImportMap(named(
                &format!("{at}.importMap"),
                m,
            )?))
        }
        (None, None) => None,
    };
    let expected = match decoded_bytes {
        Some(bytes) => parse_triple_metered(&format!("{at}.triple"), &f.triple, bytes, control)?,
        None => parse_triple(&format!("{at}.triple"), &f.triple)?,
    };
    Ok(StoredFactRef {
        dataset: f.dataset_id,
        branch: f.branch_id,
        commit: f.commit.0,
        graph,
        expected,
        anchor,
    })
}

fn resolve_req(
    main: &Dataset,
    branch: Option<&str>,
    req: ResolveRequestJson,
    control: &Control,
) -> Result<J> {
    control.check()?;
    if req.references.len() > MAX_REFERENCES {
        return Err(bad(
            "references",
            format!("at most {MAX_REFERENCES} references"),
        ));
    }
    let mut keys = HashSet::new();
    let mut references = Vec::with_capacity(req.references.len());
    for (i, r) in req.references.into_iter().enumerate() {
        control.check()?;
        let at = format!("references[{i}]");
        let key = key_of(&format!("{at}.key"), &r.key)?;
        if !keys.insert(key.clone()) {
            return Err(bad(format!("{at}.key"), "keys are unique"));
        }
        let reference = match (r.stored_fact, r.record) {
            (Some(f), None) => Reference::StoredFact(stored_fact_ref_with(
                &format!("{at}.storedFact"),
                f,
                None,
                control,
            )?),
            (None, Some(rec)) => {
                let at = format!("{at}.record");
                let mut kinds = Vec::new();
                for (j, k) in rec.kinds.iter().enumerate() {
                    control.check()?;
                    let kind = wire::record_kind(k).ok_or_else(|| {
                        bad(
                            format!("{at}.kinds[{j}]"),
                            format!("unknown record kind {k}"),
                        )
                    })?;
                    if !kinds.contains(&kind) {
                        kinds.push(kind);
                    }
                    if j == 0 && control.progress.is_some() {
                        control
                            .progress
                            .report(0.0, "evidence.binding.resolve.kinds");
                    }
                }
                let content_digest = rec
                    .content_digest
                    .as_deref()
                    .map(|d| digest(&format!("{at}.contentDigest"), d))
                    .transpose()?;
                Reference::Record(RecordRequest {
                    iri: named(&format!("{at}.iri"), &rec.iri)?,
                    kinds,
                    content_digest,
                })
            }
            _ => {
                return Err(bad(
                    at,
                    "a reference has exactly one of storedFact and record",
                ));
            }
        };
        references.push((key, reference));
    }
    let effective_branch = branch.or(req.branch.as_deref());
    let logical = logical_dataset(main, effective_branch)?;
    let mut resolution = Resolution::new(control.clone())?;
    let mut access = all_read;
    let verified = resolution.all(None, main, &logical, &references, &mut access)?;
    let resolved: Vec<J> = references
        .iter()
        .zip(verified.iter())
        .map(|((k, _), v)| wire::verified_json(k, v))
        .collect();
    Ok(json!({ "resolved": resolved }))
}

/// Resolve stored-fact and record references from raw UTF-8 JSON bytes (array or object).
pub fn resolve_bytes(
    main: &Dataset,
    branch: Option<&str>,
    bytes: &[u8],
    control: &Control,
) -> Result<J> {
    control.check()?;
    require_main(main)?;
    check_raw_bytes(bytes, MAX_RESOLVE_BYTES)?;
    let first = bytes.iter().copied().find(|b| !b.is_ascii_whitespace());
    let req = if first == Some(b'[') {
        let references: Vec<ResolveReferenceJson<FlexibleU64>> = serde_json::from_slice(bytes)
            .map_err(|e| Error::invalid(format!("invalid resolution request: {e}")))?;
        ResolveRequestJson {
            branch: None,
            references,
        }
    } else {
        serde_json::from_slice(bytes)
            .map_err(|e| Error::invalid(format!("invalid resolution request: {e}")))?
    };
    resolve_req(main, branch, req, control)
}

// ------------------------------------------------------------------ propose ----

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ClaimsRequestJson {
    branch: Option<String>,
    principal: Option<String>,
    author: Option<String>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default, deserialize_with = "de_opt_u64")]
    if_head: Option<u64>,
    idempotency_key: Option<String>,
    source_graph: Option<String>,
    proposal_graph: Option<String>,
    identity_graph: Option<String>,
    message: Option<String>,
    #[serde(default)]
    revisions: Vec<RevisionJson>,
    #[serde(default)]
    renditions: Vec<RenditionJson>,
    #[serde(default)]
    passages: Vec<PassageJson<FlexibleU64>>,
    #[serde(default)]
    references: Vec<EvidenceRefJson<FlexibleU64>>,
    #[serde(default)]
    claims: Vec<ClaimJson>,
    #[serde(default)]
    links: Vec<LinkJson>,
    #[serde(default)]
    assessments: Vec<AssessmentJson>,
    #[serde(default)]
    identities: Vec<IdentityJson>,
}

type Content = (Option<Vec<u8>>, Option<String>, Option<Sha256Digest>);

fn charge_decoded(decoded_bytes: &mut usize, add: usize) -> Result<()> {
    let requested = decoded_bytes.saturating_add(add);
    if requested > RecordKey::MAX_BYTES {
        return Err(budget_exceeded(RecordKey::MAX_BYTES, requested));
    }
    *decoded_bytes = requested;
    Ok(())
}

fn content_of(field: &str, c: ContentJson, decoded_bytes: &mut usize) -> Result<Content> {
    use base64::Engine as _;
    match (c.text, c.base64, c.digest) {
        (Some(t), None, None) => {
            charge_decoded(decoded_bytes, t.len())?;
            Ok((None, Some(t), None))
        }
        (None, Some(b), None) => {
            let bound = base64_decoded_len_bound(&b);
            let prospective = decoded_bytes.saturating_add(bound);
            if prospective > RecordKey::MAX_BYTES {
                return Err(budget_exceeded(RecordKey::MAX_BYTES, prospective));
            }
            let raw = base64::engine::general_purpose::STANDARD
                .decode(&b)
                .map_err(|e| bad(format!("{field}.base64"), e))?;
            charge_decoded(decoded_bytes, raw.len())?;
            Ok((Some(raw), None, None))
        }
        (None, None, Some(d)) => Ok((None, None, Some(digest(&format!("{field}.digest"), &d)?))),
        _ => Err(bad(
            field,
            "content has exactly one of text, base64 and digest",
        )),
    }
}

fn term_decoded_bytes(term: &Term) -> usize {
    match term {
        Term::NamedNode(n) => n.as_str().len(),
        Term::BlankNode(b) => b.as_str().len(),
        Term::Literal(l) => l
            .value()
            .len()
            .saturating_add(l.datatype().as_str().len())
            .saturating_add(l.language().map_or(0, str::len)),
        Term::Triple(t) => triple_decoded_bytes(t),
    }
}

fn triple_decoded_bytes(triple: &Triple) -> usize {
    let mut total = 0usize;
    let mut current = triple;
    loop {
        let subj = match &current.subject {
            oxrdf::NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
            oxrdf::NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
        };
        total = total
            .saturating_add(subj)
            .saturating_add(current.predicate.as_str().len());
        match &current.object {
            Term::Triple(nested) => current = nested,
            other => return total.saturating_add(term_decoded_bytes(other)),
        }
    }
}

fn parse_hex_u32(bytes: &[u8]) -> Option<u32> {
    let mut val = 0u32;
    for &b in bytes {
        let digit = match b {
            b'0'..=b'9' => (b - b'0') as u32,
            b'a'..=b'f' => (b - b'a' + 10) as u32,
            b'A'..=b'F' => (b - b'A' + 10) as u32,
            _ => return None,
        };
        val = (val << 4) | digit;
    }
    Some(val)
}

/// Upper bound on decoded-to-serialized byte expansion for any valid N-Triples
/// token: an empty plain literal `""` (2 bytes) expands to 39 bytes via its
/// implicit `xsd:string` datatype (`39 / 2 = 19.5 < 20`), and language-tagged
/// literals expand by at most `54 / 4 = 13.5` (`""@a`) or `57 / 9 = 6.33`
/// (`""@a--ltr`).
const MAX_RDF_DECODED_EXPANSION: usize = 20;

/// Meter decoded UTF-8 bytes of N-Triples text against `RecordKey::MAX_BYTES` before
/// invoking `oxrdfio`. Valid escape sequences (`\uXXXX`, `\UXXXXXXXX`, and short string
/// escapes) are charged by their decoded UTF-8 byte width rather than serialized length,
/// dotted blank-node labels are charged through their final non-dot label character, and
/// plain or language-tagged literals include their implicit datatype IRI (`xsd:string`,
/// `rdf:langString`, or `rdf:dirLangString`) to match `term_decoded_bytes`.
fn preflight_rdf_decoded_bytes(
    text: &str,
    already_decoded: usize,
    control: &Control,
) -> Result<()> {
    control.check()?;
    if already_decoded.saturating_add(text.len().saturating_mul(MAX_RDF_DECODED_EXPANSION))
        <= RecordKey::MAX_BYTES
    {
        return Ok(());
    }
    let xsd_string_len = oxrdf::vocab::xsd::STRING.as_str().len();
    let rdf_lang_string_len = oxrdf::vocab::rdf::LANG_STRING.as_str().len();
    let rdf_dir_lang_string_len = oxrdf::vocab::rdf::DIR_LANG_STRING.as_str().len();
    let dir_lang_delta = rdf_dir_lang_string_len - rdf_lang_string_len;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum State {
        Outside,
        InComment,
        InBlankNode { started: bool, pending_dots: usize },
        InString,
        AfterString,
        InLangTag { saw_dash: bool, in_dir: bool },
        InIri,
    }
    let bytes = text.as_bytes();
    let mut state = State::Outside;
    let mut produced = 0usize;
    let mut i = 0usize;
    let mut next_check = 65_536usize;
    let charge = |produced: &mut usize, add: usize| -> Result<()> {
        if add > 0 {
            *produced = produced.saturating_add(add);
            let prospective = already_decoded.saturating_add(*produced);
            if prospective > RecordKey::MAX_BYTES {
                return Err(budget_exceeded(RecordKey::MAX_BYTES, prospective));
            }
        }
        Ok(())
    };
    while i < bytes.len() {
        if i >= next_check {
            control.check()?;
            if control.progress.is_some() {
                control.progress.report(
                    i as f32 / bytes.len() as f32,
                    "evidence.binding.rdf.preflight",
                );
            }
            next_check = i.saturating_add(65_536);
        }
        let b = bytes[i];
        let add = match state {
            State::Outside => match b {
                b'"' => {
                    state = State::InString;
                    i += 1;
                    0
                }
                b'<' => {
                    if bytes.get(i + 1) == Some(&b'<') {
                        i += 2;
                    } else {
                        state = State::InIri;
                        i += 1;
                    }
                    0
                }
                b'#' => {
                    state = State::InComment;
                    i += 1;
                    0
                }
                b'_' if bytes.get(i + 1) == Some(&b':') => {
                    state = State::InBlankNode {
                        started: false,
                        pending_dots: 0,
                    };
                    i += 2;
                    0
                }
                b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'(' | b')' | b'^' | b'@' | b'.' | b'~' => {
                    i += 1;
                    0
                }
                _ => {
                    i += 1;
                    1
                }
            },
            State::InComment => {
                if b == b'\n' || b == b'\r' {
                    state = State::Outside;
                }
                i += 1;
                0
            }
            State::InBlankNode {
                started,
                pending_dots,
            } => {
                if !started {
                    if b.is_ascii_alphanumeric() || b == b'_' || !b.is_ascii() {
                        state = State::InBlankNode {
                            started: true,
                            pending_dots: 0,
                        };
                        i += 1;
                        1
                    } else {
                        state = State::Outside;
                        0
                    }
                } else if b == b'.' {
                    state = State::InBlankNode {
                        started: true,
                        pending_dots: pending_dots.saturating_add(1),
                    };
                    i += 1;
                    0
                } else if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || !b.is_ascii() {
                    state = State::InBlankNode {
                        started: true,
                        pending_dots: 0,
                    };
                    i += 1;
                    pending_dots.saturating_add(1)
                } else {
                    // Trailing dots belong to punctuation (e.g. statement terminator), not the label.
                    state = State::Outside;
                    0
                }
            }
            State::InIri => match b {
                b'>' => {
                    state = State::Outside;
                    i += 1;
                    0
                }
                b'\\' => match bytes.get(i + 1) {
                    Some(b'u') if i + 6 <= bytes.len() => {
                        let Some(ch) = parse_hex_u32(&bytes[i + 2..i + 6]).and_then(char::from_u32)
                        else {
                            break;
                        };
                        i += 6;
                        ch.len_utf8()
                    }
                    Some(b'U') if i + 10 <= bytes.len() => {
                        let Some(ch) =
                            parse_hex_u32(&bytes[i + 2..i + 10]).and_then(char::from_u32)
                        else {
                            break;
                        };
                        i += 10;
                        ch.len_utf8()
                    }
                    _ => break,
                },
                _ => {
                    i += 1;
                    1
                }
            },
            State::InString => match b {
                b'"' => {
                    state = State::AfterString;
                    i += 1;
                    0
                }
                b'\\' => match bytes.get(i + 1) {
                    Some(b't' | b'b' | b'n' | b'r' | b'f' | b'"' | b'\'' | b'\\') => {
                        i += 2;
                        1
                    }
                    Some(b'u') if i + 6 <= bytes.len() => {
                        let Some(ch) = parse_hex_u32(&bytes[i + 2..i + 6]).and_then(char::from_u32)
                        else {
                            break;
                        };
                        i += 6;
                        ch.len_utf8()
                    }
                    Some(b'U') if i + 10 <= bytes.len() => {
                        let Some(ch) =
                            parse_hex_u32(&bytes[i + 2..i + 10]).and_then(char::from_u32)
                        else {
                            break;
                        };
                        i += 10;
                        ch.len_utf8()
                    }
                    _ => break,
                },
                _ => {
                    i += 1;
                    1
                }
            },
            State::AfterString => match b {
                b' ' | b'\t' => {
                    i += 1;
                    0
                }
                b'^' if bytes.get(i + 1) == Some(&b'^') => {
                    state = State::Outside;
                    i += 2;
                    0
                }
                b'@' => {
                    state = State::InLangTag {
                        saw_dash: false,
                        in_dir: false,
                    };
                    i += 1;
                    rdf_lang_string_len
                }
                _ => {
                    state = State::Outside;
                    xsd_string_len
                }
            },
            State::InLangTag { saw_dash, in_dir } => {
                if !in_dir {
                    if b.is_ascii_alphanumeric() {
                        state = State::InLangTag {
                            saw_dash: false,
                            in_dir: false,
                        };
                        i += 1;
                        if saw_dash { 2 } else { 1 }
                    } else if b == b'-' {
                        if saw_dash {
                            state = State::InLangTag {
                                saw_dash: false,
                                in_dir: true,
                            };
                            i += 1;
                            dir_lang_delta
                        } else {
                            state = State::InLangTag {
                                saw_dash: true,
                                in_dir: false,
                            };
                            i += 1;
                            0
                        }
                    } else {
                        state = State::Outside;
                        0
                    }
                } else if b.is_ascii_alphabetic() {
                    i += 1;
                    0
                } else {
                    state = State::Outside;
                    0
                }
            }
        };
        charge(&mut produced, add)?;
    }
    if state == State::AfterString {
        charge(&mut produced, xsd_string_len)?;
    }
    control.check()?;
    Ok(())
}

fn parse_triple_metered(
    field: &str,
    text: &str,
    decoded_bytes: &mut usize,
    control: &Control,
) -> Result<Triple> {
    control.check()?;
    preflight_rdf_decoded_bytes(text, *decoded_bytes, control)?;
    let triple = parse_triple(field, text)?;
    charge_decoded(decoded_bytes, triple_decoded_bytes(&triple))?;
    Ok(triple)
}

fn parse_term_metered_with<F, D>(
    field: F,
    text: &str,
    decoded_bytes: &mut usize,
    control: &Control,
) -> Result<Term>
where
    F: FnOnce() -> D,
    D: std::fmt::Display,
{
    control.check()?;
    preflight_rdf_decoded_bytes(text, *decoded_bytes, control)?;
    let term = parse_term_with(field, text)?;
    charge_decoded(decoded_bytes, term_decoded_bytes(&term))?;
    Ok(term)
}

fn parse_term_metered(
    field: &str,
    text: &str,
    decoded_bytes: &mut usize,
    control: &Control,
) -> Result<Term> {
    parse_term_metered_with(|| field, text, decoded_bytes, control)
}

fn charge_opt_str(decoded_bytes: &mut usize, s: Option<&str>) -> Result<()> {
    if let Some(v) = s {
        charge_decoded(decoded_bytes, v.len())?;
    }
    Ok(())
}

fn charge_ref(decoded_bytes: &mut usize, r: &RefJson) -> Result<()> {
    charge_opt_str(decoded_bytes, r.key.as_deref())?;
    charge_opt_str(decoded_bytes, r.iri.as_deref())
}

fn charge_method(decoded_bytes: &mut usize, m: &MethodJson) -> Result<()> {
    charge_decoded(decoded_bytes, m.method.len())?;
    charge_decoded(decoded_bytes, m.version.len())
}

fn parse_scope(
    field: &str,
    s: &BTreeMap<String, Vec<String>>,
    decoded_bytes: &mut usize,
    control: &Control,
) -> Result<Scope> {
    let mut out = Scope::new();
    for (p, values) in s {
        control.check()?;
        charge_decoded(decoded_bytes, p.len())?;
        named(&format!("{field}.scope"), p)?;
        let mut terms = Vec::new();
        for (i, v) in values.iter().enumerate() {
            control.check()?;
            terms.push(parse_term_metered_with(
                || format!("{field}.scope[{p}][{i}]"),
                v,
                decoded_bytes,
                control,
            )?);
            if i == 0 && control.progress.is_some() {
                control.progress.report(0.0, "evidence.binding.scope");
            }
        }
        out.insert(p.clone(), terms);
    }
    Ok(out)
}

fn parse_confidence(
    field: &str,
    c: &ConfidenceJson,
    decoded_bytes: &mut usize,
    control: &Control,
) -> Result<Confidence> {
    control.check()?;
    charge_decoded(decoded_bytes, c.scale.len())?;
    charge_decoded(decoded_bytes, c.evaluator.len())?;
    if let Some(m) = &c.method {
        charge_method(decoded_bytes, m)?;
    }
    let value = if c.value.starts_with('"') {
        match parse_term_metered(&format!("{field}.value"), &c.value, decoded_bytes, control)? {
            Term::Literal(l) => l,
            _ => {
                return Err(bad(
                    format!("{field}.value"),
                    "a confidence value is a literal",
                ));
            }
        }
    } else {
        charge_decoded(decoded_bytes, c.value.len())?;
        Literal::new_typed_literal(
            c.value.as_str(),
            NamedNode::new_unchecked(format!("{XSD}decimal")),
        )
    };
    Ok(Confidence {
        scale: named(&format!("{field}.scale"), &c.scale)?,
        value,
        evaluator: named(&format!("{field}.evaluator"), &c.evaluator)?,
        method: c
            .method
            .as_ref()
            .map(|m| wire::method_ref(&format!("{field}.method"), m))
            .transpose()?,
    })
}

fn parse_boundary(
    at: &str,
    b: &BoundaryJson,
    decoded_bytes: &mut usize,
    control: &Control,
) -> Result<BoundaryInput> {
    control.check()?;
    charge_opt_str(decoded_bytes, b.earliest.as_deref())?;
    charge_opt_str(decoded_bytes, b.latest.as_deref())?;
    charge_opt_str(decoded_bytes, b.precision.as_deref())?;
    charge_opt_str(decoded_bytes, b.source_value.as_deref())?;
    Ok(wire::parse_boundary(at, b)?)
}

fn parse_validity(
    at: &str,
    v: &ValidityJson,
    decoded_bytes: &mut usize,
    control: &Control,
) -> Result<ValidityInput> {
    control.check()?;
    let n = &v.normalization;
    let at_n = format!("{at}.normalization");
    charge_decoded(decoded_bytes, n.method.len())?;
    charge_decoded(decoded_bytes, n.method_version.len())?;
    charge_decoded(decoded_bytes, n.calendar.len())?;
    charge_opt_str(decoded_bytes, n.timezone_policy.as_deref())?;
    charge_opt_str(decoded_bytes, n.tzdb_version.as_deref())?;
    let status = wire::parse_normalization_status(&at_n, &n.status)?;
    let fold_choice = wire::parse_fold_choice(&at_n, n.fold_choice.as_deref())?;
    Ok(ValidityInput {
        start: parse_boundary(&format!("{at}.start"), &v.start, decoded_bytes, control)?,
        end: parse_boundary(&format!("{at}.end"), &v.end, decoded_bytes, control)?,
        normalization: NormalizationInput {
            status,
            method: named(&format!("{at_n}.method"), &n.method)?,
            method_version: n.method_version.clone(),
            calendar: named(&format!("{at_n}.calendar"), &n.calendar)?,
            timezone_policy: n.timezone_policy.clone(),
            tzdb_version: n.tzdb_version.clone(),
            fold_choice,
        },
    })
}

fn propose_req(
    main: &Dataset,
    branch: Option<&str>,
    principal: Option<&str>,
    author: Option<&str>,
    r: ClaimsRequestJson,
    control: &Control,
) -> Result<J> {
    control.check()?;
    if r.claims.len() > MAX_BATCH_CLAIMS || r.links.len() > MAX_LINKS {
        return Err(Error::invalid(
            "evidence batch exceeds 1000 claims or 10000 links",
        ));
    }
    if r.identities.len() > MAX_IDENTITIES {
        return Err(Error::invalid(
            "evidence batch exceeds 1000 identity proposals",
        ));
    }
    let mut decoded_bytes: usize = 0;
    let mut input = EvidenceInput::default();
    for (i, v) in r.revisions.into_iter().enumerate() {
        control.check()?;
        let at = format!("revisions[{i}]");
        charge_decoded(&mut decoded_bytes, v.key.len())?;
        charge_decoded(&mut decoded_bytes, v.source.len())?;
        charge_decoded(&mut decoded_bytes, v.source_key.len())?;
        charge_opt_str(&mut decoded_bytes, v.upstream_version.as_deref())?;
        charge_opt_str(&mut decoded_bytes, v.published_at.as_deref())?;
        charge_opt_str(&mut decoded_bytes, v.reported_available_at.as_deref())?;
        let (bytes, text, metadata) =
            content_of(&format!("{at}.content"), v.content, &mut decoded_bytes)?;
        let expected = v
            .expected_digest
            .as_deref()
            .map(|d| digest(&format!("{at}.expectedDigest"), d))
            .transpose()?;
        let content = match (bytes, text, metadata) {
            (Some(b), None, None) => SourceContent::Retained {
                bytes: b,
                expected_digest: expected,
            },
            (None, Some(t), None) => SourceContent::Retained {
                bytes: t.into_bytes(),
                expected_digest: expected,
            },
            (None, None, Some(d)) => {
                if expected.is_some_and(|e| e != d) {
                    return Err(bad(
                        format!("{at}.expectedDigest"),
                        "differs from content.digest",
                    ));
                }
                SourceContent::MetadataOnly { digest: d }
            }
            _ => unreachable!("one content form"),
        };
        let mut rights = Vec::new();
        for (j, t) in v.reported_rights.iter().enumerate() {
            control.check()?;
            rights.push(parse_term_metered(
                &format!("{at}.reportedRights[{j}]"),
                t,
                &mut decoded_bytes,
                control,
            )?);
        }
        let mut locators = Vec::new();
        for (j, l) in v.locators.iter().enumerate() {
            control.check()?;
            charge_decoded(&mut decoded_bytes, l.len())?;
            locators.push(named(&format!("{at}.locators[{j}]"), l)?);
        }
        let mut upstream = Vec::new();
        for (j, u) in v.upstream_revisions.iter().enumerate() {
            control.check()?;
            charge_ref(&mut decoded_bytes, u)?;
            upstream.push(wire::reference(&format!("{at}.upstreamRevisions[{j}]"), u)?);
        }
        let mut families = Vec::new();
        for (j, f) in v.families.iter().enumerate() {
            control.check()?;
            charge_decoded(&mut decoded_bytes, f.len())?;
            families.push(named(&format!("{at}.families[{j}]"), f)?);
        }
        let was_revision_of = v
            .was_revision_of
            .as_ref()
            .map(|predecessor| {
                charge_ref(&mut decoded_bytes, predecessor)?;
                Ok::<_, Error>(wire::reference(
                    &format!("{at}.wasRevisionOf"),
                    predecessor,
                )?)
            })
            .transpose()?;
        input.revisions.push(SourceRevisionInput {
            version: RecordVersion::V1,
            key: record_key(&format!("{at}.key"), &v.key)?,
            source: named(&format!("{at}.source"), &v.source)?,
            source_key: record_key(&format!("{at}.sourceKey"), &v.source_key)?,
            upstream_version: v
                .upstream_version
                .as_deref()
                .map(|u| record_key(&format!("{at}.upstreamVersion"), u))
                .transpose()?,
            content,
            metadata: SourceMetadata {
                locators,
                reported_rights: rights,
            },
            times: SourceTimes {
                published_at: v.published_at.as_deref().map(wire::date_time),
                reported_available_at: v.reported_available_at.as_deref().map(wire::date_time),
            },
            lineage: SourceLineage {
                upstream_revisions: upstream,
                families,
            },
            was_revision_of,
        });
    }
    for (i, v) in r.renditions.into_iter().enumerate() {
        control.check()?;
        let at = format!("renditions[{i}]");
        charge_decoded(&mut decoded_bytes, v.key.len())?;
        charge_ref(&mut decoded_bytes, &v.revision)?;
        charge_decoded(&mut decoded_bytes, v.occurrence_key.len())?;
        charge_method(&mut decoded_bytes, &v.conversion)?;
        charge_decoded(&mut decoded_bytes, v.media_type.len())?;
        charge_opt_str(&mut decoded_bytes, v.language.as_deref())?;
        let (bytes, text, metadata) =
            content_of(&format!("{at}.content"), v.content, &mut decoded_bytes)?;
        let content = match (bytes, text, metadata) {
            (Some(b), None, None) => RenditionContent::RetainedBytes(b),
            (None, Some(t), None) => RenditionContent::NormalizedText(t),
            (None, None, Some(d)) => RenditionContent::MetadataOnly(d),
            _ => unreachable!("one content form"),
        };
        input.renditions.push(RenditionInput {
            version: RecordVersion::V1,
            key: record_key(&format!("{at}.key"), &v.key)?,
            revision: wire::reference(&format!("{at}.revision"), &v.revision)?,
            occurrence_key: record_key(&format!("{at}.occurrenceKey"), &v.occurrence_key)?,
            conversion: wire::method_ref(&format!("{at}.conversion"), &v.conversion)?,
            media_type: v.media_type,
            language: v.language,
            content,
            expected_digest: v
                .expected_digest
                .as_deref()
                .map(|d| digest(&format!("{at}.expectedDigest"), d))
                .transpose()?,
        });
    }
    for (i, v) in r.passages.into_iter().enumerate() {
        control.check()?;
        let at = format!("passages[{i}]");
        charge_decoded(&mut decoded_bytes, v.key.len())?;
        charge_ref(&mut decoded_bytes, &v.revision)?;
        charge_ref(&mut decoded_bytes, &v.rendition)?;
        charge_decoded(&mut decoded_bytes, v.occurrence_key.len())?;
        if let Some(q) = &v.quote {
            charge_decoded(&mut decoded_bytes, q.len())?;
        }
        input.passages.push(PassageInput {
            version: RecordVersion::V1,
            key: record_key(&format!("{at}.key"), &v.key)?,
            revision: wire::reference(&format!("{at}.revision"), &v.revision)?,
            rendition: wire::reference(&format!("{at}.rendition"), &v.rendition)?,
            occurrence_key: record_key(&format!("{at}.occurrenceKey"), &v.occurrence_key)?,
            start: v.start.0,
            end: v.end.0,
            text_digest: digest(&format!("{at}.textDigest"), &v.text_digest)?,
            quote: v.quote,
        });
    }
    for (i, v) in r.references.into_iter().enumerate() {
        control.check()?;
        let at = format!("references[{i}]");
        charge_decoded(&mut decoded_bytes, v.key.len())?;
        charge_decoded(&mut decoded_bytes, v.occurrence_key.len())?;
        let target = match (v.stored_fact, v.passage, v.structured) {
            (Some(f), None, None) => EvidenceRefTarget::StoredFact(stored_fact_ref_with(
                &format!("{at}.storedFact"),
                f,
                Some(&mut decoded_bytes),
                control,
            )?),
            (None, Some(p), None) => {
                charge_ref(&mut decoded_bytes, &p.revision)?;
                charge_ref(&mut decoded_bytes, &p.rendition)?;
                charge_ref(&mut decoded_bytes, &p.passage)?;
                EvidenceRefTarget::Passage {
                    revision: wire::reference(&format!("{at}.passage.revision"), &p.revision)?,
                    rendition: wire::reference(&format!("{at}.passage.rendition"), &p.rendition)?,
                    passage: wire::reference(&format!("{at}.passage.passage"), &p.passage)?,
                }
            }
            (None, None, Some(s)) => {
                charge_ref(&mut decoded_bytes, &s.revision)?;
                charge_decoded(&mut decoded_bytes, s.pointer.len())?;
                charge_method(&mut decoded_bytes, &s.method)?;
                EvidenceRefTarget::Structured {
                    revision: wire::reference(&format!("{at}.structured.revision"), &s.revision)?,
                    pointer: s.pointer,
                    method: wire::method_ref(&format!("{at}.structured.method"), &s.method)?,
                    value_digest: digest(&format!("{at}.structured.valueDigest"), &s.value_digest)?,
                }
            }
            _ => {
                return Err(bad(
                    at,
                    "a reference has exactly one of storedFact, passage and structured",
                ));
            }
        };
        input.references.push(EvidenceRefInput {
            version: RecordVersion::V1,
            key: record_key(&format!("{at}.key"), &v.key)?,
            occurrence_key: record_key(&format!("{at}.occurrenceKey"), &v.occurrence_key)?,
            target,
        });
    }
    for (i, v) in r.claims.iter().enumerate() {
        control.check()?;
        let at = format!("claims[{i}]");
        charge_decoded(&mut decoded_bytes, v.key.len())?;
        charge_decoded(&mut decoded_bytes, v.occurrence_key.len())?;
        charge_ref(&mut decoded_bytes, &v.revision)?;
        charge_decoded(&mut decoded_bytes, v.author.len())?;
        let proposition = parse_triple_metered(
            &format!("{at}.proposition"),
            &v.proposition,
            &mut decoded_bytes,
            control,
        )?;
        let scope = parse_scope(&at, &v.scope, &mut decoded_bytes, control)?;
        let source_conf = v
            .confidence
            .source
            .as_ref()
            .map(|c| {
                parse_confidence(
                    &format!("{at}.confidence.source"),
                    c,
                    &mut decoded_bytes,
                    control,
                )
            })
            .transpose()?;
        let extraction_conf = v
            .confidence
            .extraction
            .as_ref()
            .map(|c| {
                parse_confidence(
                    &format!("{at}.confidence.extraction"),
                    c,
                    &mut decoded_bytes,
                    control,
                )
            })
            .transpose()?;
        let analyst_conf = v
            .confidence
            .analyst
            .as_ref()
            .map(|c| {
                parse_confidence(
                    &format!("{at}.confidence.analyst"),
                    c,
                    &mut decoded_bytes,
                    control,
                )
            })
            .transpose()?;
        let validity = v
            .validity
            .as_ref()
            .map(|val| parse_validity(&format!("{at}.validity"), val, &mut decoded_bytes, control))
            .transpose()?;
        input.claims.push(ClaimInput {
            version: RecordVersion::V1,
            key: record_key(&format!("{at}.key"), &v.key)?,
            occurrence_key: record_key(&format!("{at}.occurrenceKey"), &v.occurrence_key)?,
            revision: wire::reference(&format!("{at}.revision"), &v.revision)?,
            proposition,
            kind: wire::parse_claim_kind(&format!("{at}.kind"), &v.kind)?,
            polarity: wire::parse_polarity(&format!("{at}.polarity"), &v.polarity)?,
            attributed_author: named(&format!("{at}.author"), &v.author)?,
            scope,
            confidence: ConfidenceFacets {
                source: source_conf,
                extraction: extraction_conf,
                analyst: analyst_conf,
            },
            validity,
        });
    }
    for (i, v) in r.links.iter().enumerate() {
        control.check()?;
        let at = format!("links[{i}]");
        charge_decoded(&mut decoded_bytes, v.key.len())?;
        charge_decoded(&mut decoded_bytes, v.occurrence_key.len())?;
        charge_ref(&mut decoded_bytes, &v.target)?;
        charge_ref(&mut decoded_bytes, &v.evidence)?;
        charge_decoded(&mut decoded_bytes, v.author.len())?;
        input.links.push(EvidenceLinkInput {
            version: RecordVersion::V1,
            key: record_key(&format!("{at}.key"), &v.key)?,
            occurrence_key: record_key(&format!("{at}.occurrenceKey"), &v.occurrence_key)?,
            target: wire::reference(&format!("{at}.target"), &v.target)?,
            evidence: wire::reference(&format!("{at}.evidence"), &v.evidence)?,
            relation: wire::parse_relation(&format!("{at}.relation"), &v.relation)?,
            attributed_author: named(&format!("{at}.author"), &v.author)?,
        });
    }
    for (i, v) in r.assessments.iter().enumerate() {
        control.check()?;
        let at = format!("assessments[{i}]");
        if v.inputs.len() > MAX_ASSESSMENT_INPUTS {
            return Err(bad(
                format!("{at}.inputs"),
                format!("an assessment names at most {MAX_ASSESSMENT_INPUTS} inputs"),
            ));
        }
        charge_decoded(&mut decoded_bytes, v.key.len())?;
        charge_decoded(&mut decoded_bytes, v.occurrence_key.len())?;
        charge_ref(&mut decoded_bytes, &v.target)?;
        charge_method(&mut decoded_bytes, &v.method)?;
        charge_decoded(&mut decoded_bytes, v.evaluated_at.len())?;
        charge_decoded(&mut decoded_bytes, v.evaluator.len())?;
        let conclusion = parse_term_metered(
            &format!("{at}.conclusion"),
            &v.conclusion,
            &mut decoded_bytes,
            control,
        )?;
        let confidence = v
            .confidence
            .as_ref()
            .map(|c| parse_confidence(&format!("{at}.confidence"), c, &mut decoded_bytes, control))
            .transpose()?;
        let scope = parse_scope(&at, &v.scope, &mut decoded_bytes, control)?;
        let mut inputs = Vec::with_capacity(v.inputs.len());
        for (j, x) in v.inputs.iter().enumerate() {
            control.check()?;
            charge_ref(&mut decoded_bytes, x)?;
            inputs.push(wire::reference(&format!("{at}.inputs[{j}]"), x)?);
        }
        input.assessments.push(AssessmentInput {
            version: RecordVersion::V1,
            key: record_key(&format!("{at}.key"), &v.key)?,
            occurrence_key: record_key(&format!("{at}.occurrenceKey"), &v.occurrence_key)?,
            target: wire::reference(&format!("{at}.target"), &v.target)?,
            conclusion,
            method: wire::method_ref(&format!("{at}.method"), &v.method)?,
            configuration_digest: digest(
                &format!("{at}.configurationDigest"),
                &v.configuration_digest,
            )?,
            evaluated_at: wire::date_time(&v.evaluated_at),
            attributed_evaluator: named(&format!("{at}.evaluator"), &v.evaluator)?,
            confidence,
            scope,
            inputs,
        });
    }
    for (i, v) in r.identities.iter().enumerate() {
        control.check()?;
        let at = format!("identities[{i}]");
        if v.entities.len() > MAX_IDENTITY_ENTITIES {
            return Err(bad(
                format!("{at}.entities"),
                "a proposal names 2 to 64 entities",
            ));
        }
        charge_decoded(&mut decoded_bytes, v.key.len())?;
        charge_decoded(&mut decoded_bytes, v.occurrence_key.len())?;
        charge_decoded(&mut decoded_bytes, v.author.len())?;
        charge_opt_str(&mut decoded_bytes, v.preferred_entity.as_deref())?;
        if let Some(m) = &v.method {
            charge_method(&mut decoded_bytes, m)?;
        }
        let mut entities = Vec::with_capacity(v.entities.len());
        for (j, e) in v.entities.iter().enumerate() {
            control.check()?;
            charge_decoded(&mut decoded_bytes, e.len())?;
            entities.push(named(&format!("{at}.entities[{j}]"), e)?);
        }
        input.identities.push(IdentityInput {
            version: RecordVersion::V1,
            key: record_key(&format!("{at}.key"), &v.key)?,
            occurrence_key: record_key(&format!("{at}.occurrenceKey"), &v.occurrence_key)?,
            entities,
            relation: IdentityRelation::from_name(&v.relation).ok_or_else(|| {
                bad(
                    format!("{at}.relation"),
                    "use possibleMatch or distinctEntities",
                )
            })?,
            preferred: v
                .preferred_entity
                .as_deref()
                .map(|e| named(&format!("{at}.preferredEntity"), e))
                .transpose()?,
            attributed_author: named(&format!("{at}.author"), &v.author)?,
            method: v
                .method
                .as_ref()
                .map(|m| wire::method_ref(&format!("{at}.method"), m))
                .transpose()?,
        });
    }
    if let Some(k) = &r.idempotency_key
        && (k.is_empty() || k.len() > MAX_KEY_BYTES)
    {
        return Err(bad(
            "idempotencyKey",
            format!("a key has 1 to {MAX_KEY_BYTES} bytes"),
        ));
    }
    let principal_iri = named(
        "principal",
        principal
            .or(r.principal.as_deref())
            .unwrap_or(DEFAULT_PRINCIPAL),
    )?;
    let mut options = ProposeOptions::new(principal_iri);
    options.idempotency_key = r.idempotency_key;
    options.if_head = r.if_head;
    options.dry_run = r.dry_run;
    options.source_graph = r
        .source_graph
        .as_deref()
        .map(|g| named("sourceGraph", g))
        .transpose()?;
    options.proposal_graph = r
        .proposal_graph
        .as_deref()
        .map(|g| named("proposalGraph", g))
        .transpose()?;
    options.identity_graph = r
        .identity_graph
        .as_deref()
        .map(|g| named("identityGraph", g))
        .transpose()?;
    options.message = r.message.map(Arc::from);
    options.author = author.or(r.author.as_deref()).map(Arc::from);
    let effective_branch = branch.or(r.branch.as_deref());
    let logical = logical_dataset(main, effective_branch)?;
    let mut read = all_read;
    let proposed = super::propose(None, main, &logical, &input, &options, &mut read, control)?;
    Ok(wire::propose_response_json(&proposed))
}

/// Publish an authenticated claim/evidence proposal batch from raw UTF-8 JSON bytes.
pub fn propose_bytes(
    main: &Dataset,
    branch: Option<&str>,
    principal: Option<&str>,
    author: Option<&str>,
    bytes: &[u8],
    control: &Control,
) -> Result<J> {
    control.check()?;
    require_main(main)?;
    check_raw_bytes(bytes, MAX_CLAIMS_BYTES)?;
    let r: ClaimsRequestJson = serde_json::from_slice(bytes)
        .map_err(|e| Error::invalid(format!("invalid proposal: {e}")))?;
    propose_req(main, branch, principal, author, r, control)
}

// ------------------------------------------------------------ review & withdraw

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReviewRequestJson {
    branch: Option<String>,
    principal: Option<String>,
    author: Option<String>,
    policy: String,
    #[serde(deserialize_with = "de_u32")]
    policy_version: u32,
    #[serde(deserialize_with = "de_u64")]
    if_head: u64,
    idempotency_key: Option<String>,
    #[serde(default)]
    dry_run: bool,
    message: Option<String>,
    decisions: Vec<DecisionJson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WithdrawRequestJson {
    branch: Option<String>,
    principal: Option<String>,
    author: Option<String>,
    #[serde(default, deserialize_with = "de_opt_u64")]
    if_head: Option<u64>,
    idempotency_key: Option<String>,
    #[serde(default)]
    dry_run: bool,
    message: Option<String>,
    withdrawals: Vec<WithdrawalJson>,
}

fn review_req(
    main: &Dataset,
    branch: Option<&str>,
    principal: Option<&str>,
    author: Option<&str>,
    r: ReviewRequestJson,
    control: &Control,
) -> Result<J> {
    control.check()?;
    if r.decisions.len() > MAX_DECISIONS {
        return Err(bad(
            "decisions",
            format!("a review holds at most {MAX_DECISIONS} decisions"),
        ));
    }
    let mut decisions = Vec::with_capacity(r.decisions.len());
    for (i, d) in r.decisions.iter().enumerate() {
        control.check()?;
        decisions.push(wire::parse_decision(&format!("decisions[{i}]"), d)?);
    }
    if let Some(k) = &r.idempotency_key
        && (k.is_empty() || k.len() > MAX_KEY_BYTES)
    {
        return Err(bad(
            "idempotencyKey",
            format!("a key has 1 to {MAX_KEY_BYTES} bytes"),
        ));
    }
    let principal_iri = named(
        "principal",
        principal
            .or(r.principal.as_deref())
            .unwrap_or(DEFAULT_PRINCIPAL),
    )?;
    let mut options = ReviewOptions::new(principal_iri);
    options.idempotency_key = r.idempotency_key;
    options.if_head = Some(r.if_head);
    options.dry_run = r.dry_run;
    options.message = r.message.map(Arc::from);
    options.author = author.or(r.author.as_deref()).map(Arc::from);
    let effective_branch = branch.or(r.branch.as_deref());
    let logical = logical_dataset(main, effective_branch)?;
    let mut read = all_read;
    let reviewed = super::review(
        None,
        main,
        &logical,
        &r.policy,
        r.policy_version,
        &decisions,
        &options,
        &mut read,
        control,
    )?;
    Ok(wire::review_response_json(&reviewed))
}

/// Append review decisions from raw UTF-8 JSON bytes.
pub fn review_bytes(
    main: &Dataset,
    branch: Option<&str>,
    principal: Option<&str>,
    author: Option<&str>,
    bytes: &[u8],
    control: &Control,
) -> Result<J> {
    control.check()?;
    require_main(main)?;
    check_raw_bytes(bytes, MAX_REVIEW_BYTES)?;
    let r: ReviewRequestJson = serde_json::from_slice(bytes)
        .map_err(|e| Error::invalid(format!("invalid review: {e}")))?;
    review_req(main, branch, principal, author, r, control)
}

fn withdraw_req(
    main: &Dataset,
    branch: Option<&str>,
    principal: Option<&str>,
    author: Option<&str>,
    r: WithdrawRequestJson,
    control: &Control,
) -> Result<J> {
    control.check()?;
    if r.withdrawals.len() > MAX_DECISIONS {
        return Err(bad(
            "withdrawals",
            format!("a withdrawal holds at most {MAX_DECISIONS} entries"),
        ));
    }
    let mut withdrawals = Vec::with_capacity(r.withdrawals.len());
    for (i, w) in r.withdrawals.iter().enumerate() {
        control.check()?;
        withdrawals.push(wire::parse_withdrawal(&format!("withdrawals[{i}]"), w)?);
    }
    if let Some(k) = &r.idempotency_key
        && (k.is_empty() || k.len() > MAX_KEY_BYTES)
    {
        return Err(bad(
            "idempotencyKey",
            format!("a key has 1 to {MAX_KEY_BYTES} bytes"),
        ));
    }
    let principal_iri = named(
        "principal",
        principal
            .or(r.principal.as_deref())
            .unwrap_or(DEFAULT_PRINCIPAL),
    )?;
    let mut options = ReviewOptions::new(principal_iri);
    options.idempotency_key = r.idempotency_key;
    options.if_head = r.if_head;
    options.dry_run = r.dry_run;
    options.message = r.message.map(Arc::from);
    options.author = author.or(r.author.as_deref()).map(Arc::from);
    let effective_branch = branch.or(r.branch.as_deref());
    let logical = logical_dataset(main, effective_branch)?;
    let mut read = all_read;
    let withdrawn = super::withdraw(main, &logical, &withdrawals, &options, &mut read, control)?;
    Ok(wire::withdraw_response_json(&withdrawn))
}

/// Withdraw one or more claim occurrences from raw UTF-8 JSON bytes.
pub fn withdraw_bytes(
    main: &Dataset,
    branch: Option<&str>,
    principal: Option<&str>,
    author: Option<&str>,
    bytes: &[u8],
    control: &Control,
) -> Result<J> {
    control.check()?;
    require_main(main)?;
    check_raw_bytes(bytes, MAX_REVIEW_BYTES)?;
    let r: WithdrawRequestJson = serde_json::from_slice(bytes)
        .map_err(|e| Error::invalid(format!("invalid withdrawal: {e}")))?;
    withdraw_req(main, branch, principal, author, r, control)
}

// -------------------------------------------------- identities & dependents ----

fn claim_kind_name(kind: ClaimKind) -> &'static str {
    match kind {
        ClaimKind::Reported => "reported",
        ClaimKind::Observation => "observation",
        ClaimKind::Hypothesis => "hypothesis",
        ClaimKind::Preference => "preference",
    }
}

fn polarity_name(polarity: Polarity) -> &'static str {
    match polarity {
        Polarity::Positive => "positive",
        Polarity::Negative => "negative",
        Polarity::Uncertain => "uncertain",
    }
}

/// Read the states, current decisions and origins of `claims` under a review policy.
///
/// When `at` is given, opens a bound historical evidence view (requiring activated
/// configuration history). When `at` is omitted, uses a bound live view when
/// configuration history is active and otherwise reads the live head with the current
/// managed settings.
pub fn claim_states(
    main: &Dataset,
    branch: Option<&str>,
    at: Option<&str>,
    policy: &str,
    claims: &[String],
    control: &Control,
) -> Result<J> {
    control.check()?;
    require_main(main)?;
    if claims.len() > MAX_CLAIMS {
        return Err(bad(
            "claims",
            format!("a request names at most {MAX_CLAIMS} claims"),
        ));
    }
    let mut nodes = Vec::with_capacity(claims.len());
    for (i, c) in claims.iter().enumerate() {
        control.check()?;
        nodes.push(named(&format!("claims[{i}]"), c)?);
    }
    let logical = logical_store(main, branch)?;
    let (commit, occurrences) = match at {
        Some(raw) => {
            let selector = raw.parse::<crate::history::At>()?;
            let preparation =
                crate::access::Preparation::new(control.clone(), super::propose::READS_BYTES)?;
            let view = main.store().evidence_view_committed_with_branch(
                &logical,
                &selector,
                &preparation,
            )?;
            let commit = view.commit().seq;
            let occurrences = super::claim_states(&view, policy, &nodes, None, control)?;
            (commit, occurrences)
        }
        None => {
            let preparation =
                crate::access::Preparation::new(control.clone(), super::propose::READS_BYTES)?;
            match main.store().evidence_view_committed_with_branch(
                &logical,
                &crate::history::At::Head,
                &preparation,
            ) {
                Ok(view) => {
                    let commit = view.commit().seq;
                    let occurrences = super::claim_states(&view, policy, &nodes, None, control)?;
                    (commit, occurrences)
                }
                Err(Error::Managed(ref m))
                    if m.kind == crate::managed::ManagedErrorKind::ConfigurationHistoryInactive =>
                {
                    super::claims::claim_states_live(main, &logical, policy, &nodes, None, control)?
                }
                Err(e) => return Err(e),
            }
        }
    };
    let items: Vec<J> = occurrences
        .into_iter()
        .map(|o| match o {
            None => J::Null,
            Some(c) => json!({
                "claim": c.claim.as_str(),
                "graph": c.graph.as_str(),
                "state": c.state.name(),
                "decision": c.decision.as_ref().map(|d| d.as_str()),
                "decisionVersion": c.decision_version,
                "kind": claim_kind_name(c.kind),
                "polarity": polarity_name(c.polarity),
                "proposition": c.proposition.to_string(),
                "revision": c.revision.as_ref().map(|r| r.as_str()),
                "source": c.source.as_ref().map(|s| s.as_str()),
                "by": c.by.as_ref().map(|b| b.as_str()),
                "origin": c.origin.name(),
            }),
        })
        .collect();
    Ok(json!({
        "policy": policy,
        "commit": commit,
        "claims": items,
    }))
}

/// Resolve entities through a matching policy's current resolution map.
pub fn resolve_entities(
    main: &Dataset,
    branch: Option<&str>,
    policy: &str,
    entities: &[String],
    control: &Control,
) -> Result<J> {
    control.check()?;
    require_main(main)?;
    if entities.is_empty() || entities.len() > MAX_RESOLVE {
        return Err(bad(
            "entities",
            format!("a resolution names 1 to {MAX_RESOLVE} entities"),
        ));
    }
    let mut nodes = Vec::with_capacity(entities.len());
    for (i, e) in entities.iter().enumerate() {
        control.check()?;
        nodes.push(named(&format!("entities[{i}]"), e)?);
    }
    let logical = logical_dataset(main, branch)?;
    let resolved = super::resolve_entities(main, &logical, policy, &nodes, None, control)?;
    Ok(wire::resolved_entities_json(&resolved))
}

/// Find authenticated assessments that depend on any of `changed`.
pub fn find_dependents(
    main: &Dataset,
    branch: Option<&str>,
    changed: &[String],
    transitive: bool,
    control: &Control,
) -> Result<J> {
    control.check()?;
    require_main(main)?;
    if changed.is_empty() || changed.len() > MAX_CHANGED {
        return Err(bad(
            "changed",
            format!("a request names 1 to {MAX_CHANGED} identities"),
        ));
    }
    let mut nodes = Vec::with_capacity(changed.len());
    for (i, e) in changed.iter().enumerate() {
        control.check()?;
        nodes.push(named(&format!("changed[{i}]"), e)?);
    }
    let logical = logical_dataset(main, branch)?;
    let found = super::find_dependents(main, &logical, &nodes, transitive, None, control)?;
    Ok(json!({
        "commit": found.commit,
        "dependents": found.dependents.iter().map(|d| json!({
            "assessment": d.assessment.as_str(),
            "graph": d.graph.as_str(),
            "on": d.on.as_str(),
            "dependence": d.dependence.name(),
            "depth": d.depth,
        })).collect::<Vec<_>>(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::Progress;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    fn preflight_charges_dotted_blank_node_labels_and_skips_trailing_dots() {
        let ctl = Control::none();

        // 5 MiB dotted blank-node label `_:a....z` on top of 12 MiB already decoded
        // must fail directly in preflight before invoking `oxrdfio`.
        let dotted_5m = format!(
            "_:a{}z <https://example.org/p> <https://example.org/o>",
            ".".repeat(5 * 1024 * 1024)
        );
        let err = preflight_rdf_decoded_bytes(&dotted_5m, 12 << 20, &ctl).unwrap_err();
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "expected BudgetExceeded for 5 MiB dotted blank node, got {err:?}"
        );

        // Exact boundary match against `triple_decoded_bytes` for a dotted label.
        let dotted_1k = format!("_:a{}z <urn:p> <urn:o>", ".".repeat(1_000));
        let parsed = parse_triple("triple", &dotted_1k).unwrap();
        let exact = triple_decoded_bytes(&parsed);
        assert_eq!(exact, 1_002 + 5 + 5);
        preflight_rdf_decoded_bytes(&dotted_1k, RecordKey::MAX_BYTES - exact, &ctl).unwrap();
        let err = preflight_rdf_decoded_bytes(&dotted_1k, RecordKey::MAX_BYTES - exact + 1, &ctl)
            .unwrap_err();
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "expected BudgetExceeded 1 byte past dotted label boundary, got {err:?}"
        );

        // Trailing dots belong to punctuation, not the blank-node label.
        preflight_rdf_decoded_bytes("_:abc.", RecordKey::MAX_BYTES - 3, &ctl).unwrap();
        let err =
            preflight_rdf_decoded_bytes("_:abc.", RecordKey::MAX_BYTES - 2, &ctl).unwrap_err();
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "expected BudgetExceeded 1 byte past trailing-dot blank node, got {err:?}"
        );
    }

    #[test]
    fn preflight_charges_implicit_literal_datatypes() {
        let ctl = Control::none();

        // Plain literal (`xsd:string` = 39 bytes).
        let plain = "\"hello\"";
        let plain_bytes = term_decoded_bytes(&parse_term_with(|| "lit", plain).unwrap());
        assert_eq!(plain_bytes, 5 + oxrdf::vocab::xsd::STRING.as_str().len());
        preflight_rdf_decoded_bytes(plain, RecordKey::MAX_BYTES - plain_bytes, &ctl).unwrap();
        let err = preflight_rdf_decoded_bytes(plain, RecordKey::MAX_BYTES - plain_bytes + 1, &ctl)
            .unwrap_err();
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "expected BudgetExceeded via implicit xsd:string datatype, got {err:?}"
        );

        // Plain literal followed by a trailing comment inside a triple.
        let plain_triple = "<urn:s> <urn:p> \"hello\" # note";
        let plain_triple_bytes =
            triple_decoded_bytes(&parse_triple("triple", "<urn:s> <urn:p> \"hello\"").unwrap());
        assert_eq!(plain_triple_bytes, 5 + 5 + plain_bytes);
        preflight_rdf_decoded_bytes(
            plain_triple,
            RecordKey::MAX_BYTES - plain_triple_bytes,
            &ctl,
        )
        .unwrap();
        let err = preflight_rdf_decoded_bytes(
            plain_triple,
            RecordKey::MAX_BYTES - plain_triple_bytes + 1,
            &ctl,
        )
        .unwrap_err();
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "expected BudgetExceeded via implicit xsd:string before comment, got {err:?}"
        );

        // Language-tagged literal (`rdf:langString` = 53 bytes + language tag).
        let lang = "\"hello\"@en";
        let lang_bytes = term_decoded_bytes(&parse_term_with(|| "lit", lang).unwrap());
        assert_eq!(
            lang_bytes,
            5 + oxrdf::vocab::rdf::LANG_STRING.as_str().len() + 2
        );
        preflight_rdf_decoded_bytes(lang, RecordKey::MAX_BYTES - lang_bytes, &ctl).unwrap();
        let err = preflight_rdf_decoded_bytes(lang, RecordKey::MAX_BYTES - lang_bytes + 1, &ctl)
            .unwrap_err();
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "expected BudgetExceeded via implicit rdf:langString datatype, got {err:?}"
        );

        // Directional language-tagged literal (`rdf:dirLangString` = 56 bytes + language tag).
        let dir_lang = "\"hello\"@en-US--ltr";
        let dir_lang_bytes = term_decoded_bytes(&parse_term_with(|| "lit", dir_lang).unwrap());
        assert_eq!(
            dir_lang_bytes,
            5 + oxrdf::vocab::rdf::DIR_LANG_STRING.as_str().len() + 5
        );
        preflight_rdf_decoded_bytes(dir_lang, RecordKey::MAX_BYTES - dir_lang_bytes, &ctl).unwrap();
        let err =
            preflight_rdf_decoded_bytes(dir_lang, RecordKey::MAX_BYTES - dir_lang_bytes + 1, &ctl)
                .unwrap_err();
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "expected BudgetExceeded via implicit rdf:dirLangString datatype, got {err:?}"
        );

        // Explicitly typed literal (with and without spaces before `^^`) must not double-charge.
        for typed in ["\"hello\"^^<urn:dt>", "\"hello\" ^^ <urn:dt>"] {
            let typed_bytes = term_decoded_bytes(&parse_term_with(|| "lit", typed).unwrap());
            assert_eq!(typed_bytes, 5 + 6);
            preflight_rdf_decoded_bytes(typed, RecordKey::MAX_BYTES - typed_bytes, &ctl).unwrap();
            let err =
                preflight_rdf_decoded_bytes(typed, RecordKey::MAX_BYTES - typed_bytes + 1, &ctl)
                    .unwrap_err();
            assert!(
                matches!(err, Error::BudgetExceeded(_)),
                "expected BudgetExceeded 1 byte past explicit datatype boundary, got {err:?}"
            );
        }
    }

    #[test]
    fn preflight_checks_cancellation_during_long_comment_and_at_eof() {
        // (a) Multi-megabyte comment cancels at the next 64 KiB checkpoint mid-comment.
        let long_comment = format!("# {}\n<urn:s> <urn:p> <urn:o>", "x".repeat(4 * 1024 * 1024));
        let cancel = Arc::new(AtomicBool::new(false));
        let checkpoints = Arc::new(AtomicUsize::new(0));
        let ctl = Control {
            progress: Progress::new({
                let cancel = cancel.clone();
                let checkpoints = checkpoints.clone();
                move |_, stage| {
                    if stage == "evidence.binding.rdf.preflight" {
                        checkpoints.fetch_add(1, Ordering::SeqCst);
                        cancel.store(true, Ordering::SeqCst);
                    }
                }
            }),
            ..Control::with_cancel(cancel)
        };
        let err = preflight_rdf_decoded_bytes(&long_comment, 0, &ctl).unwrap_err();
        assert!(
            matches!(err, Error::Cancelled),
            "expected Cancelled mid-comment, got {err:?}"
        );
        assert_eq!(
            checkpoints.load(Ordering::SeqCst),
            1,
            "scanner must stop at the very next 64 KiB checkpoint inside the comment"
        );

        // (b) Comment ending at EOF without a newline catches cancellation in the final check
        // even when cancelled between its last periodic 64 KiB checkpoint and EOF.
        let eof_comment = format!("# {}", "x".repeat(100_000));
        let eof_cancel = Arc::new(AtomicBool::new(false));
        let eof_checkpoints = Arc::new(AtomicUsize::new(0));
        let eof_ctl = Control {
            progress: Progress::new({
                let cancel = eof_cancel.clone();
                let checkpoints = eof_checkpoints.clone();
                move |_, stage| {
                    if stage == "evidence.binding.rdf.preflight" {
                        checkpoints.fetch_add(1, Ordering::SeqCst);
                        cancel.store(true, Ordering::SeqCst);
                    }
                }
            }),
            ..Control::with_cancel(eof_cancel)
        };
        let mut decoded = RecordKey::MAX_BYTES - 1024;
        let err = parse_triple_metered("triple", &eof_comment, &mut decoded, &eof_ctl).unwrap_err();
        assert!(
            matches!(err, Error::Cancelled),
            "expected Cancelled at EOF before oxrdfio parses empty comment, got {err:?}"
        );
        assert_eq!(eof_checkpoints.load(Ordering::SeqCst), 1);
    }
}
