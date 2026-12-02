//! Unified retained-position and replay cursor/token contract.
//!
//! History (`F06`, item `52`), broker/CDC/outbox delivery (`C01`/`C26`/`F13`, items
//! `467` and `339`) and replication/patch logs (`F10`, item `74`) all resume over the
//! same dataset commit stream and optional control keyspace. This module defines the
//! shared versioned coordinate, opaque token, retention window, fail-closed validation
//! rules, and idempotent resume classifier.

use crate::error::{Error, Result};
use crate::history::HistoryGone;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// Current wire and storage format version of [`ReplayCursor`].
pub const REPLAY_CURSOR_FORMAT: u32 = 1;

/// Version prefix prepended to an encoded [`ReplayToken`].
pub const REPLAY_TOKEN_PREFIX: &str = "v1.";

/// Maximum accepted encoded length of a [`ReplayToken`], in UTF-8 bytes.
pub const MAX_REPLAY_TOKEN_BYTES: usize = 4096;

/// Maximum accepted length of a replay fence label, in UTF-8 bytes.
pub const MAX_FENCE_LABEL_BYTES: usize = 128;

/// Maximum live replay fences permitted on one store at once.
pub const MAX_REPLAY_FENCES: usize = 1024;

/// Which consumer domain owns a [`ReplayCursor`] or retention fence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReplayDomain {
    /// Point-in-time history, change feeds and pin rebasing (spec F06, item 52).
    History,
    /// Outbox dispatch, CDC streaming and broker delivery (specs C01/C26/F13, items 339/467).
    ChangeDelivery,
    /// RDF Patch logs, replica commit streams and recovery catch-up (spec F10, item 74).
    Replication,
}

impl ReplayDomain {
    /// Canonical kebab-case domain identifier.
    pub fn as_str(self) -> &'static str {
        match self {
            ReplayDomain::History => "history",
            ReplayDomain::ChangeDelivery => "change-delivery",
            ReplayDomain::Replication => "replication",
        }
    }
}

impl fmt::Display for ReplayDomain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Stream identity and epoch fence for a [`RetainedPosition`].
///
/// Any change in dataset family, branch, durable lineage (such as replica promotion or
/// re-identification on restore), or required control/boot epoch invalidates older
/// cursors rather than allowing silent continuation against a different history.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PositionEpoch {
    /// Logical dataset family UUID (`Store::owner_dataset_id`).
    pub dataset_id: uuid::Uuid,
    /// Specific branch store UUID (`Store::branch_id`, equal to `dataset_id` on `main`).
    pub branch_id: uuid::Uuid,
    /// Durable lineage UUID (`branch_id` until F10 promotion lineages rotate it).
    pub lineage_id: uuid::Uuid,
    /// Optional monotonic boot/control epoch fence (C26 restart fencing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_epoch: Option<u64>,
}

impl PositionEpoch {
    /// Construct an epoch for a dataset family and branch using `branch_id` as the
    /// initial lineage.
    pub fn new(dataset_id: uuid::Uuid, branch_id: uuid::Uuid) -> Self {
        Self {
            dataset_id,
            branch_id,
            lineage_id: branch_id,
            control_epoch: None,
        }
    }

    /// Attach an explicit durable lineage identity.
    pub fn with_lineage(mut self, lineage_id: uuid::Uuid) -> Self {
        self.lineage_id = lineage_id;
        self
    }

    /// Attach a control/boot epoch fence.
    pub fn with_control_epoch(mut self, control_epoch: u64) -> Self {
        self.control_epoch = Some(control_epoch);
        self
    }

    /// Explicitly rebase this epoch onto a new (or cleared) `control_epoch`, such as
    /// after an authorized operator restart or checkpoint re-fencing.
    pub fn with_rebased_control_epoch(mut self, control_epoch: Option<u64>) -> Self {
        self.control_epoch = control_epoch;
        self
    }

    /// Verify that all identity UUIDs are non-nil.
    pub fn validate(&self) -> Result<()> {
        if self.dataset_id.is_nil() || self.branch_id.is_nil() || self.lineage_id.is_nil() {
            return Err(Error::invalid(
                "replay position epoch must not contain nil UUIDs",
            ));
        }
        Ok(())
    }

    /// Whether `self` and `other` identify the same dataset, branch and lineage.
    pub fn same_stream(&self, other: &Self) -> bool {
        self.dataset_id == other.dataset_id
            && self.branch_id == other.branch_id
            && self.lineage_id == other.lineage_id
    }
}

/// Exact coordinate of a retained published state or stream event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RetainedPosition {
    pub epoch: PositionEpoch,
    /// Gap-free business commit sequence (`CommitInfo::seq`).
    pub commit_seq: u64,
    /// Optional monotonic control keyspace frame sequence (`ControlState::seq`).
    /// When captured from a published store, `control_state.follows <= commit_seq`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_seq: Option<u64>,
    /// Advisory index generation number (`gen-NNNN`; `None` in memory). Never treated as
    /// a hard equality fence across compactions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u32>,
    /// Intra-commit or intra-frame event ordinal (0 at commit boundaries).
    #[serde(default)]
    pub event_ordinal: u64,
}

impl RetainedPosition {
    /// Construct a commit-boundary position with no control sequence or sub-ordinal.
    pub fn at_commit(epoch: PositionEpoch, commit_seq: u64) -> Self {
        Self {
            epoch,
            commit_seq,
            control_seq: None,
            generation: None,
            event_ordinal: 0,
        }
    }

    /// Attach a control keyspace sequence number.
    pub fn with_control_seq(mut self, control_seq: u64) -> Self {
        self.control_seq = Some(control_seq);
        self
    }

    /// Attach an advisory generation number.
    pub fn with_generation(mut self, generation: u32) -> Self {
        self.generation = Some(generation);
        self
    }

    /// Attach an intra-commit or intra-frame event ordinal.
    pub fn with_event_ordinal(mut self, event_ordinal: u64) -> Self {
        self.event_ordinal = event_ordinal;
        self
    }

    /// Explicitly rebase this position onto a new (or cleared) `control_epoch`.
    pub fn rebase_control_epoch(mut self, control_epoch: Option<u64>) -> Self {
        self.epoch = self.epoch.with_rebased_control_epoch(control_epoch);
        self
    }

    /// Verify structural validity of the position's epoch.
    pub fn validate(&self) -> Result<()> {
        self.epoch.validate()
    }

    /// Whether `self` and `other` belong to the same dataset, branch and lineage.
    pub fn same_stream(&self, other: &Self) -> bool {
        self.epoch.same_stream(&other.epoch)
    }

