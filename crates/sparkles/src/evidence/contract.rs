//! Unified authorized, commit-pinned read/write contract for evidence, bitemporal
//! selection, and bounded view preparation (Wave D item 1; specs C25, C27, C29).
//!
//! This module composes the core access/bitemporal primitives in
//! [`crate::access::contract`], the write preconditions in
//! [`crate::guard::precondition`], and the evidence profile operations in
//! [`crate::evidence`] into one request/response contract:
//!
//! - [`ReadContractRequest`] + [`prepare_read_contract`] -> [`PreparedReadContract`] /
//!   [`ReadContractEnvelope`]: enforces target identity and live authority fencing,
//!   validates bitemporal selectors, resolves the request clock once, pins the exact
//!   commit and historical evidence configuration (or admits the opt-in physical fallback
//!   snapshot) under one shared C29 [`Preparation`], prepares the caller's bounded
//!   [`PreparedView`] without ever falling back to unbounded preparation, checks
//!   review/matching policies against the pinned view's recorded settings, enforces
//!   bitemporal filtering in [`PreparedReadContract::claim_states`], and re-checks
//!   authority at result publication in [`PreparedReadContract::into_envelope`].
//! - [`WriteContractRequest`] + [`execute_propose`] / [`execute_review`] /
//!   [`execute_withdraw`] -> [`WriteContractResponse`]: checks operation kind (refusing
//!   read-only grants), dataset/branch identity, required publication authority fence for
//!   authenticated grants, head preconditions, uniform hidden-or-missing policy
//!   refusal before version disclosure, idempotency, and dry-run mode, returning
//!   authoritative [`PinnedCoordinates`], commit timestamps, and resolved policy
//!   metadata from the operation's own bound state and receipt.

use super::propose::{
    self, AuthorityFence, HeldCommit, Options as ProposeOptions, OrdinaryChanges, Proposed,
    check_authority,
};
use super::resolve::MEMORY_BYTES;
use super::review::claims::{
    ClaimOccurrence, PolicyClaims, check_matching_policy_in_settings_prepared,
    recorded_settings_controlled, unknown_matching_policy, unknown_policy,
    with_policy_claims_prepared,
};
use super::review::{self, Options as ReviewOptions, Reviewed, Withdrawn, policy_iri};
use crate::access::{GraphAccess, Preparation, PreparedView, Reservation, prepare_bounded_view};
use crate::history::{At, ConfigurationIdentity};
use crate::managed::{ManagedError, ManagedErrorKind, OwnerKind};
use crate::store::BoundEvidenceView;
use crate::task::Control;
use crate::{Catalog, Dataset, Error, Result};
use oxrdf::{Literal, NamedNode, Term};
use serde::{Deserialize, Serialize};
use sparkles_core::evidence::review::{DecisionInput, WithdrawalInput};
use sparkles_core::evidence::write::Reads;
use sparkles_core::evidence::{
    BoundaryInput, EvidenceInput, FoldChoice, NormalizationInput, NormalizationStatus, Settings,
    ValidityInput,
};
use std::sync::Arc;
use uuid::Uuid;

pub use crate::access::contract::{
    ActiveGrants, AuthorizedTarget, BitemporalSelection, BranchPin, CompletenessStatus,
    FallbackKind, FallbackNotice, GrantOperation, PartialNotice, PartialReason, PinnedCoordinates,
    StatePin, TemporalVerdict, ValidTimeSelection, VerdictPolicy, compose_graph_access,
    evaluate_validity, intersect_graphs, parse_rfc3339_ms,
};
pub use crate::guard::precondition::{HeadPrecondition, WriteGuardContract};

const EV: &str = "urn:x-sparkles:evidence:";
const VT: &str = "urn:x-sparkles:valid-time:";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const XSD_STRING: &str = "http://www.w3.org/2001/XMLSchema#string";
const XSD_INTEGER: &str = "http://www.w3.org/2001/XMLSchema#integer";
const XSD_DATE_TIME: &str = "http://www.w3.org/2001/XMLSchema#dateTime";
const PROV_ENDED_AT: &str = "http://www.w3.org/ns/prov#endedAtTime";
const PROV_WAS_DERIVED_FROM: &str = "http://www.w3.org/ns/prov#wasDerivedFrom";

/// Whether a named evidence policy governs claim reviews or entity matching.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PolicyKind {
    Review,
    Matching,
}

/// A named review or matching policy requested by a read or write contract.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyTarget {
    pub name: String,
    /// When present, the pinned view's recorded policy version must equal this value;
    /// otherwise the operation fails closed with `policy-changed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u32>,
}

impl PolicyTarget {
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            expected_version: None,
        }
    }

    pub fn versioned(name: impl Into<String>, version: u32) -> Self {
        Self {
            name: name.into(),
            expected_version: Some(version),
        }
    }
}

/// Review and matching policy selections for an authorized read contract.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicySelection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_policy: Option<PolicyTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matching_policy: Option<PolicyTarget>,
    /// Require a complete visible proof rooted in accepted claim projections.
    /// A named review policy limits proof inputs to that policy's output.
    #[serde(default)]
    pub reviewed_only: bool,
}

/// A policy resolved against a pinned view's or write capability's recorded evidence
/// settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedPolicyRef {
    pub name: String,
    pub iri: NamedNode,
    pub version: u32,
    pub output: NamedNode,
    pub kind: PolicyKind,
}

/// Summary of retained evidence provenance verified or bound by a read contract.
///
/// This metadata is data only; it confers no write or managed-owner capability (C25, C29).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RetainedEvidenceSummary {
    pub configuration: Option<ConfigurationIdentity>,
    pub verified_facts: usize,
    pub verified_records: usize,
    pub held_commits: Vec<HeldCommit>,
    pub authenticated: bool,
}

/// A visible claim occurrence returned by [`PreparedReadContract::claim_states`] after
/// applying the contract's first-availability cutoff and valid-time selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContractClaimOccurrence {
    pub occurrence: ClaimOccurrence,
    /// The C27 temporal verdict when [`ValidTimeSelection`] is `At` or `Between`, or
    /// `None` when [`ValidTimeSelection::Any`] was requested.
    pub temporal_verdict: Option<TemporalVerdict>,
    /// The server-assigned availability timestamp observed for this occurrence (from its
    /// visible source revision or authenticated receipt), when visible.
    pub first_available_ms: Option<i64>,
}

/// Request for an authorized, commit-pinned, bounded read view.
#[derive(Clone)]
pub struct ReadContractRequest {
    pub pin: StatePin,
    pub grants: ActiveGrants,
    /// Authority fence checked during view preparation, claim reads, and result
    /// publication. Required whenever `grants.requires_authority_fence()` is true.
    pub authority: Option<Arc<dyn AuthorityFence>>,
    pub policies: PolicySelection,
    pub bitemporal: BitemporalSelection,
    pub control: Control,
    /// Per-request C29 view preparation allowance in bytes. Lowered to
    /// [`ActiveGrants::preparation_memory_bytes`] when that bound is tighter.
    pub preparation_bytes: u64,
    /// When true and no review or matching policy is requested, allow a bounded physical
    /// snapshot fallback on stores whose configuration history is not yet activated,
    /// explicitly disclosing [`FallbackKind::UnactivatedEvidenceProfile`].
    pub allow_unactivated_fallback: bool,
}

