//! Replication roles, lineages, envelopes and persistent metadata (spec F10 Phase 2a).
//!
//! A dataset's replication state lives in `<db>/replication.json` (format 1) and its
//! promotion history lives in `<db>/dataset.json`'s `lineage` array. Every committed
//! replication record carries a versioned envelope (`REPLICATION_RECORD_FORMAT = 1`) with
//! an unconditional SHA-256 `recordHash` chaining each envelope to its parent, even when
//! optional F06 commit digests are disabled.

use crate::commit::{self, CommitInfo, CommitKind};
use crate::error::{Error, Result};
use crate::patch::{PatchReader, PatchRow, PatchWriter, commit_iri};
use crate::store::{DiffOp, parse_commit_iri};
use oxrdf::{GraphName, Literal, NamedNode, NamedOrBlankNode, Quad, Term};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;

pub mod registry;
pub mod v2;

/// Persistent state file inside a dataset root. Excluded from backups and clones.
pub const REPLICATION_FILE: &str = "replication.json";

/// Baseline on-disk format version of `replication.json`.
pub const REPLICATION_FORMAT: u32 = 1;

/// Highest `replication.json` format version this build reads and writes.
/// Format 2 adds settings-bearing `pendingBatch.settingsEntries` so older format-1-only
/// binaries cleanly refuse an in-flight mixed-batch intent instead of silently dropping
/// its settings evidence. Steady-state files without settings-bearing intents stay format 1.
pub const REPLICATION_FORMAT_MIXED_INTENT: u32 = 2;

/// Current wire/storage format version of `replication-record` envelopes (spec F10 §13.2).
pub const REPLICATION_RECORD_FORMAT: u32 = 1;

/// Current capture manifest format version (spec F10 §2.3.2, §13.2).
pub const CAPTURE_MANIFEST_FORMAT: u32 = 1;

/// Default piece size for capture file downloads (32 MiB, spec F10 §2.3.2).
pub const DEFAULT_PIECE_BYTES: u64 = 32 * 1024 * 1024;

/// Maximum recent `(streamPos -> recordHash)` entries retained in `replication.json` for
/// idempotent duplicate verification on retried stream pages.
pub const MAX_RETAINED_RECORD_HASHES: usize = 4096;

/// Prefix of staging directories created during bootstrap or online generation copies.
pub const SEED_DIR_PREFIX: &str = ".seed-";

/// Prefix of saved replaced directories created during lineage reseed.
pub const REPLACED_DIR_PREFIX: &str = ".replaced-";

/// Durable pre-switch rollback backup of `commits.bin` during same-head generation adoption.
pub const ADOPT_ROLLBACK_COMMITS_FILE: &str = ".adopt-rollback-commits.bin";

/// Durable pre-switch rollback backup of `annotations.bin` during same-head generation adoption.
pub const ADOPT_ROLLBACK_ANNOTATIONS_FILE: &str = ".adopt-rollback-annotations.bin";

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_safe_root_filename(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

/// Reference to the upstream primary dataset a replica follows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrimaryRef {
    pub url: String,
    pub dataset: String,
}

/// Role of a dataset on a server (spec F10 §2.1, §2.10).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Role {
    /// Accepts writes and serves reads (the default for every dataset).
    #[default]
    Primary,
    /// Follows an upstream primary (or cascading replica), serves reads, refuses writes.
    Replica { primary: PrimaryRef },
    /// Former primary taken out of service after promotion elsewhere; refuses writes.
    Demoted,
}

impl Role {
    pub fn as_str(&self) -> &'static str {
        match self {
            Role::Primary => "primary",
            Role::Replica { .. } => "replica",
            Role::Demoted => "demoted",
        }
    }

    pub fn is_primary(&self) -> bool {
        matches!(self, Role::Primary)
    }

    pub fn is_replica(&self) -> bool {
        matches!(self, Role::Replica { .. })
    }

    pub fn is_demoted(&self) -> bool {
        matches!(self, Role::Demoted)
    }

    pub fn primary_ref(&self) -> Option<&PrimaryRef> {
        match self {
            Role::Replica { primary } => Some(primary),
            _ => None,
        }
    }
}

/// One earlier dataset identity in a promoted dataset's lineage chain (spec F10 §4.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineageEntry {
    /// Previous dataset (or branch) UUID before promotion.
    pub id: uuid::Uuid,
    /// Last commit sequence that existed under `id` before the fork.
    pub end: u64,
    /// Promotion timestamp in milliseconds since Unix epoch.
    pub promoted_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LineageEntryWire {
    id: uuid::Uuid,
    end: u64,
    promoted: String,
}

impl Serialize for LineageEntry {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        LineageEntryWire {
            id: self.id,
            end: self.end,
            promoted: commit::rfc3339_ms(self.promoted_ms),
        }
        .serialize(s)
    }
}

impl<'de> Deserialize<'de> for LineageEntry {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let w = LineageEntryWire::deserialize(d)?;
        let promoted_ms = commit::parse_rfc3339_offset(&w.promoted)
            .ok_or_else(|| serde::de::Error::custom("invalid RFC 3339 promoted timestamp"))?;
        Ok(LineageEntry {
            id: w.id,
            end: w.end,
            promoted_ms,
        })
    }
}

/// Result of checking a `(query_id, seq)` pair against a dataset's current id and lineage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineageCheck {
    /// `query_id` matches the dataset's current id.
    Current,
    /// `query_id` is an earlier lineage and `seq <= entry.end` (identical state).
    AncestorCovered(LineageEntry),
    /// `query_id` is an earlier lineage and `seq > entry.end` (lost in a failover).
    AncestorLost(LineageEntry),
    /// `query_id` is neither the current id nor any recorded ancestor.
    Mismatch,
}

/// Check `(query_id, seq)` against `current_id` and `lineage` (spec F10 §4.7).
pub fn check_lineage(
    current_id: uuid::Uuid,
    lineage: &[LineageEntry],
    query_id: uuid::Uuid,
    seq: u64,
) -> LineageCheck {
    if query_id == current_id {
        return LineageCheck::Current;
    }
    for entry in lineage.iter().rev() {
        if entry.id == query_id {
            return if seq <= entry.end {
                LineageCheck::AncestorCovered(*entry)
            } else {
                LineageCheck::AncestorLost(*entry)
            };
        }
    }
    LineageCheck::Mismatch
}

/// Durable marker written to `replication.json` before `reidentify` runs during promotion,
/// so a crash mid-promotion finishes idempotently on reopen (spec F10 §6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPromotion {
    pub new_id: uuid::Uuid,
    pub old_id: uuid::Uuid,
    pub fork_seq: u64,
    pub promoted_ms: i64,
}

/// Durable marker written to `replication.json` before `reidentify_with_lineage` runs during
/// follower lineage adoption, so a crash mid-adoption completes idempotently on reopen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingLineageAdoption {
    pub new_id: uuid::Uuid,
    pub old_id: uuid::Uuid,
    pub head_seq: u64,
    pub lineage: Vec<LineageEntry>,
}

/// Canonical commit catalog metadata preserved across the WAL/catalog boundary in
/// `pending_batch` so a crash after WAL fsync recovers streamed bulk flags and counts
/// identically (spec F10 §4.2, §6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingCommitMeta {
    pub bulk: bool,
    pub exact: bool,
    pub inserted: u64,
    pub deleted: u64,
    pub quads: u64,
    pub default_graph: bool,
    pub unvalidated: bool,
}

impl From<&CommitInfo> for PendingCommitMeta {
    fn from(c: &CommitInfo) -> Self {
        Self {
            bulk: c.bulk,
            exact: c.exact,
            inserted: c.inserted,
            deleted: c.deleted,
            quads: c.quads,
            default_graph: c.default_graph,
            unvalidated: c.unvalidated,
        }
    }
}

/// Durable metadata for one commit in an in-flight replicated batch, persisted before WAL
/// fsync so crash recovery reconciles WAL, catalog metadata, annotations, and replication
/// cursor to the exact same replayed prefix.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingBatchEntry {
    pub seq: u64,
    pub stream_pos: u64,
    pub record_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_meta: Option<PendingCommitMeta>,
}

/// Durable metadata for a `SettingsUpdate` record in an in-flight mixed replicated batch.
///
/// `required_seq` names the next `DataCommit` sequence in the same batch that depends on this
/// settings record (`None` when the settings record trails the last data commit). Recovery
/// restores its `recordHash` evidence if and only if `required_seq` is `Some(seq)` with
/// `seq <= head_seq`, preserving settings evidence for recovered data commits without
/// prematurely advancing past unrecovered data commits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingSettingsEntry {
    pub stream_pos: u64,
    pub record_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_seq: Option<u64>,
}

/// Durable in-flight batch intent written before annotations and WAL fsync.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingBatch {
    pub base_seq: u64,
    pub entries: Vec<PendingBatchEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settings_entries: Vec<PendingSettingsEntry>,
}