    /// Whether `self` and `other` identify the exact same logical coordinate and control
    /// epoch fence, ignoring advisory `generation` differences across compactions.
    pub fn same_coordinate(&self, other: &Self) -> bool {
        self.epoch == other.epoch
            && self.commit_seq == other.commit_seq
            && self.control_seq == other.control_seq
            && self.event_ordinal == other.event_ordinal
    }

    /// Verify that `next` is a valid non-regressing advance from `self` on the same
    /// stream and identical control epoch fence. Changing or stripping `control_epoch`
    /// requires an explicit rebase via [`Self::rebase_control_epoch`].
    pub fn check_monotonic_advance(&self, next: &Self) -> Result<()> {
        if !self.same_stream(next) {
            return Err(Error::Conflict(
                "lineage-mismatch: cannot advance replay position across dataset, branch or lineage"
                    .into(),
            ));
        }
        if self.epoch.control_epoch != next.epoch.control_epoch {
            return Err(Error::Conflict(format!(
                "epoch-mismatch: control epoch {:?} cannot silently transition to {:?}",
                self.epoch.control_epoch, next.epoch.control_epoch
            )));
        }
        if next.commit_seq < self.commit_seq {
            return Err(Error::Conflict(format!(
                "replay position regressed from commit {} to {}",
                self.commit_seq, next.commit_seq
            )));
        }
        match (self.control_seq, next.control_seq) {
            (Some(a), Some(b)) if b < a => {
                return Err(Error::Conflict(format!(
                    "replay position regressed from control frame {a} to {b}"
                )));
            }
            (Some(_), None) => {
                return Err(Error::Conflict(
                    "replay position cannot drop control sequence tracking once bound".into(),
                ));
            }
            _ => {}
        }
        if next.commit_seq == self.commit_seq
            && next.control_seq == self.control_seq
            && next.event_ordinal < self.event_ordinal
        {
            return Err(Error::Conflict(format!(
                "replay position regressed from event ordinal {} to {}",
                self.event_ordinal, next.event_ordinal
            )));
        }
        Ok(())
    }
}

/// Versioned replay cursor shared by history feeds, outbox/CDC consumers and replicas.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReplayCursor {
    pub format: u32,
    pub domain: ReplayDomain,
    pub position: RetainedPosition,
    /// Optional `sha256:<64-hex>` binding consumer filter/scope (such as graph access,
    /// topic/stream key or patch-log selector).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_digest: Option<String>,
    /// Optional active retention fence UUID protecting history at or below `position`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fence_id: Option<uuid::Uuid>,
}

impl ReplayCursor {
    /// Create a cursor at `position` for `domain` using the current format version.
    pub fn new(domain: ReplayDomain, position: RetainedPosition) -> Self {
        Self {
            format: REPLAY_CURSOR_FORMAT,
            domain,
            position,
            resume_digest: None,
            fence_id: None,
        }
    }

    /// Bind an explicit `sha256:...` scope digest to this cursor.
    pub fn with_resume_digest(mut self, digest: impl Into<String>) -> Self {
        self.resume_digest = Some(digest.into());
        self
    }

    /// Associate a retention fence identifier with this cursor.
    pub fn with_fence(mut self, fence_id: uuid::Uuid) -> Self {
        self.fence_id = Some(fence_id);
        self
    }

    /// Validate version, epoch UUIDs, scope digest shape and fence identifier.
    pub fn validate(&self) -> Result<()> {
        if self.format != REPLAY_CURSOR_FORMAT {
            return Err(Error::Unsupported(format!(
                "replay cursor format {}; Sparkles {} reads format {REPLAY_CURSOR_FORMAT}",
                self.format,
                crate::formats::SPARKLES_VERSION
            )));
        }
        self.position.validate()?;
        if let Some(digest) = &self.resume_digest
            && !is_valid_sha256_digest(digest)
        {
            return Err(Error::invalid(format!(
                "invalid replay cursor resumeDigest {digest:?}: expected sha256:<64 lowercase hex>"
            )));
        }
        if let Some(fence_id) = self.fence_id
            && fence_id.is_nil()
        {
            return Err(Error::invalid(
                "replay cursor fenceId must not be a nil UUID",
            ));
        }
        Ok(())
    }

    /// Advance this cursor monotonically to `next_position`, preserving domain, scope
    /// digest and fence binding.
    pub fn advance_to(&self, next_position: RetainedPosition) -> Result<Self> {
        self.position.check_monotonic_advance(&next_position)?;
        let next = Self {
            format: self.format,
            domain: self.domain,
            position: next_position,
            resume_digest: self.resume_digest.clone(),
            fence_id: self.fence_id,
        };
        next.validate()?;
        Ok(next)
    }

    /// Explicitly rebase this cursor onto a new (or cleared) `control_epoch`, preserving
    /// coordinate, domain, scope digest and fence binding.
    pub fn rebase_control_epoch(&self, control_epoch: Option<u64>) -> Result<Self> {
        let next = Self {
            format: self.format,
            domain: self.domain,
            position: self.position.rebase_control_epoch(control_epoch),
            resume_digest: self.resume_digest.clone(),
            fence_id: self.fence_id,
        };
        next.validate()?;
        Ok(next)
    }

