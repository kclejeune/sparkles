//! Unified authorized, commit-pinned read/write contract primitives
//! (specs C25 §3/§5/§7, C27 §3/§4/§6, C29).
//!
//! This module holds the engine-level types shared across core access, evidence, and
//! server authorization layers:
//!
//! - [`StatePin`] and [`PinnedCoordinates`]: immutable dataset, branch, and commit
//!   coordinates that prevent cross-branch or cross-dataset numeric commit aliasing.
//! - [`ActiveGrants`], [`GrantOperation`], and [`AuthorizedTarget`]: current caller
//!   grants bound to an operation kind and resolved target identity, revocation-registry
//!   epoch checks, bounded view preparation, and sound grant/access composition.
//! - [`ValidTimeSelection`], [`VerdictPolicy`], [`TemporalVerdict`],
//!   [`BitemporalSelection`], [`evaluate_validity`], and strict [`parse_rfc3339_ms`]:
//!   explicit dual-axis valid-time and server-assigned first-availability bounds.
//! - [`CompletenessStatus`], [`PartialNotice`], [`PartialReason`], [`FallbackNotice`],
//!   and [`FallbackKind`]: additive disclosure of bounded truncation and opt-in
//!   fallbacks without permitting forbidden fallbacks or erasing prior notices.

use super::authority::{AuthorityHold, AuthorityRegistry};
use super::triples::{Limits, Rule, TripleRules};
use super::{GraphAccess, GraphRule, Graphs, Preparation, PreparedView, Reservation, glob};
use crate::error::{Error, Result};
use crate::evidence::{BoundaryInput, NormalizationStatus, ValidityInput};
use crate::history::{At, HistoryOptions, ReadLimit, Resolved};
use crate::managed::{ManagedError, ManagedErrorKind};
use crate::store::{BoundEvidenceView, Snapshot, Store};
use oxrdf::{Literal, vocab::xsd};
use oxsdatatypes::DateTime;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// Identifies which branch a read or write contract targets.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BranchPin {
    /// A branch referenced by current name (`"main"` for the dataset itself).
    Named(String),
    /// A branch referenced by immutable branch UUID (the dataset UUID for `main`).
    Id(Uuid),
}

impl Default for BranchPin {
    fn default() -> Self {
        Self::Named(crate::branch::MAIN.to_string())
    }
}

impl BranchPin {
    pub fn main() -> Self {
        Self::default()
    }

    pub fn named(name: impl Into<String>) -> Self {
        Self::Named(name.into())
    }

    pub fn id(id: Uuid) -> Self {
        Self::Id(id)
    }

    /// The branch name when pinned by name.
    pub fn as_name(&self) -> Option<&str> {
        match self {
            Self::Named(name) => Some(name.as_str()),
            Self::Id(_) => None,
        }
    }
}

/// Requested state pin for a commit-pinned read contract.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatePin {
    pub branch: BranchPin,
    pub at: At,
}

impl Default for StatePin {
    fn default() -> Self {
        Self {
            branch: BranchPin::main(),
            at: At::Head,
        }
    }
}

impl StatePin {
    pub fn head() -> Self {
        Self::default()
    }

    pub fn on_branch(branch: BranchPin, at: At) -> Self {
        Self { branch, at }
    }

    pub fn at_commit(branch: BranchPin, seq: u64) -> Self {
        Self {
            branch,
            at: At::Commit(seq),
        }
    }

    pub fn at_time(branch: BranchPin, timestamp_ms: i64) -> Self {
        Self {
            branch,
            at: At::Time(timestamp_ms),
        }
    }

    pub fn at_snapshot(branch: BranchPin, name: impl Into<String>) -> Self {
        Self {
            branch,
            at: At::Snapshot(name.into()),
        }
    }
}

/// Resolved, immutable coordinates of a pinned snapshot or published commit.
///
/// Numeric commits are always paired with their dataset and branch UUIDs so equal
/// sequence numbers on different datasets or branches can never alias (C27 A7, C25 §3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedCoordinates {
    pub dataset_id: Uuid,
    pub logical_branch_id: Uuid,
    /// The branch whose retained history served the commit (`logical_branch_id`, or an
    /// upstream branch for inherited history before a fork).
    pub serving_branch_id: Uuid,
    pub commit: u64,
    /// Server-recorded commit timestamp in Unix milliseconds (non-decreasing along a
    /// branch), or `None` when a replay's historical origin commit is unavailable and
    /// carried no recorded timestamp. Never substituted from an unrelated head commit.
    pub commit_time_ms: Option<i64>,
    pub requested_at: At,
    pub selected_by: At,
}

impl PinnedCoordinates {
    /// Extract resolved coordinates from a store-minted [`BoundEvidenceView`].
    pub fn from_bound_view(view: &BoundEvidenceView) -> Self {
        let commit = view.commit();
        Self {
            dataset_id: view.dataset_id(),
            logical_branch_id: view.logical_branch_id(),
            serving_branch_id: view.serving_branch_id(),
            commit: commit.seq,
            commit_time_ms: Some(commit.timestamp_ms),
            requested_at: view.requested_at().clone(),
            selected_by: view.selected_by().clone(),
        }
    }

    /// Whether these coordinates identify the exact dataset, logical branch, and commit.
    pub fn matches_identity(&self, dataset_id: Uuid, branch_id: Uuid, commit: u64) -> bool {
        self.dataset_id == dataset_id
            && self.logical_branch_id == branch_id
            && self.commit == commit
    }
}

/// Whether an [`ActiveGrants`] authorizes read-only access or reads and writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GrantOperation {
    ReadOnly,
    ReadWrite,
}

/// Resolved dataset and branch identity to which an [`ActiveGrants`] is bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthorizedTarget {
    pub dataset_id: Uuid,
    pub branch_id: Uuid,
}

/// Current effective grants for one operation.
///
/// Current authorization governs every live and historical read (C27 §6, C25 §7, C29):
/// a retained snapshot is never an old permission grant.
#[derive(Clone, Debug)]
pub struct ActiveGrants {
    /// Stable log name or identifier of the authenticated principal, `None` when local
    /// or unauthenticated.
    pub principal: Option<String>,
    /// Effective graph and triple access rules for the target dataset and branch.
    pub access: Arc<GraphAccess>,
    /// Whether these grants authorize read-only operations or writes as well.
    pub operation: GrantOperation,
    /// Optional resolved dataset and branch UUID binding checked before reads and writes.
    pub target: Option<AuthorizedTarget>,
    /// Stable even generation observed on [`AuthorityRegistry`] before authenticating
    /// the request, when authority fencing is active.
    pub access_epoch: Option<u64>,
    /// Optional per-request C29 view preparation memory cap in bytes.
    pub preparation_memory_bytes: Option<u64>,
}

impl ActiveGrants {
    /// Unrestricted read/write access (for embedded callers or servers without auth).
    pub fn unrestricted() -> Self {
        Self {
            principal: None,
            access: Arc::new(GraphAccess::all()),
            operation: GrantOperation::ReadWrite,
            target: None,
            access_epoch: None,
            preparation_memory_bytes: None,
        }
    }