/// Durable generation-adoption intent written before switching `CURRENT`, so a crash
/// on either side of the `CURRENT` switch reconciles metadata and cut cursor atomically.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingGenerationAdoption {
    pub target_generation: String,
    pub head_seq: u64,
    pub cut_stream_pos: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut_record_hash: Option<String>,
    /// True when adopting a replacement generation at the same head sequence.
    #[serde(default, skip_serializing_if = "is_false")]
    pub same_head: bool,
    /// Filename of the pre-switch backup of `commits.bin` inside the dataset root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_commits: Option<String>,
    /// Filename of the pre-switch backup of `annotations.bin` inside the dataset root
    /// (`None` when `annotations.bin` did not exist prior to a same-head adoption).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_annotations: Option<String>,
}

/// Follower record persisted on a primary in `replication.json` (spec F10 §2.3.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowerRecord {
    pub name: String,
    pub applied: u64,
    #[serde(default)]
    pub applied_stream_pos: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_record_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    pub last_seen_ms: i64,
}

/// Persistent representation of `<db>/replication.json` (format 1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplicationFile {
    pub format: u32,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<PrimaryRef>,
    #[serde(default)]
    pub applied_stream_pos: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_record_hash: Option<String>,
    /// Recent `(streamPos -> hex recordHash)` entries retained for idempotent duplicate
    /// checks on retried stream pages and primary hash-chain continuity (spec F10 §13.2).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub record_hashes: BTreeMap<u64, String>,
    /// Followers known to this primary, keyed by follower name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub followers: BTreeMap<String, FollowerRecord>,
    /// Set while a promotion is in flight; completed idempotently on reopen after crash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoting: Option<PendingPromotion>,
    /// Set while follower lineage adoption is in flight; completed idempotently on reopen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adopting_lineage: Option<PendingLineageAdoption>,
    /// Set while a replicated batch apply is in flight; reconciled against WAL head on open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_batch: Option<PendingBatch>,
    /// Set while an online generation adoption is switching `CURRENT`; reconciled on open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_adoption: Option<PendingGenerationAdoption>,
    /// Last administrative role transition (`"promote"`, `"demote"`, `"follow"`), respected
    /// across restart and SIGHUP so promoted/demoted datasets are not silently reverted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_transition: Option<String>,
    /// Canonical SHA-256 tag of the last applied followed settings bundle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_tag: Option<String>,
    /// Lowest local generation number eligible for historical reads and cascade hash
    /// resolution after a same-head replacement supersedes earlier generations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_history_generation: Option<u32>,
}

impl Default for ReplicationFile {
    fn default() -> Self {
        Self::primary()
    }
}

impl ReplicationFile {
    pub fn primary() -> Self {
        Self {
            format: REPLICATION_FORMAT,
            role: "primary".to_string(),
            primary: None,
            applied_stream_pos: 0,
            last_record_hash: None,
            record_hashes: BTreeMap::new(),
            followers: BTreeMap::new(),
            promoting: None,
            adopting_lineage: None,
            pending_batch: None,
            pending_adoption: None,
            last_transition: None,
            settings_tag: None,
            min_history_generation: None,
        }
    }

    pub fn for_role(role: &Role) -> Self {
        let mut f = Self::primary();
        f.set_role(role);
        f
    }

    pub fn role(&self) -> Result<Role> {
        match self.role.as_str() {
            "primary" => Ok(Role::Primary),
            "demoted" => Ok(Role::Demoted),
            "replica" => {
                let primary = self.primary.clone().ok_or_else(|| {
                    Error::Corrupt("replication.json: role 'replica' requires a primary".into())
                })?;
                Ok(Role::Replica { primary })
            }
            other => Err(Error::Unsupported(format!(
                "replication.json: unknown role '{other}'"
            ))),
        }
    }

    pub fn set_role(&mut self, role: &Role) {
        self.role = role.as_str().to_string();
        self.primary = role.primary_ref().cloned();
    }

    /// Record a durable `(stream_pos, record_hash)` pair, keeping the bounded ring trimmed.
    pub fn note_record_hash(&mut self, stream_pos: u64, hash: [u8; 32]) {
        let hex = hex_encode(&hash);
        if stream_pos >= self.applied_stream_pos {
            self.applied_stream_pos = stream_pos;
            self.last_record_hash = Some(hex.clone());
        }
        self.record_hashes.insert(stream_pos, hex);
        while self.record_hashes.len() > MAX_RETAINED_RECORD_HASHES {
            if let Some(&oldest) = self.record_hashes.keys().next() {
                self.record_hashes.remove(&oldest);
            }
        }
    }

    /// Decode `last_record_hash` as 32 bytes if present.
    pub fn last_hash_bytes(&self) -> Result<Option<[u8; 32]>> {
        self.last_record_hash
            .as_deref()
            .map(hex_decode_32)
            .transpose()
    }

    /// Remove retained record hashes at or below `max_pos` when a same-head replacement
    /// supersedes earlier divergent history, so cascade resolution never reads stale anchors.
    pub fn prune_record_hashes_through(&mut self, max_pos: u64) {
        self.record_hashes.retain(|&pos, _| pos > max_pos);
        if self.applied_stream_pos <= max_pos {
            self.last_record_hash = None;
        }
    }

    /// Effective minimum local generation number eligible for historical reads on `current_gen`.
    pub fn effective_min_history_generation(&self, current_gen: &str) -> u32 {
        let mut min_gen = self.min_history_generation.unwrap_or(0);
        if let Some(pa) = &self.pending_adoption
            && pa.same_head
            && pa.target_generation == current_gen
        {
            min_gen = min_gen.max(commit::generation_number(&pa.target_generation));
        }
        min_gen
    }

    /// Look up the retained `record_hash` for a previously applied `stream_pos`.
    pub fn hash_at(&self, stream_pos: u64) -> Result<Option<[u8; 32]>> {
        if let Some(h) = self.record_hashes.get(&stream_pos) {
            return Ok(Some(hex_decode_32(h)?));
        }
        if stream_pos == self.applied_stream_pos
            && let Some(h) = &self.last_record_hash
        {
            return Ok(Some(hex_decode_32(h)?));
        }
        Ok(None)
    }
}

/// Parse `<db>/replication.json` bytes with fail-closed version checking before field
/// deserialization so newer formats are always refused as `Error::Unsupported`.
pub fn parse_replication_file(bytes: &[u8]) -> Result<ReplicationFile> {
    let raw: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|e| Error::Corrupt(format!("{REPLICATION_FILE}: invalid JSON: {e}")))?;
    let format = match raw.get("format") {
        Some(v) => v.as_u64().ok_or_else(|| {
            Error::Corrupt(format!("{REPLICATION_FILE}: format is not an integer"))
        })?,
        None => {
            return Err(Error::Corrupt(format!(
                "{REPLICATION_FILE}: missing required format field"
            )));
        }
    };
    if format != u64::from(REPLICATION_FORMAT)
        && format != u64::from(REPLICATION_FORMAT_MIXED_INTENT)
    {
        return Err(Error::Unsupported(format!(
            "{REPLICATION_FILE} has format {format}; Sparkles {} reads formats {REPLICATION_FORMAT}..={REPLICATION_FORMAT_MIXED_INTENT}",
            crate::formats::SPARKLES_VERSION
        )));
    }
    let parsed: ReplicationFile = serde_json::from_value(raw)
        .map_err(|e| Error::Corrupt(format!("{REPLICATION_FILE}: invalid contents: {e}")))?;
    // Validate role string and invariants eagerly.
    let _ = parsed.role()?;
    if let Some(h) = &parsed.last_record_hash {
        let _ = hex_decode_32(h)?;
    }
    for h in parsed.record_hashes.values() {
        let _ = hex_decode_32(h)?;
    }
    if let Some(pb) = &parsed.pending_batch {
        if format < u64::from(REPLICATION_FORMAT_MIXED_INTENT) && !pb.settings_entries.is_empty() {
            return Err(Error::Corrupt(format!(
                "{REPLICATION_FILE}: format {format} cannot contain pendingBatch.settingsEntries"
            )));
        }
        for e in &pb.entries {
            let _ = hex_decode_32(&e.record_hash)?;
            if let Some(d) = &e.digest {
                let _ = hex_decode_32(d)?;
            }
        }
        for s in &pb.settings_entries {
            let _ = hex_decode_32(&s.record_hash)?;
        }
    }
    if let Some(pa) = &parsed.pending_adoption {
        if let Some(h) = &pa.cut_record_hash {
            let _ = hex_decode_32(h)?;
        }
        for (field, name) in [
            ("rollbackCommits", pa.rollback_commits.as_deref()),
            ("rollbackAnnotations", pa.rollback_annotations.as_deref()),
        ] {
            if let Some(n) = name
                && !is_safe_root_filename(n)
            {
                return Err(Error::Corrupt(format!(
                    "{REPLICATION_FILE}: invalid {field} filename '{n}'"
                )));
            }
        }
    }
    Ok(parsed)
}