    /// Encode this cursor as a deterministic, version-prefixed [`ReplayToken`].
    pub fn encode_token(&self) -> Result<ReplayToken> {
        use base64::Engine as _;
        self.validate()?;
        let value = serde_json::to_value(self)
            .map_err(|e| Error::invalid(format!("replay cursor does not serialize: {e}")))?;
        let canonical = crate::jobs::canonical_json(&value);
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&canonical);
        let token = format!("{REPLAY_TOKEN_PREFIX}{encoded}");
        if token.len() > MAX_REPLAY_TOKEN_BYTES {
            return Err(Error::invalid(format!(
                "replay token exceeds {MAX_REPLAY_TOKEN_BYTES} bytes"
            )));
        }
        Ok(ReplayToken(token))
    }

    /// Decode a [`ReplayToken`] string, refusing unknown canonical versions with
    /// [`Error::Unsupported`] and malformed, non-canonical-prefix, duplicate-key, or
    /// unknown-field payloads with [`Error::Invalid`].
    ///
    /// Encoding always emits canonical sorted compact JSON, while decoding accepts any
    /// valid UTF-8 JSON object with unique keys at every nesting level and a canonical
    /// `v<digits>.` prefix (no leading zeros or sign characters).
    pub fn decode_token(token: &str) -> Result<Self> {
        use base64::Engine as _;
        if token.is_empty() || token.len() > MAX_REPLAY_TOKEN_BYTES {
            return Err(Error::invalid(format!(
                "replay token must be 1 to {MAX_REPLAY_TOKEN_BYTES} bytes"
            )));
        }
        let Some((prefix, payload)) = token.split_once('.') else {
            return Err(Error::invalid(
                "invalid replay token: expected <version>.<payload>",
            ));
        };
        let Some(ver_str) = prefix.strip_prefix('v') else {
            return Err(Error::invalid(format!(
                "invalid replay token prefix {prefix:?}: expected v<version>"
            )));
        };
        if ver_str.is_empty()
            || !ver_str.bytes().all(|b| b.is_ascii_digit())
            || (ver_str.len() > 1 && ver_str.starts_with('0'))
        {
            return Err(Error::invalid(format!(
                "invalid replay token version {prefix:?}"
            )));
        }
        let prefix_version: u32 = ver_str
            .parse()
            .map_err(|_| Error::invalid(format!("invalid replay token version {prefix:?}")))?;
        if prefix_version != REPLAY_CURSOR_FORMAT {
            return Err(Error::Unsupported(format!(
                "replay token version v{prefix_version}; Sparkles {} reads {REPLAY_TOKEN_PREFIX}",
                crate::formats::SPARKLES_VERSION
            )));
        }
        if payload.is_empty() {
            return Err(Error::invalid("invalid replay token: empty payload"));
        }
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload)
            .map_err(|e| Error::invalid(format!("invalid replay token base64: {e}")))?;
        let value = crate::jobs::parse_strict_json(&bytes)
            .map_err(|e| Error::invalid(format!("invalid replay token JSON: {e}")))?;
        let Some(obj) = value.as_object() else {
            return Err(Error::invalid("invalid replay token: expected JSON object"));
        };
        match obj.get("format").and_then(serde_json::Value::as_u64) {
            Some(fmt) if fmt == u64::from(REPLAY_CURSOR_FORMAT) => {}
            Some(fmt) if fmt <= u64::from(u32::MAX) => {
                return Err(Error::Unsupported(format!(
                    "replay cursor format {fmt}; Sparkles {} reads format {REPLAY_CURSOR_FORMAT}",
                    crate::formats::SPARKLES_VERSION
                )));
            }
            Some(fmt) => {
                return Err(Error::invalid(format!(
                    "invalid replay token format version {fmt}"
                )));
            }
            None => {
                return Err(Error::invalid(
                    "invalid replay token: missing integer format version",
                ));
            }
        }
        let cursor: ReplayCursor = serde_json::from_value(value)
            .map_err(|e| Error::invalid(format!("invalid replay cursor payload: {e}")))?;
        cursor.validate()?;
        Ok(cursor)
    }
}

/// Opaque, versioned, URL-safe token encoding of a [`ReplayCursor`].
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ReplayToken(String);

impl ReplayToken {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_inner(self) -> String {
        self.0
    }

    /// Decode and validate the underlying [`ReplayCursor`].
    pub fn decode(&self) -> Result<ReplayCursor> {
        ReplayCursor::decode_token(&self.0)
    }
}

impl fmt::Display for ReplayToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for ReplayToken {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        let cursor = ReplayCursor::decode_token(s)?;
        cursor.encode_token()
    }
}

/// Why a commit range in the change log cannot supply exact per-quad deltas.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GapKind {
    /// Commits precede the oldest retained change-log segment.
    BeforeLog,
    /// Commits were not recorded (log disabled or crash gap before flush).
    Gap,
    /// Bulk commit recorded with counts only (no individual quad delta).
    Summary,
}

impl fmt::Display for GapKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GapKind::BeforeLog => f.write_str("before-log"),
            GapKind::Gap => f.write_str("gap"),
            GapKind::Summary => f.write_str("summary"),
        }
    }
}

/// An inclusive range of commits whose changes are missing or counts-only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayGap {
    pub from: u64,
    pub to: u64,
    pub kind: GapKind,
}

/// Summary of active replay retention fences on a store.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayFenceSummary {
    pub active_fences: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_pinned_commit: Option<u64>,
}

/// Consistent view of what a store currently retains and publishes for replay validation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetainedWindow {
    pub epoch: PositionEpoch,
    pub head_commit: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_control_seq: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_follows: Option<u64>,
    /// Inclusive `(first, last)` contiguous suffix of retained control frame sequences
    /// currently readable from `control.log` and retained generation WALs (`None` when no
    /// historical control frames are retained, e.g. after checkpointing or in memory).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_retained_range: Option<(u64, u64)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<u32>,
    /// Ascending, disjoint inclusive commit ranges reconstructable from retained
    /// generations (or in-memory history).
    pub reconstructable: Vec<(u64, u64)>,
    /// Inclusive `(first, last)` commit range currently held by the change log.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changelog_range: Option<(u64, u64)>,
    /// Unrecorded commit ranges inside the inspected change-log window, ascending by `from`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changelog_gaps: Vec<ReplayGap>,
    /// Lowest active replay fence commit currently pinning history/change-log retention.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_fence_floor: Option<u64>,
}

impl RetainedWindow {
    /// Current head coordinate represented by this window.
    pub fn head_position(&self) -> RetainedPosition {
        RetainedPosition {
            epoch: self.epoch,
            commit_seq: self.head_commit,
            control_seq: self.head_control_seq,
            generation: self.generation,
            event_ordinal: 0,
        }
    }