    /// Read-only grants whose write graph set is forced empty (`Graphs::none()`).
    pub fn read_only(
        principal: Option<String>,
        access: Arc<GraphAccess>,
        access_epoch: Option<u64>,
        preparation_memory_bytes: Option<u64>,
    ) -> Self {
        let mut stripped = (*access).clone();
        stripped.write = Graphs::none();
        Self {
            principal,
            access: Arc::new(stripped),
            operation: GrantOperation::ReadOnly,
            target: None,
            access_epoch,
            preparation_memory_bytes,
        }
    }

    /// Read/write grants preserving the caller's write graph rules.
    pub fn read_write(
        principal: Option<String>,
        access: Arc<GraphAccess>,
        access_epoch: Option<u64>,
        preparation_memory_bytes: Option<u64>,
    ) -> Self {
        Self {
            principal,
            access,
            operation: GrantOperation::ReadWrite,
            target: None,
            access_epoch,
            preparation_memory_bytes,
        }
    }

    /// Build grants inferring [`GrantOperation::ReadOnly`] when `access.write` allows no
    /// graphs, and [`GrantOperation::ReadWrite`] otherwise.
    pub fn new(
        principal: Option<String>,
        access: Arc<GraphAccess>,
        access_epoch: Option<u64>,
        preparation_memory_bytes: Option<u64>,
    ) -> Self {
        let operation = if access.write == Graphs::none() {
            GrantOperation::ReadOnly
        } else {
            GrantOperation::ReadWrite
        };
        Self {
            principal,
            access,
            operation,
            target: None,
            access_epoch,
            preparation_memory_bytes,
        }
    }

    /// Bind these grants to one resolved `(dataset_id, branch_id)` pair.
    pub fn bound_to(mut self, dataset_id: Uuid, branch_id: Uuid) -> Self {
        self.target = Some(AuthorizedTarget {
            dataset_id,
            branch_id,
        });
        self
    }

    /// Whether these grants carry an authenticated authority epoch and therefore require
    /// a live authority fence on reads and writes.
    pub fn requires_authority_fence(&self) -> bool {
        self.access_epoch.is_some()
    }

    /// Verify that these grants authorize writes (not [`GrantOperation::ReadOnly`]).
    pub fn check_write_operation(&self) -> Result<()> {
        if self.operation != GrantOperation::ReadWrite {
            return Err(Error::NotPermitted(
                "active grants authorize read-only access, not writes".into(),
            ));
        }
        Ok(())
    }

    /// Verify that these grants match the resolved `(dataset_id, branch_id)` when bound.
    pub fn check_target(&self, dataset_id: Uuid, branch_id: Uuid) -> Result<()> {
        if let Some(bound) = self.target
            && (bound.dataset_id != dataset_id || bound.branch_id != branch_id)
        {
            return Err(Error::NotPermitted(
                "active grants are bound to a different dataset or branch identity".into(),
            ));
        }
        Ok(())
    }

    /// Prepare the caller's bounded view over `snap` under `preparation` (spec C29).
    ///
    /// Never falls back to unbounded [`GraphAccess::masked`] on budget exhaustion,
    /// cancellation, or an unsupported guard provider.
    pub fn prepare_controlled(
        &self,
        snap: &Arc<Snapshot>,
        preparation: &Preparation,
    ) -> Result<PreparedView> {
        preparation.check()?;
        self.access.masked_controlled(snap, preparation)
    }

    /// Verify without blocking that `registry` is still at the stable even generation
    /// recorded in [`access_epoch`](Self::access_epoch).
    pub fn verify_epoch(&self, registry: &AuthorityRegistry) -> Result<Option<u64>> {
        let Some(expected) = self.access_epoch else {
            return Ok(None);
        };
        if expected % 2 != 0 {
            return Err(ManagedError::error(
                ManagedErrorKind::AuthorityChanged,
                "observed authority generation was unstable; retry with fresh authentication",
            ));
        }
        let current = registry.generation();
        if current != expected {
            return Err(ManagedError::error(
                ManagedErrorKind::AuthorityChanged,
                "authorization changed after the request authenticated; nothing was read or written",
            ));
        }
        Ok(Some(expected))
    }

    /// Acquire the shared [`AuthorityHold`] fence on `registry` and verify that no
    /// authority mutation occurred since [`access_epoch`](Self::access_epoch).
    ///
    /// Call under the dataset writer lock right before publication; never wait on a
    /// writer lock while holding the returned guard.
    pub fn begin_authorized_hold(
        &self,
        registry: &AuthorityRegistry,
    ) -> Result<Option<AuthorityHold>> {
        let Some(expected) = self.access_epoch else {
            return Ok(None);
        };
        if expected % 2 != 0 {
            return Err(ManagedError::error(
                ManagedErrorKind::AuthorityChanged,
                "observed authority generation was unstable; nothing was written",
            ));
        }
        let hold = registry.begin_hold();
        if hold.generation() != expected {
            return Err(ManagedError::error(
                ManagedErrorKind::AuthorityChanged,
                "authorization changed before publication; nothing was written",
            ));
        }
        Ok(Some(hold))
    }

    /// Return a copy of these grants narrowed to the intersection of its current graph
    /// permissions with `read_limit` and `write_limit`.
    ///
    /// Preserves all exclusions, protected graphs, snapshot guards, triple protections,
    /// operation kind, and target identity from the original grants. Refuses to
    /// approximate disjoint wildcard pattern intersections.
    pub fn narrow_graphs(&self, read_limit: &Graphs, write_limit: &Graphs) -> Result<Self> {
        let read = intersect_graphs(&self.access.read, read_limit)?;
        let write = if self.operation == GrantOperation::ReadOnly {
            Graphs::none()
        } else {
            intersect_graphs(&self.access.write, write_limit)?
        };
        Ok(Self {
            principal: self.principal.clone(),
            access: Arc::new(GraphAccess {
                read,
                write,
                triples: self.access.triples.clone(),
                views: self.access.views.clone(),
            }),
            operation: self.operation,
            target: self.target,
            access_epoch: self.access_epoch,
            preparation_memory_bytes: self.preparation_memory_bytes,
        })
    }
}

/// Prepare a bounded physical snapshot on `main` / `logical` and reserve its retained
/// state on the caller's shared [`Preparation`] (spec C29).
///
/// The returned [`Reservation`] keeps the snapshot's retained memory charged to
/// `preparation` for the lifetime of the snapshot, so subsequent controlled permission
/// preparation and reads consume only the remaining shared allowance.
pub fn prepare_bounded_snapshot(
    main: &Store,
    logical: &Store,
    at: &At,
    preparation: &Preparation,
) -> Result<(Arc<Snapshot>, Resolved, Uuid, Reservation)> {
    preparation.check()?;
    let (allowance, mut held) = preparation.reserve_available()?;
    let options = HistoryOptions {
        cancel: Some(preparation.control().cancel.flag()),
        deadline: preparation.control().deadline,
    };
    let (snapshot, resolved, serving_branch, charge) =
        main.snapshot_at_with_branch_limited_charged(logical, at, &options, allowance)?;
    let limit = ReadLimit {
        options: &options,
        memory: Some(allowance),
        held: 0,
    };
    let retained = charge
        .delta_bytes
        .checked_add(snapshot.generation.retained_bytes_with(&limit)?)
        .and_then(|bytes| bytes.checked_add(1024))
        .ok_or_else(|| preparation.exhausted())?;
    if retained > allowance {
        return Err(preparation.exhausted());
    }
    held.release_to(retained);
    preparation.check()?;
    Ok((snapshot, resolved, serving_branch, held))
}