/// Read `<root>/replication.json` if it exists; returns `Ok(None)` when absent.
pub fn read_replication_file(root: &Path) -> Result<Option<ReplicationFile>> {
    match std::fs::read(root.join(REPLICATION_FILE)) {
        Ok(bytes) => parse_replication_file(&bytes).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Return the required on-disk format version for `file`: format 2 when an in-flight
/// `pendingBatch` carries `settingsEntries`, otherwise baseline format 1.
pub(crate) fn required_replication_format(file: &ReplicationFile) -> u32 {
    if file
        .pending_batch
        .as_ref()
        .is_some_and(|pb| !pb.settings_entries.is_empty())
    {
        REPLICATION_FORMAT_MIXED_INTENT
    } else {
        REPLICATION_FORMAT
    }
}

/// Atomically replace `<root>/replication.json` via temp-file write, fsync, and rename
/// without syncing the parent directory yet. Callers must call `sync_dir(root)` to make the
/// rename durable. Returning `Err` means the rename did not occur.
pub(crate) fn replace_replication_file(root: &Path, file: &ReplicationFile) -> Result<()> {
    let mut normalized = file.clone();
    normalized.format = required_replication_format(&normalized);
    let bytes = serde_json::to_vec_pretty(&normalized)
        .map_err(|e| Error::Invalid(format!("serializing {REPLICATION_FILE}: {e}")))?;
    let path = root.join(REPLICATION_FILE);
    let tmp = path.with_extension("tmp");
    crate::fsutil::replace_via(&path, &tmp, &bytes)?;
    Ok(())
}

/// Atomically write and fsync `<root>/replication.json`.
pub fn write_replication_file(root: &Path, file: &ReplicationFile) -> Result<()> {
    let mut normalized = file.clone();
    normalized.format = required_replication_format(&normalized);
    let bytes = serde_json::to_vec_pretty(&normalized)
        .map_err(|e| Error::Invalid(format!("serializing {REPLICATION_FILE}: {e}")))?;
    crate::store::write_atomic(&root.join(REPLICATION_FILE), &bytes)
}

/// A replicated commit ready to apply via [`crate::store::Store::apply_replicated`]
/// (spec F10 §2.10, §4.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplicatedCommit {
    pub commit: CommitInfo,
    pub next_bnode: u64,
    pub message: Option<Arc<str>>,
    pub digest: Option<[u8; 32]>,
    pub changes: Vec<(DiffOp, Quad)>,
}

/// Typed payload of a versioned F10 replication envelope (spec F10 §13.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnvelopeVariant {
    /// Standard data commit carrying exact net quad deltas.
    DataCommit(ReplicatedCommit),
    /// Bulk commit signalling the follower to perform a verified generation copy
    /// (`H transfer "copy"`), carrying commit metadata and zero quad rows.
    BulkCopy {
        commit: CommitInfo,
        next_bnode: u64,
        message: Option<Arc<str>>,
        digest: Option<[u8; 32]>,
    },
    /// Settings transition marker on the causal stream.
    SettingsUpdate {
        settings_tag: String,
        changed_files: Vec<String>,
    },
}

/// Versioned F10 replication envelope (`replication-record` format 1) with unconditional
/// `recordHash` chain verification (spec F10 §13.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplicationEnvelope {
    pub format: u32,
    pub dataset_id: uuid::Uuid,
    pub branch_id: uuid::Uuid,
    pub stream_pos: u64,
    pub parent_record_hash: [u8; 32],
    pub record_hash: [u8; 32],
    /// Canonical SHA-256 of streamed net quad changes on a streamed bulk `DataCommit`,
    /// verifying streamed quads without making `record_hash` depend on transfer mode.
    pub payload_hash: Option<[u8; 32]>,
    pub variant: EnvelopeVariant,
}

impl ReplicationEnvelope {
    /// Build a format-1 `DataCommit` envelope and compute its canonical `record_hash`.
    pub fn data_commit(
        dataset_id: uuid::Uuid,
        stream_pos: u64,
        parent_record_hash: [u8; 32],
        commit: ReplicatedCommit,
    ) -> Self {
        let payload_hash = if commit.commit.bulk {
            Some(compute_changes_hash(&commit.changes))
        } else {
            None
        };
        let variant = EnvelopeVariant::DataCommit(commit);
        let record_hash = compute_envelope_hash(
            REPLICATION_RECORD_FORMAT,
            dataset_id,
            dataset_id,
            stream_pos,
            parent_record_hash,
            &variant,
        );
        Self {
            format: REPLICATION_RECORD_FORMAT,
            dataset_id,
            branch_id: dataset_id,
            stream_pos,
            parent_record_hash,
            record_hash,
            payload_hash,
            variant,
        }
    }

    /// Build a format-1 `BulkCopy` envelope and compute its canonical `record_hash`.
    pub fn bulk_copy(
        dataset_id: uuid::Uuid,
        stream_pos: u64,
        parent_record_hash: [u8; 32],
        commit: CommitInfo,
        next_bnode: u64,
        message: Option<Arc<str>>,
        digest: Option<[u8; 32]>,
    ) -> Self {
        let variant = EnvelopeVariant::BulkCopy {
            commit,
            next_bnode,
            message,
            digest,
        };
        let record_hash = compute_envelope_hash(
            REPLICATION_RECORD_FORMAT,
            dataset_id,
            dataset_id,
            stream_pos,
            parent_record_hash,
            &variant,
        );
        Self {
            format: REPLICATION_RECORD_FORMAT,
            dataset_id,
            branch_id: dataset_id,
            stream_pos,
            parent_record_hash,
            record_hash,
            payload_hash: None,
            variant,
        }
    }

    /// Build a format-1 `SettingsUpdate` envelope and compute its canonical `record_hash`.
    pub fn settings_update(
        dataset_id: uuid::Uuid,
        stream_pos: u64,
        parent_record_hash: [u8; 32],
        settings_tag: String,
        changed_files: Vec<String>,
    ) -> Self {
        let variant = EnvelopeVariant::SettingsUpdate {
            settings_tag,
            changed_files,
        };
        let record_hash = compute_envelope_hash(
            REPLICATION_RECORD_FORMAT,
            dataset_id,
            dataset_id,
            stream_pos,
            parent_record_hash,
            &variant,
        );
        Self {
            format: REPLICATION_RECORD_FORMAT,
            dataset_id,
            branch_id: dataset_id,
            stream_pos,
            parent_record_hash,
            record_hash,
            payload_hash: None,
            variant,
        }
    }

    /// Verify format version, canonical `record_hash`, and bulk `payload_hash` if applicable.
    pub fn verify(&self) -> Result<()> {
        if self.format != REPLICATION_RECORD_FORMAT {
            return Err(Error::Unsupported(format!(
                "replication-record format {}; Sparkles {} reads format {REPLICATION_RECORD_FORMAT}",
                self.format,
                crate::formats::SPARKLES_VERSION
            )));
        }
        let expected = compute_envelope_hash(
            self.format,
            self.dataset_id,
            self.branch_id,
            self.stream_pos,
            self.parent_record_hash,
            &self.variant,
        );
        if expected != self.record_hash {
            return Err(Error::Diverged(format!(
                "recordHash mismatch at streamPos {} (expected {}, got {})",
                self.stream_pos,
                hex_encode(&expected),
                hex_encode(&self.record_hash)
            )));
        }
        if let EnvelopeVariant::DataCommit(rc) = &self.variant
            && rc.commit.bulk
            && let Some(ph) = self.payload_hash
        {
            let actual = compute_changes_hash(&rc.changes);
            if actual != ph {
                return Err(Error::Diverged(format!(
                    "payloadHash mismatch on streamed bulk commit {} (expected {}, got {})",
                    rc.commit.seq,
                    hex_encode(&ph),
                    hex_encode(&actual)
                )));
            }
        }
        Ok(())
    }

    /// The commit sequence for data/bulk envelopes.
    pub fn commit_seq(&self) -> Option<u64> {
        match &self.variant {
            EnvelopeVariant::DataCommit(c) => Some(c.commit.seq),
            EnvelopeVariant::BulkCopy { commit, .. } => Some(commit.seq),
            EnvelopeVariant::SettingsUpdate { .. } => None,
        }
    }
}

/// Compute the canonical domain-separated SHA-256 hash of a commit's net quad changes.
pub fn compute_changes_hash(changes: &[(DiffOp, Quad)]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"sparkles-replication-changes-v1\0");
    let mut canonical: Vec<(u8, String)> = changes
        .iter()
        .map(|(op, q)| {
            let tag = match op {
                DiffOp::Remove => 0u8,
                DiffOp::Add => 1u8,
            };
            (tag, canonical_quad_string(q))
        })
        .collect();
    canonical.sort_unstable();
    h.update((canonical.len() as u64).to_le_bytes());
    for (tag, line) in canonical {
        h.update([tag]);
        h.update((line.len() as u64).to_le_bytes());
        h.update(line.as_bytes());
    }
    h.finalize().into()
}