    /// Oldest commit currently retained by either generations or the change log.
    pub fn oldest_retained_commit(&self) -> Option<u64> {
        let gen_min = self.reconstructable.first().map(|(a, _)| *a);
        let log_min = self.changelog_range.map(|(a, _)| a);
        match (gen_min, log_min) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Evaluate whether `cursor` can safely resume against this retained window under
    /// `policy`. Never skips a pruned position, unrecorded gap, unread control interval,
    /// or nonzero intra-commit ordinal.
    pub fn evaluate(
        &self,
        cursor: &ReplayCursor,
        policy: &ReplayPolicy,
    ) -> std::result::Result<ResumeDecision, ReplayRefusal> {
        if let Some(expected) = policy.expected_domain
            && cursor.domain != expected
        {
            return Err(ReplayRefusal::DomainMismatch {
                expected,
                got: cursor.domain,
            });
        }
        if cursor.position.epoch.dataset_id != self.epoch.dataset_id {
            return Err(ReplayRefusal::DatasetMismatch {
                expected: self.epoch.dataset_id,
                got: cursor.position.epoch.dataset_id,
            });
        }
        if cursor.position.epoch.branch_id != self.epoch.branch_id {
            return Err(ReplayRefusal::BranchMismatch {
                expected: self.epoch.branch_id,
                got: cursor.position.epoch.branch_id,
            });
        }
        if cursor.position.epoch.lineage_id != self.epoch.lineage_id {
            return Err(ReplayRefusal::LineageMismatch {
                expected: self.epoch.lineage_id,
                got: cursor.position.epoch.lineage_id,
            });
        }
        if policy.require_control_epoch {
            if self.epoch.control_epoch.is_none()
                || cursor.position.epoch.control_epoch != self.epoch.control_epoch
            {
                return Err(ReplayRefusal::ControlEpochMismatch {
                    expected: self.epoch.control_epoch,
                    got: cursor.position.epoch.control_epoch,
                });
            }
        } else if cursor.position.epoch.control_epoch != self.epoch.control_epoch {
            return Err(ReplayRefusal::ControlEpochMismatch {
                expected: self.epoch.control_epoch,
                got: cursor.position.epoch.control_epoch,
            });
        }
        if let Some(expected_digest) = &policy.expected_resume_digest
            && cursor.resume_digest.as_deref() != Some(expected_digest.as_str())
        {
            return Err(ReplayRefusal::ScopeDigestMismatch);
        }
        if cursor.position.event_ordinal != 0 {
            return Err(ReplayRefusal::UnsupportedEventOrdinal {
                event_ordinal: cursor.position.event_ordinal,
            });
        }
        let after = cursor.position.commit_seq;
        if after > self.head_commit {
            return Err(ReplayRefusal::AheadOfHead {
                requested_commit: after,
                head_commit: self.head_commit,
            });
        }
        if let Some(req_ctrl) = cursor.position.control_seq {
            let Some(head_ctrl) = self.head_control_seq else {
                return Err(ReplayRefusal::ControlUnavailable);
            };
            if req_ctrl > head_ctrl {
                return Err(ReplayRefusal::ControlAheadOfHead {
                    requested_control_seq: req_ctrl,
                    head_control_seq: Some(head_ctrl),
                });
            }
            if req_ctrl == head_ctrl
                && let Some(follows) = self.control_follows
                && after < follows
            {
                return Err(ReplayRefusal::ControlCoordinateMismatch {
                    commit_seq: after,
                    control_seq: req_ctrl,
                    required_commit_seq: follows,
                });
            }
        }

        if after == self.head_commit {
            if let (Some(req_ctrl), Some(head_ctrl)) =
                (cursor.position.control_seq, self.head_control_seq)
                && req_ctrl < head_ctrl
            {
                let next_ctrl = req_ctrl + 1;
                let covered = self
                    .control_retained_range
                    .is_some_and(|(first, last)| first <= next_ctrl && head_ctrl <= last);
                if !covered {
                    return Err(ReplayRefusal::ControlPruned {
                        requested_control_seq: next_ctrl,
                        oldest_retained_control_seq: self.control_retained_range.map(|(a, _)| a),
                        head_control_seq: head_ctrl,
                        head_commit: self.head_commit,
                        reconstructable: self.reconstructable.clone(),
                    });
                }
                return Ok(ResumeDecision::ReplayControl {
                    from_control_seq: next_ctrl,
                    through_control_seq: head_ctrl,
                    business_head: self.head_commit,
                });
            }
            return Ok(ResumeDecision::CaughtUp {
                position: self.head_position(),
            });
        }

        let next = after + 1;
        let gen_through = self
            .reconstructable
            .iter()
            .find(|(a, b)| *a <= after && next <= *b)
            .map(|(_, b)| (*b).min(self.head_commit));

        if policy.require_exact_state {
            return match gen_through {
                Some(through_commit) => Ok(ResumeDecision::Replay {
                    from_commit: next,
                    through_commit,
                    source: ReplaySource::RetainedGenerations,
                }),
                None => Err(ReplayRefusal::PositionPruned {
                    requested_commit: after,
                    oldest_retained: self.oldest_retained_commit(),
                    head_commit: self.head_commit,
                    reconstructable: self.reconstructable.clone(),
                }),
            };
        }

        if let Some(through_commit) = gen_through {
            return Ok(ResumeDecision::Replay {
                from_commit: next,
                through_commit,
                source: ReplaySource::RetainedGenerations,
            });
        }

        let Some((log_first, log_last)) = self.changelog_range else {
            return Err(ReplayRefusal::PositionPruned {
                requested_commit: next,
                oldest_retained: self.oldest_retained_commit(),
                head_commit: self.head_commit,
                reconstructable: self.reconstructable.clone(),
            });
        };
        if next < log_first || next > log_last {
            return Err(ReplayRefusal::PositionPruned {
                requested_commit: next,
                oldest_retained: self.oldest_retained_commit(),
                head_commit: self.head_commit,
                reconstructable: self.reconstructable.clone(),
            });
        }

        let mut through_commit = log_last.min(self.head_commit);
        // End a ChangeLog replay span right where retained generations begin covering
        // deltas (`(a, b)` with `a < b` covers commit `a + 1..=b`), so the next call
        // transitions cleanly to `ReplaySource::RetainedGenerations` instead of crossing
        // a source boundary inside a ChangeLog page.
        for &(a, b) in &self.reconstructable {
            if b > a && a >= next && a < through_commit {
                through_commit = a;
                break;
            }
        }
        for gap in &self.changelog_gaps {
            if gap.to < next || gap.from > through_commit {
                continue;
            }
            if gap.kind == GapKind::Summary && policy.allow_summary_commits {
                continue;
            }
            if gap.from <= next {
                return Err(ReplayRefusal::GapDetected {
                    from_commit: gap.from,
                    to_commit: gap.to,
                    reason: gap.kind,
                    head_commit: self.head_commit,
                    reconstructable: self.reconstructable.clone(),
                });
            }
            through_commit = through_commit.min(gap.from - 1);
            break;
        }

        Ok(ResumeDecision::Replay {
            from_commit: next,
            through_commit,
            source: ReplaySource::ChangeLog,
        })
    }
}

/// Validation strictness applied when resuming a [`ReplayCursor`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReplayPolicy {
    /// Require the cursor's domain to match.
    pub expected_domain: Option<ReplayDomain>,
    /// Require the cursor's `resume_digest` to match this exact digest.
    pub expected_resume_digest: Option<String>,
    /// Require an authoritative `Some(control_epoch)` on both store window and cursor
    /// (failing closed when either is `None` or they differ).
    pub require_control_epoch: bool,
    /// Permit counts-only bulk summary commits (`GapKind::Summary`). Set `false` for
    /// lossless replication or strict footprint verification.
    pub allow_summary_commits: bool,
    /// Require exact point-in-time state reconstruction from retained generations rather
    /// than change-log deltas alone.
    pub require_exact_state: bool,
    /// Require that `cursor.fence_id`, if present, still refers to an active unexpired
    /// fence on the store owned by `cursor.domain` whose floor covers `cursor.position`.
    pub require_live_fence: bool,
}