/// Conservatively compose two [`GraphAccess`] policies so the result admits only graphs
/// and triples allowed by both.
///
/// Intersects read and write graph sets via [`intersect_graphs`], retains every triple
/// protection from both policies (intersecting lift sets for identical protections and
/// tightening limits), intersects explicit view grants, and fails closed with
/// [`Error::Unsupported`] when two triple-rule sets belong to different callers or carry
/// unrepresentable wildcard intersections.
pub fn compose_graph_access(a: &GraphAccess, b: &GraphAccess) -> Result<GraphAccess> {
    let read = intersect_graphs(&a.read, &b.read)?;
    let write = intersect_graphs(&a.write, &b.write)?;
    let views = {
        let names: Vec<String> = a
            .views
            .names()
            .iter()
            .filter(|name| b.views.grants(name))
            .cloned()
            .collect();
        let audit_id = if a.views.audit_id() == b.views.audit_id() {
            a.views.audit_id()
        } else {
            None
        };
        if names.is_empty() && audit_id.is_none() {
            super::ViewGrants::default()
        } else {
            super::ViewGrants::new(names, audit_id)
        }
    };
    let mut composed = match (&a.triples, &b.triples) {
        (None, None) => GraphAccess::graphs(read, write),
        (Some(t), None) | (None, Some(t)) => GraphAccess::with_triples(read, write, (**t).clone()),
        (Some(ta), Some(tb)) => {
            if Arc::ptr_eq(ta, tb) || ta == tb {
                GraphAccess::with_triples(read, write, (**ta).clone())
            } else {
                if ta.caller != tb.caller {
                    return Err(Error::Unsupported(
                        "cannot compose triple protections for different callers".into(),
                    ));
                }
                let mut rules: Vec<Rule> = Vec::with_capacity(ta.rules.len() + tb.rules.len());
                for r in ta.rules.iter().chain(&tb.rules) {
                    if let Some(existing) = rules.iter_mut().find(|e| e.protection == r.protection)
                    {
                        existing.read = intersect_graphs(&existing.read, &r.read)?;
                        existing.write = intersect_graphs(&existing.write, &r.write)?;
                    } else {
                        rules.push(r.clone());
                    }
                }
                let limits = Limits {
                    max_hidden: ta.limits.max_hidden.min(tb.limits.max_hidden),
                    max_pattern_rows: ta.limits.max_pattern_rows.min(tb.limits.max_pattern_rows),
                };
                GraphAccess::with_triples(
                    read,
                    write,
                    TripleRules {
                        rules,
                        caller: ta.caller.clone(),
                        limits,
                    },
                )
            }
        }
    };
    composed.views = views;
    Ok(composed)
}

/// Conservative, exact intersection of two [`Graphs`] rules.
///
/// Fails closed with [`Error::Unsupported`] if both sides carry wildcard patterns that
/// neither side subsumes, rather than silently over-admitting or dropping allowed graphs.
pub fn intersect_graphs(a: &Graphs, b: &Graphs) -> Result<Graphs> {
    match (a, b) {
        (Graphs::All, other) | (other, Graphs::All) => Ok(other.clone()),
        (Graphs::Only(ra), Graphs::Only(rb)) => {
            let mut out = GraphRule {
                default_graph: ra.default_graph && rb.default_graph,
                blank_nodes: ra.blank_nodes && rb.blank_nodes,
                ..Default::default()
            };
            // Keep exact IRIs admitted by the opposite side (treating undecided guards as
            // pending because both sides' guards are retained on `out`).
            for iri in &ra.iris {
                if rb.matches_iri_with(iri, true) {
                    out.iris.push(iri.clone());
                }
            }
            for iri in &rb.iris {
                if ra.matches_iri_with(iri, true) {
                    out.iris.push(iri.clone());
                }
            }
            // Intersect wildcard patterns when one side subsumes the other (`glob(q, p)`
            // implies every string matching `p` also matches `q`).
            let mut unmatched_a = false;
            for p in &ra.patterns {
                if rb.patterns.iter().any(|q| glob(q, p)) {
                    out.patterns.push(p.clone());
                } else {
                    unmatched_a = true;
                }
            }
            let mut unmatched_b = false;
            for p in &rb.patterns {
                if ra.patterns.iter().any(|q| glob(q, p)) {
                    out.patterns.push(p.clone());
                } else {
                    unmatched_b = true;
                }
            }
            if unmatched_a && unmatched_b {
                return Err(Error::Unsupported(
                    "intersecting disjoint wildcard graph patterns is not supported".into(),
                ));
            }
            out.protected.extend(ra.protected.iter().cloned());
            out.protected.extend(rb.protected.iter().cloned());
            out.excluded.extend(ra.excluded.iter().cloned());
            out.excluded.extend(rb.excluded.iter().cloned());
            out.guards.extend(ra.guards.iter().cloned());
            out.guards.extend(rb.guards.iter().cloned());
            out.normalize();
            Ok(Graphs::Only(out))
        }
    }
}

/// Valid-time query selection (spec C27 §3.3 and §4.1).
///
/// Always distinct from the recorded-state pin (`StatePin::at`). Half-open `[start, end)`
/// semantics apply to intervals: `start_ms` is included and `end_ms` is excluded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum ValidTimeSelection {
    /// No valid-time filter is requested.
    #[default]
    Any,
    /// Match validity intervals active at this exact UTC instant (Unix milliseconds).
    At { instant_ms: i64 },
    /// Match validity intervals overlapping the half-open interval `[start_ms, end_ms)`.
    Between { start_ms: i64, end_ms: i64 },
}

impl ValidTimeSelection {
    /// Validate selector invariants before any candidate scan (spec C27 A1, §4.2).
    pub fn validate(&self) -> Result<()> {
        if let Self::Between { start_ms, end_ms } = *self
            && start_ms >= end_ms
        {
            return Err(Error::invalid(format!(
                "temporal-selector-invalid: validBetween requires start ({start_ms}) < end ({end_ms})"
            )));
        }
        Ok(())
    }
}

/// Explicit policy for which temporal verdicts a valid-time query keeps (spec C27 §3.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VerdictPolicy {
    /// Keep only rows proved to match the valid-time selection.
    DefiniteOnly,
    /// Keep rows proved to match and rows that may match given uncertain boundaries.
    #[default]
    DefiniteOrPossible,
    /// Keep definite, possible, and unknown rows (explicitly retaining unknowns).
    IncludeUnknown,
    /// Keep rows proved outside the selection. Unknown rows are excluded unless
    /// `include_unknown` is explicitly true (spec C27 A6).
    OutsideOnly { include_unknown: bool },
}

/// Four-valued temporal matching verdict (spec C27 §3.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TemporalVerdict {
    Definite,
    Possible,
    Unknown,
    Outside,
}

impl TemporalVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Definite => "definite",
            Self::Possible => "possible",
            Self::Unknown => "unknown",
            Self::Outside => "outside",
        }
    }

    /// Whether `policy` admits a row with this verdict.
    pub fn matches(self, policy: VerdictPolicy) -> bool {
        match policy {
            VerdictPolicy::DefiniteOnly => matches!(self, Self::Definite),
            VerdictPolicy::DefiniteOrPossible => matches!(self, Self::Definite | Self::Possible),
            VerdictPolicy::IncludeUnknown => {
                matches!(self, Self::Definite | Self::Possible | Self::Unknown)
            }
            VerdictPolicy::OutsideOnly { include_unknown } => {
                matches!(self, Self::Outside) || (include_unknown && matches!(self, Self::Unknown))
            }
        }
    }
}