impl Default for ReadContractRequest {
    fn default() -> Self {
        Self {
            pin: StatePin::head(),
            grants: ActiveGrants::unrestricted(),
            authority: None,
            policies: PolicySelection::default(),
            bitemporal: BitemporalSelection::default(),
            control: Control::none(),
            preparation_bytes: MEMORY_BYTES,
            allow_unactivated_fallback: false,
        }
    }
}

impl ReadContractRequest {
    pub fn new(pin: StatePin, grants: ActiveGrants) -> Self {
        Self {
            pin,
            grants,
            ..Default::default()
        }
    }
}

/// Metadata attached to every authorized, commit-pinned read response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadContractMetadata {
    pub coordinates: PinnedCoordinates,
    /// Request clock resolved once before any reads (spec C27 A14).
    pub clock_ms: i64,
    /// Normalized bitemporal selection (with `clock_ms` resolved once).
    pub bitemporal: BitemporalSelection,
    /// Effective upper bound on server-assigned `ev:firstAvailableAt` for this read
    /// (`<= coordinates.commit_time_ms`).
    pub first_available_cutoff_ms: i64,
    pub review_policy: Option<ResolvedPolicyRef>,
    pub matching_policy: Option<ResolvedPolicyRef>,
    pub retained_evidence: RetainedEvidenceSummary,
    pub completeness: CompletenessStatus,
}

/// Unified response envelope pairing [`ReadContractMetadata`] with operation data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadContractEnvelope<T> {
    pub metadata: ReadContractMetadata,
    pub payload: T,
}

/// An active, commit-pinned, C29-bounded authorized read view.
///
/// Holds the single shared [`Preparation`], the charged parsed [`Settings`] reservation,
/// the store-minted [`BoundEvidenceView`] (when configuration history is active), and the
/// bounded [`PreparedView`] (which owns its snapshot selection reservation for both
/// activated evidence views and physical fallback views) so all stages share one
/// allowance without reparsing or releasing snapshot credit while cloned views survive.
pub struct PreparedReadContract {
    // Payloads are declared ahead of their reservations and the shared Preparation so
    // Rust drops retained allocations before releasing their budget credits.
    prepared_view: PreparedView,
    pub(super) recorded_settings: Option<Arc<Settings>>,
    evidence_view: Option<BoundEvidenceView>,
    _settings_reservation: Option<Reservation>,
    preparation: Preparation,
    authority: Option<Arc<dyn AuthorityFence>>,
    metadata: ReadContractMetadata,
    control: Control,
}

impl PreparedReadContract {
    pub fn metadata(&self) -> &ReadContractMetadata {
        &self.metadata
    }

    pub fn coordinates(&self) -> &PinnedCoordinates {
        &self.metadata.coordinates
    }

    pub fn prepared_view(&self) -> &PreparedView {
        &self.prepared_view
    }

    /// The single shared C29 [`Preparation`] ledger backing this read contract's pinned
    /// snapshot, decoded settings, permission mask, and claim reads.
    pub fn preparation(&self) -> &Preparation {
        &self.preparation
    }

    pub fn evidence_view(&self) -> Option<&BoundEvidenceView> {
        self.evidence_view.as_ref()
    }

    /// Re-verify the caller's live authority fence (epoch, expiry, revocation).
    pub fn verify_authority(&self) -> Result<Option<Box<dyn std::any::Any>>> {
        self.authority.as_ref().map(|a| a.enter()).transpose()
    }

    /// Whether a record whose server-assigned `ev:firstAvailableAt` is
    /// `first_available_ms` is visible in this pinned as-known view (spec C27 §4.3).
    pub fn admits_first_available(&self, first_available_ms: i64) -> bool {
        first_available_ms <= self.metadata.first_available_cutoff_ms
    }

    /// Whether this read carries a valid-time filter or an explicit/tightened
    /// first-availability cutoff.
    pub fn has_temporal_filter(&self) -> bool {
        self.metadata.bitemporal.valid_time != ValidTimeSelection::Any
            || self.metadata.bitemporal.max_first_available_ms.is_some()
            || self
                .metadata
                .coordinates
                .commit_time_ms
                .is_some_and(|commit_ms| self.metadata.first_available_cutoff_ms < commit_ms)
    }

    /// Record additional verified retained-evidence counts into this view's metadata.
    pub fn record_verified_evidence(
        &mut self,
        facts: usize,
        records: usize,
        held: impl IntoIterator<Item = HeldCommit>,
    ) {
        self.metadata.retained_evidence.verified_facts = self
            .metadata
            .retained_evidence
            .verified_facts
            .saturating_add(facts);
        self.metadata.retained_evidence.verified_records = self
            .metadata
            .retained_evidence
            .verified_records
            .saturating_add(records);
        self.metadata.retained_evidence.held_commits.extend(held);
        self.metadata.retained_evidence.held_commits.sort();
        self.metadata.retained_evidence.held_commits.dedup();
    }

    /// Record a partial-result notice without erasing any disclosed fallbacks.
    pub fn mark_partial(&mut self, reason: PartialReason, detail: Option<String>) {
        self.metadata.completeness.add_partial(reason, detail);
    }

    /// Read claim states under this contract's resolved review policy, enforcing:
    /// 1. Short-hold live authority fence verification before work and before returning.
    /// 2. The single shared C29 [`Preparation`], charged [`Settings`], and [`PreparedView`].
    /// 3. The contract's `first_available_cutoff_ms` against authenticated claim
    ///    publications and authenticated source revisions under pinned protection nonces
    ///    and masked access.
    /// 4. The contract's [`ValidTimeSelection`] and [`VerdictPolicy`] over visible C27
    ///    validity records, recording [`PartialReason::UnknownValidityRows`] if any
    ///    retained row carries [`TemporalVerdict::Unknown`].
    pub fn claim_states(
        &mut self,
        claims: &[NamedNode],
    ) -> Result<Vec<Option<ContractClaimOccurrence>>> {
        self.select_claim_states(claims, |_| false)
    }