/// Compute a deterministic cut anchor `recordHash` for a capture taken at commit `seq` when
/// earlier history was compacted before any replication hash chain was anchored.
pub fn compute_cut_anchor_hash(
    dataset_id: uuid::Uuid,
    commit: &CommitInfo,
    next_bnode: u64,
    message: Option<&str>,
    digest: Option<[u8; 32]>,
) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"sparkles-replication-cut-anchor-v1\0");
    h.update(REPLICATION_RECORD_FORMAT.to_le_bytes());
    h.update(dataset_id.as_bytes());
    hash_commit_meta(&mut h, commit, next_bnode, message, digest);
    h.finalize().into()
}

/// Compute the canonical domain-separated SHA-256 `recordHash` for an envelope.
///
/// Computed unconditionally even when optional F06 commit digest chaining is disabled.
/// Bulk commits hash identically under both `BulkCopy` and streamed `DataCommit` modes so
/// followers using different bulk modes share one canonical chain.
pub fn compute_envelope_hash(
    format: u32,
    dataset_id: uuid::Uuid,
    branch_id: uuid::Uuid,
    stream_pos: u64,
    parent_record_hash: [u8; 32],
    variant: &EnvelopeVariant,
) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"sparkles-replication-record-v1\0");
    h.update(format.to_le_bytes());
    h.update(dataset_id.as_bytes());
    h.update(branch_id.as_bytes());
    h.update(stream_pos.to_le_bytes());
    h.update(parent_record_hash);

    match variant {
        EnvelopeVariant::DataCommit(rc) if rc.commit.bulk => {
            // Transfer-mode-independent canonical identity for bulk commits (matches BulkCopy).
            h.update([2u8]);
            hash_commit_meta(
                &mut h,
                &rc.commit,
                rc.next_bnode,
                rc.message.as_deref(),
                rc.digest,
            );
        }
        EnvelopeVariant::DataCommit(rc) => {
            h.update([1u8]);
            hash_commit_meta(
                &mut h,
                &rc.commit,
                rc.next_bnode,
                rc.message.as_deref(),
                rc.digest,
            );
            // Canonicalize quad changes: deletions before additions, sorted by N-Quads representation.
            let mut canonical: Vec<(u8, String)> = rc
                .changes
                .iter()
                .map(|(op, q)| {
                    let tag = match op {
                        DiffOp::Remove => 0u8,
                        DiffOp::Add => 1u8,
                    };
                    (tag, canonical_quad_string(q))
                })
                .collect();
            canonical.sort_unstable();
            h.update((canonical.len() as u64).to_le_bytes());
            for (tag, line) in canonical {
                h.update([tag]);
                h.update((line.len() as u64).to_le_bytes());
                h.update(line.as_bytes());
            }
        }
        EnvelopeVariant::BulkCopy {
            commit,
            next_bnode,
            message,
            digest,
        } => {
            h.update([2u8]);
            hash_commit_meta(&mut h, commit, *next_bnode, message.as_deref(), *digest);
        }
        EnvelopeVariant::SettingsUpdate {
            settings_tag,
            changed_files,
        } => {
            h.update([3u8]);
            h.update((settings_tag.len() as u64).to_le_bytes());
            h.update(settings_tag.as_bytes());
            h.update((changed_files.len() as u64).to_le_bytes());
            for f in changed_files {
                h.update((f.len() as u64).to_le_bytes());
                h.update(f.as_bytes());
            }
        }
    }
    h.finalize().into()
}

/// Where a commit's canonical metadata goes: a hash of format 1, or the payload of format 2.
trait MetaSink {
    fn put(&mut self, bytes: &[u8]);
}

impl MetaSink for Sha256 {
    fn put(&mut self, bytes: &[u8]) {
        Digest::update(self, bytes);
    }
}

fn hash_commit_meta(
    h: &mut impl MetaSink,
    c: &CommitInfo,
    next_bnode: u64,
    message: Option<&str>,
    digest: Option<[u8; 32]>,
) {
    h.put(&c.seq.to_le_bytes());
    h.put(&c.timestamp_ms.to_le_bytes());
    h.put(&[c.kind.code()]);
    h.put(&c.inserted.to_le_bytes());
    h.put(&c.deleted.to_le_bytes());
    h.put(&c.quads.to_le_bytes());
    let mut flags = 0u8;
    if c.exact {
        flags |= 1;
    }
    if c.bulk {
        flags |= 2;
    }
    if c.unvalidated {
        flags |= 4;
    }
    h.put(&[flags]);
    h.put(&next_bnode.to_le_bytes());
    match message {
        Some(m) => {
            h.put(&[1u8]);
            h.put(&(m.len() as u64).to_le_bytes());
            h.put(m.as_bytes());
        }
        None => h.put(&[0u8]),
    }
    match digest {
        Some(d) => {
            h.put(&[1u8]);
            h.put(&d);
        }
        None => h.put(&[0u8]),
    }
}

fn canonical_quad_string(q: &Quad) -> String {
    let mut out = String::new();
    write_canonical_subject(&mut out, &q.subject);
    out.push(' ');
    out.push_str(&q.predicate.to_string());
    out.push(' ');
    write_canonical_term(&mut out, &q.object);
    match &q.graph_name {
        GraphName::DefaultGraph => {}
        GraphName::NamedNode(n) => {
            out.push(' ');
            out.push_str(&n.to_string());
        }
        GraphName::BlankNode(b) => {
            out.push_str(" _:");
            out.push_str(b.as_str());
        }
    }
    out
}

fn write_canonical_subject(out: &mut String, s: &NamedOrBlankNode) {
    match s {
        NamedOrBlankNode::NamedNode(n) => out.push_str(&n.to_string()),
        NamedOrBlankNode::BlankNode(b) => {
            out.push_str("_:");
            out.push_str(b.as_str());
        }
    }
}

fn write_canonical_term(out: &mut String, t: &Term) {
    match t {
        Term::NamedNode(n) => out.push_str(&n.to_string()),
        Term::BlankNode(b) => {
            out.push_str("_:");
            out.push_str(b.as_str());
        }
        Term::Literal(l) => out.push_str(&l.to_string()),
        Term::Triple(tr) => {
            out.push_str("<<( ");
            write_canonical_subject(out, &tr.subject);
            out.push(' ');
            out.push_str(&tr.predicate.to_string());
            out.push(' ');
            write_canonical_term(out, &tr.object);
            out.push_str(" )>>");
        }
    }
}

// ------------------------------------------------ RDF Patch wire encoding/decoding ----

fn xsd_integer(n: u64) -> Term {
    Term::Literal(Literal::new_typed_literal(
        n.to_string(),
        NamedNode::new_unchecked("http://www.w3.org/2001/XMLSchema#integer"),
    ))
}

fn xsd_datetime(ms: i64) -> Term {
    Term::Literal(Literal::new_typed_literal(
        commit::rfc3339_ms(ms),
        NamedNode::new_unchecked("http://www.w3.org/2001/XMLSchema#dateTime"),
    ))
}

fn xsd_string(s: &str) -> Term {
    Term::Literal(Literal::new_simple_literal(s))
}

/// Format commit flags as space-separated tokens per spec F10 §2.3.1.
pub fn format_commit_flags(c: &CommitInfo) -> String {
    let mut parts = Vec::new();
    if c.exact {
        parts.push("exact");
    }
    if c.bulk {
        parts.push("bulk");
    }
    if c.unvalidated {
        parts.push("unvalidated");
    }
    parts.join(" ")
}

/// Encode a single [`ReplicationEnvelope`] into an RDF Patch stream (text or binary).
pub fn write_envelope<W: Write>(
    w: &mut PatchWriter<W>,
    env: &ReplicationEnvelope,
) -> std::io::Result<()> {
    match &env.variant {
        EnvelopeVariant::DataCommit(rc) => {
            write_commit_headers(
                w,
                env,
                &rc.commit,
                rc.next_bnode,
                rc.message.as_deref(),
                rc.digest,
                false,
            )?;
            w.begin()?;
            for (op, q) in &rc.changes {
                w.change(*op, q)?;
            }
            w.commit()?;
        }
        EnvelopeVariant::BulkCopy {
            commit,
            next_bnode,
            message,
            digest,
        } => {
            write_commit_headers(
                w,
                env,
                commit,
                *next_bnode,
                message.as_deref(),
                *digest,
                true,
            )?;
            // Segment boundary delineates a transaction-less bulk copy patch in multi-patch streams.
            w.row(&PatchRow::Segment)?;
        }
        EnvelopeVariant::SettingsUpdate {
            settings_tag,
            changed_files,
        } => {
            w.header_term("replicationFormat", &xsd_integer(u64::from(env.format)))?;
            w.header_term("datasetId", &xsd_string(&env.dataset_id.to_string()))?;
            w.header_term("streamPos", &xsd_integer(env.stream_pos))?;
            w.header_term("recordHash", &xsd_string(&hex_encode(&env.record_hash)))?;
            w.header_term(
                "parentRecordHash",
                &xsd_string(&hex_encode(&env.parent_record_hash)),
            )?;
            w.header_term("variant", &xsd_string("settings-update"))?;
            w.header_term("settingsTag", &xsd_string(settings_tag))?;
            if !changed_files.is_empty() {
                w.header_term("changedFiles", &xsd_string(&changed_files.join(",")))?;
            }
            w.row(&PatchRow::Segment)?;
        }
    }
    Ok(())
}