/// Dual-axis bitemporal controls for a commit-pinned read (spec C27 §4.1 and §4.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BitemporalSelection {
    pub valid_time: ValidTimeSelection,
    pub verdict_policy: VerdictPolicy,
    /// Request clock resolved once before execution (spec C27 A14). When `None`, the
    /// executor resolves the wall clock once at contract preparation time.
    pub clock_ms: Option<i64>,
    /// Optional upper bound on server-assigned `ev:firstAvailableAt` (Unix milliseconds).
    /// Never overrides or relaxes the pinned snapshot's commit time.
    pub max_first_available_ms: Option<i64>,
}

impl BitemporalSelection {
    /// Validate selector invariants before preparing views or scanning data.
    pub fn validate(&self) -> Result<()> {
        self.valid_time.validate()
    }

    /// Resolve the request clock once (Unix milliseconds).
    pub fn resolve_clock_ms(&self) -> i64 {
        self.clock_ms.unwrap_or_else(now_unix_ms)
    }

    /// The effective upper bound on `ev:firstAvailableAt` for a read pinned at
    /// `commit_time_ms`: always at most `commit_time_ms`, and further tightened by
    /// `max_first_available_ms` when present.
    pub fn effective_first_available_cutoff(&self, commit_time_ms: i64) -> i64 {
        match self.max_first_available_ms {
            Some(bound) => bound.min(commit_time_ms),
            None => commit_time_ms,
        }
    }

    /// Whether a source revision whose server-assigned `ev:firstAvailableAt` is
    /// `first_available_ms` can enter an as-known state pinned at `commit_time_ms`
    /// (spec C27 §4.3, A4).
    pub fn admits_first_available(&self, first_available_ms: i64, commit_time_ms: i64) -> bool {
        first_available_ms <= self.effective_first_available_cutoff(commit_time_ms)
    }
}

/// Strictly parse an RFC 3339 timestamp with an explicit offset into exact Unix
/// milliseconds (spec C27 §3.1 and §3.2).
///
/// Separate from the URL-tolerant history transport parser:
/// - Requires `YYYY-MM-DD(T|t)HH:MM:SS(.frac)?(Z|z|+HH:MM|-HH:MM)` with no spaces.
/// - Validates Gregorian calendar dates (including leap years; rejects e.g. February 30).
/// - Validates time bounds (`00..=23`, `00..=59`, `00..=59`) and rejects leap second `60`.
/// - Validates explicit offset bounds (`+`/`-`, `00..=23`, `00..=59`).
/// - Enforces an exact millisecond precision policy: fractional seconds with 1–3 digits
///   are accepted, trailing zeros beyond 3 digits are accepted, and any non-zero
///   sub-millisecond digit is rejected rather than silently rounded or truncated.
pub fn parse_rfc3339_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't') {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let digits = |lo: usize, hi: usize| -> Option<i64> {
        let mut n = 0i64;
        for &c in b.get(lo..hi)? {
            if !c.is_ascii_digit() {
                return None;
            }
            n = n * 10 + (c - b'0') as i64;
        }
        Some(n)
    };
    let year = digits(0, 4)?;
    let month = digits(5, 7)?;
    let day = digits(8, 10)?;
    let hour = digits(11, 13)?;
    let minute = digits(14, 16)?;
    let second = digits(17, 19)?;

    if !(1..=12).contains(&month) || !(0..=23).contains(&hour) || !(0..=59).contains(&minute) {
        return None;
    }
    // Reject leap seconds (`60`) per C27 §3.2 rather than silently rolling them forward.
    if !(0..=59).contains(&second) {
        return None;
    }
    let max_day = days_in_month(year, month)?;
    if !(1..=max_day).contains(&day) {
        return None;
    }

    let mut pos = 19;
    let mut millis = 0i64;
    if b.get(pos) == Some(&b'.') {
        pos += 1;
        let frac_start = pos;
        let mut frac_digits = 0usize;
        let mut scale = 100i64;
        while let Some(&c) = b.get(pos) {
            if !c.is_ascii_digit() {
                break;
            }
            let d = (c - b'0') as i64;
            if frac_digits < 3 {
                millis += d * scale;
                scale /= 10;
            } else if d != 0 {
                // Reject non-zero sub-millisecond precision instead of silently rounding.
                return None;
            }
            frac_digits += 1;
            pos += 1;
        }
        if pos == frac_start {
            return None;
        }
    }

    let offset_secs = match *b.get(pos)? {
        b'Z' | b'z' => {
            if pos + 1 != b.len() {
                return None;
            }
            0i64
        }
        sign @ (b'+' | b'-') => {
            if pos + 6 != b.len() || b[pos + 3] != b':' {
                return None;
            }
            let oh = digits(pos + 1, pos + 3)?;
            let om = digits(pos + 4, pos + 6)?;
            if !(0..=23).contains(&oh) || !(0..=59).contains(&om) {
                return None;
            }
            let secs = oh * 3600 + om * 60;
            if sign == b'+' { secs } else { -secs }
        }
        _ => return None,
    };

    // Howard Hinnant's civil-to-days algorithm (Gregorian proleptic calendar).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;

    let total_secs = days
        .checked_mul(86_400)?
        .checked_add(hour * 3600 + minute * 60 + second)?
        .checked_sub(offset_secs)?;
    total_secs.checked_mul(1000)?.checked_add(millis)
}

fn days_in_month(year: i64, month: i64) -> Option<i64> {
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    Some(match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    })
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

const VT_GREGORIAN: &str = "urn:x-sparkles:valid-time:Gregorian";

enum ParsedBoundary {
    Known {
        earliest: DateTime,
        latest: DateTime,
    },
    Unknown,
    Unbounded,
}

fn parse_utc_instant(lit: &Literal) -> Option<DateTime> {
    if lit.datatype() != xsd::DATE_TIME {
        return None;
    }
    let dt: DateTime = lit.value().parse().ok()?;
    dt.timezone_offset()?;
    Some(dt)
}

fn parse_boundary(b: &BoundaryInput) -> Option<ParsedBoundary> {
    match b {
        BoundaryInput::Known {
            earliest, latest, ..
        } => {
            let e = parse_utc_instant(earliest)?;
            let l = parse_utc_instant(latest)?;
            if e.partial_cmp(&l) == Some(Ordering::Greater) {
                return None;
            }
            Some(ParsedBoundary::Known {
                earliest: e,
                latest: l,
            })
        }
        BoundaryInput::Unknown { .. } => Some(ParsedBoundary::Unknown),
        BoundaryInput::Unbounded { .. } => Some(ParsedBoundary::Unbounded),
    }
}

fn datetime_from_ms(ms: i64) -> Result<DateTime> {
    crate::commit::rfc3339_ms(ms)
        .parse::<DateTime>()
        .map_err(|_| {
            Error::invalid(format!(
                "temporal-selector-invalid: timestamp {ms} is outside the supported xsd:dateTime range"
            ))
        })
}

