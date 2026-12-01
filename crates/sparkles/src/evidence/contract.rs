//! Unified authorized, commit-pinned read/write contract for evidence, bitemporal
//! selection, and bounded view preparation (Wave D item 1; specs C25, C27, C29).
//!
//! This module composes the core access/bitemporal primitives in
//! [`crate::access::contract`], the write preconditions in
//! [`crate::guard::precondition`], and the evidence profile operations in
//! [`crate::evidence`] into one request/response contract:
//!
//! - [`ReadContractRequest`] + [`prepare_read_contract`] -> [`PreparedReadContract`] /
//!   [`ReadContractEnvelope`]: validates bitemporal selectors, resolves the request clock
//!   once, pins the exact commit and historical evidence configuration under one shared
//!   C29 [`Preparation`], prepares the caller's bounded [`PreparedView`] without ever
//!   falling back to unbounded preparation, checks review/matching policies against the
//!   pinned view's recorded settings, and returns explicit [`CompletenessStatus`] and
//!   [`RetainedEvidenceSummary`] metadata.
//! - [`WriteContractRequest`] + [`execute_propose`] / [`execute_review`] /
//!   [`execute_withdraw`] -> [`WriteContractResponse`]: checks dataset/branch identity,
//!   head preconditions, policy version expectations, idempotency, dry-run mode, and the
//!   caller's [`AuthorityFence`] before publication, returning immutable
//!   [`PinnedCoordinates`] and receipts.

use super::propose::{
    self, AuthorityFence, HeldCommit, Options as ProposeOptions, OrdinaryChanges, Proposed,
};
use super::resolve::MEMORY_BYTES;
use super::review::claims::{
    PolicyClaims, check_matching_policy, recorded_settings, unknown_matching_policy,
    unknown_policy, with_policy_claims,
};
use super::review::{self, Options as ReviewOptions, Reviewed, Withdrawn, policy_iri};
use crate::access::{GraphAccess, Preparation, PreparedView};
use crate::history::{At, ConfigurationIdentity, HistoryOptions};
use crate::managed::{ManagedError, ManagedErrorKind};
use crate::store::{BoundEvidenceView, Snapshot};
use crate::task::Control;
use crate::{Catalog, Dataset, Error, Result};
use oxrdf::{NamedNode, Term};
use serde::{Deserialize, Serialize};
use sparkles_core::evidence::review::{DecisionInput, WithdrawalInput};
use sparkles_core::evidence::{EvidenceInput, Settings};
use std::sync::Arc;
use uuid::Uuid;

pub use crate::access::contract::{
    ActiveGrants, BitemporalSelection, BranchPin, CompletenessStatus, FallbackKind, PartialReason,
    PinnedCoordinates, StatePin, TemporalVerdict, ValidTimeSelection, VerdictPolicy,
    evaluate_validity, intersect_graphs, parse_rfc3339_ms,
};
pub use crate::guard::precondition::{HeadPrecondition, WriteGuardContract};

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
    /// Require reviewed-only visibility over inferred data (boundary with F18 / item 18).
    /// Until F13/416 reasoner witness filtering is active on the read path, this
    /// conservatively hides the materialized inferred graph and discloses
    /// [`FallbackKind::LegacyReviewedOnlyHideInferred`].
    #[serde(default)]
    pub reviewed_only: bool,
}

/// A policy resolved against a pinned view's recorded evidence settings.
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

/// Request for an authorized, commit-pinned, bounded read view.
#[derive(Clone)]
pub struct ReadContractRequest {
    pub pin: StatePin,
    pub grants: ActiveGrants,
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
/// Holds both the store-minted [`BoundEvidenceView`] (when configuration history is
/// active) and the bounded [`PreparedView`] so their shared [`Preparation`] reservation
/// stays alive for the lifetime of the read.
pub struct PreparedReadContract {
    _preparation: Preparation,
    evidence_view: Option<BoundEvidenceView>,
    prepared_view: PreparedView,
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

    pub fn evidence_view(&self) -> Option<&BoundEvidenceView> {
        self.evidence_view.as_ref()
    }