fn write_commit_headers<W: Write>(
    w: &mut PatchWriter<W>,
    env: &ReplicationEnvelope,
    c: &CommitInfo,
    next_bnode: u64,
    message: Option<&str>,
    digest: Option<[u8; 32]>,
    bulk_copy: bool,
) -> std::io::Result<()> {
    w.header("id", &commit_iri(env.dataset_id, c.seq))?;
    if let Some(prev) = c.parent() {
        w.header("prev", &commit_iri(env.dataset_id, prev))?;
    }
    w.header_term("replicationFormat", &xsd_integer(u64::from(env.format)))?;
    w.header_term("streamPos", &xsd_integer(env.stream_pos))?;
    w.header_term("recordHash", &xsd_string(&hex_encode(&env.record_hash)))?;
    w.header_term(
        "parentRecordHash",
        &xsd_string(&hex_encode(&env.parent_record_hash)),
    )?;
    if let Some(ph) = env.payload_hash {
        w.header_term("payloadHash", &xsd_string(&hex_encode(&ph)))?;
    }
    w.header_term("timestamp", &xsd_datetime(c.timestamp_ms))?;
    w.header_term("kind", &xsd_string(c.kind.name()))?;
    w.header_term("inserted", &xsd_integer(c.inserted))?;
    w.header_term("deleted", &xsd_integer(c.deleted))?;
    w.header_term("quads", &xsd_integer(c.quads))?;
    let flags = format_commit_flags(c);
    if !flags.is_empty() {
        w.header_term("flags", &xsd_string(&flags))?;
    }
    w.header_term("nextBnode", &xsd_integer(next_bnode))?;
    if let Some(m) = message {
        w.header_term("message", &xsd_string(m))?;
    }
    if let Some(d) = digest {
        w.header_term("digest", &xsd_string(&hex_encode(&d)))?;
    }
    if bulk_copy {
        w.header_term("transfer", &xsd_string("copy"))?;
    }
    Ok(())
}

/// How an envelope terminated in the strict replication patch grammar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EnvelopeBoundary {
    /// Terminated by `TX ... TC` (valid only for `DataCommit`).
    Transaction,
    /// Terminated by `Z` segment marker without a transaction (valid only for `BulkCopy` / `SettingsUpdate`).
    Segment,
}

/// Decode a multi-patch replication stream (text or binary RDF Patch) into validated
/// [`ReplicationEnvelope`]s, enforcing the strict versioned replication grammar and
/// refusing unknown `replicationFormat` versions, duplicate headers, missing anchors,
/// incomplete transactions, or disallowed row kinds immediately.
pub fn read_envelopes<R: Read>(
    reader: R,
    binary: bool,
    fallback_dataset_id: uuid::Uuid,
) -> Result<Vec<ReplicationEnvelope>> {
    let patch_reader = PatchReader::new(reader, binary);
    let mut out = Vec::new();
    let mut headers: BTreeMap<String, Term> = BTreeMap::new();
    let mut changes: Vec<(DiffOp, Quad)> = Vec::new();
    let mut in_txn = false;

    for row_res in patch_reader {
        let row = row_res?;
        match row {
            PatchRow::Header(k, v) => {
                if in_txn {
                    return Err(Error::Corrupt(format!(
                        "replication stream: header '{k}' is not permitted inside TX..TC"
                    )));
                }
                if headers.insert(k.clone(), v).is_some() {
                    return Err(Error::Corrupt(format!(
                        "replication stream: duplicate header '{k}'"
                    )));
                }
            }
            PatchRow::Begin => {
                if in_txn {
                    return Err(Error::Corrupt(
                        "replication stream: nested TX is not permitted".into(),
                    ));
                }
                if headers.is_empty() {
                    return Err(Error::Corrupt(
                        "replication stream: TX without preceding envelope headers".into(),
                    ));
                }
                in_txn = true;
            }
            PatchRow::Add(q) => {
                if !in_txn {
                    return Err(Error::Corrupt(
                        "replication stream: A row outside TX..TC".into(),
                    ));
                }
                changes.push((DiffOp::Add, q));
            }
            PatchRow::Delete(q) => {
                if !in_txn {
                    return Err(Error::Corrupt(
                        "replication stream: D row outside TX..TC".into(),
                    ));
                }
                changes.push((DiffOp::Remove, q));
            }
            PatchRow::Commit => {
                if !in_txn {
                    return Err(Error::Corrupt(
                        "replication stream: TC without matching TX".into(),
                    ));
                }
                in_txn = false;
                let env = build_envelope_from_patch(
                    std::mem::take(&mut headers),
                    std::mem::take(&mut changes),
                    EnvelopeBoundary::Transaction,
                    fallback_dataset_id,
                )?;
                out.push(env);
            }
            PatchRow::Segment => {
                if in_txn {
                    return Err(Error::Corrupt(
                        "replication stream: segment marker Z inside TX..TC".into(),
                    ));
                }
                if headers.is_empty() {
                    return Err(Error::Corrupt(
                        "replication stream: unexpected empty segment marker Z".into(),
                    ));
                }
                let env = build_envelope_from_patch(
                    std::mem::take(&mut headers),
                    std::mem::take(&mut changes),
                    EnvelopeBoundary::Segment,
                    fallback_dataset_id,
                )?;
                out.push(env);
            }
            PatchRow::Abort => {
                return Err(Error::Corrupt(
                    "replication stream contained an aborted transaction (TA)".into(),
                ));
            }
            PatchRow::PrefixSet(_, _) | PatchRow::PrefixRemove(_) => {
                return Err(Error::Corrupt(
                    "replication stream: prefix rows (PA/PD) are not permitted in versioned replication envelopes".into(),
                ));
            }
        }
    }
    if in_txn {
        return Err(Error::Corrupt(
            "replication stream ended mid-transaction (missing TC)".into(),
        ));
    }
    if !headers.is_empty() || !changes.is_empty() {
        return Err(Error::Corrupt(
            "replication stream ended with an incomplete envelope (missing TC or Z)".into(),
        ));
    }
    Ok(out)
}

fn term_str(t: &Term) -> Option<&str> {
    match t {
        Term::Literal(l) => Some(l.value()),
        Term::NamedNode(n) => Some(n.as_str()),
        Term::BlankNode(b) => Some(b.as_str()),
        Term::Triple(_) => None,
    }
}

fn term_u64(t: &Term) -> Option<u64> {
    term_str(t)?.parse().ok()
}