/// Evaluate a C27 validity record against a [`ValidTimeSelection`] (spec C27 §3.1–§3.3,
/// A1–A6).
///
/// Returns `Ok(None)` when `selection` is [`ValidTimeSelection::Any`]. For `At` and
/// `Between`, enforces half-open `[start, end)` semantics, exact `xsd:dateTime` value
/// comparisons with explicit timezone offsets, and unknown-boundary discipline: missing
/// validity, non-`Normalized` status, non-Gregorian calendars, or malformed/overlapping
/// boundaries yield [`TemporalVerdict::Unknown`], and an unknown endpoint yields
/// [`TemporalVerdict::Unknown`] unless the known opposite boundary already proves
/// [`TemporalVerdict::Outside`].
pub fn evaluate_validity(
    validity: Option<&ValidityInput>,
    selection: &ValidTimeSelection,
) -> Result<Option<TemporalVerdict>> {
    selection.validate()?;
    match *selection {
        ValidTimeSelection::Any => Ok(None),
        ValidTimeSelection::At { instant_ms } => {
            let t = datetime_from_ms(instant_ms)?;
            Ok(Some(eval_instant(validity, t)))
        }
        ValidTimeSelection::Between { start_ms, end_ms } => {
            let q0 = datetime_from_ms(start_ms)?;
            let q1 = datetime_from_ms(end_ms)?;
            Ok(Some(eval_between(validity, q0, q1)))
        }
    }
}

fn parsed_validity(validity: Option<&ValidityInput>) -> Option<(ParsedBoundary, ParsedBoundary)> {
    let v = validity?;
    if v.normalization.status != NormalizationStatus::Normalized
        || v.normalization.calendar.as_str() != VT_GREGORIAN
    {
        return None;
    }
    let start = parse_boundary(&v.start)?;
    let end = parse_boundary(&v.end)?;
    if let (
        ParsedBoundary::Known {
            latest: latest_start,
            ..
        },
        ParsedBoundary::Known {
            earliest: earliest_end,
            ..
        },
    ) = (&start, &end)
        && latest_start.partial_cmp(earliest_end) != Some(Ordering::Less)
    {
        return None;
    }
    Some((start, end))
}

fn eval_instant(validity: Option<&ValidityInput>, t: DateTime) -> TemporalVerdict {
    let Some((start, end)) = parsed_validity(validity) else {
        return TemporalVerdict::Unknown;
    };
    if let ParsedBoundary::Known { earliest: s0, .. } = start
        && t.partial_cmp(&s0) == Some(Ordering::Less)
    {
        return TemporalVerdict::Outside;
    }
    if let ParsedBoundary::Known { latest: e1, .. } = end
        && t.partial_cmp(&e1) != Some(Ordering::Less)
    {
        return TemporalVerdict::Outside;
    }
    let (s0, s1) = match start {
        ParsedBoundary::Known { earliest, latest } => (Some(earliest), Some(latest)),
        ParsedBoundary::Unbounded => (None, None),
        ParsedBoundary::Unknown => return TemporalVerdict::Unknown,
    };
    let (e0, e1) = match end {
        ParsedBoundary::Known { earliest, latest } => (Some(earliest), Some(latest)),
        ParsedBoundary::Unbounded => (None, None),
        ParsedBoundary::Unknown => return TemporalVerdict::Unknown,
    };
    let possible = s0.is_none_or(|s| s.partial_cmp(&t) != Some(Ordering::Greater))
        && e1.is_none_or(|e| t.partial_cmp(&e) == Some(Ordering::Less));
    if !possible {
        return TemporalVerdict::Outside;
    }
    let definite = s1.is_none_or(|s| s.partial_cmp(&t) != Some(Ordering::Greater))
        && e0.is_none_or(|e| t.partial_cmp(&e) == Some(Ordering::Less));
    if definite {
        TemporalVerdict::Definite
    } else {
        TemporalVerdict::Possible
    }
}

fn eval_between(validity: Option<&ValidityInput>, q0: DateTime, q1: DateTime) -> TemporalVerdict {
    let Some((start, end)) = parsed_validity(validity) else {
        return TemporalVerdict::Unknown;
    };
    if let ParsedBoundary::Known { earliest: s0, .. } = start
        && s0.partial_cmp(&q1) != Some(Ordering::Less)
    {
        return TemporalVerdict::Outside;
    }
    if let ParsedBoundary::Known { latest: e1, .. } = end
        && q0.partial_cmp(&e1) != Some(Ordering::Less)
    {
        return TemporalVerdict::Outside;
    }
    let (s0, s1) = match start {
        ParsedBoundary::Known { earliest, latest } => (Some(earliest), Some(latest)),
        ParsedBoundary::Unbounded => (None, None),
        ParsedBoundary::Unknown => return TemporalVerdict::Unknown,
    };
    let (e0, e1) = match end {
        ParsedBoundary::Known { earliest, latest } => (Some(earliest), Some(latest)),
        ParsedBoundary::Unbounded => (None, None),
        ParsedBoundary::Unknown => return TemporalVerdict::Unknown,
    };
    let possible = s0.is_none_or(|s| s.partial_cmp(&q1) == Some(Ordering::Less))
        && e1.is_none_or(|e| q0.partial_cmp(&e) == Some(Ordering::Less));
    if !possible {
        return TemporalVerdict::Outside;
    }
    let definite = s1.is_none_or(|s| s.partial_cmp(&q1) == Some(Ordering::Less))
        && e0.is_none_or(|e| q0.partial_cmp(&e) == Some(Ordering::Less));
    if definite {
        TemporalVerdict::Definite
    } else {
        TemporalVerdict::Possible
    }
}

/// Why a contract response is explicitly partial rather than complete.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PartialReason {
    /// Entity resolution cluster membership reached its configured member cap.
    MembersTruncated,
    /// A guard provider does not implement controlled bounded preparation (C29).
    UnsupportedGuardProvider,
    /// An explicit caller bound stopped enumeration before exhaustion.
    BudgetBound,
    /// One or more candidate rows produced an `unknown` temporal verdict.
    UnknownValidityRows,
    /// Evidence record scanning hit its configured per-operation record bound.
    EvidenceBoundReached,
}

/// One partial-completeness notice disclosed on a contract response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PartialNotice {
    pub reason: PartialReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Documented, opt-in fallback mode disclosed on a contract response.
///
/// Forbidden fallbacks (unbounded permission preparation after C29 refusal, or reading
/// `head` / another branch when retained history is gone) are hard errors and never
/// represented here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FallbackKind {
    /// The dataset has no activated configuration history and the caller explicitly
    /// permitted a bounded physical snapshot read without policy configuration binding.
    UnactivatedEvidenceProfile,
    /// `reviewedOnly` hid the inferred graph conservatively because F13/416 reasoner
    /// witness filtering is not yet active on the read path (spec F18 §7.2).
    LegacyReviewedOnlyHideInferred,
}

/// One fallback notice disclosed on a contract response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FallbackNotice {
    pub kind: FallbackKind,
    pub detail: String,
}

/// Explicit completeness status carried on every unified read/write contract response.
///
/// Retains all disclosed fallback modes and all partial-result notices simultaneously so
/// recording truncation never erases a prior fallback disclosure.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletenessStatus {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub partials: Vec<PartialNotice>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallbacks: Vec<FallbackNotice>,
}

impl CompletenessStatus {
    pub fn complete() -> Self {
        Self::default()
    }

    pub fn is_complete(&self) -> bool {
        self.partials.is_empty() && self.fallbacks.is_empty()
    }

    pub fn is_partial(&self) -> bool {
        !self.partials.is_empty()
    }

