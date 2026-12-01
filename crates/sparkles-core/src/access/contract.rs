//! Unified authorized, commit-pinned read/write contract primitives
//! (specs C25 §3/§5/§7, C27 §3/§4/§6, C29).
//!
//! This module holds the engine-level types shared across core access, evidence, and
//! server authorization layers:
//!
//! - [`StatePin`] and [`PinnedCoordinates`]: immutable dataset, branch, and commit
//!   coordinates that prevent cross-branch or cross-dataset numeric commit aliasing.
//! - [`ActiveGrants`]: current caller grants, revocation-registry epoch, bounded view
//!   preparation helper, and sound grant narrowing.
//! - [`ValidTimeSelection`], [`VerdictPolicy`], [`TemporalVerdict`], and
//!   [`BitemporalSelection`]: explicit dual-axis valid-time and server-assigned
//!   first-availability bounds.
//! - [`CompletenessStatus`], [`PartialReason`], and [`FallbackKind`]: explicit
//!   disclosure of bounded truncation or degraded modes without permitting forbidden
//!   fallbacks.

use super::authority::{AuthorityHold, AuthorityRegistry};
use super::{GraphAccess, GraphRule, Graphs, Preparation, PreparedView, glob};
use crate::error::{Error, Result};
use crate::evidence::{BoundaryInput, NormalizationStatus, ValidityInput};
use crate::history::At;
use crate::managed::{ManagedError, ManagedErrorKind};
use crate::store::{BoundEvidenceView, Snapshot};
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
    /// branch).
    pub commit_time_ms: i64,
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
            commit_time_ms: commit.timestamp_ms,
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
    /// Stable even generation observed on [`AuthorityRegistry`] before authenticating
    /// the request, when authority fencing is active.
    pub access_epoch: Option<u64>,
    /// Optional per-request C29 view preparation memory cap in bytes.
    pub preparation_memory_bytes: Option<u64>,
}

impl ActiveGrants {
    /// Unrestricted access (for embedded callers or servers without auth).
    pub fn unrestricted() -> Self {
        Self {
            principal: None,
            access: Arc::new(GraphAccess::all()),
            access_epoch: None,
            preparation_memory_bytes: None,
        }
    }

    pub fn new(
        principal: Option<String>,
        access: Arc<GraphAccess>,
        access_epoch: Option<u64>,
        preparation_memory_bytes: Option<u64>,
    ) -> Self {
        Self {
            principal,
            access,
            access_epoch,
            preparation_memory_bytes,
        }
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
    /// Preserves all exclusions, protected graphs, snapshot guards, and triple
    /// protections from the original grants. Refuses to approximate disjoint wildcard
    /// pattern intersections.
    pub fn narrow_graphs(&self, read_limit: &Graphs, write_limit: &Graphs) -> Result<Self> {
        let read = intersect_graphs(&self.access.read, read_limit)?;
        let write = intersect_graphs(&self.access.write, write_limit)?;
        Ok(Self {
            principal: self.principal.clone(),
            access: Arc::new(GraphAccess {
                read,
                write,
                triples: self.access.triples.clone(),
            }),
            access_epoch: self.access_epoch,
            preparation_memory_bytes: self.preparation_memory_bytes,
        })
    }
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

/// Parse an RFC 3339 timestamp with an explicit offset into Unix milliseconds.
pub fn parse_rfc3339_ms(s: &str) -> Option<i64> {
    crate::commit::parse_rfc3339_offset(s)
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
    // Known opposite boundary can still prove Outside even when the other is Unknown.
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
    // Known opposite boundary can still prove Outside even when the other is Unknown.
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

/// Explicit completeness status carried on every unified read/write contract response.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "status")]
pub enum CompletenessStatus {
    #[default]
    Complete,
    Partial {
        reason: PartialReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    Fallback {
        kind: FallbackKind,
        detail: String,
    },
}

impl CompletenessStatus {
    pub fn is_complete(&self) -> bool {
        matches!(self, Self::Complete)
    }

    pub fn is_partial(&self) -> bool {
        matches!(self, Self::Partial { .. })
    }

    pub fn is_fallback(&self) -> bool {
        matches!(self, Self::Fallback { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::GuardDecision;
    use crate::store::{Store, StoreOptions};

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
    fn active_grants_epoch_and_hold_detect_authority_drift() {
        let registry = AuthorityRegistry::default();
        let grants = ActiveGrants::new(
            Some("user:alice".into()),
            Arc::new(GraphAccess::all()),
            Some(registry.generation()),
            Some(1 << 20),
        );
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

        let odd = ActiveGrants::new(None, Arc::new(GraphAccess::all()), Some(1), None);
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
        let grants = ActiveGrants::new(None, access, None, Some(1 << 20));
        let prep = Preparation::new(crate::task::Control::none(), 1 << 20).unwrap();
        let err = match grants.prepare_controlled(&store.snapshot(), &prep) {
            Ok(_) => panic!("uncontrolled guard provider must fail closed"),
            Err(e) => e,
        };
        assert!(matches!(err, Error::Unsupported(_)));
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
        crate::commit::parse_rfc3339_offset(s).expect("rfc3339")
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
        // Exact interval with offset equivalence (A1, A3):
        // [2026-01-01T00:00:00Z, 2026-02-01T00:00:00Z)
        let exact = ValidityInput {
            start: known("2026-01-01T02:00:00+02:00", "2026-01-01T02:00:00+02:00"),
            end: known("2026-02-01T00:00:00Z", "2026-02-01T00:00:00Z"),
            normalization: normalized(),
        };
        assert_eq!(
            evaluate_validity(Some(&exact), &ValidTimeSelection::Any).unwrap(),
            None
        );
        // Start is inclusive, end is exclusive (A1).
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
        // Adjacent intervals do not overlap (A1).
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

        // Uncertain bounds produce Possible vs Definite (A2).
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

        // Unknown opposite boundary proves Outside before start, otherwise Unknown (A2).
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

        // Unbounded start is negative infinity and differs from Unknown (A2).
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

        // Non-normalized or missing validity yields Unknown (A6).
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