    /// The bounded, masked physical snapshot. Callers must still enforce
    /// [`access`](Self::access) for graph restrictions (spec C29).
    pub fn snapshot(&self) -> &Snapshot {
        self.prepared_view.snapshot()
    }

    /// The snapshot-bound effective graph and triple access policy.
    pub fn access(&self) -> &GraphAccess {
        self.prepared_view.access()
    }

    /// Whether a record whose server-assigned `ev:firstAvailableAt` is
    /// `first_available_ms` is visible in this pinned as-known view (spec C27 §4.3).
    pub fn admits_first_available(&self, first_available_ms: i64) -> bool {
        first_available_ms <= self.metadata.first_available_cutoff_ms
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

    /// Mark this read as explicitly partial (for example when a bounded scan or cluster
    /// member list reached its cap).
    pub fn mark_partial(&mut self, reason: PartialReason, detail: Option<String>) {
        self.metadata.completeness = CompletenessStatus::Partial { reason, detail };
    }

    /// Read claim states under this contract's resolved review policy at the pinned
    /// [`BoundEvidenceView`], using the caller's bound access view.
    pub fn with_review_claims<R>(
        &self,
        f: impl FnOnce(&mut PolicyClaims<'_>) -> Result<R>,
    ) -> Result<R> {
        let Some(view) = &self.evidence_view else {
            return Err(ManagedError::error(
                ManagedErrorKind::ConfigurationHistoryInactive,
                "review policy reads require an evidence view with active configuration history",
            ));
        };
        let Some(policy) = &self.metadata.review_policy else {
            return Err(Error::invalid(
                "read contract has no resolved review policy selected",
            ));
        };
        let access = Arc::new(self.prepared_view.access().clone());
        with_policy_claims(view, &policy.name, Some(access), &self.control, f)
    }

    /// Finish the read and return its [`ReadContractEnvelope`] carrying `payload`.
    pub fn into_envelope<T>(self, payload: T) -> ReadContractEnvelope<T> {
        ReadContractEnvelope {
            metadata: self.metadata,
            payload,
        }
    }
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

fn can_read_graph(access: &GraphAccess, iri: &str) -> bool {
    let term = Term::NamedNode(NamedNode::new_unchecked(iri));
    access.readable(Some(&term))
}

fn resolve_review_policy(
    settings: &Settings,
    target: &PolicyTarget,
    access: &GraphAccess,
) -> Result<ResolvedPolicyRef> {
    let Some(p) = settings
        .policies
        .get(&target.name)
        .filter(|_| settings.enabled)
    else {
        return Err(unknown_policy(&target.name));
    };
    for g in [&p.decisions, &p.supports, &p.output] {
        if !can_read_graph(access, g) {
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
    view: &BoundEvidenceView,
    settings: &Settings,
    target: &PolicyTarget,
    access: &Arc<GraphAccess>,
) -> Result<ResolvedPolicyRef> {
    let version = check_matching_policy(view, &target.name, Some(access))?;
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
/// 1. Validates cancellation/deadline and bitemporal selector syntax (`validBetween`).
/// 2. Resolves the request clock once (C27 A14).
/// 3. Verifies the requested [`BranchPin`] matches `logical` (no cross-branch aliasing).
/// 4. Allocates one shared C29 [`Preparation`] capped at the smaller of
///    `req.preparation_bytes` and `req.grants.preparation_memory_bytes`.
/// 5. Pins the exact commit and historical evidence configuration via
///    `Store::evidence_view_with_branch` (or bounded physical snapshot only when
///    `allow_unactivated_fallback` is opted in and no policy is requested).
/// 6. Prepares the caller's bounded permission view via `ActiveGrants::prepare_controlled`
///    (never falling back to unbounded preparation).
/// 7. Resolves requested review and matching policies against the pinned view's recorded
///    settings with uniform hidden-or-missing refusal.
pub fn prepare_read_contract(
    main: &Dataset,
    logical: &Dataset,
    req: &ReadContractRequest,
) -> Result<PreparedReadContract> {
    req.control.check()?;
    req.bitemporal.validate()?;
    let clock_ms = req.bitemporal.resolve_clock_ms();
    check_branch_pin(main, logical, &req.pin.branch, &req.control)?;

    let effective_bytes = req
        .grants
        .preparation_memory_bytes
        .map_or(req.preparation_bytes, |g| g.min(req.preparation_bytes));
    let preparation = Preparation::new(req.control.clone(), effective_bytes)?;

    let mut completeness = CompletenessStatus::Complete;
    let (evidence_view, snapshot, coordinates, configuration, authenticated) = match main
        .store()
        .evidence_view_with_branch(logical.store(), &req.pin.at, &preparation)
    {
        Ok(view) => {
            let coords = PinnedCoordinates::from_bound_view(&view);
            let snap = view.shared_snapshot().clone();
            let config = view.configuration();
            (Some(view), snap, coords, Some(config), true)
        }
        Err(Error::Managed(m))
            if m.kind == ManagedErrorKind::ConfigurationHistoryInactive
                && req.allow_unactivated_fallback
                && req.policies.review_policy.is_none()
                && req.policies.matching_policy.is_none() =>
        {
            let hist_opts = HistoryOptions {
                cancel: Some(req.control.cancel.flag()),
                deadline: req.control.deadline,
            };
            let (snap, resolved, serving_branch) = main.store().snapshot_at_with_branch_limited(
                logical.store(),
                &req.pin.at,
                &hist_opts,
                effective_bytes,
            )?;
            let coords = PinnedCoordinates {
                dataset_id: main.dataset_id(),
                logical_branch_id: logical.store().branch_id(),
                serving_branch_id: serving_branch,
                commit: resolved.commit.seq,
                commit_time_ms: resolved.commit.timestamp_ms,
                requested_at: req.pin.at.clone(),
                selected_by: resolved.at,
            };
            completeness = CompletenessStatus::Fallback {
                kind: FallbackKind::UnactivatedEvidenceProfile,
                detail: "configuration history is inactive; read bound to physical snapshot without evidence configuration binding".into(),
            };
            (None, snap, coords, None, false)
        }
        Err(e) => return Err(e),
    };

    // Apply conservative F18 §7.2 reviewedOnly hiding of materialized inferences when
    // requested, and explicitly disclose it as a fallback until F13/416 witnesses wire in.
    let effective_grants = if req.policies.reviewed_only {
        let mut access = (*req.grants.access).clone();
        access.read = access
            .read
            .without_iri(crate::access::triples::INFERRED_GRAPH);
        if completeness.is_complete() {
            completeness = CompletenessStatus::Fallback {
                kind: FallbackKind::LegacyReviewedOnlyHideInferred,
                detail: "reviewedOnly hid materialized inferences conservatively without F13 witness filtering".into(),
            };
        }
        ActiveGrants::new(
            req.grants.principal.clone(),
            Arc::new(access),
            req.grants.access_epoch,
            req.grants.preparation_memory_bytes,
        )
    } else {
        req.grants.clone()
    };

    let prepared_view = effective_grants.prepare_controlled(&snapshot, &preparation)?;

    let (review_policy, matching_policy) = if let Some(ev_view) = &evidence_view {
        let settings = recorded_settings(ev_view)?;
        let bound_access = Arc::new(prepared_view.access().clone());
        let review = req
            .policies
            .review_policy
            .as_ref()
            .map(|target| resolve_review_policy(&settings, target, &bound_access))
            .transpose()?;
        let matching = req
            .policies
            .matching_policy
            .as_ref()
            .map(|target| resolve_matching_policy(ev_view, &settings, target, &bound_access))
            .transpose()?;
        (review, matching)
    } else {
        (None, None)
    };

    let first_available_cutoff_ms = req
        .bitemporal
        .effective_first_available_cutoff(coordinates.commit_time_ms);

    let metadata = ReadContractMetadata {
        coordinates,
        clock_ms,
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

    Ok(PreparedReadContract {
        _preparation: preparation,
        evidence_view,
        prepared_view,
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

    /// Validate preconditions, cancellation, and dataset/branch identity before touching
    /// any write lock or source hold.
    pub fn preflight(&self, main: &Dataset, logical: &Dataset) -> Result<()> {
        self.control.check()?;
        self.precondition.head.validate()?;
        check_branch_pin(main, logical, &self.branch, &self.control)?;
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

fn write_coordinates(
    main: &Dataset,
    logical: &Dataset,
    branch: Uuid,
    commit: u64,
    first_available_at: Option<&str>,
) -> PinnedCoordinates {
    let commit_time_ms = first_available_at
        .and_then(parse_rfc3339_ms)
        .or_else(|| logical.store().commit(commit).map(|c| c.timestamp_ms))
        .unwrap_or_else(|| logical.store().head_commit().timestamp_ms);
    let at = At::Commit(commit);
    PinnedCoordinates {
        dataset_id: main.dataset_id(),
        logical_branch_id: branch,
        serving_branch_id: branch,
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
    let coordinates = write_coordinates(
        main,
        logical,
        proposed.branch,
        proposed.commit,
        proposed.first_available_at.as_deref(),
    );
    Ok(WriteContractResponse {
        operation: proposed.operation.clone(),
        committed: proposed.committed,
        replayed: proposed.replayed,
        coordinates,
        first_available_at: proposed.first_available_at.clone(),
        hold: proposed.hold,
        policy: None,
        completeness: CompletenessStatus::Complete,
        payload: proposed,
    })
}

/// Execute an authenticated review decision batch through the unified write contract.
///
/// Requires both an expected head commit ([`HeadPrecondition::expected_head`]) and a
/// versioned [`WritePrecondition::expected_policy`].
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
    let reviewed = review::review(
        catalog,
        main,
        logical,
        &target.name,
        version,
        decisions,
        &opts,
        read,
        &req.control,
    )?;
    let coordinates = write_coordinates(main, logical, reviewed.branch, reviewed.commit, None);
    let resolved_policy = super::settings(main).ok().and_then(|s| {
        if let Some(p) = s.settings.policies.get(&target.name) {
            NamedNode::new(p.output.as_str())
                .ok()
                .map(|output| ResolvedPolicyRef {
                    name: target.name.clone(),
                    iri: policy_iri(&target.name),
                    version: p.version,
                    output,
                    kind: PolicyKind::Review,
                })
        } else if let Some(mp) = s.settings.matching_policies.get(&target.name) {
            NamedNode::new(mp.output.as_str())
                .ok()
                .map(|output| ResolvedPolicyRef {
                    name: target.name.clone(),
                    iri: policy_iri(&target.name),
                    version: mp.version,
                    output,
                    kind: PolicyKind::Matching,
                })
        } else {
            None
        }
    });
    Ok(WriteContractResponse {
        operation: reviewed.operation.clone(),
        committed: reviewed.committed,
        replayed: reviewed.replayed,
        coordinates,
        first_available_at: None,
        hold: None,
        policy: resolved_policy,
        completeness: CompletenessStatus::Complete,
        payload: reviewed,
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
    let withdrawn = review::withdraw(main, logical, withdrawals, &opts, read, &req.control)?;
    let coordinates = write_coordinates(main, logical, withdrawn.branch, withdrawn.commit, None);
    Ok(WriteContractResponse {
        operation: withdrawn.operation.clone(),
        committed: withdrawn.committed,
        replayed: withdrawn.replayed,
        coordinates,
        first_available_at: None,
        hold: None,
        policy: None,
        completeness: CompletenessStatus::Complete,
        payload: withdrawn,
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
    fn write_contract_preflight_rejects_mismatched_dataset_or_branch_identity() {
        let ds = Dataset::memory();
        let mut req = WriteContractRequest::new(
            NamedNode::new_unchecked("urn:x-sparkles:principal:alice"),
            BranchPin::main(),
            ActiveGrants::unrestricted(),
        );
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