    /// An A01 alternative may be omitted only after authenticating a visible
    /// occurrence and proving that the requested time window excludes it.
    /// Missing or inaccessible occurrences retain their explicit None slot.
    pub(super) fn select_claim_states(
        &mut self,
        claims: &[NamedNode],
        omit_excluded: impl Fn(&NamedNode) -> bool,
    ) -> Result<Vec<Option<ContractClaimOccurrence>>> {
        drop(self.verify_authority()?);
        let Some(view) = &self.evidence_view else {
            return Err(ManagedError::error(
                ManagedErrorKind::ConfigurationHistoryInactive,
                "review policy reads require an evidence view with active configuration history",
            ));
        };
        let Some(settings) = &self.recorded_settings else {
            return Err(ManagedError::error(
                ManagedErrorKind::ConfigurationHistoryInactive,
                "review policy reads require bound evidence settings",
            ));
        };
        let Some(policy) = &self.metadata.review_policy else {
            return Err(Error::invalid(
                "read contract has no resolved review policy selected",
            ));
        };
        let raw = with_policy_claims_prepared(
            view,
            Arc::clone(settings),
            &self.prepared_view,
            &self.preparation,
            &policy.name,
            &self.control,
            |c| c.states(claims),
        )?;

        let require_proven_availability = self.metadata.bitemporal.max_first_available_ms.is_some()
            || self
                .metadata
                .coordinates
                .commit_time_ms
                .is_some_and(|commit_ms| self.metadata.first_available_cutoff_ms < commit_ms);
        let check_valid_time = self.metadata.bitemporal.valid_time != ValidTimeSelection::Any;
        let mut masked_reads = Reads::from_prepared(&self.preparation, &self.prepared_view);
        let mut out = Vec::with_capacity(raw.len());
        let mut retained_unknown = false;

        for entry in raw {
            self.control.check()?;
            let Some(occ) = entry else {
                out.push(None);
                continue;
            };
            let first_available_ms = read_occurrence_first_available(
                view,
                &mut masked_reads,
                &self.prepared_view,
                settings,
                &occ,
            )?;
            if let Some(ts) = first_available_ms {
                if !self.admits_first_available(ts) {
                    if !omit_excluded(&occ.claim) {
                        out.push(None);
                    }
                    continue;
                }
            } else if require_proven_availability {
                // Tightened or explicit as-known cutoff fails closed when authenticated
                // claim publication and source revision availability cannot be proved.
                out.push(None);
                continue;
            }

            let temporal_verdict = if check_valid_time {
                let validity = read_claim_validity(&mut masked_reads, &occ.claim, &occ.graph)?;
                let verdict =
                    evaluate_validity(validity.as_ref(), &self.metadata.bitemporal.valid_time)?
                        .unwrap_or(TemporalVerdict::Unknown);
                if !verdict.matches(self.metadata.bitemporal.verdict_policy) {
                    if first_available_ms.is_none()
                        || verdict != TemporalVerdict::Outside
                        || !omit_excluded(&occ.claim)
                    {
                        out.push(None);
                    }
                    continue;
                }
                if verdict == TemporalVerdict::Unknown {
                    retained_unknown = true;
                }
                Some(verdict)
            } else {
                None
            };

            out.push(Some(ContractClaimOccurrence {
                occurrence: occ,
                temporal_verdict,
                first_available_ms,
            }));
        }

        if retained_unknown {
            self.metadata
                .completeness
                .add_partial(PartialReason::UnknownValidityRows, None);
        }
        drop(self.verify_authority()?);
        Ok(out)
    }