fn build_envelope_from_patch(
    headers: BTreeMap<String, Term>,
    changes: Vec<(DiffOp, Quad)>,
    boundary: EnvelopeBoundary,
    fallback_dataset_id: uuid::Uuid,
) -> Result<ReplicationEnvelope> {
    let format = match headers.get("replicationFormat") {
        Some(t) => {
            let v = term_u64(t).ok_or_else(|| {
                Error::Corrupt("replication stream: invalid replicationFormat header".into())
            })?;
            if v != u64::from(REPLICATION_RECORD_FORMAT) {
                return Err(Error::Unsupported(format!(
                    "replication-record format {v}; Sparkles {} reads format {REPLICATION_RECORD_FORMAT}",
                    crate::formats::SPARKLES_VERSION
                )));
            }
            v as u32
        }
        None => {
            return Err(Error::Corrupt(
                "replication stream: missing required replicationFormat header".into(),
            ));
        }
    };

    let stream_pos = headers
        .get("streamPos")
        .and_then(term_u64)
        .ok_or_else(|| Error::Corrupt("replication envelope missing required streamPos".into()))?;
    let record_hash = hex_decode_32(headers.get("recordHash").and_then(term_str).ok_or_else(
        || Error::Corrupt("replication envelope missing required recordHash".into()),
    )?)?;
    let parent_record_hash = hex_decode_32(
        headers
            .get("parentRecordHash")
            .and_then(term_str)
            .ok_or_else(|| {
                Error::Corrupt("replication envelope missing required parentRecordHash".into())
            })?,
    )?;

    if let Some(variant_name) = headers.get("variant").and_then(term_str) {
        if variant_name != "settings-update" {
            return Err(Error::Unsupported(format!(
                "replication stream: unsupported envelope variant '{variant_name}'"
            )));
        }
        if boundary != EnvelopeBoundary::Segment || !changes.is_empty() {
            return Err(Error::Corrupt(
                "settings-update envelope must be terminated by Z and carry no transaction rows"
                    .into(),
            ));
        }
        let dataset_id = match headers.get("datasetId").and_then(term_str) {
            Some(s) => uuid::Uuid::parse_str(s)
                .map_err(|_| Error::Corrupt(format!("settings-update invalid datasetId '{s}'")))?,
            None => fallback_dataset_id,
        };
        let settings_tag = headers
            .get("settingsTag")
            .and_then(term_str)
            .ok_or_else(|| Error::Corrupt("settings-update missing settingsTag".into()))?
            .to_string();
        let changed_files = headers
            .get("changedFiles")
            .and_then(term_str)
            .map(|s| {
                s.split(',')
                    .filter(|p| !p.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let env = ReplicationEnvelope {
            format,
            dataset_id,
            branch_id: dataset_id,
            stream_pos,
            parent_record_hash,
            record_hash,
            payload_hash: None,
            variant: EnvelopeVariant::SettingsUpdate {
                settings_tag,
                changed_files,
            },
        };
        env.verify()?;
        return Ok(env);
    }

    let id_iri = headers
        .get("id")
        .and_then(term_str)
        .ok_or_else(|| Error::Corrupt("replication patch missing H id header".into()))?;
    let (dataset_id, seq) = parse_commit_iri(id_iri)
        .ok_or_else(|| Error::Corrupt(format!("invalid replication commit IRI '{id_iri}'")))?;
    if seq == 0 {
        return Err(Error::Corrupt(
            "replication stream: commit seq 0 cannot be transmitted as a delta envelope".into(),
        ));
    }
    let prev_iri = headers
        .get("prev")
        .and_then(term_str)
        .ok_or_else(|| Error::Corrupt(format!("commit {seq}: missing required H prev header")))?;
    let (prev_ds, prev_seq) = parse_commit_iri(prev_iri)
        .ok_or_else(|| Error::Corrupt(format!("commit {seq}: invalid H prev IRI '{prev_iri}'")))?;
    if prev_ds != dataset_id {
        return Err(Error::Corrupt(format!(
            "commit {seq}: H prev dataset {prev_ds} does not match H id dataset {dataset_id}"
        )));
    }
    if prev_seq != seq - 1 {
        return Err(Error::Corrupt(format!(
            "commit {seq}: H prev commit {prev_seq} does not equal expected parent {}",
            seq - 1
        )));
    }

    let timestamp_ms = headers
        .get("timestamp")
        .and_then(term_str)
        .and_then(commit::parse_rfc3339_offset)
        .ok_or_else(|| Error::Corrupt(format!("commit {seq}: missing or invalid timestamp")))?;
    let kind_str = headers
        .get("kind")
        .and_then(term_str)
        .ok_or_else(|| Error::Corrupt(format!("commit {seq}: missing required kind header")))?;
    let kind = CommitKind::from_name(kind_str)
        .ok_or_else(|| Error::Corrupt(format!("commit {seq}: unknown kind '{kind_str}'")))?;
    let inserted = headers
        .get("inserted")
        .and_then(term_u64)
        .ok_or_else(|| Error::Corrupt(format!("commit {seq}: missing inserted count")))?;
    let deleted = headers
        .get("deleted")
        .and_then(term_u64)
        .ok_or_else(|| Error::Corrupt(format!("commit {seq}: missing deleted count")))?;
    let quads = headers
        .get("quads")
        .and_then(term_u64)
        .ok_or_else(|| Error::Corrupt(format!("commit {seq}: missing quads count")))?;
    let next_bnode = headers
        .get("nextBnode")
        .and_then(term_u64)
        .ok_or_else(|| Error::Corrupt(format!("commit {seq}: missing nextBnode")))?;
    let flags_str = headers.get("flags").and_then(term_str).unwrap_or("");
    let mut exact = false;
    let mut bulk = false;
    let mut unvalidated = false;
    for tok in flags_str.split_whitespace() {
        match tok {
            "exact" => exact = true,
            "bulk" => bulk = true,
            "unvalidated" => unvalidated = true,
            other => {
                return Err(Error::Corrupt(format!(
                    "commit {seq}: unknown flag token '{other}'"
                )));
            }
        }
    }
    let message = headers
        .get("message")
        .and_then(term_str)
        .map(Arc::<str>::from);
    let digest = headers
        .get("digest")
        .and_then(term_str)
        .map(hex_decode_32)
        .transpose()?;
    let payload_hash = headers
        .get("payloadHash")
        .and_then(term_str)
        .map(hex_decode_32)
        .transpose()?;
    let transfer_copy = match headers.get("transfer").and_then(term_str) {
        None => false,
        Some("copy") => true,
        Some(other) => {
            return Err(Error::Corrupt(format!(
                "commit {seq}: unknown transfer mode '{other}'"
            )));
        }
    };

    let commit = CommitInfo {
        seq,
        timestamp_ms,
        kind,
        inserted,
        deleted,
        quads,
        generation: 0,
        bulk,
        exact,
        reconstructed: false,
        default_graph: true,
        unvalidated,
    };

    let variant = if transfer_copy {
        if boundary != EnvelopeBoundary::Segment || !changes.is_empty() {
            return Err(Error::Corrupt(format!(
                "commit {seq}: transfer=copy envelope must terminate with Z and carry no transaction rows"
            )));
        }
        if !bulk {
            return Err(Error::Corrupt(format!(
                "commit {seq}: transfer=copy requires the bulk flag"
            )));
        }
        EnvelopeVariant::BulkCopy {
            commit,
            next_bnode,
            message,
            digest,
        }
    } else {
        if boundary != EnvelopeBoundary::Transaction {
            return Err(Error::Corrupt(format!(
                "commit {seq}: data commit envelope must be framed by TX..TC"
            )));
        }
        if bulk && payload_hash.is_none() {
            return Err(Error::Corrupt(format!(
                "commit {seq}: streamed bulk commit missing required payloadHash header"
            )));
        }
        EnvelopeVariant::DataCommit(ReplicatedCommit {
            commit,
            next_bnode,
            message,
            digest,
            changes,
        })
    };

    let env = ReplicationEnvelope {
        format,
        dataset_id,
        branch_id: dataset_id,
        stream_pos,
        parent_record_hash,
        record_hash,
        payload_hash,
        variant,
    };
    env.verify()?;
    Ok(env)
}

// ------------------------------------------------ Capture manifest & validation -------

/// Capture manifest returned by `POST /$/replication/{ds}/captures` (spec F10 §2.3.2, §13.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureManifest {
    pub format: u32,
    pub capture_kind: String,
    #[serde(default)]
    pub requires: Vec<String>,
    pub minimum_reader: u32,
    pub id: String,
    pub expires: String,
    pub dataset: CaptureDatasetInfo,
    pub commit: CaptureCommitInfo,
    pub generation: String,
    pub index_format: u32,
    #[serde(default)]
    pub index_features: Vec<String>,
    pub piece_bytes: u64,
    /// Last applied/cut `streamPos` and `recordHash` when known.
    #[serde(default)]
    pub cut_stream_pos: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut_record_hash: Option<String>,
    pub files: Vec<CaptureFileEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureDatasetInfo {
    pub name: String,
    pub id: uuid::Uuid,
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureCommitInfo {
    pub seq: u64,
    pub timestamp: String,
    pub kind: String,
    pub inserted: u64,
    pub deleted: u64,
    pub quads: u64,
    pub bulk: bool,
    pub exact: bool,
    #[serde(default)]
    pub unvalidated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureFileEntry {
    pub path: String,
    pub kind: String,
    pub size: u64,
}

impl CaptureManifest {
    /// Bind a freshly downloaded, piece-verified capture before writable recovery.
    pub fn validate_staged(&self, root: &Path) -> Result<()> {
        self.validate()?;
        let (generation, meta, reader) = staged_index(root)?;
        if generation != self.generation
            || commit::read_dataset_file(root)? != Some(self.dataset.id)
        {
            return Err(Error::Corrupt(
                "capture identity or CURRENT disagrees with manifest".into(),
            ));
        }
        // Only old producers used this exact placeholder triple. Their files
        // still have to pass every check, including the actual dataset floor.
        let legacy = self.index_format == 5
            && self.minimum_reader == 5
            && self.index_features.is_empty()
            && matches!(meta.format_version, 5 | 6)
            && reader <= crate::format6::BP128_READER;
        if !legacy
            && (self.index_format != meta.format_version
                || self.index_features != meta.features
                || self.minimum_reader != reader)
        {
            return Err(Error::Corrupt(
                "capture index or reader disagrees with manifest".into(),
            ));
        }
        self.validate_inventory(root, &meta)?;
        crate::formats::check_dataset_dir(root)?;
        let (report, checked) =
            crate::check::check_with_metadata(root, &crate::check::CheckOptions { quick: true })?;
        if report.status == crate::check::Status::Error {
            return Err(Error::Corrupt(format!(
                "invalid staged capture: {}",
                report.to_text()
            )));
        }
        // Every authenticated history member had to be present in the exact
        // directory inventory. Equal counts therefore exclude even a surplus
        // member with a valid lineage or imported-source path.
        let history_files = self
            .files
            .iter()
            .filter(|f| f.path.starts_with("evidence-history/"))
            .count();
        if history_files as u64 != checked.history_files {
            return Err(Error::Corrupt(
                "capture configuration history inventory mismatch".into(),
            ));
        }
        // With no replay, open uses commit.json as the head. After replay the
        // base still describes the index, while the catalog includes deltas.
        let base = checked
            .base
            .ok_or_else(|| Error::Corrupt("missing staged base commit".into()))?;
        if base.quads != meta.quads
            || (base.seq == self.commit.seq && base.quads != self.commit.quads)
        {
            return Err(Error::Corrupt(
                "staged base commit disagrees with index or manifest".into(),
            ));
        }
        let path = root.join("commits.bin");
        let head =
            commit::walk_catalog_with(&path, &mut crate::budgeted::Unlimited, |_, _| Ok(()))?;
        let size = std::fs::metadata(path)?.len();
        if report.head != Some(self.commit.seq)
            || !matches!(head, Some((id, first, Some(h))) if id == self.dataset.id
                && h.seq == self.commit.seq && h.quads == self.commit.quads
                && (h.seq - first + 2).checked_mul(commit::REC as u64) == Some(size))
        {
            return Err(Error::Corrupt(
                "staged capture head disagrees with manifest".into(),
            ));
        }
        Ok(())
    }

    fn validate_inventory(&self, root: &Path, meta: &crate::builder::IndexMeta) -> Result<()> {
        use std::collections::BTreeSet;
        let prefix = format!("{}/", self.generation);
        let mut members = BTreeSet::new();
        let mut files = BTreeSet::new();
        let mut dirs = BTreeSet::new();
        for entry in &self.files {
            let path = entry.path.as_str();
            if let Some(name) = path.strip_prefix(&prefix) {
                members.insert(name);
            } else if !crate::store::BackupCapture::replication_payload(path)
                // an older primary sends its validation record, which the replica drops
                && !crate::guard::quality::is_record(path)
            {
                return Err(Error::Corrupt(format!("unexpected capture payload {path}")));
            }
            files.insert(path);
            for (i, _) in path.match_indices('/') {
                dirs.insert(&path[..i]);
            }
        }
        // Walk only declared directories. Reject links and surplus entries
        // even if the corresponding manifest was itself complete.
        let mut pending = vec![String::new()];
        while let Some(prefix) = pending.pop() {
            for entry in std::fs::read_dir(root.join(&prefix))? {
                let entry = entry?;
                let name = entry
                    .file_name()
                    .into_string()
                    .map_err(|_| Error::Corrupt("non-UTF-8 capture member".into()))?;
                let path = format!("{prefix}{name}");
                let kind = entry.file_type()?;
                if kind.is_dir() && dirs.remove(path.as_str()) {
                    pending.push(format!("{path}/"));
                } else if !kind.is_file() || !files.remove(path.as_str()) {
                    return Err(Error::Corrupt(format!("unexpected staged member {path}")));
                }
            }
        }
        if !files.is_empty() || !dirs.is_empty() {
            return Err(Error::Corrupt("incomplete staged capture".into()));
        }
        for entry in &self.files {
            if std::fs::metadata(root.join(&entry.path))?.len() != entry.size {
                return Err(Error::Corrupt(format!(
                    "capture size mismatch for {}",
                    entry.path
                )));
            }
        }

        let mut expected = BTreeSet::<String>::new();
        if let Some(d) = &meta.directory {
            expected.extend(d.files().into_iter().map(|(name, _)| name));
        } else {
            for perm in crate::index::Perm::ALL {
                for ext in ["dat", "meta", "seg"] {
                    expected.insert(format!("{}.{ext}", perm.name()));
                }
            }
            expected
                .extend(["stats.json", "vocab.dat", "vocab.off", "vocab.idx"].map(String::from));
            if meta.has_feature(crate::builder::FEATURE_FSST_VOCAB) {
                expected.insert("vocab.fsst".into());
            }
            if meta.patterns.as_ref().is_some_and(|p| p.format != 0) {
                expected.insert("patterns.bin".into());
            }
            if meta.reifiers.as_ref().is_some_and(|r| r.bytes != 0) {
                expected.insert("reifiers.bin".into());
            }
            for name in ["stats.bin", "vocab.num"] {
                if members.contains(name) {
                    expected.insert(name.into());
                }
            }
        }
        expected.extend(["meta.json", "commit.json", "wal.log"].map(String::from));
        if members.contains("delta.vocab") {
            expected.insert("delta.vocab".into());
        }
        if !expected.iter().map(String::as_str).eq(members) {
            return Err(Error::Corrupt(
                "capture generation inventory mismatch".into(),
            ));
        }
        Ok(())
    }

    /// Total declared bytes across all files in this capture manifest, refusing overflow.
    pub fn total_bytes(&self) -> Result<u64> {
        let mut total = 0u64;
        for f in &self.files {
            total = total.checked_add(f.size).ok_or_else(|| {
                Error::Invalid("capture manifest total file size overflow".into())
            })?;
        }
        Ok(total)
    }

    /// Validate a capture manifest before writing any staged bytes (spec F10 §7, §13.2).
    ///
    /// Rejects unknown format versions, unknown `captureKind`, unknown `requires`,
    /// unsupported `indexFormat` or `indexFeatures`, newer `minimumReader`, invalid
    /// capture ID or generation name, invalid piece size, duplicate or unsafe relative
    /// file paths, unknown file kinds, total size overflow, and missing core files.
    pub fn validate(&self) -> Result<()> {
        if self.format != CAPTURE_MANIFEST_FORMAT {
            return Err(Error::Unsupported(format!(
                "capture manifest format {}; Sparkles {} reads format {CAPTURE_MANIFEST_FORMAT}",
                self.format,
                crate::formats::SPARKLES_VERSION
            )));
        }
        if self.capture_kind != "single" {
            return Err(Error::Unsupported(format!(
                "capture kind '{}' is not supported by Phase 2a (expected 'single')",
                self.capture_kind
            )));
        }
        if !self.requires.is_empty() {
            return Err(Error::Unsupported(format!(
                "capture requires unsupported features: {}",
                self.requires.join(", ")
            )));
        }
        if !crate::formats::READABLE_INDEX_FORMATS.contains(&self.index_format) {
            return Err(Error::Unsupported(format!(
                "capture indexFormat {} is incompatible with this release",
                self.index_format
            )));
        }
        for feat in &self.index_features {
            if !crate::builder::KNOWN_FEATURES.contains(&feat.as_str()) {
                return Err(Error::Unsupported(format!(
                    "capture index feature '{feat}' is not supported by this release"
                )));
            }
        }
        if self
            .index_features
            .iter()
            .any(|f| f == crate::builder::FEATURE_DEFAULT_GSPO)
            && (!matches!(
                self.index_format,
                crate::format6::VERSION | crate::format6::runs::VERSION
            ) || self.minimum_reader < crate::format6::DEFAULT_GSPO_READER)
        {
            return Err(Error::Invalid("capture under-declares virtual GSPO".into()));
        }
        let layered = self.index_format == crate::format6::runs::VERSION;
        if layered
            != self
                .index_features
                .iter()
                .any(|f| f == crate::format6::runs::FEATURE)
            || (layered && self.minimum_reader < crate::format6::runs::READER)
        {
            return Err(Error::Invalid(
                "capture under-declares immutable runs".into(),
            ));
        }
        let packed = self
            .index_features
            .iter()
            .any(|f| f == crate::builder::FEATURE_BP128);
        if self.minimum_reader < commit::OLDEST_DATASET_READER
            || (self.index_format == crate::format6::VERSION
                && self.minimum_reader < crate::format6::READER)
            || (packed
                && (!matches!(
                    self.index_format,
                    crate::format6::VERSION | crate::format6::runs::VERSION
                ) || self.minimum_reader < crate::format6::BP128_READER))
        {
            return Err(Error::Invalid(
                "capture under-declares its index requirements".into(),
            ));
        }
        if self.minimum_reader > commit::DATASET_READER {
            return Err(Error::Unsupported(format!(
                "capture requires dataset reader {}; this release reads up to {}",
                self.minimum_reader,
                commit::DATASET_READER
            )));
        }
        validate_capture_id(&self.id)?;
        let gen_digits = self.generation.strip_prefix("gen-").unwrap_or("");
        if gen_digits.is_empty() || !gen_digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::Invalid(format!(
                "invalid capture generation name '{}'",
                self.generation
            )));
        }
        if self.piece_bytes == 0 || self.piece_bytes > 128 * 1024 * 1024 {
            return Err(Error::Invalid(format!(
                "capture pieceBytes {} is out of allowed range",
                self.piece_bytes
            )));
        }
        if self.cut_stream_pos != self.commit.seq {
            return Err(Error::Invalid(format!(
                "capture cutStreamPos {} does not match commit seq {}",
                self.cut_stream_pos, self.commit.seq
            )));
        }
        if let Some(h) = &self.cut_record_hash {
            let _ = hex_decode_32(h)?;
        }
        if self.files.is_empty() {
            return Err(Error::Invalid(
                "capture manifest file inventory must not be empty".into(),
            ));
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut has_current = false;
        let mut has_dataset = false;
        let mut has_catalog = false;
        let mut has_gen_file = false;
        let gen_prefix = format!("{}/", self.generation);
        let mut total = 0u64;
        for f in &self.files {
            validate_capture_rel_path(&f.path)?;
            if !seen.insert(f.path.as_str()) {
                return Err(Error::Invalid(format!(
                    "capture manifest contains duplicate file path '{}'",
                    f.path
                )));
            }
            if !matches!(f.kind.as_str(), "immutable" | "append" | "meta") {
                return Err(Error::Invalid(format!(
                    "capture manifest file '{}' has unknown kind '{}'",
                    f.path, f.kind
                )));
            }
            total = total.checked_add(f.size).ok_or_else(|| {
                Error::Invalid("capture manifest total file size overflow".into())
            })?;
            if f.path == "CURRENT" {
                has_current = true;
            } else if f.path == "dataset.json" {
                has_dataset = true;
            } else if f.path == "commits.bin" {
                has_catalog = true;
            } else if f.path.starts_with(&gen_prefix) {
                has_gen_file = true;
            }
        }
        let _ = total;
        if !has_current || !has_dataset || !has_catalog || !has_gen_file {
            return Err(Error::Invalid(
                "capture manifest is missing required dataset files (CURRENT, dataset.json, commits.bin, generation files)".into(),
            ));
        }
        Ok(())
    }
}

/// Shared by follower preflight and direct online adoption. The dataset
/// barrier is checked independently of any manifest compatibility exception.
pub(crate) fn staged_index(root: &Path) -> Result<(String, crate::builder::IndexMeta, u32)> {
    let reader = commit::read_dataset_versions(root)?
        .ok_or_else(|| Error::Corrupt("missing staged dataset.json".into()))?
        .minimum_reader;
    let generation = std::fs::read_to_string(root.join("CURRENT"))?
        .trim()
        .to_owned();
    if !generation
        .strip_prefix("gen-")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(Error::Corrupt("invalid staged CURRENT".into()));
    }
    let dir = root.join(&generation);
    let meta = crate::builder::read_index_meta(&dir, None)?;
    let required = meta
        .required_reader(dir.join("stats.bin").try_exists()?)
        .max(crate::store::BackupCapture::staged_reader(root)?);
    if reader < required {
        return Err(Error::Corrupt(format!(
            "staged dataset declares reader {reader}, capture requires {required}"
        )));
    }
    // Both callers run check::check before recovery or adoption. Its
    // partitioned scan verifies every descriptor digest even in quick mode.
    Ok((generation, meta, reader))
}

/// Validate a capture identifier as a safe single URL path segment.
pub fn validate_capture_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(Error::Invalid(format!("invalid capture id '{id}'")));
    }
    Ok(())
}

/// Ensure a manifest file path is strictly relative, contains no `..` or `\` or leading `/`,
/// and stays inside the staged dataset directory (spec F10 §7).
pub fn validate_capture_rel_path(path: &str) -> Result<()> {
    if path.is_empty() || path.starts_with('/') || path.contains('\\') || path.contains('\0') {
        return Err(Error::Invalid(format!("unsafe capture file path '{path}'")));
    }
    for comp in Path::new(path).components() {
        match comp {
            std::path::Component::Normal(_) => {}
            _ => {
                return Err(Error::Invalid(format!("unsafe capture file path '{path}'")));
            }
        }
    }
    Ok(())
}

// ------------------------------------------------ Suspend-aware monotonic clock -------

/// Monotonic suspend-aware clock in milliseconds (`CLOCK_BOOTTIME` on Linux,
/// monotonic fallback elsewhere; spec F10 §13.3).
pub fn boottime_ms() -> u64 {
    #[cfg(target_os = "linux")]
    {
        use rustix::time::{DynamicClockId, clock_gettime_dynamic};
        // The dynamic form reports a clock that the kernel refuses, where `clock_gettime`
        // would panic instead of reaching the fallback below.
        if let Ok(ts) = clock_gettime_dynamic(DynamicClockId::Boottime)
            && ts.tv_sec >= 0
            && ts.tv_nsec >= 0
        {
            return (ts.tv_sec as u64)
                .saturating_mul(1000)
                .saturating_add((ts.tv_nsec as u64) / 1_000_000);
        }
    }
    static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let origin = ORIGIN.get_or_init(std::time::Instant::now);
    origin.elapsed().as_millis() as u64
}

// ------------------------------------------------ Hex helpers -------------------------

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn hex_decode_32(s: &str) -> Result<[u8; 32]> {
    let b = s.as_bytes();
    if b.len() != 64 {
        return Err(Error::Corrupt(format!(
            "expected 64-character hex digest, got {} bytes",
            b.len()
        )));
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = hex_nibble(b[i * 2])?;
        let lo = hex_nibble(b[i * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(Error::Corrupt("invalid hex digit in digest".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replication_file_refuses_unknown_format() {
        let bad = br#"{"format": 99, "role": "primary"}"#;
        let err = parse_replication_file(bad).unwrap_err();
        assert!(matches!(err, Error::Unsupported(_)), "got {err:?}");
    }

    #[test]
    fn envelope_roundtrip_text_and_binary() {
        let ds_id = uuid::Uuid::new_v4();
        let commit = CommitInfo {
            seq: 1,
            timestamp_ms: 1_700_000_000_123,
            kind: CommitKind::Update,
            inserted: 1,
            deleted: 0,
            quads: 1,
            generation: 1,
            bulk: false,
            exact: true,
            reconstructed: false,
            default_graph: true,
            unvalidated: false,
        };
        let q = Quad::new(
            NamedNode::new_unchecked("http://ex.org/s"),
            NamedNode::new_unchecked("http://ex.org/p"),
            Term::Literal(Literal::new_simple_literal("hello")),
            GraphName::DefaultGraph,
        );
        let rc = ReplicatedCommit {
            commit,
            next_bnode: 42,
            message: Some(Arc::from("test msg")),
            digest: Some([0xab; 32]),
            changes: vec![(DiffOp::Add, q)],
        };
        let env = ReplicationEnvelope::data_commit(ds_id, 1, [0u8; 32], rc);
        env.verify().unwrap();

        for binary in [false, true] {
            let mut buf = Vec::new();
            let mut w = PatchWriter::new(&mut buf, binary);
            write_envelope(&mut w, &env).unwrap();
            w.flush().unwrap();
            let decoded = read_envelopes(&buf[..], binary, ds_id).unwrap();
            assert_eq!(decoded.len(), 1);
            assert_eq!(decoded[0].record_hash, env.record_hash);
            assert_eq!(decoded[0].stream_pos, 1);
            decoded[0].verify().unwrap();
        }
    }

    #[test]
    fn envelope_refuses_unknown_format() {
        let patch = format!(
            "H id <urn:uuid:{}#commit:1> .\nH replicationFormat \"2\"^^<http://www.w3.org/2001/XMLSchema#integer> .\nTX .\nTC .\n",
            uuid::Uuid::new_v4()
        );
        let err = read_envelopes(patch.as_bytes(), false, uuid::Uuid::new_v4()).unwrap_err();
        assert!(matches!(err, Error::Unsupported(_)), "got {err:?}");
    }

    #[test]
    fn lineage_check_semantics() {
        let old = uuid::Uuid::new_v4();
        let cur = uuid::Uuid::new_v4();
        let other = uuid::Uuid::new_v4();
        let entry = LineageEntry {
            id: old,
            end: 100,
            promoted_ms: 1_700_000_000_000,
        };
        assert_eq!(
            check_lineage(cur, &[entry], cur, 150),
            LineageCheck::Current
        );
        assert_eq!(
            check_lineage(cur, &[entry], old, 100),
            LineageCheck::AncestorCovered(entry)
        );
        assert_eq!(
            check_lineage(cur, &[entry], old, 101),
            LineageCheck::AncestorLost(entry)
        );
        assert_eq!(
            check_lineage(cur, &[entry], other, 1),
            LineageCheck::Mismatch
        );
    }

    #[test]
    fn capture_manifest_refuses_unknown_versions_and_unsafe_paths() {
        let mut m = CaptureManifest {
            format: 2,
            capture_kind: "single".into(),
            requires: vec![],
            minimum_reader: commit::DATASET_READER,
            id: "c-1".into(),
            expires: "2026-12-02T00:00:00.000Z".into(),
            dataset: CaptureDatasetInfo {
                name: "ds".into(),
                id: uuid::Uuid::new_v4(),
                kind: "persistent".into(),
            },
            commit: CaptureCommitInfo {
                seq: 0,
                timestamp: "2026-12-02T00:00:00.000Z".into(),
                kind: "create".into(),
                inserted: 0,
                deleted: 0,
                quads: 0,
                bulk: false,
                exact: true,
                unvalidated: false,
            },
            generation: "gen-0001".into(),
            index_format: crate::builder::FORMAT_VERSION,
            index_features: vec![],
            piece_bytes: DEFAULT_PIECE_BYTES,
            cut_stream_pos: 0,
            cut_record_hash: None,
            files: vec![],
        };
        assert!(matches!(m.validate(), Err(Error::Unsupported(_))));
        m.format = 1;
        m.capture_kind = "family".into();
        assert!(matches!(m.validate(), Err(Error::Unsupported(_))));
        m.capture_kind = "single".into();
        m.files.push(CaptureFileEntry {
            path: "../escape".into(),
            kind: "meta".into(),
            size: 10,
        });
        assert!(matches!(m.validate(), Err(Error::Invalid(_))));
    }
}