    pub fn is_fallback(&self) -> bool {
        !self.fallbacks.is_empty()
    }

    pub fn has_partial(&self, reason: PartialReason) -> bool {
        self.partials.iter().any(|p| p.reason == reason)
    }

    pub fn has_fallback(&self, kind: FallbackKind) -> bool {
        self.fallbacks.iter().any(|f| f.kind == kind)
    }

    /// Record a partial-result notice without erasing any existing fallback disclosures.
    pub fn add_partial(&mut self, reason: PartialReason, detail: Option<String>) {
        if !self
            .partials
            .iter()
            .any(|p| p.reason == reason && p.detail == detail)
        {
            self.partials.push(PartialNotice { reason, detail });
        }
    }

    /// Record a fallback disclosure without erasing any prior fallback or partial notice.
    pub fn add_fallback(&mut self, kind: FallbackKind, detail: impl Into<String>) {
        if !self.fallbacks.iter().any(|f| f.kind == kind) {
            self.fallbacks.push(FallbackNotice {
                kind,
                detail: detail.into(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::GuardDecision;
    use crate::access::triples::{Caller, Protection};
    use crate::store::{Store, StoreOptions};
    use std::collections::BTreeMap;

    #[test]
    fn valid_time_selection_rejects_reversed_or_zero_length_intervals() {
        assert!(ValidTimeSelection::Any.validate().is_ok());
        assert!(
            ValidTimeSelection::At { instant_ms: 100 }
                .validate()
                .is_ok()
        );
        assert!(
            ValidTimeSelection::Between {
                start_ms: 100,
                end_ms: 200
            }
            .validate()
            .is_ok()
        );
        let zero = ValidTimeSelection::Between {
            start_ms: 100,
            end_ms: 100,
        }
        .validate()
        .unwrap_err();
        assert!(zero.to_string().contains("temporal-selector-invalid"));
        let rev = ValidTimeSelection::Between {
            start_ms: 200,
            end_ms: 100,
        }
        .validate()
        .unwrap_err();
        assert!(rev.to_string().contains("temporal-selector-invalid"));
    }

    #[test]
    fn verdict_policy_never_silently_treats_unknown_as_outside() {
        assert!(
            TemporalVerdict::Outside.matches(VerdictPolicy::OutsideOnly {
                include_unknown: false
            })
        );
        assert!(
            !TemporalVerdict::Unknown.matches(VerdictPolicy::OutsideOnly {
                include_unknown: false
            })
        );
        assert!(
            TemporalVerdict::Unknown.matches(VerdictPolicy::OutsideOnly {
                include_unknown: true
            })
        );
        assert!(TemporalVerdict::Definite.matches(VerdictPolicy::DefiniteOnly));
        assert!(!TemporalVerdict::Possible.matches(VerdictPolicy::DefiniteOnly));
        assert!(TemporalVerdict::Possible.matches(VerdictPolicy::DefiniteOrPossible));
        assert!(TemporalVerdict::Unknown.matches(VerdictPolicy::IncludeUnknown));
    }

    #[test]
    fn bitemporal_first_available_cutoff_never_exceeds_commit_time() {
        let sel = BitemporalSelection {
            max_first_available_ms: Some(5_000),
            ..Default::default()
        };
        assert_eq!(sel.effective_first_available_cutoff(2_000), 2_000);
        assert!(sel.admits_first_available(2_000, 2_000));
        assert!(!sel.admits_first_available(2_001, 2_000));

        let tighter = BitemporalSelection {
            max_first_available_ms: Some(1_000),
            ..Default::default()
        };
        assert_eq!(tighter.effective_first_available_cutoff(2_000), 1_000);
        assert!(tighter.admits_first_available(1_000, 2_000));
        assert!(!tighter.admits_first_available(1_500, 2_000));
    }

    #[test]
    fn parse_rfc3339_ms_validates_calendar_offsets_leap_seconds_and_precision() {
        // Valid UTC, offsets, leap-year Feb 29, and exact millisecond/trailing-zero fractions.
        let base = parse_rfc3339_ms("2026-01-01T00:00:00Z").unwrap();
        assert_eq!(parse_rfc3339_ms("2026-01-01t00:00:00z"), Some(base));
        assert_eq!(parse_rfc3339_ms("2026-01-01T02:00:00+02:00"), Some(base));
        assert_eq!(parse_rfc3339_ms("2025-12-31T22:00:00-02:00"), Some(base));
        assert_eq!(parse_rfc3339_ms("2026-01-01T00:00:00.5Z"), Some(base + 500));
        assert_eq!(
            parse_rfc3339_ms("2026-01-01T00:00:00.123000Z"),
            Some(base + 123)
        );
        assert!(parse_rfc3339_ms("2024-02-29T12:00:00Z").is_some());
        assert!(parse_rfc3339_ms("2000-02-29T12:00:00Z").is_some());

        // Invalid calendar dates.
        assert_eq!(parse_rfc3339_ms("2026-02-30T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("2023-02-29T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("1900-02-29T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("2026-04-31T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("2026-00-10T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("2026-13-10T00:00:00Z"), None);

        // Leap seconds are explicitly rejected rather than rolled forward.
        assert_eq!(parse_rfc3339_ms("2016-12-31T23:59:60Z"), None);

        // Invalid offsets and URL-decoded space in place of `+` or `T`.
        assert_eq!(parse_rfc3339_ms("2026-01-01T00:00:00+24:00"), None);
        assert_eq!(parse_rfc3339_ms("2026-01-01T00:00:00+01:60"), None);
        assert_eq!(parse_rfc3339_ms("2026-01-01T00:00:00 02:00"), None);
        assert_eq!(parse_rfc3339_ms("2026-01-01 00:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("2026-01-01T00:00:00"), None);

        // Non-zero sub-millisecond precision is rejected instead of rounded.
        assert_eq!(parse_rfc3339_ms("2026-01-01T00:00:00.0001Z"), None);
        assert_eq!(parse_rfc3339_ms("2026-01-01T00:00:00.1234Z"), None);
        assert_eq!(parse_rfc3339_ms("2026-01-01T00:00:00.Z"), None);
    }

    #[test]
    fn active_grants_enforces_operation_kind_target_identity_and_epoch_fence() {
        let ds_a = Uuid::new_v4();
        let br_a = Uuid::new_v4();
        let ds_b = Uuid::new_v4();

        // Read-only grants over all readable graphs never expose write access.
        let ro = ActiveGrants::read_only(
            Some("user:reader".into()),
            Arc::new(GraphAccess::all()),
            None,
            None,
        )
        .bound_to(ds_a, br_a);
        assert_eq!(ro.operation, GrantOperation::ReadOnly);
        assert_eq!(ro.access.write, Graphs::none());
        assert!(!ro.access.writable_iri("http://ex/g"));
        assert!(matches!(
            ro.check_write_operation(),
            Err(Error::NotPermitted(_))
        ));
        assert!(ro.check_target(ds_a, br_a).is_ok());
        assert!(matches!(
            ro.check_target(ds_b, br_a),
            Err(Error::NotPermitted(_))
        ));

        // Epoch drift detection.
        let registry = AuthorityRegistry::default();
        let grants = ActiveGrants::read_write(
            Some("user:alice".into()),
            Arc::new(GraphAccess::all()),
            Some(registry.generation()),
            Some(1 << 20),
        );
        assert!(grants.requires_authority_fence());
        assert_eq!(grants.verify_epoch(&registry).unwrap(), Some(0));
        let hold = grants.begin_authorized_hold(&registry).unwrap().unwrap();
        assert_eq!(hold.generation(), 0);
        drop(hold);

        drop(registry.begin_update());
        assert!(matches!(
            grants.verify_epoch(&registry),
            Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged
        ));
        assert!(matches!(
            grants.begin_authorized_hold(&registry),
            Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged
        ));

        let odd = ActiveGrants::read_write(None, Arc::new(GraphAccess::all()), Some(1), None);
        assert!(matches!(
            odd.verify_epoch(&registry),
            Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged
        ));
    }

    #[test]
    fn active_grants_controlled_preparation_never_falls_back_for_unsupported_guard() {
        struct Uncontrolled;
        impl GuardDecision for Uncontrolled {
            fn exempt(&self, _snap: &Arc<Snapshot>) -> Vec<String> {
                vec!["urn:x-guarded:a".into()]
            }
        }
        let store = Store::in_memory(StoreOptions::default());
        let access = Arc::new(GraphAccess::graphs(
            Graphs::All.guarded_by(
                "urn:x-guarded:*",
                super::super::Decider(Arc::new(Uncontrolled)),
            ),
            Graphs::none(),
        ));
        let grants = ActiveGrants::read_only(None, access, None, Some(1 << 20));
        let prep = Preparation::new(crate::task::Control::none(), 1 << 20).unwrap();
        let err = match grants.prepare_controlled(&store.snapshot(), &prep) {
            Ok(_) => panic!("uncontrolled guard provider must fail closed"),
            Err(e) => e,
        };
        assert!(matches!(err, Error::Unsupported(_)));
    }

    #[test]
    fn compose_graph_access_preserves_narrower_graphs_and_triple_protections() {
        let prot_a = Arc::new(Protection {
            name: "secret".into(),
            predicates: Some(vec!["http://ex/secret".into()]),
            classes: None,
            subclasses: false,
            graphs: None,
            pattern: None,
            prefixes: BTreeMap::new(),
            hide_inferences: true,
        });
        let restricted = GraphAccess::with_triples(
            Graphs::Only(GraphRule::new(["http://ex/a/*"], &[])),
            Graphs::Only(GraphRule::new(["http://ex/a/1"], &[])),
            TripleRules {
                rules: vec![Rule {
                    protection: prot_a.clone(),
                    read: Graphs::none(),
                    write: Graphs::none(),
                }],
                caller: Caller {
                    user: Some("alice".into()),
                    roles: vec![],
                    groups: vec![],
                },
                limits: Limits::default(),
            },
        );
        let broad = GraphAccess::all();
        let composed = compose_graph_access(&restricted, &broad).unwrap();
        assert!(composed.readable(Some(&oxrdf::Term::NamedNode(
            oxrdf::NamedNode::new_unchecked("http://ex/a/1")
        ))));
        assert!(!composed.readable(Some(&oxrdf::Term::NamedNode(
            oxrdf::NamedNode::new_unchecked("http://ex/b/1")
        ))));
        assert!(composed.writable_iri("http://ex/a/1"));
        assert!(!composed.writable_iri("http://ex/a/2"));
        assert!(composed.triples.is_some());

        // Different callers fail closed.
        let other_caller = GraphAccess::with_triples(
            Graphs::All,
            Graphs::All,
            TripleRules {
                rules: vec![Rule {
                    protection: prot_a,
                    read: Graphs::none(),
                    write: Graphs::none(),
                }],
                caller: Caller {
                    user: Some("bob".into()),
                    roles: vec![],
                    groups: vec![],
                },
                limits: Limits::default(),
            },
        );
        assert!(matches!(
            compose_graph_access(&restricted, &other_caller),
            Err(Error::Unsupported(_))
        ));

        // Duplicate protections on the right (and left) must intersect every lift set
        // rather than discarding later rules sharing the same protection.
        let g1 = oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked("http://ex/g1"));
        let g2 = oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked("http://ex/g2"));
        let g3 = oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked("http://ex/g3"));
        let shared_prot = Arc::new(Protection {
            name: "secret-p".into(),
            predicates: Some(vec!["http://ex/secret".into()]),
            classes: None,
            subclasses: false,
            graphs: None,
            pattern: None,
            prefixes: std::collections::BTreeMap::new(),
            hide_inferences: false,
        });
        let caller = Caller {
            user: Some("alice".into()),
            roles: vec![],
            groups: vec![],
        };
        let left_dup = GraphAccess::with_triples(
            Graphs::All,
            Graphs::All,
            TripleRules {
                rules: vec![Rule {
                    protection: shared_prot.clone(),
                    read: Graphs::Only(GraphRule::new(["http://ex/g1", "http://ex/g2"], &[])),
                    write: Graphs::Only(GraphRule::new(["http://ex/g1", "http://ex/g2"], &[])),
                }],
                caller: caller.clone(),
                limits: Limits::default(),
            },
        );
        let right_dup = GraphAccess::with_triples(
            Graphs::All,
            Graphs::All,
            TripleRules {
                rules: vec![
                    // First right rule lifts g1 and g2.
                    Rule {
                        protection: shared_prot.clone(),
                        read: Graphs::Only(GraphRule::new(["http://ex/g1", "http://ex/g2"], &[])),
                        write: Graphs::Only(GraphRule::new(["http://ex/g1", "http://ex/g2"], &[])),
                    },
                    // Second right rule with the same protection lifts only g2 (denying g1).
                    Rule {
                        protection: shared_prot.clone(),
                        read: Graphs::Only(GraphRule::new(["http://ex/g2", "http://ex/g3"], &[])),
                        write: Graphs::Only(GraphRule::new(["http://ex/g2", "http://ex/g3"], &[])),
                    },
                ],
                caller,
                limits: Limits::default(),
            },
        );
        let composed_dup = compose_graph_access(&left_dup, &right_dup).unwrap();
        let rules = composed_dup.triples.as_ref().expect("triple rules kept");
        assert!(
            rules.hides_quad("http://ex/secret", Some(&g1)),
            "g1 must remain hidden because right's second duplicate rule does not lift it"
        );
        assert!(
            !rules.hides_quad("http://ex/secret", Some(&g2)),
            "g2 is lifted by every rule on both sides"
        );
        assert!(
            rules.hides_quad("http://ex/secret", Some(&g3)),
            "g3 is not lifted by the left rule"
        );
        // Check write enforcement directly through WriteCheck.
        let store = Store::in_memory(crate::store::StoreOptions::default());
        let snap = store.snapshot();
        let mut guard = crate::access::triples::WriteCheck::new(rules, snap)
            .unwrap()
            .expect("write check");
        let undef = [
            crate::id::Id::UNDEF,
            crate::id::Id::UNDEF,
            crate::id::Id::UNDEF,
            crate::id::Id::UNDEF,
        ];
        assert!(
            matches!(
                guard.check(undef, "http://ex/secret", Some(&g1)),
                Err(Error::NotPermitted(_))
            ),
            "write in g1 must be denied by composed duplicate right rules"
        );
        assert!(
            guard.check(undef, "http://ex/secret", Some(&g2)).is_ok(),
            "write in g2 must be allowed because every rule lifts g2"
        );
        assert!(
            matches!(
                guard.check(undef, "http://ex/secret", Some(&g3)),
                Err(Error::NotPermitted(_))
            ),
            "write in g3 must be denied because left does not lift g3"
        );
    }

    #[test]
    fn completeness_status_retains_both_fallbacks_and_partials() {
        let mut status = CompletenessStatus::complete();
        assert!(status.is_complete());
        status.add_fallback(
            FallbackKind::UnactivatedEvidenceProfile,
            "unactivated store",
        );
        status.add_fallback(
            FallbackKind::LegacyReviewedOnlyHideInferred,
            "legacy reviewedOnly",
        );
        status.add_partial(
            PartialReason::MembersTruncated,
            Some("cluster cap reached".into()),
        );
        assert!(!status.is_complete());
        assert!(status.is_fallback());
        assert!(status.is_partial());
        assert!(status.has_fallback(FallbackKind::UnactivatedEvidenceProfile));
        assert!(status.has_fallback(FallbackKind::LegacyReviewedOnlyHideInferred));
        assert!(status.has_partial(PartialReason::MembersTruncated));
        assert_eq!(status.fallbacks.len(), 2);
        assert_eq!(status.partials.len(), 1);
    }

    #[test]
    fn narrow_graphs_intersects_exact_and_subsumed_patterns_and_refuses_disjoint_wildcards() {
        let broad = Graphs::Only(GraphRule::new(["http://ex/*", "default"], &[]));
        let sub = Graphs::Only(GraphRule::new(["http://ex/a/*", "http://other/1"], &[]));
        let narrowed = intersect_graphs(&broad, &sub).unwrap();
        assert!(narrowed.allows_iri("http://ex/a/1"));
        assert!(!narrowed.allows_iri("http://ex/b/1"));
        assert!(!narrowed.allows_iri("http://other/1"));
        assert!(!narrowed.default_graph());

        let left = Graphs::Only(GraphRule::new(["http://ex/*"], &[]));
        let right = Graphs::Only(GraphRule::new(["*/public"], &[]));
        assert!(matches!(
            intersect_graphs(&left, &right),
            Err(Error::Unsupported(_))
        ));
    }

    fn dt(s: &str) -> Literal {
        Literal::new_typed_literal(s, xsd::DATE_TIME)
    }

    fn ms(s: &str) -> i64 {
        parse_rfc3339_ms(s).expect("rfc3339")
    }

    fn normalized() -> crate::evidence::NormalizationInput {
        crate::evidence::NormalizationInput {
            status: NormalizationStatus::Normalized,
            method: oxrdf::NamedNode::new_unchecked("https://example.org/norm"),
            method_version: "1".into(),
            calendar: oxrdf::NamedNode::new_unchecked(VT_GREGORIAN),
            timezone_policy: None,
            tzdb_version: None,
            fold_choice: None,
        }
    }

    fn known(earliest: &str, latest: &str) -> BoundaryInput {
        BoundaryInput::Known {
            earliest: dt(earliest),
            latest: dt(latest),
            precision: oxrdf::NamedNode::new_unchecked("urn:x-sparkles:valid-time:Second"),
            source_value: earliest.into(),
        }
    }

    #[test]
    fn evaluate_validity_enforces_c27_a1_through_a6() {
        let exact = ValidityInput {
            start: known("2026-01-01T02:00:00+02:00", "2026-01-01T02:00:00+02:00"),
            end: known("2026-02-01T00:00:00Z", "2026-02-01T00:00:00Z"),
            normalization: normalized(),
        };
        assert_eq!(
            evaluate_validity(Some(&exact), &ValidTimeSelection::Any).unwrap(),
            None
        );
        assert_eq!(
            evaluate_validity(
                Some(&exact),
                &ValidTimeSelection::At {
                    instant_ms: ms("2026-01-01T00:00:00Z")
                }
            )
            .unwrap(),
            Some(TemporalVerdict::Definite)
        );
        assert_eq!(
            evaluate_validity(
                Some(&exact),
                &ValidTimeSelection::At {
                    instant_ms: ms("2026-02-01T00:00:00Z")
                }
            )
            .unwrap(),
            Some(TemporalVerdict::Outside)
        );
        assert_eq!(
            evaluate_validity(
                Some(&exact),
                &ValidTimeSelection::Between {
                    start_ms: ms("2026-02-01T00:00:00Z"),
                    end_ms: ms("2026-03-01T00:00:00Z")
                }
            )
            .unwrap(),
            Some(TemporalVerdict::Outside)
        );

        let uncertain = ValidityInput {
            start: known("2026-01-01T00:00:00Z", "2026-01-10T00:00:00Z"),
            end: known("2026-02-01T00:00:00Z", "2026-02-10T00:00:00Z"),
            normalization: normalized(),
        };
        assert_eq!(
            evaluate_validity(
                Some(&uncertain),
                &ValidTimeSelection::At {
                    instant_ms: ms("2026-01-05T00:00:00Z")
                }
            )
            .unwrap(),
            Some(TemporalVerdict::Possible)
        );
        assert_eq!(
            evaluate_validity(
                Some(&uncertain),
                &ValidTimeSelection::At {
                    instant_ms: ms("2026-01-15T00:00:00Z")
                }
            )
            .unwrap(),
            Some(TemporalVerdict::Definite)
        );
        assert_eq!(
            evaluate_validity(
                Some(&uncertain),
                &ValidTimeSelection::At {
                    instant_ms: ms("2025-12-31T23:59:59Z")
                }
            )
            .unwrap(),
            Some(TemporalVerdict::Outside)
        );

        let unknown_end = ValidityInput {
            start: known("2026-01-01T00:00:00Z", "2026-01-01T00:00:00Z"),
            end: BoundaryInput::Unknown { source_value: None },
            normalization: normalized(),
        };
        assert_eq!(
            evaluate_validity(
                Some(&unknown_end),
                &ValidTimeSelection::At {
                    instant_ms: ms("2025-12-31T00:00:00Z")
                }
            )
            .unwrap(),
            Some(TemporalVerdict::Outside)
        );
        assert_eq!(
            evaluate_validity(
                Some(&unknown_end),
                &ValidTimeSelection::At {
                    instant_ms: ms("2026-01-15T00:00:00Z")
                }
            )
            .unwrap(),
            Some(TemporalVerdict::Unknown)
        );

        let unbounded_start = ValidityInput {
            start: BoundaryInput::Unbounded { source_value: None },
            end: known("2026-02-01T00:00:00Z", "2026-02-01T00:00:00Z"),
            normalization: normalized(),
        };
        assert_eq!(
            evaluate_validity(
                Some(&unbounded_start),
                &ValidTimeSelection::At {
                    instant_ms: ms("2020-01-01T00:00:00Z")
                }
            )
            .unwrap(),
            Some(TemporalVerdict::Definite)
        );

        let mut unsupported_cal = exact.clone();
        unsupported_cal.normalization.status = NormalizationStatus::UnsupportedCalendar;
        assert_eq!(
            evaluate_validity(
                Some(&unsupported_cal),
                &ValidTimeSelection::At {
                    instant_ms: ms("2026-01-15T00:00:00Z")
                }
            )
            .unwrap(),
            Some(TemporalVerdict::Unknown)
        );
        assert_eq!(
            evaluate_validity(
                None,
                &ValidTimeSelection::At {
                    instant_ms: ms("2026-01-15T00:00:00Z")
                }
            )
            .unwrap(),
            Some(TemporalVerdict::Unknown)
        );
    }
}