    /// Read claim states under this contract's resolved review policy using the shared
    /// C29 preparation and prepared view.
    ///
    /// Refuses when a valid-time filter or explicit/tightened `max_first_available_ms`
    /// cutoff is active so callers never silently bypass temporal filtering; use
    /// [`claim_states`](Self::claim_states) for filtered reads or
    /// [`with_unfiltered_review_claims`](Self::with_unfiltered_review_claims) when raw
    /// unfiltered access is explicitly intended.
    pub fn with_review_claims<R>(
        &self,
        f: impl FnOnce(&mut PolicyClaims<'_>) -> Result<R>,
    ) -> Result<R> {
        if self.has_temporal_filter() {
            return Err(Error::invalid(
                "temporal filter is active on this read contract; use claim_states for filtered reads or with_unfiltered_review_claims for raw policy claims",
            ));
        }
        self.with_unfiltered_review_claims(f)
    }

    /// Low-level unfiltered access to [`PolicyClaims`] over the contract's shared C29
    /// preparation and prepared view, verifying live authority before invoking `f` and
    /// again before returning without holding any authority registry guard across `f`.
    ///
    /// Callers using this method are responsible for applying
    /// [`ReadContractMetadata::bitemporal`] and
    /// [`ReadContractMetadata::first_available_cutoff_ms`] themselves.
    pub fn with_unfiltered_review_claims<R>(
        &self,
        f: impl FnOnce(&mut PolicyClaims<'_>) -> Result<R>,
    ) -> Result<R> {
        drop(self.verify_authority()?);
        let Some(view) = &self.evidence_view else {
            return Err(ManagedError::error(
                ManagedErrorKind::ConfigurationHistoryInactive,
                "review policy reads require an evidence view with active configuration history",
            ));
        };
        let Some(settings) = &self.recorded_settings else {
            return Err(ManagedError::error(
                ManagedErrorKind::ConfigurationHistoryInactive,
                "review policy reads require bound evidence settings",
            ));
        };
        let Some(policy) = &self.metadata.review_policy else {
            return Err(Error::invalid(
                "read contract has no resolved review policy selected",
            ));
        };
        let res = with_policy_claims_prepared(
            view,
            Arc::clone(settings),
            &self.prepared_view,
            &self.preparation,
            &policy.name,
            &self.control,
            f,
        )?;
        drop(self.verify_authority()?);
        Ok(res)
    }

    /// Verify live authority one final time and return the [`ReadContractEnvelope`]
    /// carrying `payload`.
    pub fn into_envelope<T>(self, payload: T) -> Result<ReadContractEnvelope<T>> {
        drop(self.verify_authority()?);
        Ok(ReadContractEnvelope {
            metadata: self.metadata,
            payload,
        })
    }
}

fn read_single_term(
    reads: &mut Reads<'_>,
    subject: &str,
    predicate: &str,
    graph: &str,
) -> Result<Option<Term>> {
    let (mut vals, more) = reads.objects_up_to(subject, predicate, graph, 2)?;
    if more || vals.len() != 1 {
        return Ok(None);
    }
    Ok(vals.pop())
}

fn read_single_iri(
    reads: &mut Reads<'_>,
    subject: &str,
    predicate: &str,
    graph: &str,
) -> Result<Option<NamedNode>> {
    Ok(match read_single_term(reads, subject, predicate, graph)? {
        Some(Term::NamedNode(n)) => Some(n),
        _ => None,
    })
}

fn read_single_literal(
    reads: &mut Reads<'_>,
    subject: &str,
    predicate: &str,
    graph: &str,
) -> Result<Option<Literal>> {
    Ok(match read_single_term(reads, subject, predicate, graph)? {
        Some(Term::Literal(l)) => Some(l),
        _ => None,
    })
}

pub(super) fn verify_authenticated_receipt_time(
    reads: &mut Reads<'_>,
    subject: &str,
    expected_type: &str,
    graph: &str,
    nonce: Option<Uuid>,
) -> Result<Option<i64>> {
    if nonce.is_none() {
        return Ok(None);
    }
    let ty = Term::NamedNode(NamedNode::new_unchecked(expected_type));
    if !reads.contains(subject, RDF_TYPE, &ty, graph)? {
        return Ok(None);
    }
    if !reads.authenticated(subject, graph, nonce)? {
        return Ok(None);
    }
    let Some(op) = read_single_iri(reads, subject, &format!("{EV}availabilityReceipt"), graph)?
    else {
        return Ok(None);
    };
    for pred in ["datasetId", "branchId"] {
        let Some(lit) = read_single_literal(reads, op.as_str(), &format!("{EV}{pred}"), graph)?
        else {
            return Ok(None);
        };
        if lit.datatype().as_str() != XSD_STRING || Uuid::parse_str(lit.value()).is_err() {
            return Ok(None);
        }
    }
    let Some(commit_lit) = read_single_literal(reads, op.as_str(), &format!("{EV}commit"), graph)?
    else {
        return Ok(None);
    };
    if commit_lit.datatype().as_str() != XSD_INTEGER || commit_lit.value().parse::<u64>().is_err() {
        return Ok(None);
    }
    let Some(ended_lit) = read_single_literal(reads, op.as_str(), PROV_ENDED_AT, graph)? else {
        return Ok(None);
    };
    if ended_lit.datatype().as_str() != XSD_DATE_TIME {
        return Ok(None);
    }
    Ok(parse_rfc3339_ms(ended_lit.value()))
}

/// Prove the occurrence's authenticated availability time under the pinned configuration,
/// current protection nonces, operation receipts, and masked caller view (spec C27 §4.3).
///
/// Requires the claim occurrence's own authenticated publication time in `occ.graph` and,
/// when `occ.revision` is present, proves that the referenced `ev:SourceRevision` appears
/// uniquely in a readable protected source-record graph with a matching protection nonce,
/// authenticated receipt, and `ev:firstAvailableAt` matching its receipt's `endedAtTime`.
/// Returns `claim_time_ms.max(rev_avail_ms)` so a later claim citing an earlier revision
/// cannot inherit the earlier revision's timestamp to bypass a cutoff.
fn read_occurrence_first_available(
    view: &BoundEvidenceView,
    reads: &mut Reads<'_>,
    prepared_view: &PreparedView,
    settings: &Settings,
    occ: &ClaimOccurrence,
) -> Result<Option<i64>> {
    let owner = view.owner(OwnerKind::Evidence);
    let nonce_of = |g: &str| -> Option<Uuid> {
        owner
            .filter(|e| e.graphs.iter().any(|x| x == g))
            .and_then(|e| e.protections.get(g).copied())
    };
    if !can_read_graph(prepared_view, occ.graph.as_str()) {
        return Ok(None);
    }
    let Some(claim_time_ms) = verify_authenticated_receipt_time(
        reads,
        occ.claim.as_str(),
        &format!("{EV}Claim"),
        occ.graph.as_str(),
        nonce_of(occ.graph.as_str()),
    )?
    else {
        return Ok(None);
    };
    let (mut derived_vals, more_derived) = reads.objects_up_to(
        occ.claim.as_str(),
        PROV_WAS_DERIVED_FROM,
        occ.graph.as_str(),
        2,
    )?;
    if more_derived || derived_vals.len() > 1 {
        return Ok(None);
    }
    let derived_from = match derived_vals.pop() {
        Some(Term::NamedNode(n)) => Some(n),
        Some(_) => return Ok(None),
        None => None,
    };
    let rev = match (&occ.revision, derived_from) {
        (Some(a), Some(b)) if a == &b => Some(b),
        (Some(_), _) => return Ok(None),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    let Some(rev) = rev else {
        return Ok(Some(claim_time_ms));
    };
    let found = authenticated_revision(
        reads,
        &settings.source_records,
        &|g| can_read_graph(prepared_view, g),
        &nonce_of,
        &rev,
    )?;
    Ok(found.map(|(_, rev_avail_ms)| claim_time_ms.max(rev_avail_ms)))
}

/// The source-record graph that holds the source revision `rev` and the time it became
/// available there, when both are proved: `rev` is an `ev:SourceRevision` of exactly one
/// readable graph of `graphs`, it and its receipt operation carry the graph's protection
/// nonce, and its `ev:firstAvailableAt` is the time the receipt ended. `None` otherwise,
/// so a forged, ambiguous or partly hidden revision proves nothing.
pub(super) fn authenticated_revision<'g>(
    reads: &mut Reads<'_>,
    graphs: &'g [String],
    readable: &dyn Fn(&str) -> bool,
    nonce_of: &dyn Fn(&str) -> Option<Uuid>,
    rev: &NamedNode,
) -> Result<Option<(&'g str, i64)>> {
    let rev_type_iri = format!("{EV}SourceRevision");
    let rev_type_term = Term::NamedNode(NamedNode::new_unchecked(rev_type_iri.as_str()));
    let mut rev_graph: Option<&str> = None;
    for sg in graphs {
        if !readable(sg) {
            continue;
        }
        if reads.contains(rev.as_str(), RDF_TYPE, &rev_type_term, sg)? {
            if rev_graph.is_some() {
                return Ok(None);
            }
            rev_graph = Some(sg.as_str());
        }
    }
    let Some(sg) = rev_graph else {
        return Ok(None);
    };
    let Some(rev_op_time_ms) =
        verify_authenticated_receipt_time(reads, rev.as_str(), &rev_type_iri, sg, nonce_of(sg))?
    else {
        return Ok(None);
    };
    let first_avail_pred = format!("{EV}firstAvailableAt");
    let Some(avail_lit) = read_single_literal(reads, rev.as_str(), &first_avail_pred, sg)? else {
        return Ok(None);
    };
    if avail_lit.datatype().as_str() != XSD_DATE_TIME {
        return Ok(None);
    }
    let Some(rev_avail_ms) = parse_rfc3339_ms(avail_lit.value()) else {
        return Ok(None);
    };
    if rev_avail_ms != rev_op_time_ms {
        return Ok(None);
    }
    Ok(Some((sg, rev_avail_ms)))
}

fn read_boundary_input(
    reads: &mut Reads<'_>,
    node: &NamedNode,
    graph: &str,
) -> Result<Option<BoundaryInput>> {
    let Some(kind) = read_single_iri(reads, node.as_str(), &format!("{VT}kind"), graph)? else {
        return Ok(None);
    };
    let source_value =
        read_single_literal(reads, node.as_str(), &format!("{VT}sourceValue"), graph)?
            .map(|l| l.value().to_string());
    match kind.as_str() {
        "urn:x-sparkles:valid-time:Known" => {
            let Some(earliest) =
                read_single_literal(reads, node.as_str(), &format!("{VT}earliest"), graph)?
            else {
                return Ok(None);
            };
            let Some(latest) =
                read_single_literal(reads, node.as_str(), &format!("{VT}latest"), graph)?
            else {
                return Ok(None);
            };
            let Some(precision) =
                read_single_iri(reads, node.as_str(), &format!("{VT}precision"), graph)?
            else {
                return Ok(None);
            };
            let Some(source_value) = source_value else {
                return Ok(None);
            };
            Ok(Some(BoundaryInput::Known {
                earliest,
                latest,
                precision,
                source_value,
            }))
        }
        "urn:x-sparkles:valid-time:Unknown" => Ok(Some(BoundaryInput::Unknown { source_value })),
        "urn:x-sparkles:valid-time:Unbounded" => {
            Ok(Some(BoundaryInput::Unbounded { source_value }))
        }
        _ => Ok(None),
    }
}

fn parse_normalization_status(iri: &str) -> Option<NormalizationStatus> {
    match iri {
        "urn:x-sparkles:valid-time:Normalized" => Some(NormalizationStatus::Normalized),
        "urn:x-sparkles:valid-time:Unresolved" => Some(NormalizationStatus::Unresolved),
        "urn:x-sparkles:valid-time:UnsupportedCalendar" => {
            Some(NormalizationStatus::UnsupportedCalendar)
        }
        "urn:x-sparkles:valid-time:UnsupportedPrecision" => {
            Some(NormalizationStatus::UnsupportedPrecision)
        }
        "urn:x-sparkles:valid-time:IndeterminateOrder" => {
            Some(NormalizationStatus::IndeterminateOrder)
        }
        "urn:x-sparkles:valid-time:NonexistentLocalTime" => {
            Some(NormalizationStatus::NonexistentLocalTime)
        }
        _ => None,
    }
}

pub(super) fn read_claim_validity(
    reads: &mut Reads<'_>,
    claim: &NamedNode,
    graph: &NamedNode,
) -> Result<Option<ValidityInput>> {
    let g = graph.as_str();
    let Some(interval) = read_single_iri(reads, claim.as_str(), &format!("{VT}validDuring"), g)?
    else {
        return Ok(None);
    };
    let Some(start_node) = read_single_iri(reads, interval.as_str(), &format!("{VT}start"), g)?
    else {
        return Ok(None);
    };
    let Some(end_node) = read_single_iri(reads, interval.as_str(), &format!("{VT}end"), g)? else {
        return Ok(None);
    };
    let Some(norm_node) =
        read_single_iri(reads, interval.as_str(), &format!("{VT}normalization"), g)?
    else {
        return Ok(None);
    };
    let Some(start) = read_boundary_input(reads, &start_node, g)? else {
        return Ok(None);
    };
    let Some(end) = read_boundary_input(reads, &end_node, g)? else {
        return Ok(None);
    };
    let Some(status_iri) = read_single_iri(reads, norm_node.as_str(), &format!("{VT}status"), g)?
    else {
        return Ok(None);
    };
    let Some(status) = parse_normalization_status(status_iri.as_str()) else {
        return Ok(None);
    };
    let Some(method) = read_single_iri(reads, norm_node.as_str(), &format!("{VT}method"), g)?
    else {
        return Ok(None);
    };
    let Some(method_version) =
        read_single_literal(reads, norm_node.as_str(), &format!("{VT}methodVersion"), g)?
            .map(|l| l.value().to_string())
    else {
        return Ok(None);
    };
    let Some(calendar) = read_single_iri(reads, norm_node.as_str(), &format!("{VT}calendar"), g)?
    else {
        return Ok(None);
    };
    let timezone_policy =
        read_single_literal(reads, norm_node.as_str(), &format!("{VT}timezonePolicy"), g)?
            .map(|l| l.value().to_string());
    let tzdb_version =
        read_single_literal(reads, norm_node.as_str(), &format!("{VT}tzdbVersion"), g)?
            .map(|l| l.value().to_string());
    let fold_choice =
        read_single_literal(reads, norm_node.as_str(), &format!("{VT}foldChoice"), g)?.and_then(
            |l| match l.value() {
                "earlier" => Some(FoldChoice::Earlier),
                "later" => Some(FoldChoice::Later),
                _ => None,
            },
        );

    Ok(Some(ValidityInput {
        start,
        end,
        normalization: NormalizationInput {
            status,
            method,
            method_version,
            calendar,
            timezone_policy,
            tzdb_version,
            fold_choice,
        },
    }))
}

fn check_branch_pin(
    main: &Dataset,
    logical: &Dataset,
    pin: &BranchPin,
    control: &Control,
) -> Result<()> {
    let store = logical.store();
    if main.store().is_branch() {
        return Err(Error::invalid(
            "read/write contract requires the owning main dataset",
        ));
    }
    if main.dataset_id() != store.owner_dataset_id() {
        return Err(Error::invalid(
            "logical branch dataset belongs to a different dataset family",
        ));
    }
    match pin {
        BranchPin::Id(expected) => {
            if store.branch_id() != *expected {
                return Err(Error::invalid(format!(
                    "branch pin {expected} does not match dataset branch {}",
                    store.branch_id()
                )));
            }
        }
        BranchPin::Named(expected) => {
            let opts = crate::guard::WriteOptions {
                cancel: Some(control.cancel.flag()),
                deadline: control.deadline,
                ..Default::default()
            };
            let actual = if store.is_branch() {
                main.store().listed_branch_name(store.branch_id(), &opts)?
            } else {
                Some(crate::branch::MAIN.to_string())
            };
            if actual.as_deref() != Some(expected.as_str()) {
                return Err(Error::invalid(format!(
                    "branch pin '{expected}' does not match logical branch '{}'",
                    actual.as_deref().unwrap_or("<deleted>")
                )));
            }
        }
    }
    Ok(())
}

fn can_read_graph(view: &PreparedView, iri: &str) -> bool {
    let term = Term::NamedNode(NamedNode::new_unchecked(iri));
    view.readable(Some(&term))
}

fn resolve_review_policy(
    settings: &Settings,
    target: &PolicyTarget,
    prepared_view: &PreparedView,
) -> Result<ResolvedPolicyRef> {
    let Some(p) = settings
        .policies
        .get(&target.name)
        .filter(|_| settings.enabled)
    else {
        return Err(unknown_policy(&target.name));
    };
    for g in [&p.decisions, &p.supports, &p.output] {
        if !can_read_graph(prepared_view, g) {
            return Err(unknown_policy(&target.name));
        }
    }
    if let Some(expected) = target.expected_version
        && p.version != expected
    {
        return Err(ManagedError::error(
            ManagedErrorKind::PolicyChanged,
            format!(
                "policy {}: pinned view records version {}, not {expected}",
                target.name, p.version
            ),
        ));
    }
    let output = NamedNode::new(p.output.as_str())
        .map_err(|e| Error::invalid(format!("policy output graph: {e}")))?;
    Ok(ResolvedPolicyRef {
        name: target.name.clone(),
        iri: policy_iri(&target.name),
        version: p.version,
        output,
        kind: PolicyKind::Review,
    })
}

fn resolve_matching_policy(
    settings: &Settings,
    target: &PolicyTarget,
    prepared_view: &PreparedView,
) -> Result<ResolvedPolicyRef> {
    let version =
        check_matching_policy_in_settings_prepared(settings, &target.name, prepared_view)?;
    if let Some(expected) = target.expected_version
        && version != expected
    {
        return Err(ManagedError::error(
            ManagedErrorKind::PolicyChanged,
            format!(
                "matching policy {}: pinned view records version {}, not {expected}",
                target.name, version
            ),
        ));
    }
    let Some(mp) = settings.matching_policies.get(&target.name) else {
        return Err(unknown_matching_policy(&target.name));
    };
    let output = NamedNode::new(mp.output.as_str())
        .map_err(|e| Error::invalid(format!("matching policy output graph: {e}")))?;
    Ok(ResolvedPolicyRef {
        name: target.name.clone(),
        iri: policy_iri(&target.name),
        version,
        output,
        kind: PolicyKind::Matching,
    })
}

/// Prepare one authorized, commit-pinned, C29-bounded read view.
///
/// Enforces every contract invariant in order:
/// 1. Validates cancellation/deadline, bitemporal selector syntax (`validBetween`),
///    resolved target identity on [`ActiveGrants`], and required live authority fence
///    when grants carry an `access_epoch`.
/// 2. Checks the authority fence with a short hold before preparation and again before
///    returning, without holding the registry guard across permission-guard or progress
///    callbacks.
/// 3. Resolves the request clock once (C27 A14) and verifies [`BranchPin`] matches
///    `logical` (no cross-branch aliasing).
/// 4. Allocates one shared C29 [`Preparation`] capped at the smaller of
///    `req.preparation_bytes` and `req.grants.preparation_memory_bytes`.
/// 5. Pins the exact commit and historical evidence configuration via
///    `Store::evidence_view_with_branch` (or admits the bounded physical snapshot on the
///    same [`Preparation`] only when `allow_unactivated_fallback` is opted in and no
///    policy is requested).
/// 6. Prepares the caller's bounded permission view via `ActiveGrants::prepare_controlled`
///    under the remaining shared allowance (never falling back to unbounded preparation).
/// 7. Decodes and retains the pinned view's recorded settings once under the same shared
///    [`Preparation`], and resolves requested review and matching policies with uniform
///    hidden-or-missing refusal.
pub fn prepare_read_contract(
    main: &Dataset,
    logical: &Dataset,
    req: &ReadContractRequest,
) -> Result<PreparedReadContract> {
    req.control.check()?;
    req.bitemporal.validate()?;
    if req.grants.requires_authority_fence() && req.authority.is_none() {
        return Err(ManagedError::error(
            ManagedErrorKind::AuthorityChanged,
            "authenticated read contract requires an authority fence",
        ));
    }
    check_authority(req.authority.as_ref())?;
    check_branch_pin(main, logical, &req.pin.branch, &req.control)?;
    req.grants
        .check_target(main.dataset_id(), logical.store().branch_id())?;

    let clock_ms = req.bitemporal.resolve_clock_ms();
    let mut normalized_bitemporal = req.bitemporal;
    normalized_bitemporal.clock_ms = Some(clock_ms);

    let effective_bytes = req
        .grants
        .preparation_memory_bytes
        .map_or(req.preparation_bytes, |g| g.min(req.preparation_bytes));
    let preparation = Preparation::new(req.control.clone(), effective_bytes)?;

    let mut completeness = CompletenessStatus::complete();
    let (evidence_view, prepared_view, coordinates, commit_time_ms, configuration, authenticated) =
        match main
            .store()
            .evidence_view_with_branch(logical.store(), &req.pin.at, &preparation)
        {
            Ok(view) => {
                let coords = PinnedCoordinates::from_bound_view(&view);
                let commit_ts = view.commit().timestamp_ms;
                let config = view.configuration();
                let access = Arc::clone(&req.grants.access);
                let prepared_view = if req.policies.reviewed_only {
                    view.prepare_reviewed_view(
                        access,
                        req.policies.review_policy.as_ref().map(|p| p.name.as_str()),
                        &preparation,
                    )?
                } else {
                    view.prepare_read_only_view(access, &preparation)?
                };
                (
                    Some(view),
                    prepared_view,
                    coords,
                    commit_ts,
                    Some(config),
                    true,
                )
            }
            Err(Error::Managed(m))
                if m.kind == ManagedErrorKind::ConfigurationHistoryInactive
                    && req.allow_unactivated_fallback
                    && req.policies.review_policy.is_none()
                    && req.policies.matching_policy.is_none() =>
            {
                // An unactivated store cannot authenticate an acceptance support.
                let prepare = if req.policies.reviewed_only {
                    crate::access::contract::prepare_reviewed_bounded_view
                } else {
                    prepare_bounded_view
                };
                let (prepared_view, resolved, serving_branch) = prepare(
                    main.store(),
                    logical.store(),
                    &req.pin.at,
                    Arc::clone(&req.grants.access),
                    &preparation,
                )?;
                let commit_ts = resolved.commit.timestamp_ms;
                let coords = PinnedCoordinates {
                    dataset_id: main.dataset_id(),
                    logical_branch_id: logical.store().branch_id(),
                    serving_branch_id: serving_branch,
                    commit: resolved.commit.seq,
                    commit_time_ms: Some(commit_ts),
                    requested_at: req.pin.at.clone(),
                    selected_by: resolved.at,
                };
                completeness.add_fallback(
                    FallbackKind::UnactivatedEvidenceProfile,
                    "configuration history is inactive; read bound to physical snapshot without evidence configuration binding",
                );
                (None, prepared_view, coords, commit_ts, None, false)
            }
            Err(e) => return Err(e),
        };

    let (recorded_settings, settings_reservation, review_policy, matching_policy) =
        if let Some(ev_view) = &evidence_view {
            let (settings, held_settings) = recorded_settings_controlled(ev_view, &preparation)?;
            let review = req
                .policies
                .review_policy
                .as_ref()
                .map(|target| resolve_review_policy(&settings, target, &prepared_view))
                .transpose()?;
            let matching = req
                .policies
                .matching_policy
                .as_ref()
                .map(|target| resolve_matching_policy(&settings, target, &prepared_view))
                .transpose()?;
            (Some(settings), Some(held_settings), review, matching)
        } else {
            (None, None, None, None)
        };

    let first_available_cutoff_ms =
        normalized_bitemporal.effective_first_available_cutoff(commit_time_ms);

    let metadata = ReadContractMetadata {
        coordinates,
        clock_ms,
        bitemporal: normalized_bitemporal,
        first_available_cutoff_ms,
        review_policy,
        matching_policy,
        retained_evidence: RetainedEvidenceSummary {
            configuration,
            verified_facts: 0,
            verified_records: 0,
            held_commits: Vec::new(),
            authenticated,
        },
        completeness,
    };

    check_authority(req.authority.as_ref())?;
    Ok(PreparedReadContract {
        preparation,
        _settings_reservation: settings_reservation,
        evidence_view,
        recorded_settings,
        prepared_view,
        authority: req.authority.clone(),
        metadata,
        control: req.control.clone(),
    })
}

/// Commit, identity, policy, and idempotency preconditions on a write contract.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WritePrecondition {
    /// When set, the target dataset UUID must match exactly (prevents aliasing).
    pub expected_dataset: Option<Uuid>,
    /// When set, the target branch UUID must match exactly (prevents aliasing).
    pub expected_branch: Option<Uuid>,
    /// Expected head commit precondition checked before and under the writer lock.
    pub head: HeadPrecondition,
    /// Required policy name and version for review writes.
    pub expected_policy: Option<PolicyTarget>,
    /// Idempotency key for deterministic replay without duplicate publication.
    pub idempotency_key: Option<String>,
    /// Preview the write without committing or acquiring durable holds.
    pub dry_run: bool,
}

/// Unified authorized, commit-preconditioned write request.
#[derive(Clone)]
pub struct WriteContractRequest {
    pub principal: NamedNode,
    pub branch: BranchPin,
    pub grants: ActiveGrants,
    /// Publication authority fence. Required whenever `grants.requires_authority_fence()`
    /// is true.
    pub authority: Option<Arc<dyn AuthorityFence>>,
    pub precondition: WritePrecondition,
    pub message: Option<Arc<str>>,
    pub author: Option<Arc<str>>,
    pub control: Control,
}

impl WriteContractRequest {
    pub fn new(principal: NamedNode, branch: BranchPin, grants: ActiveGrants) -> Self {
        Self {
            principal,
            branch,
            grants,
            authority: None,
            precondition: WritePrecondition::default(),
            message: None,
            author: None,
            control: Control::none(),
        }
    }