impl ReplayPolicy {
    /// Default policy for history change feeds (item 52): allows summary commits and
    /// change-log fallback.
    pub fn history_feed() -> Self {
        Self {
            expected_domain: Some(ReplayDomain::History),
            allow_summary_commits: true,
            ..Self::default()
        }
    }

    /// Strict policy for CDC / transactional outbox delivery (items 339 and 467):
    /// refuses gaps, summaries and mismatched or missing control epochs.
    pub fn change_delivery() -> Self {
        Self {
            expected_domain: Some(ReplayDomain::ChangeDelivery),
            require_control_epoch: true,
            allow_summary_commits: false,
            ..Self::default()
        }
    }

    /// Strict policy for lossless replication / patch-log catch-up (item 74): refuses
    /// gaps and summary commits.
    pub fn replication() -> Self {
        Self {
            expected_domain: Some(ReplayDomain::Replication),
            allow_summary_commits: false,
            ..Self::default()
        }
    }
}

/// Which backing storage serves a validated replay range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReplaySource {
    RetainedGenerations,
    ChangeLog,
}

/// Structured outcome of validating a [`ReplayCursor`] against a [`RetainedWindow`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResumeDecision {
    /// Business commits and tracked control frames are already at head (idempotent no-op).
    CaughtUp { position: RetainedPosition },
    /// Business commits are caught up, and a verified retained interval of unread control
    /// frames (which may span control-only and/or lagged business-embedded frames) is
    /// available after `cursor.control_seq`.
    ReplayControl {
        from_control_seq: u64,
        through_control_seq: u64,
        business_head: u64,
    },
    /// Safe contiguous commit range ready to replay without crossing any disallowed gap.
    Replay {
        from_commit: u64,
        through_commit: u64,
        source: ReplaySource,
    },
}

/// Structured fail-closed refusal when a [`ReplayCursor`] cannot safely resume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayRefusal {
    DatasetMismatch {
        expected: uuid::Uuid,
        got: uuid::Uuid,
    },
    BranchMismatch {
        expected: uuid::Uuid,
        got: uuid::Uuid,
    },
    LineageMismatch {
        expected: uuid::Uuid,
        got: uuid::Uuid,
    },
    ControlEpochMismatch {
        expected: Option<u64>,
        got: Option<u64>,
    },
    DomainMismatch {
        expected: ReplayDomain,
        got: ReplayDomain,
    },
    ScopeDigestMismatch,
    UnsupportedEventOrdinal {
        event_ordinal: u64,
    },
    AheadOfHead {
        requested_commit: u64,
        head_commit: u64,
    },
    ControlAheadOfHead {
        requested_control_seq: u64,
        head_control_seq: Option<u64>,
    },
    ControlCoordinateMismatch {
        commit_seq: u64,
        control_seq: u64,
        required_commit_seq: u64,
    },
    ControlPruned {
        requested_control_seq: u64,
        oldest_retained_control_seq: Option<u64>,
        head_control_seq: u64,
        head_commit: u64,
        reconstructable: Vec<(u64, u64)>,
    },
    ControlUnavailable,
    FenceMissing {
        fence_id: uuid::Uuid,
    },
    FenceDomainMismatch {
        fence_id: uuid::Uuid,
        fence_domain: ReplayDomain,
        cursor_domain: ReplayDomain,
    },
    FenceFloorAdvanced {
        fence_id: uuid::Uuid,
        fence_commit: u64,
        cursor_commit: u64,
    },
    FenceControlAdvanced {
        fence_id: uuid::Uuid,
        fence_control_seq: u64,
        cursor_control_seq: Option<u64>,
    },
    PositionPruned {
        requested_commit: u64,
        oldest_retained: Option<u64>,
        head_commit: u64,
        reconstructable: Vec<(u64, u64)>,
    },
    GapDetected {
        from_commit: u64,
        to_commit: u64,
        reason: GapKind,
        head_commit: u64,
        reconstructable: Vec<(u64, u64)>,
    },
}

impl ReplayRefusal {
    /// Convert this refusal into the canonical Sparkles [`Error`] variant.
    pub fn into_error(self) -> Error {
        match self {
            ReplayRefusal::DatasetMismatch { expected, got } => Error::Conflict(format!(
                "lineage-mismatch: cursor dataset {got} does not match dataset {expected}"
            )),
            ReplayRefusal::BranchMismatch { expected, got } => Error::Conflict(format!(
                "lineage-mismatch: cursor branch {got} does not match branch {expected}"
            )),
            ReplayRefusal::LineageMismatch { expected, got } => Error::Conflict(format!(
                "lineage-mismatch: cursor lineage {got} does not match lineage {expected}"
            )),
            ReplayRefusal::ControlEpochMismatch { expected, got } => Error::Conflict(format!(
                "epoch-mismatch: cursor control epoch {got:?} does not match {expected:?}"
            )),
            ReplayRefusal::DomainMismatch { expected, got } => Error::invalid(format!(
                "replay cursor domain {got} does not match expected domain {expected}"
            )),
            ReplayRefusal::ScopeDigestMismatch => Error::PreconditionFailed(
                "scope-mismatch: replay cursor scope digest does not match consumer scope".into(),
            ),
            ReplayRefusal::UnsupportedEventOrdinal { event_ordinal } => Error::Unsupported(format!(
                "commit-level replay does not support nonzero eventOrdinal {event_ordinal}; resume at a commit or frame boundary (eventOrdinal 0)"
            )),
            ReplayRefusal::AheadOfHead {
                requested_commit,
                head_commit,
            } => Error::NotFound(format!(
                "no commit {requested_commit} (head is {head_commit})"
            )),
            ReplayRefusal::ControlAheadOfHead {
                requested_control_seq,
                head_control_seq,
            } => Error::NotFound(format!(
                "no control frame {requested_control_seq} (head is {head_control_seq:?})"
            )),
            ReplayRefusal::ControlCoordinateMismatch {
                commit_seq,
                control_seq,
                required_commit_seq,
            } => Error::Conflict(format!(
                "control-coordinate-mismatch: control frame {control_seq} follows commit {required_commit_seq}, ahead of cursor commit {commit_seq}"
            )),
            ReplayRefusal::ControlPruned {
                requested_control_seq,
                oldest_retained_control_seq,
                head_control_seq,
                head_commit,
                reconstructable,
            } => {
                let oldest = oldest_retained_control_seq.map_or(String::new(), |o| {
                    format!("; the oldest retained control frame is {o}")
                });
                Error::HistoryGone(Box::new(HistoryGone {
                    message: format!(
                        "control frame {requested_control_seq} (head control {head_control_seq}) is no longer retained{oldest}"
                    ),
                    seq: None,
                    at: None,
                    head: head_commit,
                    snapshot: None,
                    reconstructable,
                    metadata: None,
                }))
            }
            ReplayRefusal::ControlUnavailable => Error::PreconditionFailed(
                "replay cursor requires control keyspace frames, which are not enabled on this dataset".into(),
            ),
            ReplayRefusal::FenceMissing { fence_id } => Error::PreconditionFailed(format!(
                "replay retention fence {fence_id} is not active or has expired"
            )),
            ReplayRefusal::FenceDomainMismatch {
                fence_id,
                fence_domain,
                cursor_domain,
            } => Error::PreconditionFailed(format!(
                "replay retention fence {fence_id} belongs to domain {fence_domain}, not {cursor_domain}"
            )),
            ReplayRefusal::FenceFloorAdvanced {
                fence_id,
                fence_commit,
                cursor_commit,
            } => Error::PreconditionFailed(format!(
                "replay retention fence {fence_id} floor at commit {fence_commit} does not cover cursor commit {cursor_commit}"
            )),
            ReplayRefusal::FenceControlAdvanced {
                fence_id,
                fence_control_seq,
                cursor_control_seq,
            } => Error::PreconditionFailed(format!(
                "replay retention fence {fence_id} control floor {fence_control_seq} does not cover cursor controlSeq {cursor_control_seq:?}"
            )),
            ReplayRefusal::PositionPruned {
                requested_commit,
                oldest_retained,
                head_commit,
                reconstructable,
            } => {
                let oldest = oldest_retained.map_or(String::new(), |o| {
                    format!("; the oldest retained commit is {o}")
                });
                Error::HistoryGone(Box::new(HistoryGone {
                    message: format!(
                        "replay position at commit {requested_commit} has been pruned{oldest}"
                    ),
                    seq: Some(requested_commit),
                    at: None,
                    head: head_commit,
                    snapshot: None,
                    reconstructable,
                    metadata: None,
                }))
            }
            ReplayRefusal::GapDetected {
                from_commit,
                to_commit,
                reason,
                head_commit,
                reconstructable,
            } => Error::HistoryGone(Box::new(HistoryGone {
                message: format!(
                    "replay refused across unrecorded commits {from_commit}..={to_commit} ({reason})"
                ),
                seq: Some(from_commit),
                at: None,
                head: head_commit,
                snapshot: None,
                reconstructable,
                metadata: None,
            })),
        }
    }
}

