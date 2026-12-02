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

/// Persistent state file inside a dataset root. Excluded from backups and clones.
pub const REPLICATION_FILE: &str = "replication.json";

/// Current on-disk format version of `replication.json`.
pub const REPLICATION_FORMAT: u32 = 1;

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
    /// checks on retried stream pages (spec F10 §13.2).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub record_hashes: BTreeMap<u64, String>,
    /// Followers known to this primary, keyed by follower name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub followers: BTreeMap<String, FollowerRecord>,
    /// Set while a promotion is in flight; completed idempotently on reopen after crash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoting: Option<PendingPromotion>,
    /// Canonical SHA-256 tag of the last applied followed settings bundle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_tag: Option<String>,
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
            settings_tag: None,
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
    if format != u64::from(REPLICATION_FORMAT) {
        return Err(Error::Unsupported(format!(
            "{REPLICATION_FILE} has format {format}; Sparkles {} reads format {REPLICATION_FORMAT}",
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

/// Atomically write and fsync `<root>/replication.json`.
pub fn write_replication_file(root: &Path, file: &ReplicationFile) -> Result<()> {
    let mut normalized = file.clone();
    normalized.format = REPLICATION_FORMAT;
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
            variant,
        }
    }

    /// Verify format version and recompute `record_hash`.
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

/// Compute the canonical domain-separated SHA-256 `recordHash` for an envelope.
///
/// Computed unconditionally even when optional F06 commit digest chaining is disabled.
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

fn hash_commit_meta(
    h: &mut Sha256,
    c: &CommitInfo,
    next_bnode: u64,
    message: Option<&str>,
    digest: Option<[u8; 32]>,
) {
    h.update(c.seq.to_le_bytes());
    h.update(c.timestamp_ms.to_le_bytes());
    h.update([c.kind.code()]);
    h.update(c.inserted.to_le_bytes());
    h.update(c.deleted.to_le_bytes());
    h.update(c.quads.to_le_bytes());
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
    h.update([flags]);
    h.update(next_bnode.to_le_bytes());
    match message {
        Some(m) => {
            h.update([1u8]);
            h.update((m.len() as u64).to_le_bytes());
            h.update(m.as_bytes());
        }
        None => h.update([0u8]),
    }
    match digest {
        Some(d) => {
            h.update([1u8]);
            h.update(d);
        }
        None => h.update([0u8]),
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

/// Decode a multi-patch replication stream (text or binary RDF Patch) into validated
/// [`ReplicationEnvelope`]s, refusing unknown `replicationFormat` versions immediately.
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
    let mut saw_rows = false;

    for row_res in patch_reader {
        let row = row_res?;
        match row {
            PatchRow::Header(k, v) => {
                // If we already finished a previous header-only patch (without explicit Z)
                // and see a new `id` header, flush the previous one.
                if k == "id" && !in_txn && saw_rows && !headers.is_empty() {
                    let env = build_envelope_from_patch(
                        std::mem::take(&mut headers),
                        std::mem::take(&mut changes),
                        fallback_dataset_id,
                    )?;
                    out.push(env);
                }
                headers.insert(k, v);
                saw_rows = true;
            }
            PatchRow::Begin => {
                in_txn = true;
                saw_rows = true;
            }
            PatchRow::Add(q) => {
                changes.push((DiffOp::Add, q));
                saw_rows = true;
            }
            PatchRow::Delete(q) => {
                changes.push((DiffOp::Remove, q));
                saw_rows = true;
            }
            PatchRow::Commit => {
                in_txn = false;
                let env = build_envelope_from_patch(
                    std::mem::take(&mut headers),
                    std::mem::take(&mut changes),
                    fallback_dataset_id,
                )?;
                out.push(env);
                saw_rows = false;
            }
            PatchRow::Segment => {
                if !headers.is_empty() {
                    let env = build_envelope_from_patch(
                        std::mem::take(&mut headers),
                        std::mem::take(&mut changes),
                        fallback_dataset_id,
                    )?;
                    out.push(env);
                    saw_rows = false;
                }
            }
            PatchRow::Abort => {
                return Err(Error::Corrupt(
                    "replication stream contained an aborted transaction (TA)".into(),
                ));
            }
            PatchRow::PrefixSet(_, _) | PatchRow::PrefixRemove(_) => {
                // Prefixes replicate through `/$/replication/{ds}/settings` in Phase 2a.
            }
        }
    }
    if in_txn {
        return Err(Error::Corrupt(
            "replication stream ended mid-transaction (missing TC)".into(),
        ));
    }
    if !headers.is_empty() {
        let env = build_envelope_from_patch(headers, changes, fallback_dataset_id)?;
        out.push(env);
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
        None => REPLICATION_RECORD_FORMAT,
    };

    if headers
        .get("variant")
        .and_then(term_str)
        .is_some_and(|v| v == "settings-update")
    {
        let stream_pos = headers
            .get("streamPos")
            .and_then(term_u64)
            .ok_or_else(|| Error::Corrupt("settings-update missing streamPos".into()))?;
        let record_hash = hex_decode_32(
            headers
                .get("recordHash")
                .and_then(term_str)
                .ok_or_else(|| Error::Corrupt("settings-update missing recordHash".into()))?,
        )?;
        let parent_record_hash = headers
            .get("parentRecordHash")
            .and_then(term_str)
            .map(hex_decode_32)
            .transpose()?
            .unwrap_or([0u8; 32]);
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
            dataset_id: fallback_dataset_id,
            branch_id: fallback_dataset_id,
            stream_pos,
            parent_record_hash,
            record_hash,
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
    let timestamp_ms = headers
        .get("timestamp")
        .and_then(term_str)
        .and_then(commit::parse_rfc3339_offset)
        .ok_or_else(|| Error::Corrupt(format!("commit {seq}: missing or invalid timestamp")))?;
    let kind = headers
        .get("kind")
        .and_then(term_str)
        .and_then(CommitKind::from_name)
        .unwrap_or(CommitKind::Unknown);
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
            _ => {}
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
    let transfer_copy = headers
        .get("transfer")
        .and_then(term_str)
        .is_some_and(|t| t == "copy");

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

    let stream_pos = headers.get("streamPos").and_then(term_u64).unwrap_or(seq);
    let parent_record_hash = headers
        .get("parentRecordHash")
        .and_then(term_str)
        .map(hex_decode_32)
        .transpose()?
        .unwrap_or([0u8; 32]);

    let variant = if transfer_copy {
        EnvelopeVariant::BulkCopy {
            commit,
            next_bnode,
            message,
            digest,
        }
    } else {
        EnvelopeVariant::DataCommit(ReplicatedCommit {
            commit,
            next_bnode,
            message,
            digest,
            changes,
        })
    };

    let record_hash = match headers.get("recordHash").and_then(term_str) {
        Some(h) => hex_decode_32(h)?,
        None => compute_envelope_hash(
            format,
            dataset_id,
            dataset_id,
            stream_pos,
            parent_record_hash,
            &variant,
        ),
    };

    let env = ReplicationEnvelope {
        format,
        dataset_id,
        branch_id: dataset_id,
        stream_pos,
        parent_record_hash,
        record_hash,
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
    /// Validate a capture manifest before writing any staged bytes (spec F10 §7, §13.2).
    ///
    /// Rejects unknown format versions, unknown `captureKind`, unknown `requires`,
    /// unsupported `indexFormat` or `indexFeatures`, newer `minimumReader`, invalid
    /// piece size, and unsafe relative file paths.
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
        if self.minimum_reader > commit::DATASET_READER {
            return Err(Error::Unsupported(format!(
                "capture requires dataset reader {}; this release reads up to {}",
                self.minimum_reader,
                commit::DATASET_READER
            )));
        }
        if self.piece_bytes == 0 || self.piece_bytes > 128 * 1024 * 1024 {
            return Err(Error::Invalid(format!(
                "capture pieceBytes {} is out of allowed range",
                self.piece_bytes
            )));
        }
        if let Some(h) = &self.cut_record_hash {
            let _ = hex_decode_32(h)?;
        }
        for f in &self.files {
            validate_capture_rel_path(&f.path)?;
        }
        Ok(())
    }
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
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `ts` is a valid aligned pointer to `libc::timespec`.
        let rc = unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) };
        if rc == 0 && ts.tv_sec >= 0 && ts.tv_nsec >= 0 {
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