    /// Validate operation authorization, authority fence presence, target binding,
    /// preconditions, cancellation, and dataset/branch identity before touching any write
    /// lock or source hold.
    pub fn preflight(&self, main: &Dataset, logical: &Dataset) -> Result<()> {
        self.control.check()?;
        self.grants.check_write_operation()?;
        if self.grants.requires_authority_fence() && self.authority.is_none() {
            return Err(ManagedError::error(
                ManagedErrorKind::AuthorityChanged,
                "authenticated write contract requires a publication authority fence",
            ));
        }
        check_authority(self.authority.as_ref())?;
        self.precondition.head.validate()?;
        check_branch_pin(main, logical, &self.branch, &self.control)?;
        self.grants
            .check_target(main.dataset_id(), logical.store().branch_id())?;
        if let Some(expected_ds) = self.precondition.expected_dataset
            && main.dataset_id() != expected_ds
        {
            return Err(Error::PreconditionFailed(format!(
                "expected dataset {expected_ds}, found {}",
                main.dataset_id()
            )));
        }
        if let Some(expected_branch) = self.precondition.expected_branch
            && logical.store().branch_id() != expected_branch
        {
            return Err(Error::PreconditionFailed(format!(
                "expected branch {expected_branch}, found {}",
                logical.store().branch_id()
            )));
        }
        Ok(())
    }