/// Why an incoming position conflicts with the last durably committed consumer position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeConflict {
    StreamMismatch,
    ControlEpochMismatch,
    ControlTrackingMismatch,
    CoordinateRegression,
}

/// Classification of an incoming replay coordinate against the consumer's last committed
/// position, supporting idempotent resume and duplicate suppression.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdempotentOutcome {
    /// Already committed at or before `last_committed`; skip or return cached receipt.
    Duplicate,
    /// Strictly newer coordinate on the same stream; safe to apply and checkpoint.
    Advance,
    /// Contradictory stream, epoch or dual-sequence regression; fail closed.
    Conflict(ResumeConflict),
}

/// Classify `incoming` against `last_committed` for idempotent consumer resume.
pub fn classify_resume(
    last_committed: &RetainedPosition,
    incoming: &RetainedPosition,
) -> IdempotentOutcome {
    if !last_committed.same_stream(incoming) {
        return IdempotentOutcome::Conflict(ResumeConflict::StreamMismatch);
    }
    if last_committed.epoch.control_epoch != incoming.epoch.control_epoch {
        return IdempotentOutcome::Conflict(ResumeConflict::ControlEpochMismatch);
    }
    if last_committed.control_seq.is_some() != incoming.control_seq.is_some() {
        return IdempotentOutcome::Conflict(ResumeConflict::ControlTrackingMismatch);
    }
    let commit_cmp = incoming.commit_seq.cmp(&last_committed.commit_seq);
    let ctrl_cmp = incoming.control_seq.cmp(&last_committed.control_seq);
    match (commit_cmp, ctrl_cmp) {
        (std::cmp::Ordering::Greater, std::cmp::Ordering::Less)
        | (std::cmp::Ordering::Less, std::cmp::Ordering::Greater) => {
            IdempotentOutcome::Conflict(ResumeConflict::CoordinateRegression)
        }
        (std::cmp::Ordering::Equal, std::cmp::Ordering::Equal) => {
            if incoming.event_ordinal <= last_committed.event_ordinal {
                IdempotentOutcome::Duplicate
            } else {
                IdempotentOutcome::Advance
            }
        }
        (std::cmp::Ordering::Less, _) | (_, std::cmp::Ordering::Less) => {
            IdempotentOutcome::Duplicate
        }
        (std::cmp::Ordering::Greater, _) | (_, std::cmp::Ordering::Greater) => {
            IdempotentOutcome::Advance
        }
    }
}

/// Validate a replay fence label: 1..=128 ASCII letters, digits, `:`, `-`, `_`, `.`.
pub fn valid_fence_label(label: &str) -> bool {
    let bytes = label.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_FENCE_LABEL_BYTES
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_' | b'.'))
}