    /// Convert into [`ProposeOptions`] carrying the contract's preconditions, grants, and
    /// authority fence.
    pub fn to_propose_options(
        &self,
        source_graph: Option<NamedNode>,
        proposal_graph: Option<NamedNode>,
        identity_graph: Option<NamedNode>,
        ordinary: Option<OrdinaryChanges>,
    ) -> ProposeOptions {
        let mut opts = ProposeOptions::new(self.principal.clone());
        opts.idempotency_key = self.precondition.idempotency_key.clone();
        opts.if_head = self.precondition.head.expected_head;
        opts.dry_run = self.precondition.dry_run;
        opts.source_graph = source_graph;
        opts.proposal_graph = proposal_graph;
        opts.identity_graph = identity_graph;
        opts.message = self.message.clone();
        opts.author = self.author.clone();
        opts.write = Some(self.grants.access.clone());
        opts.authority = self.authority.clone();
        opts.ordinary = ordinary;
        opts
    }

    /// Convert into [`ReviewOptions`] carrying the contract's preconditions, grants, and
    /// authority fence.
    pub fn to_review_options(&self) -> ReviewOptions {
        let mut opts = ReviewOptions::new(self.principal.clone());
        opts.idempotency_key = self.precondition.idempotency_key.clone();
        opts.if_head = self.precondition.head.expected_head;
        opts.dry_run = self.precondition.dry_run;
        opts.message = self.message.clone();
        opts.author = self.author.clone();
        opts.write = Some(self.grants.access.clone());
        opts.authority = self.authority.clone();
        opts
    }
}

/// Unified response envelope returned by an authorized, commit-preconditioned write.
#[derive(Debug)]
pub struct WriteContractResponse<T> {
    pub operation: NamedNode,
    pub committed: bool,
    pub replayed: bool,
    pub coordinates: PinnedCoordinates,
    pub first_available_at: Option<String>,
    pub hold: Option<Uuid>,
    pub policy: Option<ResolvedPolicyRef>,
    pub completeness: CompletenessStatus,
    pub payload: T,
}

/// Build authoritative write coordinates from the operation's recorded origin and stamp.
///
/// Uses `authoritative_time_ms` from the commit or authenticated replay receipt first.
/// Only falls back to looking up `commit` on the exact origin store (`main` when
/// `serving_branch == main.dataset_id()`, or `logical` when
/// `serving_branch == logical.store().branch_id()`). Never substitutes an unrelated head
/// commit's timestamp.
fn write_coordinates(
    main: &Dataset,
    logical: &Dataset,
    serving_branch: Uuid,
    commit: u64,
    authoritative_time_ms: Option<i64>,
) -> PinnedCoordinates {
    let commit_time_ms = authoritative_time_ms.or_else(|| {
        if serving_branch == logical.store().branch_id() {
            logical.store().commit(commit).map(|c| c.timestamp_ms)
        } else if serving_branch == main.dataset_id() {
            main.store().commit(commit).map(|c| c.timestamp_ms)
        } else {
            None
        }
    });
    let at = At::Commit(commit);
    PinnedCoordinates {
        dataset_id: main.dataset_id(),
        logical_branch_id: logical.store().branch_id(),
        serving_branch_id: serving_branch,
        commit,
        commit_time_ms,
        requested_at: at.clone(),
        selected_by: at,
    }
}

/// Execute an authenticated claim proposal through the unified write contract.
#[allow(clippy::too_many_arguments)]
pub fn execute_propose(
    catalog: Option<&Catalog>,
    main: &Dataset,
    logical: &Dataset,
    input: &EvidenceInput,
    req: &WriteContractRequest,
    source_graph: Option<NamedNode>,
    proposal_graph: Option<NamedNode>,
    identity_graph: Option<NamedNode>,
    ordinary: Option<OrdinaryChanges>,
    read: &mut dyn FnMut(&Dataset, &str) -> Option<Arc<GraphAccess>>,
) -> Result<WriteContractResponse<Proposed>> {
    req.preflight(main, logical)?;
    let opts = req.to_propose_options(source_graph, proposal_graph, identity_graph, ordinary);
    let proposed = propose::propose(catalog, main, logical, input, &opts, read, &req.control)?;
    let authoritative_time_ms = proposed
        .first_available_at
        .as_deref()
        .and_then(parse_rfc3339_ms);
    let coordinates = write_coordinates(
        main,
        logical,
        proposed.branch,
        proposed.commit,
        authoritative_time_ms,
    );
    Ok(WriteContractResponse {
        operation: proposed.operation.clone(),
        committed: proposed.committed,
        replayed: proposed.replayed,
        coordinates,
        first_available_at: proposed.first_available_at.clone(),
        hold: proposed.hold,
        policy: None,
        completeness: CompletenessStatus::complete(),
        payload: proposed,
    })
}

/// Execute an authenticated review decision batch through the unified write contract.
///
/// Requires both an expected head commit ([`HeadPrecondition::expected_head`]) and a
/// versioned [`WritePrecondition::expected_policy`]. Enforces uniform hidden-or-missing
/// policy refusal before version disclosure against the exact settings bound by the
/// writer capability, and returns the bound policy metadata and authoritative commit
/// timestamp without re-reading current settings.
pub fn execute_review(
    catalog: Option<&Catalog>,
    main: &Dataset,
    logical: &Dataset,
    decisions: &[DecisionInput],
    req: &WriteContractRequest,
    read: &mut dyn FnMut(&Dataset, &str) -> Option<Arc<GraphAccess>>,
) -> Result<WriteContractResponse<Reviewed>> {
    req.preflight(main, logical)?;
    let Some(target) = &req.precondition.expected_policy else {
        return Err(Error::invalid(
            "policy: review writes require expected_policy with a name and version",
        ));
    };
    let Some(version) = target.expected_version else {
        return Err(Error::invalid(format!(
            "policy {}: review writes require an explicit expected_version",
            target.name
        )));
    };
    if req.precondition.head.expected_head.is_none() {
        return Err(Error::invalid(
            "ifHead: review writes require an expected head commit",
        ));
    }
    let opts = req.to_review_options();
    let receipt = review::review_for_contract(
        review::ReviewRequest {
            catalog,
            main,
            logical,
            policy_name: &target.name,
            policy_version: version,
            decisions,
            options: &opts,
            control: &req.control,
        },
        read,
    )?;
    let coordinates = write_coordinates(
        main,
        logical,
        receipt.reviewed.branch,
        receipt.reviewed.commit,
        receipt.commit_time_ms,
    );
    Ok(WriteContractResponse {
        operation: receipt.reviewed.operation.clone(),
        committed: receipt.reviewed.committed,
        replayed: receipt.reviewed.replayed,
        coordinates,
        first_available_at: None,
        hold: None,
        policy: receipt.policy,
        completeness: CompletenessStatus::complete(),
        payload: receipt.reviewed,
    })
}

/// Execute an authenticated claim withdrawal batch through the unified write contract.
pub fn execute_withdraw(
    main: &Dataset,
    logical: &Dataset,
    withdrawals: &[WithdrawalInput],
    req: &WriteContractRequest,
    read: &mut dyn FnMut(&Dataset, &str) -> Option<Arc<GraphAccess>>,
) -> Result<WriteContractResponse<Withdrawn>> {
    req.preflight(main, logical)?;
    let opts = req.to_review_options();
    let receipt =
        review::withdraw_for_contract(main, logical, withdrawals, &opts, read, &req.control)?;
    let coordinates = write_coordinates(
        main,
        logical,
        receipt.withdrawn.branch,
        receipt.withdrawn.commit,
        receipt.commit_time_ms,
    );
    Ok(WriteContractResponse {
        operation: receipt.withdrawn.operation.clone(),
        committed: receipt.withdrawn.committed,
        replayed: receipt.withdrawn.replayed,
        coordinates,
        first_available_at: None,
        hold: None,
        policy: None,
        completeness: CompletenessStatus::complete(),
        payload: receipt.withdrawn,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_contract_rejects_invalid_bitemporal_selector_before_opening_views() {
        let ds = Dataset::memory();
        let mut req = ReadContractRequest::default();
        req.bitemporal.valid_time = ValidTimeSelection::Between {
            start_ms: 500,
            end_ms: 500,
        };
        let err = match prepare_read_contract(&ds, &ds, &req) {
            Ok(_) => panic!("zero-length validBetween must fail"),
            Err(e) => e,
        };
        assert!(err.to_string().contains("temporal-selector-invalid"));
    }

    #[test]
    fn write_contract_preflight_rejects_mismatched_identity_readonly_and_unfenced_auth() {
        let ds = Dataset::memory();
        let principal = NamedNode::new_unchecked("urn:x-sparkles:principal:alice");

        // Read-only grants are refused on write preflight.
        let ro = ActiveGrants::read_only(None, Arc::new(GraphAccess::all()), None, None);
        let ro_req = WriteContractRequest::new(principal.clone(), BranchPin::main(), ro);
        assert!(matches!(
            ro_req.preflight(&ds, &ds),
            Err(Error::NotPermitted(_))
        ));

        // Authenticated/epoch-bound grants without a publication fence are refused.
        let auth_grants = ActiveGrants::read_write(
            Some("user:alice".into()),
            Arc::new(GraphAccess::all()),
            Some(0),
            None,
        );
        let unfenced = WriteContractRequest::new(principal.clone(), BranchPin::main(), auth_grants);
        assert!(matches!(
            unfenced.preflight(&ds, &ds),
            Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged
        ));

        // Target identity mismatch on ActiveGrants is refused.
        let wrong_target =
            ActiveGrants::unrestricted().bound_to(Uuid::new_v4(), ds.store().branch_id());
        let wrong_target_req =
            WriteContractRequest::new(principal.clone(), BranchPin::main(), wrong_target);
        assert!(matches!(
            wrong_target_req.preflight(&ds, &ds),
            Err(Error::NotPermitted(_))
        ));

        // Explicit dataset/branch preconditions are checked.
        let mut req =
            WriteContractRequest::new(principal, BranchPin::main(), ActiveGrants::unrestricted());
        req.precondition.expected_dataset = Some(Uuid::new_v4());
        assert!(matches!(
            req.preflight(&ds, &ds),
            Err(Error::PreconditionFailed(_))
        ));

        req.precondition.expected_dataset = Some(ds.dataset_id());
        req.precondition.expected_branch = Some(Uuid::new_v4());
        assert!(matches!(
            req.preflight(&ds, &ds),
            Err(Error::PreconditionFailed(_))
        ));

        req.precondition.expected_branch = Some(ds.store().branch_id());
        assert!(req.preflight(&ds, &ds).is_ok());
    }
}