fn is_valid_sha256_digest(s: &str) -> bool {
    let Some(hex) = s.strip_prefix("sha256:") else {
        return false;
    };
    hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_epoch() -> PositionEpoch {
        PositionEpoch::new(
            uuid::Uuid::parse_str("11111111-1111-4111-8111-111111111111").unwrap(),
            uuid::Uuid::parse_str("22222222-2222-4222-8222-222222222222").unwrap(),
        )
    }

    #[test]
    fn token_round_trip_is_canonical_and_refuses_unknown_versions() {
        let epoch = sample_epoch().with_control_epoch(7);
        let pos = RetainedPosition::at_commit(epoch, 42)
            .with_control_seq(99)
            .with_generation(3)
            .with_event_ordinal(2);
        let digest = crate::jobs::digest_hex(b"graph:urn:g");
        let fence = uuid::Uuid::parse_str("33333333-3333-4333-8333-333333333333").unwrap();
        let cursor = ReplayCursor::new(ReplayDomain::ChangeDelivery, pos)
            .with_resume_digest(digest)
            .with_fence(fence);

        let token = cursor.encode_token().unwrap();
        assert!(token.as_str().starts_with(REPLAY_TOKEN_PREFIX));
        let decoded = token.decode().unwrap();
        assert_eq!(decoded, cursor);
        assert_eq!(decoded.encode_token().unwrap(), token);

        // Unknown token prefix version -> Error::Unsupported
        let future_prefix = format!("v2.{}", &token.as_str()[REPLAY_TOKEN_PREFIX.len()..]);
        assert!(matches!(
            ReplayCursor::decode_token(&future_prefix),
            Err(Error::Unsupported(_))
        ));

        // Unknown inner JSON format version -> Error::Unsupported
        use base64::Engine as _;
        let future_json = br#"{"format":9,"futureField":true}"#;
        let future_inner = format!(
            "{REPLAY_TOKEN_PREFIX}{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(future_json)
        );
        assert!(matches!(
            ReplayCursor::decode_token(&future_inner),
            Err(Error::Unsupported(_))
        ));

        // Unknown field in format 1 -> Error::Invalid
        let mut v = serde_json::to_value(&cursor).unwrap();
        v.as_object_mut()
            .unwrap()
            .insert("extra".into(), serde_json::json!(1));
        let bad_fields = format!(
            "{REPLAY_TOKEN_PREFIX}{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(serde_json::to_vec(&v).unwrap())
        );
        assert!(matches!(
            ReplayCursor::decode_token(&bad_fields),
            Err(Error::Invalid(_))
        ));

        // Non-canonical prefixes (leading zero / plus sign) -> Error::Invalid
        let raw_payload = &token.as_str()[REPLAY_TOKEN_PREFIX.len()..];
        for bad_prefix in ["v01", "v+1", "v-1", "v00", "v"] {
            let malformed = format!("{bad_prefix}.{raw_payload}");
            assert!(
                matches!(
                    ReplayCursor::decode_token(&malformed),
                    Err(Error::Invalid(_))
                ),
                "expected Invalid for prefix {bad_prefix}"
            );
        }

        // Duplicate JSON object keys (both version orders and nested fields) -> Error::Invalid
        let canonical_json = std::str::from_utf8(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(raw_payload)
                .unwrap(),
        )
        .unwrap()
        .to_owned();
        let wrap = |json: String| {
            format!(
                "{REPLAY_TOKEN_PREFIX}{}",
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json.as_bytes())
            )
        };
        assert!(matches!(
            ReplayCursor::decode_token(&wrap(canonical_json.replacen(
                r#""format":1"#,
                r#""format":9,"format":1"#,
                1
            ))),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            ReplayCursor::decode_token(&wrap(canonical_json.replacen(
                r#""format":1"#,
                r#""format":1,"format":9"#,
                1
            ))),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            ReplayCursor::decode_token(&wrap(canonical_json.replacen(
                r#""commitSeq":42"#,
                r#""commitSeq":1,"commitSeq":42"#,
                1
            ))),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            ReplayCursor::decode_token(&wrap(canonical_json.replacen(
                r#""datasetId":"11111111-1111-4111-8111-111111111111""#,
                r#""datasetId":"44444444-4444-4444-8444-444444444444","datasetId":"11111111-1111-4111-8111-111111111111""#,
                1
            ))),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn window_evaluation_enforces_epoch_gaps_pruned_positions_and_control_only_frames() {
        let epoch = sample_epoch().with_control_epoch(3);
        let window = RetainedWindow {
            epoch,
            head_commit: 20,
            head_control_seq: Some(15),
            control_follows: Some(20),
            control_retained_range: Some((13, 15)),
            generation: Some(4),
            reconstructable: vec![(15, 20)],
            changelog_range: Some((5, 20)),
            changelog_gaps: vec![ReplayGap {
                from: 10,
                to: 11,
                kind: GapKind::Gap,
            }],
            active_fence_floor: Some(8),
        };

        // Caught up completely
        let at_head = ReplayCursor::new(
            ReplayDomain::ChangeDelivery,
            RetainedPosition::at_commit(epoch, 20).with_control_seq(15),
        );
        assert!(matches!(
            window.evaluate(&at_head, &ReplayPolicy::change_delivery()),
            Ok(ResumeDecision::CaughtUp { .. })
        ));

        // Business head caught up, retained control frames available
        let ctrl_behind = ReplayCursor::new(
            ReplayDomain::ChangeDelivery,
            RetainedPosition::at_commit(epoch, 20).with_control_seq(12),
        );
        assert_eq!(
            window.evaluate(&ctrl_behind, &ReplayPolicy::change_delivery()),
            Ok(ResumeDecision::ReplayControl {
                from_control_seq: 13,
                through_control_seq: 15,
                business_head: 20,
            })
        );

        // Control frame before control_retained_range fails closed with ControlPruned
        let ctrl_pruned = ReplayCursor::new(
            ReplayDomain::ChangeDelivery,
            RetainedPosition::at_commit(epoch, 20).with_control_seq(11),
        );
        assert!(matches!(
            window.evaluate(&ctrl_pruned, &ReplayPolicy::change_delivery()),
            Err(ReplayRefusal::ControlPruned {
                requested_control_seq: 12,
                oldest_retained_control_seq: Some(13),
                head_control_seq: 15,
                ..
            })
        ));

        // Cursor claiming head control_seq while commit_seq < control_follows fails closed
        let bad_ctrl_pair = ReplayCursor::new(
            ReplayDomain::ChangeDelivery,
            RetainedPosition::at_commit(epoch, 18).with_control_seq(15),
        );
        assert!(matches!(
            window.evaluate(&bad_ctrl_pair, &ReplayPolicy::change_delivery()),
            Err(ReplayRefusal::ControlCoordinateMismatch {
                commit_seq: 18,
                control_seq: 15,
                required_commit_seq: 20,
            })
        ));

        // Nonzero eventOrdinal fails closed at both head and historical commit
        let head_ord = ReplayCursor::new(
            ReplayDomain::ChangeDelivery,
            RetainedPosition::at_commit(epoch, 20)
                .with_control_seq(15)
                .with_event_ordinal(1),
        );
        assert!(matches!(
            window.evaluate(&head_ord, &ReplayPolicy::change_delivery()),
            Err(ReplayRefusal::UnsupportedEventOrdinal { event_ordinal: 1 })
        ));
        let hist_ord = ReplayCursor::new(
            ReplayDomain::ChangeDelivery,
            RetainedPosition::at_commit(epoch, 16)
                .with_control_seq(10)
                .with_event_ordinal(2),
        );
        assert!(matches!(
            window.evaluate(&hist_ord, &ReplayPolicy::change_delivery()),
            Err(ReplayRefusal::UnsupportedEventOrdinal { event_ordinal: 2 })
        ));

        // Contiguous change-log prefix stops right before gap 10..=11
        let before_gap = ReplayCursor::new(
            ReplayDomain::ChangeDelivery,
            RetainedPosition::at_commit(epoch, 6).with_control_seq(4),
        );
        assert_eq!(
            window.evaluate(&before_gap, &ReplayPolicy::change_delivery()),
            Ok(ResumeDecision::Replay {
                from_commit: 7,
                through_commit: 9,
                source: ReplaySource::ChangeLog,
            })
        );

        // Stepping into gap 10..=11 fails closed
        let at_gap = ReplayCursor::new(
            ReplayDomain::ChangeDelivery,
            RetainedPosition::at_commit(epoch, 9).with_control_seq(4),
        );
        assert!(matches!(
            window.evaluate(&at_gap, &ReplayPolicy::change_delivery()),
            Err(ReplayRefusal::GapDetected {
                from_commit: 10,
                to_commit: 11,
                reason: GapKind::Gap,
                ..
            })
        ));

        // Pruned commit before change log fails closed
        let pruned = ReplayCursor::new(
            ReplayDomain::ChangeDelivery,
            RetainedPosition::at_commit(epoch, 2).with_control_seq(1),
        );
        assert!(matches!(
            window.evaluate(&pruned, &ReplayPolicy::change_delivery()),
            Err(ReplayRefusal::PositionPruned {
                requested_commit: 3,
                oldest_retained: Some(5),
                ..
            })
        ));

        // Wrong control epoch fails closed
        let stale_epoch = ReplayCursor::new(
            ReplayDomain::ChangeDelivery,
            RetainedPosition::at_commit(sample_epoch().with_control_epoch(2), 18)
                .with_control_seq(10),
        );
        assert!(matches!(
            window.evaluate(&stale_epoch, &ReplayPolicy::change_delivery()),
            Err(ReplayRefusal::ControlEpochMismatch {
                expected: Some(3),
                got: Some(2),
            })
        ));

        // Strict require_control_epoch rejects None vs None as well as stripping/adding epoch
        let unepoched_window = RetainedWindow {
            epoch: sample_epoch(),
            ..window.clone()
        };
        let unepoched_cursor = ReplayCursor::new(
            ReplayDomain::ChangeDelivery,
            RetainedPosition::at_commit(sample_epoch(), 20).with_control_seq(15),
        );
        assert!(matches!(
            unepoched_window.evaluate(&unepoched_cursor, &ReplayPolicy::change_delivery()),
            Err(ReplayRefusal::ControlEpochMismatch {
                expected: None,
                got: None,
            })
        ));
        assert!(matches!(
            unepoched_window.evaluate(&at_head, &ReplayPolicy::history_feed()),
            Err(ReplayRefusal::DomainMismatch { .. })
        ));
        let mut lenient_delivery = ReplayPolicy::change_delivery();
        lenient_delivery.require_control_epoch = false;
        assert!(matches!(
            unepoched_window.evaluate(&at_head, &lenient_delivery),
            Err(ReplayRefusal::ControlEpochMismatch {
                expected: None,
                got: Some(3),
            })
        ));
        assert!(matches!(
            window.evaluate(&unepoched_cursor, &lenient_delivery),
            Err(ReplayRefusal::ControlEpochMismatch {
                expected: Some(3),
                got: None,
            })
        ));
    }

    #[test]
    fn idempotent_resume_classifies_duplicate_advance_and_conflicts() {
        let epoch = sample_epoch().with_control_epoch(1);
        let committed = RetainedPosition::at_commit(epoch, 10)
            .with_control_seq(5)
            .with_event_ordinal(2);

        // Exact same coordinate or earlier ordinal -> Duplicate
        assert_eq!(
            classify_resume(&committed, &committed),
            IdempotentOutcome::Duplicate
        );
        assert_eq!(
            classify_resume(&committed, &committed.with_event_ordinal(1)),
            IdempotentOutcome::Duplicate
        );
        assert_eq!(
            classify_resume(
                &committed,
                &RetainedPosition::at_commit(epoch, 9).with_control_seq(4)
            ),
            IdempotentOutcome::Duplicate
        );

        // Next ordinal, next control frame, or next commit -> Advance
        assert_eq!(
            classify_resume(&committed, &committed.with_event_ordinal(3)),
            IdempotentOutcome::Advance
        );
        assert_eq!(
            classify_resume(
                &committed,
                &RetainedPosition::at_commit(epoch, 10).with_control_seq(6)
            ),
            IdempotentOutcome::Advance
        );
        assert_eq!(
            classify_resume(
                &committed,
                &RetainedPosition::at_commit(epoch, 11).with_control_seq(5)
            ),
            IdempotentOutcome::Advance
        );

        // Contradictory dual sequence (commit forward, control backward) -> Conflict
        assert_eq!(
            classify_resume(
                &committed,
                &RetainedPosition::at_commit(epoch, 11).with_control_seq(4)
            ),
            IdempotentOutcome::Conflict(ResumeConflict::CoordinateRegression)
        );

        // Epoch presence changes in both directions and epoch rotation are consistently
        // refused across classify_resume, check_monotonic_advance, and same_coordinate.
        let stripped = RetainedPosition::at_commit(sample_epoch(), 10)
            .with_control_seq(5)
            .with_event_ordinal(2);
        let stripped_next = RetainedPosition::at_commit(sample_epoch(), 11).with_control_seq(6);
        let rotated = RetainedPosition::at_commit(sample_epoch().with_control_epoch(2), 11)
            .with_control_seq(6);
        assert!(!committed.same_coordinate(&stripped));
        assert!(!stripped.same_coordinate(&committed));
        assert_eq!(
            classify_resume(&committed, &stripped),
            IdempotentOutcome::Conflict(ResumeConflict::ControlEpochMismatch)
        );
        assert_eq!(
            classify_resume(&committed, &stripped_next),
            IdempotentOutcome::Conflict(ResumeConflict::ControlEpochMismatch)
        );
        assert_eq!(
            classify_resume(&stripped, &committed),
            IdempotentOutcome::Conflict(ResumeConflict::ControlEpochMismatch)
        );
        assert_eq!(
            classify_resume(&committed, &rotated),
            IdempotentOutcome::Conflict(ResumeConflict::ControlEpochMismatch)
        );
        assert!(matches!(
            committed.check_monotonic_advance(&stripped_next),
            Err(Error::Conflict(_))
        ));
        assert!(matches!(
            stripped.check_monotonic_advance(&committed),
            Err(Error::Conflict(_))
        ));
        assert!(matches!(
            committed.check_monotonic_advance(&rotated),
            Err(Error::Conflict(_))
        ));

        // Explicit rebase enables continuing on the new epoch.
        let rebased = committed.rebase_control_epoch(Some(2));
        assert!(rebased.check_monotonic_advance(&rotated).is_ok());
        assert_eq!(
            classify_resume(&rebased, &rotated),
            IdempotentOutcome::Advance
        );

        // Different lineage -> Conflict
        let other_lineage = epoch.with_lineage(uuid::Uuid::new_v4());
        assert_eq!(
            classify_resume(
                &committed,
                &RetainedPosition::at_commit(other_lineage, 11).with_control_seq(6)
            ),
            IdempotentOutcome::Conflict(ResumeConflict::StreamMismatch)
        );
    }
}
