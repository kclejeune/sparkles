//! Protected managed graphs (spec C25 §5 and §7, shared with C26 §2.3).
//!
//! A dataset can hand named graphs to an owner, such as the evidence profile. Once
//! a graph is managed, no ordinary write may change it. SPARQL Update, Graph Store
//! writes, LOAD, RDF Patch, merges, replays and cherry-picks are all refused with
//! `profile-managed-graph` before anything is published, and `bypass_validation`
//! does not skip the check. Only a write that carries the owner's [`ManagedWrite`]
//! capability may change the owner's graphs.
//!
//! The registry is recorded in `managed.json` at the dataset root:
//!
//! ```json
//! {"format": 2, "revision": 3,
//!  "owners": {"evidence": {"profile": 1, "settingsDigest": "sha256:…", "graphs": ["…"],
//!                            "protections": {"…": "<uuid>"},
//!                            "visibility": "public", "merge": "refuse"}}}
//! ```
//!
//! Each managed graph has a protection nonce, a random UUID chosen when the graph
//! becomes protected and kept while it stays protected. Detaching a graph drops its
//! nonce, and protecting it again chooses a new one. A typed writer records the nonce
//! of each graph it writes, so a reader can tell a record written under the current
//! protection from one written while the graph was detached: nobody could write the
//! graph while it was protected, and the nonce of a later protection is unknown until
//! it begins.
//!
//! Each owner keeps its settings in its own file, such as `evidence.json`, whose SHA-256
//! digest `managed.json` records. An evidence entry can also carry a versioned sparse
//! override, published with the entry and captured by the same backups. Older builds
//! refuse the unknown entry member. A dataset with `managed.json` needs dataset reader 6
//! ([`READER`]), so a release that does not enforce the registry refuses to open it.
//!
//! A `managed.json` of a format this build does not read, an owner it does not know, a
//! profile it does not support, or an owner settings file whose digest does not match
//! makes the registry unavailable. Reads continue, and every write of the dataset and
//! its branches fails closed with `managed-unavailable` until the files are repaired.
//!
//! The output graphs of `graph` views have the owner `views`, whose settings are
//! `view-graphs.json` (see [`crate::view_contract::graphs`]). A refused write to one of
//! them has the code `view-graph`. The graph of a mirrored catalog source has the owner
//! `mirror`, whose settings are `mirror.json` (see [`crate::mirror`]).
//!
//! The registry is shared by the dataset's main store and all its branches, including
//! branches created before the registry was enabled. Branch directories do not copy
//! `managed.json`. Backups and clones carry it.
//!
//! In library mode the capability guards against accidents. Code linked into the same
//! process can construct its own writes through [`crate::store::Store::managed_writer`],
//! so the check does not defend against a hostile embedder.

use crate::error::{Error, Result};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// The registry file at the dataset root.
pub const FILE: &str = "managed.json";

/// The dataset reader capability that enforces the registry (`minimumReader` of
/// `dataset.json`).
pub const READER: u32 = 6;

/// The `managed.json` format this build writes when projection-only graphs are recorded.
/// Format 1 has no `protections` (read as graphs without nonces until re-enabled).
/// Format 2 adds `protections`. Format 3 adds `configurationHistory` for activated
/// datasets without `projectionOnly` graphs. Format 4 records registries carrying at
/// least one `projectionOnly` graph (with or without `configurationHistory`), fencing
/// older writers that do not enforce the projection-only contract.
pub const FORMAT: u32 = 4;

/// Whether this build reads the `managed.json` format `f`.
fn reads_format(f: u64) -> bool {
    (1..=u64::from(FORMAT)).contains(&f)
}

/// The most graphs one owner may manage.
pub const MAX_GRAPHS: usize = 4096;

/// The longest graph IRI, in UTF-8 bytes.
pub const MAX_IRI_BYTES: usize = 4096;

/// The largest owner settings file, in bytes.
pub const MAX_SETTINGS_BYTES: usize = 16 << 20;

/// Whether any owner in `owners` marks at least one graph as projection-only.
pub(crate) fn owners_have_projection_only(owners: &BTreeMap<OwnerKind, OwnerEntry>) -> bool {
    owners
        .values()
        .any(|entry| !entry.projection_only.is_empty())
}

/// The canonical `managed.json` format version for `owners` and `has_history`.
pub(crate) fn expected_format(owners: &BTreeMap<OwnerKind, OwnerEntry>, has_history: bool) -> u32 {
    if owners_have_projection_only(owners) {
        FORMAT
    } else if has_history {
        3
    } else {
        2
    }
}

/// Who owns a set of managed graphs. Each owner has its own typed writer and settings
/// file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum OwnerKind {
    /// The evidence profile (spec C25), whose settings are `evidence.json`.
    Evidence,
    /// The durable job ledger (spec C26), whose settings are `jobs.json`.
    Jobs,
    /// The `graph` views (spec F13 §2.3), whose settings are `view-graphs.json`.
    Views,
    /// The mirror of a catalog source (spec C30), whose settings are `mirror.json`.
    Mirror,
    /// A further owner for the engine's own tests.
    #[cfg(test)]
    Test,
}

impl OwnerKind {
    /// Every owner this build knows.
    #[cfg(not(test))]
    pub const ALL: [OwnerKind; 4] = [
        OwnerKind::Evidence,
        OwnerKind::Jobs,
        OwnerKind::Views,
        OwnerKind::Mirror,
    ];
    #[cfg(test)]
    pub const ALL: [OwnerKind; 5] = [
        OwnerKind::Evidence,
        OwnerKind::Jobs,
        OwnerKind::Views,
        OwnerKind::Mirror,
        OwnerKind::Test,
    ];

    /// The owner's name in `managed.json`.
    pub fn as_str(self) -> &'static str {
        match self {
            OwnerKind::Evidence => "evidence",
            OwnerKind::Jobs => "jobs",
            OwnerKind::Views => "views",
            OwnerKind::Mirror => "mirror",
            #[cfg(test)]
            OwnerKind::Test => "test",
        }
    }

    /// The owner named `name` in `managed.json`, if this build knows it.
    pub fn parse(name: &str) -> Option<OwnerKind> {
        OwnerKind::ALL.into_iter().find(|o| o.as_str() == name)
    }

    /// The owner's settings file at the dataset root.
    pub fn settings_file(self) -> &'static str {
        match self {
            OwnerKind::Evidence => "evidence.json",
            OwnerKind::Jobs => crate::jobs::FILE,
            OwnerKind::Views => crate::view_contract::graphs::FILE,
            OwnerKind::Mirror => crate::mirror::FILE,
            #[cfg(test)]
            OwnerKind::Test => "managed-test.json",
        }
    }

    /// Why this build cannot read the owner's settings `bytes` for `profile`, if it
    /// cannot: the settings file's envelope, its `format` and `profile` members, must
    /// be ones this build reads.
    pub(crate) fn check_settings(self, bytes: &[u8], profile: u32) -> Option<String> {
        match self {
            OwnerKind::Evidence => {
                let file = self.settings_file();
                let v: serde_json::Value = match serde_json::from_slice(bytes) {
                    Ok(v @ serde_json::Value::Object(_)) => v,
                    Ok(_) => return Some(format!("{file} is not a JSON object")),
                    Err(e) => return Some(format!("{file} is not JSON: {e}")),
                };
                if let Err(e) = crate::formats::check_settings(file, &v) {
                    return Some(e.to_string());
                }
                match v.get("profile").map(serde_json::Value::as_u64) {
                    None => None,
                    Some(Some(p)) if p == u64::from(profile) => None,
                    Some(p) => Some(format!(
                        "{file} has profile {}, not the managed profile {profile}",
                        p.map_or_else(|| "?".to_string(), |p| p.to_string())
                    )),
                }
            }
            OwnerKind::Jobs => crate::jobs::check_settings(bytes, profile),
            OwnerKind::Views => crate::view_contract::graphs::check_settings(bytes, profile),
            OwnerKind::Mirror => crate::mirror::check_settings(bytes, profile),
            #[cfg(test)]
            OwnerKind::Test => None,
        }
    }

    /// The profile versions of this owner that this build enforces.
    pub fn supports_profile(self, profile: u32) -> bool {
        match self {
            OwnerKind::Evidence => profile == 1,
            OwnerKind::Jobs => crate::jobs::supports_profile(profile),
            OwnerKind::Views => profile == crate::view_contract::graphs::PROFILE,
            OwnerKind::Mirror => profile == crate::mirror::PROFILE,
            #[cfg(test)]
            OwnerKind::Test => profile == 1,
        }
    }
}

impl std::fmt::Display for OwnerKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One owner's entry in `managed.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OwnerEntry {
    /// The owner's profile version.
    pub profile: u32,
    /// `sha256:` and the lowercase hex SHA-256 digest of the owner's settings file.
    pub settings_digest: String,
    /// Sparse runtime overrides of declared evidence settings. This independently
    /// versioned extension is stored only on the evidence entry and only when nonempty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_overrides: Option<EvidenceOverrides>,
    /// The absolute IRIs of the graphs the owner manages.
    pub graphs: Vec<String>,
    /// The protection nonce of each managed graph, chosen at random when the graph
    /// became protected. Enabling an owner keeps the nonce of each graph that stays
    /// protected and chooses one for each graph that becomes protected, whatever the
    /// entry it is given holds. A registry written before nonces were recorded has none,
    /// and its graphs get one when the owner is enabled again.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub protections: BTreeMap<String, uuid::Uuid>,
    /// Managed graphs of the evidence owner that are dedicated projection outputs
    /// (never used as record-role graphs under their current protection nonce, or
    /// verified free of genuinely published `ev:Operation` history across the dataset
    /// family when upgraded from a pre-format-4 registry). Written only in
    /// `managed.json` format 4 so older writers refuse the registry rather than
    /// publishing records into a projection-only graph.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub projection_only: BTreeSet<String>,
    /// Who sees the graphs through the ordinary read surfaces: `public`, under the
    /// caller's grants. `hidden` is reserved for owners whose control graphs only
    /// their typed inspection renders (spec C26 §2.3), and this build refuses it.
    #[serde(default)]
    pub visibility: Visibility,
    /// What a merge does with changes to the graphs: `refuse` the merge. `exclude` is
    /// reserved for owners whose records stay on their branch, and this build refuses
    /// it.
    #[serde(default)]
    pub merge: MergePolicy,
}

/// Versioned settings-layer data attached to the evidence entry at publication.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvidenceOverrides {
    #[serde(deserialize_with = "read_overrides_format")]
    overrides_format: u32,
    patch: serde_json::Map<String, serde_json::Value>,
}

impl EvidenceOverrides {
    /// An empty runtime patch has no representation in the registry.
    pub fn new(patch: serde_json::Map<String, serde_json::Value>) -> Option<Self> {
        (!patch.is_empty()).then_some(Self {
            overrides_format: 1,
            patch,
        })
    }

    /// The sparse settings patch with its version envelope removed.
    pub fn into_patch(self) -> serde_json::Map<String, serde_json::Value> {
        self.patch
    }
}

fn read_overrides_format<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<u32, D::Error> {
    let format = u32::deserialize(deserializer)?;
    if format == 1 {
        Ok(format)
    } else {
        Err(serde::de::Error::custom(format!(
            "evidence overrides format {format} is unsupported; this build reads format 1"
        )))
    }
}

/// An owner's [`OwnerEntry::visibility`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Visibility {
    #[default]
    Public,
    /// Reserved: refused by this build.
    Hidden,
}

/// An owner's [`OwnerEntry::merge`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MergePolicy {
    #[default]
    Refuse,
    /// Reserved: refused by this build.
    Exclude,
}

impl OwnerEntry {
    /// The reason this build cannot enforce the entry's reserved members, if any.
    pub(crate) fn reserved(&self) -> Option<&'static str> {
        if self.visibility != Visibility::Public {
            return Some("visibility \"hidden\" is reserved and not supported by this build");
        }
        if self.merge != MergePolicy::Refuse {
            return Some("merge \"exclude\" is reserved and not supported by this build");
        }
        None
    }
}

impl OwnerEntry {
    /// An entry for `graphs` whose settings file holds `settings`.
    pub fn for_settings(profile: u32, graphs: Vec<String>, settings: &[u8]) -> OwnerEntry {
        OwnerEntry {
            profile,
            settings_digest: settings_digest(settings),
            evidence_overrides: None,
            graphs,
            protections: BTreeMap::new(),
            projection_only: BTreeSet::new(),
            visibility: Visibility::Public,
            merge: MergePolicy::Refuse,
        }
    }
}

/// [`settings_digest`] of the concatenation of `parts`, without concatenating them.
pub fn settings_digest_parts<'a>(parts: impl IntoIterator<Item = &'a [u8]>) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    let hash = h.finalize();
    let mut out = String::with_capacity(7 + 64);
    out.push_str("sha256:");
    for byte in hash {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// `sha256:` and the lowercase hex SHA-256 digest of `bytes`.
pub fn settings_digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    let hash = Sha256::digest(bytes);
    let mut out = String::with_capacity(7 + 64);
    out.push_str("sha256:");
    for byte in hash {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// The managed graphs of a dataset: the registry's revision and its owners.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedGraphs {
    /// Raised by every change of the registry.
    pub revision: u64,
    pub owners: BTreeMap<OwnerKind, OwnerEntry>,
}

impl ManagedGraphs {
    /// The owner of the graph `iri`, if it is managed.
    pub fn owner_of(&self, iri: &str) -> Option<OwnerKind> {
        self.owners
            .iter()
            .find(|(_, e)| e.graphs.iter().any(|g| g == iri))
            .map(|(o, _)| *o)
    }
}

/// The `managed.json` document.
#[derive(Serialize)]
struct ManagedFile<'a> {
    format: u32,
    revision: u64,
    owners: BTreeMap<&'static str, &'a OwnerEntry>,
    #[serde(
        rename = "configurationHistory",
        skip_serializing_if = "Option::is_none"
    )]
    configuration_history: Option<&'a crate::store::managed_history::Root>,
}

/// Why writes are refused: a stable code and the reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagedErrorKind {
    /// A write without the owner's capability would change a managed graph.
    Protected,
    /// The registry cannot be enforced, so every write fails closed.
    Unavailable,
    /// The owner or profile is not enabled or not supported by this build.
    UnsupportedProfile,
    /// A source hold of that id already holds other commits (see [`crate::holds`]).
    HoldConflict,
    /// The holds would name more than [`crate::holds::MAX_COMMITS`] commits.
    HoldsLimit,
    /// The dataset's `holds.json` cannot be read, so holds cannot change.
    HoldsUnavailable,
    /// A reference or record cannot be read: it is missing, unretained, hidden from the
    /// caller or not an authenticated profile record. The answer is the same in each
    /// case, so it does not disclose which (see [`crate::evidence::resolve`]).
    EvidenceUnavailable,
    /// Resolution stopped within its preparation limit or before an access policy
    /// could be prepared within it, so the references were not all verified.
    IncompleteEvidence,
    /// A stored fact with blank nodes has no stable reifier at the referenced view.
    UnanchoredEvidence,
    /// A passage selector or its text digest does not match the retained rendition.
    SpanMismatch,
    /// A record's publication receipt does not name this dataset's history.
    OriginNotReproduced,
    /// A record's immutable content differs from what the reference expects, or the
    /// record is stored more than once.
    ImmutableRecordConflict,
    /// A typed operation's expected head is no longer the branch head.
    HeadChanged,
    /// An idempotency key was used before with a different payload.
    IdempotencyConflict,
    /// The caller's authority changed between authorization and publication, as when
    /// its credential was revoked or the access policy was reloaded.
    AuthorityChanged,
    /// A review names another version of its policy than the settings record.
    PolicyChanged,
    /// A reviewed or withdrawn record's content digest differs from the request's.
    TargetChanged,
    /// A review's `supersedes` is not the current decision of its target.
    DecisionSuperseded,
    /// An acceptance names a claim occurrence that was withdrawn.
    TargetWithdrawn,
    /// An acceptance under a policy that refuses conflicts meets contrary evidence.
    EvidenceConflict,
    /// A policy's projection was written under protections that have since changed,
    /// so its supports no longer authenticate and it must be reconciled first.
    ProjectionUnavailable,
    /// A review of identity proposals would put two entities that an accepted
    /// separation keeps apart into one cluster of its resolution map.
    IdentityConflict,
    /// A read that needs historical evidence configuration found a store whose
    /// configuration history is not activated.
    ConfigurationHistoryInactive,
    /// A job lease token is stale: its generation was superseded, its lease expired, its
    /// process epoch is gone or its run was cancelled (spec C26 §4.2).
    LeaseLost,
    /// A publication operation id was completed before with another digest.
    PublicationConflict,
    /// The dataset's bound on queued runs is reached, so no run was stored.
    JobsOverloaded,
    /// The dataset was restored and its jobs recovery is pausing the restored work, so
    /// the transition was refused (spec C26 §7.3).
    JobsRecovering,
    /// The server's declared evidence settings differ from the settings recorded on the
    /// dataset, so typed evidence operations are refused until reconciled (spec C25, C19).
    EvidenceSettingsDrift,
    /// A write other than the view's own would change the output graph of a `graph` view
    /// (spec F13 §2.3).
    ViewGraph,
}

impl ManagedErrorKind {
    /// Every kind, in declaration order.
    pub const ALL: [ManagedErrorKind; 29] = [
        ManagedErrorKind::Protected,
        ManagedErrorKind::Unavailable,
        ManagedErrorKind::UnsupportedProfile,
        ManagedErrorKind::HoldConflict,
        ManagedErrorKind::HoldsLimit,
        ManagedErrorKind::HoldsUnavailable,
        ManagedErrorKind::EvidenceUnavailable,
        ManagedErrorKind::IncompleteEvidence,
        ManagedErrorKind::UnanchoredEvidence,
        ManagedErrorKind::SpanMismatch,
        ManagedErrorKind::OriginNotReproduced,
        ManagedErrorKind::ImmutableRecordConflict,
        ManagedErrorKind::HeadChanged,
        ManagedErrorKind::IdempotencyConflict,
        ManagedErrorKind::AuthorityChanged,
        ManagedErrorKind::PolicyChanged,
        ManagedErrorKind::TargetChanged,
        ManagedErrorKind::DecisionSuperseded,
        ManagedErrorKind::TargetWithdrawn,
        ManagedErrorKind::EvidenceConflict,
        ManagedErrorKind::ProjectionUnavailable,
        ManagedErrorKind::IdentityConflict,
        ManagedErrorKind::ConfigurationHistoryInactive,
        ManagedErrorKind::LeaseLost,
        ManagedErrorKind::PublicationConflict,
        ManagedErrorKind::JobsOverloaded,
        ManagedErrorKind::JobsRecovering,
        ManagedErrorKind::EvidenceSettingsDrift,
        ManagedErrorKind::ViewGraph,
    ];

    /// The stable code of the kind.
    pub fn code(self) -> &'static str {
        match self {
            ManagedErrorKind::Protected => "profile-managed-graph",
            ManagedErrorKind::Unavailable => "managed-unavailable",
            ManagedErrorKind::UnsupportedProfile => "unsupported-profile",
            ManagedErrorKind::HoldConflict => "hold-conflict",
            ManagedErrorKind::HoldsLimit => "holds-limit",
            ManagedErrorKind::HoldsUnavailable => "holds-unavailable",
            ManagedErrorKind::EvidenceUnavailable => "evidence-unavailable",
            ManagedErrorKind::IncompleteEvidence => "incomplete-evidence",
            ManagedErrorKind::UnanchoredEvidence => "unanchored-evidence",
            ManagedErrorKind::SpanMismatch => "span-mismatch",
            ManagedErrorKind::OriginNotReproduced => "origin-not-reproduced",
            ManagedErrorKind::ImmutableRecordConflict => "immutable-record-conflict",
            ManagedErrorKind::HeadChanged => "head-changed",
            ManagedErrorKind::IdempotencyConflict => "idempotency-conflict",
            ManagedErrorKind::AuthorityChanged => "authority-changed",
            ManagedErrorKind::PolicyChanged => "policy-changed",
            ManagedErrorKind::TargetChanged => "target-changed",
            ManagedErrorKind::DecisionSuperseded => "decision-superseded",
            ManagedErrorKind::TargetWithdrawn => "target-withdrawn",
            ManagedErrorKind::EvidenceConflict => "evidence-conflict",
            ManagedErrorKind::ProjectionUnavailable => "projection-unavailable",
            ManagedErrorKind::IdentityConflict => "identity-conflict",
            ManagedErrorKind::ConfigurationHistoryInactive => "configuration-history-inactive",
            ManagedErrorKind::LeaseLost => "lease-lost",
            ManagedErrorKind::PublicationConflict => "publication-conflict",
            ManagedErrorKind::JobsOverloaded => "jobs-overloaded",
            ManagedErrorKind::JobsRecovering => "jobs-recovering",
            ManagedErrorKind::EvidenceSettingsDrift => "evidence-settings-drift",
            ManagedErrorKind::ViewGraph => "view-graph",
        }
    }

    /// The kind whose code is `code`.
    pub fn from_code(code: &str) -> Option<ManagedErrorKind> {
        Self::ALL.into_iter().find(|k| k.code() == code)
    }

    /// The HTTP status of an error of the kind.
    pub fn status(self) -> u16 {
        ManagedError {
            kind: self,
            code: self.code(),
            message: String::new(),
        }
        .status()
    }
}

/// An error of the managed-graph boundary, with its stable code. Nothing was written.
#[derive(Clone, Debug)]
pub struct ManagedError {
    pub kind: ManagedErrorKind,
    /// `profile-managed-graph`, `managed-unavailable`, `unsupported-profile`,
    /// `hold-conflict`, `holds-limit`, `holds-unavailable` or one of the evidence
    /// resolution codes, `evidence-unavailable`, `incomplete-evidence`,
    /// `unanchored-evidence`, `span-mismatch`, `origin-not-reproduced` and
    /// `immutable-record-conflict`, and the typed-write codes `head-changed`,
    /// `idempotency-conflict` and `authority-changed`, and the review codes
    /// `policy-changed`, `target-changed`, `decision-superseded`, `target-withdrawn`,
    /// `evidence-conflict`, `projection-unavailable` and `identity-conflict`,
    /// `configuration-history-inactive` for a historical evidence read of a store
    /// without activated configuration history, and the job codes `lease-lost`,
    /// `publication-conflict`, `jobs-overloaded` and `jobs-recovering`, and `view-graph`
    /// for a write to the output graph of a view
    pub code: &'static str,
    pub message: String,
}

impl ManagedError {
    /// The error of `kind`, with the kind's code.
    pub fn error(kind: ManagedErrorKind, message: impl Into<String>) -> Error {
        let code = kind.code();
        Error::Managed(Box::new(ManagedError {
            kind,
            code,
            message: message.into(),
        }))
    }

    /// The HTTP status of the error.
    pub fn status(&self) -> u16 {
        match self.kind {
            ManagedErrorKind::Protected => 409,
            ManagedErrorKind::Unavailable => 503,
            ManagedErrorKind::UnsupportedProfile => 409,
            ManagedErrorKind::HoldConflict => 409,
            ManagedErrorKind::HoldsLimit => 409,
            ManagedErrorKind::HoldsUnavailable => 503,
            ManagedErrorKind::EvidenceUnavailable
            | ManagedErrorKind::IncompleteEvidence
            | ManagedErrorKind::UnanchoredEvidence
            | ManagedErrorKind::SpanMismatch
            | ManagedErrorKind::OriginNotReproduced => 422,
            ManagedErrorKind::ImmutableRecordConflict
            | ManagedErrorKind::HeadChanged
            | ManagedErrorKind::IdempotencyConflict
            | ManagedErrorKind::PolicyChanged
            | ManagedErrorKind::TargetChanged
            | ManagedErrorKind::DecisionSuperseded
            | ManagedErrorKind::TargetWithdrawn
            | ManagedErrorKind::EvidenceConflict
            | ManagedErrorKind::IdentityConflict
            | ManagedErrorKind::ConfigurationHistoryInactive
            | ManagedErrorKind::LeaseLost
            | ManagedErrorKind::PublicationConflict
            | ManagedErrorKind::JobsRecovering
            | ManagedErrorKind::EvidenceSettingsDrift
            | ManagedErrorKind::ViewGraph => 409,
            ManagedErrorKind::JobsOverloaded => 429,
            ManagedErrorKind::AuthorityChanged | ManagedErrorKind::ProjectionUnavailable => 503,
        }
    }
}

impl std::fmt::Display for ManagedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// The runs graph has a permanent owner, independent of configurable owners.
pub fn builtin(iri: &str) -> bool {
    iri == crate::guard::RUNS_GRAPH
}

pub(crate) fn protected(iri: &str) -> Error {
    if builtin(iri) {
        return ManagedError::error(
            ManagedErrorKind::Protected,
            format!("only gated merges may write <{iri}>"),
        );
    }
    ManagedError::error(
        ManagedErrorKind::Protected,
        format!(
            "graph <{iri}> is managed by a profile; change it through the profile's operations, or detach it first"
        ),
    )
}

/// The refusal of an ordinary write to the graph `iri` of `owner`.
pub(crate) fn protected_by(owner: OwnerKind, iri: &str) -> Error {
    if owner == OwnerKind::Views {
        return ManagedError::error(
            ManagedErrorKind::ViewGraph,
            format!(
                "graph <{iri}> is the output of a view, and only the view writes it; delete the view first"
            ),
        );
    }
    if owner == OwnerKind::Mirror {
        return ManagedError::error(
            ManagedErrorKind::Protected,
            format!(
                "graph <{iri}> is a mirror of a catalog source, and only a promotion writes it"
            ),
        );
    }
    protected(iri)
}

fn unavailable(reason: &str) -> Error {
    ManagedError::error(
        ManagedErrorKind::Unavailable,
        format!(
            "writes are refused because the managed-graph registry cannot be enforced: {reason}"
        ),
    )
}

/// The installed registry of a dataset family, or why it cannot be enforced.
#[derive(Debug)]
pub(crate) enum ManagedState {
    Installed(Installed),
    /// Every write is refused with this reason. `repairable` states can be replaced by
    /// enabling an owner again: a settings file whose digest does not match.
    Unavailable {
        reason: String,
        repairable: bool,
    },
}

#[derive(Debug)]
pub(crate) struct Installed {
    pub graphs: ManagedGraphs,
    /// graph vocabulary key (`<` and the IRI) to its owner
    by_key: FxHashMap<Box<[u8]>, OwnerKind>,
    /// each owner's settings file, as recorded
    pub settings: BTreeMap<OwnerKind, Arc<[u8]>>,
    /// Present only after a real configuration-history activation/publication.
    pub configuration_history: Option<crate::store::managed_history::Root>,
    pub history_memory: Option<Arc<crate::store::managed_history::MemoryHistory>>,
    /// Review-policy configuration for support-aware projection visibility
    /// (spec C25 §5, item 582), computed once when this registry revision is installed.
    evidence_visibility: crate::access::triples::evidence::EvidenceConfig,
    /// The graphs that a view wrote and nobody declassified, resolved once like
    /// `evidence_visibility` since every request of a restricted caller asks for them.
    view_marks: Arc<[Box<str>]>,
}

impl Installed {
    pub(crate) fn new(
        graphs: ManagedGraphs,
        settings: BTreeMap<OwnerKind, Arc<[u8]>>,
    ) -> Result<Installed> {
        let mut by_key = FxHashMap::default();
        for (owner, entry) in &graphs.owners {
            if let Some(overrides) = &entry.evidence_overrides
                && (*owner != OwnerKind::Evidence || overrides.patch.is_empty())
            {
                return Err(Error::invalid(
                    "only an evidence entry can carry a nonempty evidence override",
                ));
            }
            if *owner != OwnerKind::Evidence && !entry.projection_only.is_empty() {
                return Err(Error::invalid(
                    "only the evidence owner can carry projectionOnly graphs",
                ));
            }
            for g in &entry.projection_only {
                if !entry.graphs.contains(g) || !entry.protections.contains_key(g) {
                    return Err(Error::invalid(format!(
                        "projectionOnly graph <{g}> is not a protected graph of {owner}"
                    )));
                }
            }
            for g in &entry.graphs {
                let key = crate::id::iri_key(g).into_boxed_slice();
                if let Some(other) = by_key.insert(key, *owner)
                    && other != *owner
                {
                    return Err(Error::Conflict(format!(
                        "graph <{g}> is managed by both {other} and {owner}"
                    )));
                }
            }
        }
        let evidence_visibility =
            crate::access::triples::evidence::ProjectionConfig::from_installed_parts(
                &graphs, &settings,
            );
        let view_marks = crate::view_contract::graphs::marks(&settings);
        Ok(Installed {
            view_marks,
            graphs,
            by_key,
            settings,
            configuration_history: None,
            history_memory: None,
            evidence_visibility,
        })
    }

    /// A standalone branch starts a new registry without main's job owner.
    /// Leave the shared family and any authenticated source history intact.
    pub(crate) fn standalone_branch(&self) -> Result<Self> {
        let mut graphs = self.graphs.clone();
        if let Some(jobs) = graphs.owners.remove(&OwnerKind::Jobs)
            && !jobs.graphs.is_empty()
        {
            return Err(Error::Corrupt(
                "the jobs owner cannot protect branch graphs".into(),
            ));
        }
        let mut settings = self.settings.clone();
        settings.remove(&OwnerKind::Jobs);
        Self::new(graphs, settings)
    }

    /// Whether a raw history read may reach evidence writes. A pristine registry
    /// can have configuration history, but installing any owner advances its
    /// revision. Later revisions may have exported or removed evidence graphs.
    pub(crate) fn may_have_evidence_history(&self) -> bool {
        (self.configuration_history.is_some() && self.graphs.revision != 0)
            || self.graphs.owners.contains_key(&OwnerKind::Evidence)
            || self.settings.contains_key(&OwnerKind::Evidence)
    }

    /// Evidence review-policy configuration for support-aware projection visibility,
    /// resolved once at registry installation.
    pub(crate) fn evidence_visibility(&self) -> crate::access::triples::evidence::EvidenceConfig {
        self.evidence_visibility.clone()
    }

    /// The marked output graphs of views (see [`crate::view_contract::graphs`]).
    pub(crate) fn view_marks(&self) -> Arc<[Box<str>]> {
        self.view_marks.clone()
    }

    /// The owner of the graph whose vocabulary key is `key`.
    pub(crate) fn owner_of_key(&self, key: &[u8]) -> Option<OwnerKind> {
        self.by_key.get(key).copied()
    }

    pub(crate) fn has_graphs(&self) -> bool {
        !self.by_key.is_empty()
    }

    /// The managed graph IRIs and their owners, for a builder that sees parsed quads.
    pub(crate) fn iris(&self) -> GraphFence {
        Arc::new(
            self.graphs
                .owners
                .iter()
                .flat_map(|(owner, e)| e.graphs.iter().map(move |g| (g.as_str().into(), *owner)))
                .collect(),
        )
    }

    /// The bytes of `managed.json` for this registry.
    pub(crate) fn file_bytes(&self) -> Vec<u8> {
        file_bytes_with_history(&self.graphs, self.configuration_history.as_ref())
    }
}

#[cfg(test)]
pub(crate) fn file_bytes(graphs: &ManagedGraphs) -> Vec<u8> {
    file_bytes_with_history(graphs, None)
}

fn managed_file<'a>(
    graphs: &'a ManagedGraphs,
    history: Option<&'a crate::store::managed_history::Root>,
) -> ManagedFile<'a> {
    ManagedFile {
        // Legacy registries without projection-only graphs keep format 2 (plain) or
        // format 3 (activated configuration history). Registries carrying any
        // `projectionOnly` graph write format 4 so pre-581 writers refuse them.
        format: expected_format(&graphs.owners, history.is_some()),
        revision: graphs.revision,
        owners: graphs.owners.iter().map(|(o, e)| (o.as_str(), e)).collect(),
        configuration_history: history,
    }
}

fn file_bytes_with_history(
    graphs: &ManagedGraphs,
    history: Option<&crate::store::managed_history::Root>,
) -> Vec<u8> {
    serde_json::to_vec_pretty(&managed_file(graphs, history)).expect("managed.json serializes")
}

impl Installed {
    /// The length and SHA-256 of [`Installed::file_bytes`], streamed through the
    /// hash so that no encoding of the registry is materialized.
    pub(crate) fn file_pin(&self) -> (u64, [u8; 32]) {
        use sha2::Digest;
        struct Pin(sha2::Sha256, u64);
        impl std::io::Write for Pin {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.update(bytes);
                self.1 += bytes.len() as u64;
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut pin = Pin(sha2::Sha256::new(), 0);
        serde_json::to_writer_pretty(
            &mut pin,
            &managed_file(&self.graphs, self.configuration_history.as_ref()),
        )
        .expect("managed.json serializes");
        (pin.1, pin.0.finalize().into())
    }
}

/// The capability to change one owner's managed graphs in one write transaction
/// ([`crate::store::WriteTxn::set_managed`]). Only
/// [`Store::managed_writer`](crate::store::Store::managed_writer) makes one, and it is
/// valid only for the registry that was installed in its store's dataset when it was
/// made: a capability of another dataset, or of a registry that changed since, is
/// refused.
///
/// In library mode this guards against accidents, not against a hostile embedder,
/// which can always call `managed_writer` itself.
pub struct ManagedWrite {
    pub(crate) owner: OwnerKind,
    pub(crate) operation: uuid::Uuid,
    pub(crate) state: Arc<ManagedState>,
}

impl ManagedWrite {
    /// The owner whose graphs the capability may change.
    pub fn owner(&self) -> OwnerKind {
        self.owner
    }

    /// The typed operation the capability was made for.
    pub fn operation(&self) -> uuid::Uuid {
        self.operation
    }

    /// The protection nonce of `graph` in the registry this capability is valid for,
    /// when the capability's owner manages it there. A commit made with the capability
    /// is refused if the registry changes, so a nonce read here is the graph's nonce
    /// when the commit publishes.
    pub fn protection(&self, graph: &str) -> Option<uuid::Uuid> {
        match &*self.state {
            ManagedState::Installed(i) => i
                .graphs
                .owners
                .get(&self.owner)
                .filter(|e| e.graphs.iter().any(|g| g == graph))
                .and_then(|e| e.protections.get(graph).copied()),
            ManagedState::Unavailable { .. } => None,
        }
    }

    /// Whether `graph` is marked as a dedicated projection-only graph of this
    /// capability's owner in the registry this capability is valid for.
    pub fn is_projection_only(&self, graph: &str) -> bool {
        match &*self.state {
            ManagedState::Installed(i) => i.graphs.owners.get(&self.owner).is_some_and(|e| {
                e.graphs.iter().any(|g| g == graph) && e.projection_only.contains(graph)
            }),
            ManagedState::Unavailable { .. } => false,
        }
    }

    /// The protection nonce of `graph` for publishing profile records, or `None` when
    /// `graph` is unmanaged, lacks a nonce, or is marked projection-only.
    pub fn record_protection(&self, graph: &str) -> Option<uuid::Uuid> {
        if self.is_projection_only(graph) {
            return None;
        }
        self.protection(graph)
    }

    /// Whether any owner manages `graph` in the registry this capability is valid for.
    /// A registry this build cannot enforce answers `true` for every graph, so that a
    /// writer refuses rather than treats a graph as ordinary.
    pub fn managed_by_any(&self, graph: &str) -> bool {
        if builtin(graph) {
            return true;
        }
        match &*self.state {
            ManagedState::Installed(i) => i.graphs.owner_of(graph).is_some(),
            ManagedState::Unavailable { .. } => true,
        }
    }

    /// The owner's settings file in the registry this capability is valid for, so that
    /// a writer plans from the same registry state that its commit is checked against.
    pub fn settings(&self) -> Option<Arc<[u8]>> {
        match &*self.state {
            ManagedState::Installed(i) => i.settings.get(&self.owner).cloned(),
            ManagedState::Unavailable { .. } => None,
        }
    }
}

impl std::fmt::Debug for ManagedWrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManagedWrite")
            .field("owner", &self.owner)
            .field("operation", &self.operation)
            .finish_non_exhaustive()
    }
}

/// Admission of one candidate commit against the installed registry `state`. Each
/// distinct graph is looked up once, by its vocabulary key. Graphs without a key (the
/// default graph and blank nodes) are never managed.
pub(crate) struct Admission<'a> {
    state: Option<&'a Arc<ManagedState>>,
    managed: Option<&'a ManagedWrite>,
    seen: rustc_hash::FxHashSet<u64>,
}

impl<'a> Admission<'a> {
    /// `None` when nothing needs checking: no registry and no capability.
    pub(crate) fn start(
        state: Option<&'a Arc<ManagedState>>,
        managed: Option<&'a ManagedWrite>,
    ) -> Result<Option<Admission<'a>>> {
        if let Some(m) = managed
            && !state.is_some_and(|s| Arc::ptr_eq(s, &m.state))
        {
            return Err(ManagedError::error(
                ManagedErrorKind::Protected,
                "the managed-write capability belongs to another dataset or to a registry that has changed since; make a new one",
            ));
        }
        let Some(state) = state else {
            return Ok(None);
        };
        match &**state {
            ManagedState::Unavailable { reason, .. } => Err(unavailable(reason)),
            ManagedState::Installed(i) if !i.has_graphs() => Ok(None),
            ManagedState::Installed(_) => Ok(Some(Admission {
                state: Some(state),
                managed,
                seen: Default::default(),
            })),
        }
    }

    /// The installed registry being checked against.
    pub(crate) fn installed(&self) -> &Installed {
        match self.state.map(|s| &**s) {
            Some(ManagedState::Installed(i)) => i,
            _ => unreachable!("admission starts only with an installed registry"),
        }
    }

    /// Check the graph `id` once, with `key` decoding its vocabulary key.
    pub(crate) fn graph<K: AsRef<[u8]>>(
        &mut self,
        id: u64,
        key: impl FnOnce() -> Option<K>,
    ) -> Result<()> {
        if !self.seen.insert(id) {
            return Ok(());
        }
        match key() {
            Some(k) => self.key(k.as_ref()),
            None => Ok(()),
        }
    }

    /// Check the graph whose vocabulary key is `key`.
    pub(crate) fn key(&self, key: &[u8]) -> Result<()> {
        let Some(owner) = self.installed().owner_of_key(key) else {
            return Ok(());
        };
        if self.managed.is_some_and(|m| m.owner == owner) {
            return Ok(());
        }
        let iri = String::from_utf8_lossy(key.strip_prefix(b"<").unwrap_or(key));
        Err(protected_by(owner, &iri))
    }
}

/// A builder-side check of parsed quads: a quad in a managed graph refuses the build.
pub(crate) type GraphFence = Arc<FxHashMap<Box<str>, OwnerKind>>;

// ------------------------------------------------------------------ the file ------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    #[serde(default = "one")]
    format: u64,
    revision: u64,
    owners: BTreeMap<String, serde_json::Value>,
    #[serde(default, rename = "configurationHistory")]
    configuration_history: Option<crate::store::managed_history::Root>,
}

fn one() -> u64 {
    1
}

/// Decode `managed.json` and verify each owner's settings with `read_settings`, which
/// returns the bytes of an owner's settings file (`None` when it is missing). An `Err`
/// is a refusal of the whole registry: the state is then unavailable.
pub(crate) fn decode(
    bytes: &[u8],
    mut read_settings: impl FnMut(OwnerKind) -> Result<Option<Vec<u8>>>,
) -> ManagedState {
    match decode_inner(bytes, &mut read_settings) {
        Ok(installed) => ManagedState::Installed(installed),
        Err((reason, repairable)) => ManagedState::Unavailable { reason, repairable },
    }
}

fn decode_inner(
    bytes: &[u8],
    read_settings: &mut impl FnMut(OwnerKind) -> Result<Option<Vec<u8>>>,
) -> std::result::Result<Installed, (String, bool)> {
    let v: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| (format!("{FILE} is not JSON: {e}"), false))?;
    match v.get("format").map(serde_json::Value::as_u64) {
        None => {}
        Some(Some(f)) if reads_format(f) => {}
        Some(Some(f)) => {
            return Err((
                format!(
                    "{FILE} has format {f}; Sparkles {} reads formats 1 to {FORMAT}. It was written by a newer release",
                    crate::formats::SPARKLES_VERSION
                ),
                false,
            ));
        }
        Some(None) => return Err((format!("{FILE}: format is not a version"), false)),
    }
    let raw: RawFile = serde_json::from_value(v).map_err(|e| (format!("{FILE}: {e}"), false))?;
    debug_assert!(reads_format(raw.format));
    if raw.format < 3 && raw.configuration_history.is_some() {
        return Err((
            format!("{FILE}: configuration history requires format 3 or {FORMAT}"),
            false,
        ));
    }
    if raw.format == 3 && raw.configuration_history.is_none() {
        return Err((
            format!("{FILE}: format 3 requires configuration history and its complete root"),
            false,
        ));
    }
    if let Some(root) = &raw.configuration_history {
        root.validate()
            .map_err(|error| (error.to_string(), false))?;
    }
    let mut owners = BTreeMap::new();
    for (name, value) in raw.owners {
        let Some(owner) = OwnerKind::parse(&name) else {
            return Err((
                format!("{FILE} names the owner {name:?}, which this build does not know"),
                false,
            ));
        };
        let entry: OwnerEntry = serde_json::from_value(value)
            .map_err(|e| (format!("{FILE}: owner {name}: {e}"), false))?;
        if !owner.supports_profile(entry.profile) {
            return Err((
                format!(
                    "{FILE}: owner {name} has profile {}, which this build does not enforce",
                    entry.profile
                ),
                false,
            ));
        }
        if let Some(why) = entry.reserved() {
            return Err((format!("{FILE}: owner {name}: {why}"), false));
        }
        if raw.format < 2 && !entry.protections.is_empty() {
            return Err((
                format!("{FILE}: owner {name}: format 1 has no protections"),
                false,
            ));
        }
        if raw.format < 4 && !entry.projection_only.is_empty() {
            return Err((
                format!(
                    "{FILE}: owner {name}: format {} does not support projectionOnly graphs",
                    raw.format
                ),
                false,
            ));
        }
        if entry
            .protections
            .iter()
            .any(|(graph, nonce)| nonce.is_nil() || !entry.graphs.contains(graph))
        {
            return Err((
                format!("{FILE}: owner {name} has an invalid graph protection"),
                false,
            ));
        }
        check_graphs(&entry.graphs).map_err(|e| (format!("{FILE}: owner {name}: {e}"), false))?;
        owners.insert(owner, entry);
    }
    if raw.format == 4 && !owners_have_projection_only(&owners) {
        return Err((
            format!("{FILE}: format 4 requires at least one projectionOnly graph"),
            false,
        ));
    }
    let mut installed = Installed::new(
        ManagedGraphs {
            revision: raw.revision,
            owners,
        },
        BTreeMap::new(),
    )
    .map_err(|e| (e.to_string(), false))?;
    installed.configuration_history = raw.configuration_history;
    if installed.configuration_history.is_some() && installed.file_bytes() != bytes {
        return Err((
            format!("{FILE}: history registry is not its unique canonical encoding"),
            false,
        ));
    }
    // Repair may replace settings only after every owner and the complete
    // registry have passed structural validation.
    for (owner, entry) in &installed.graphs.owners {
        let file = owner.settings_file();
        let found = read_settings(*owner).map_err(|e| (format!("{file}: {e}"), false))?;
        let Some(found) = found else {
            return Err((
                format!("{file} of the managed owner {owner} is missing"),
                true,
            ));
        };
        if settings_digest(&found) != entry.settings_digest {
            return Err((
                format!("{file} does not match the digest {FILE} records for it"),
                true,
            ));
        }
        if let Some(why) = owner.check_settings(&found, entry.profile) {
            return Err((why, false));
        }
        installed.settings.insert(*owner, Arc::from(found));
    }
    installed.evidence_visibility =
        crate::access::triples::evidence::ProjectionConfig::from_installed_parts(
            &installed.graphs,
            &installed.settings,
        );
    installed.view_marks = crate::view_contract::graphs::marks(&installed.settings);
    Ok(installed)
}

/// Read only the explicit history root. It still requires full lineage and registry
/// verification; parsing this reference never certifies a publication on its own.
pub(crate) fn recorded_history(
    bytes: &[u8],
) -> Result<Option<crate::store::managed_history::Root>> {
    #[derive(Deserialize)]
    struct Envelope {
        #[serde(default = "one")]
        format: u64,
        #[serde(default, rename = "configurationHistory")]
        history: Option<crate::store::managed_history::Root>,
    }
    let envelope: Envelope = serde_json::from_slice(bytes)
        .map_err(|_| Error::Corrupt("invalid managed history envelope".into()))?;
    if !reads_format(envelope.format)
        || (envelope.format < 3 && envelope.history.is_some())
        || (envelope.format == 3 && envelope.history.is_none())
    {
        return Err(Error::Unsupported(
            "managed history envelope has an unsupported version or missing root".into(),
        ));
    }
    if let Some(root) = &envelope.history {
        root.validate()?;
    }
    Ok(envelope.history)
}

/// The owners a `managed.json` names, when this build reads its format and knows
/// every owner, else why not.
pub(crate) fn recorded_owners(bytes: &[u8]) -> std::result::Result<Vec<OwnerKind>, String> {
    let v: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| format!("{FILE} is not JSON: {e}"))?;
    match v.get("format") {
        None => {}
        Some(f) if f.as_u64().is_some_and(reads_format) => {}
        Some(f) => {
            return Err(format!(
                "{FILE} has format {f}, which this build does not read"
            ));
        }
    }
    let Some(owners) = v.get("owners").and_then(serde_json::Value::as_object) else {
        return Err(format!("{FILE} has no owners"));
    };
    owners
        .keys()
        .map(|name| {
            OwnerKind::parse(name).ok_or_else(|| {
                format!("{FILE} names the owner {name:?}, which this build does not know")
            })
        })
        .collect()
}

/// The digest that the `managed.json` in `bytes` records for the settings of `owner`,
/// `None` when it does not name the owner. Fails when this build cannot tell.
pub(crate) fn recorded_settings_digest(
    bytes: &[u8],
    owner: OwnerKind,
) -> std::result::Result<Option<String>, String> {
    if !recorded_owners(bytes)?.contains(&owner) {
        return Ok(None);
    }
    let v: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| format!("{FILE} is not JSON: {e}"))?;
    serde_json::from_value::<OwnerEntry>(v["owners"][owner.as_str()].clone())
        .map(|e| Some(e.settings_digest))
        .map_err(|e| format!("{FILE}: owner {owner}: {e}"))
}

/// Refuse graph lists that are not absolute IRIs within the bounds.
pub(crate) fn check_graphs(graphs: &[String]) -> Result<()> {
    if graphs.len() > MAX_GRAPHS {
        return Err(Error::invalid(format!(
            "{} managed graphs; an owner manages at most {MAX_GRAPHS}",
            graphs.len()
        )));
    }
    let mut seen = std::collections::HashSet::new();
    for g in graphs {
        if builtin(g) {
            return Err(protected(g));
        }
        if g.len() > MAX_IRI_BYTES {
            return Err(Error::invalid(format!(
                "a managed graph IRI is longer than {MAX_IRI_BYTES} bytes"
            )));
        }
        oxrdf::NamedNode::new(g.as_str())
            .map_err(|e| Error::invalid(format!("managed graph <{g}>: {e}")))?;
        if !seen.insert(g.as_str()) {
            return Err(Error::invalid(format!(
                "managed graph <{g}> is listed twice"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(graphs: &[&str], settings: &[u8]) -> OwnerEntry {
        OwnerEntry::for_settings(1, graphs.iter().map(|g| g.to_string()).collect(), settings)
    }

    #[test]
    fn a_file_round_trips() {
        let graphs = ManagedGraphs {
            revision: 2,
            owners: [(OwnerKind::Evidence, entry(&["http://e/g"], b"{}"))].into(),
        };
        let bytes = file_bytes(&graphs);
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["format"], 2);
        assert_eq!(v["revision"], 2);
        assert_eq!(v["owners"]["evidence"]["graphs"][0], "http://e/g");
        assert_eq!(v["owners"]["evidence"]["visibility"], "public");
        assert_eq!(v["owners"]["evidence"]["merge"], "refuse");
        // written before the members existed: the defaults
        let mut old = v.clone();
        old["owners"]["evidence"]
            .as_object_mut()
            .unwrap()
            .remove("visibility");
        old["owners"]["evidence"]
            .as_object_mut()
            .unwrap()
            .remove("merge");
        match decode(&serde_json::to_vec(&old).unwrap(), |_| {
            Ok(Some(b"{}".to_vec()))
        }) {
            ManagedState::Installed(i) => assert_eq!(i.graphs, graphs),
            s => panic!("{s:?}"),
        }
        assert!(
            v["owners"]["evidence"]["settingsDigest"]
                .as_str()
                .unwrap()
                .starts_with("sha256:")
        );
        match decode(&bytes, |_| Ok(Some(b"{}".to_vec()))) {
            ManagedState::Installed(i) => assert_eq!(i.graphs, graphs),
            s => panic!("{s:?}"),
        }
    }

    #[test]
    fn format_1_has_no_protections() {
        let mut e = entry(&["http://e/g"], b"{}");
        e.protections = [("http://e/g".to_string(), uuid::Uuid::from_u128(7))].into();
        let graphs = ManagedGraphs {
            revision: 1,
            owners: [(OwnerKind::Evidence, e)].into(),
        };
        let mut v: serde_json::Value = serde_json::from_slice(&file_bytes(&graphs)).unwrap();
        assert_eq!(
            v["owners"]["evidence"]["protections"]["http://e/g"],
            uuid::Uuid::from_u128(7).to_string()
        );
        v["format"] = 1.into();
        // a format 1 file with protections is not one this build wrote
        assert!(matches!(
            decode(&serde_json::to_vec(&v).unwrap(), |_| Ok(Some(
                b"{}".to_vec()
            ))),
            ManagedState::Unavailable { .. }
        ));
        // without them it reads as graphs that have no nonces yet
        v["owners"]["evidence"]
            .as_object_mut()
            .unwrap()
            .remove("protections");
        match decode(&serde_json::to_vec(&v).unwrap(), |_| {
            Ok(Some(b"{}".to_vec()))
        }) {
            ManagedState::Installed(i) => {
                assert!(i.graphs.owners[&OwnerKind::Evidence].protections.is_empty());
                assert_eq!(
                    i.graphs.owners[&OwnerKind::Evidence].graphs,
                    vec!["http://e/g".to_string()]
                );
            }
            s => panic!("{s:?}"),
        }
    }

    #[test]
    fn unknown_states_are_unavailable() {
        let graphs = ManagedGraphs {
            revision: 1,
            owners: [(OwnerKind::Evidence, entry(&["http://e/g"], b"{}"))].into(),
        };
        let good = file_bytes(&graphs);
        let mut v: serde_json::Value = serde_json::from_slice(&good).unwrap();
        v["format"] = 3.into();
        let newer = serde_json::to_vec(&v).unwrap();
        let mut v: serde_json::Value = serde_json::from_slice(&good).unwrap();
        v["format"] = 4.into();
        let empty_v4 = serde_json::to_vec(&v).unwrap();
        let mut v: serde_json::Value = serde_json::from_slice(&good).unwrap();
        v["format"] = 5.into();
        let unknown_future = serde_json::to_vec(&v).unwrap();
        let mut v: serde_json::Value = serde_json::from_slice(&good).unwrap();
        v["owners"]["widgets"] = v["owners"]["evidence"].clone();
        let unknown_owner = serde_json::to_vec(&v).unwrap();
        let mut v: serde_json::Value = serde_json::from_slice(&good).unwrap();
        v["owners"]["evidence"]["profile"] = 2.into();
        let unknown_profile = serde_json::to_vec(&v).unwrap();
        let mut v: serde_json::Value = serde_json::from_slice(&good).unwrap();
        v["owners"]["evidence"]["visibility"] = "hidden".into();
        let hidden = serde_json::to_vec(&v).unwrap();
        let mut v: serde_json::Value = serde_json::from_slice(&good).unwrap();
        v["owners"]["evidence"]["merge"] = "exclude".into();
        let exclude = serde_json::to_vec(&v).unwrap();
        let mut v: serde_json::Value = serde_json::from_slice(&good).unwrap();
        v["owners"]["evidence"]["merge"] = "later".into();
        let unknown_merge = serde_json::to_vec(&v).unwrap();
        for (bytes, repairable, settings) in [
            (&newer[..], false, Some(b"{}".to_vec())),
            (&empty_v4, false, Some(b"{}".to_vec())),
            (&empty_v4, false, None),
            (&unknown_owner, false, None),
            (&unknown_future, false, Some(b"{}".to_vec())),
            (&unknown_owner, false, Some(b"{}".to_vec())),
            (&unknown_profile, false, Some(b"{}".to_vec())),
            (&hidden, false, Some(b"{}".to_vec())),
            (&exclude, false, Some(b"{}".to_vec())),
            (&unknown_merge, false, Some(b"{}".to_vec())),
            (&good, true, Some(b"{ }".to_vec())),
            (&good, true, None),
            (b"[", false, None),
        ] {
            match decode(bytes, |_| Ok(settings.clone())) {
                ManagedState::Unavailable { repairable: r, .. } => assert_eq!(r, repairable),
                s => panic!("{s:?}"),
            }
        }
    }

    #[test]
    fn projection_only_graphs_write_format_4_and_fence_older_readers() {
        let mut e = entry(&["http://e/rec", "http://e/proj"], b"{}");
        let rec_nonce = uuid::Uuid::new_v4();
        let proj_nonce = uuid::Uuid::new_v4();
        e.protections = [
            ("http://e/rec".to_string(), rec_nonce),
            ("http://e/proj".to_string(), proj_nonce),
        ]
        .into();
        e.projection_only = ["http://e/proj".to_string()].into();
        let graphs = ManagedGraphs {
            revision: 3,
            owners: [(OwnerKind::Evidence, e)].into(),
        };
        let bytes = file_bytes(&graphs);
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        // A registry carrying a projectionOnly graph writes format 4, which a
        // pre-581 reader (accepting formats 1..=3 only) must refuse.
        let written_format = v["format"].as_u64().unwrap();
        assert_eq!(written_format, 4);
        assert!(
            !(1..=3).contains(&written_format),
            "older readers accepting 1..=3 must refuse a format-4 projectionOnly registry"
        );
        assert_eq!(
            v["owners"]["evidence"]["projectionOnly"],
            serde_json::json!(["http://e/proj"])
        );
        // Current reader decodes format 4 cleanly.
        match decode(&bytes, |_| Ok(Some(b"{}".to_vec()))) {
            ManagedState::Installed(i) => assert_eq!(i.graphs, graphs),
            s => panic!("expected Installed for format 4, got {s:?}"),
        }
        // Downgrading the format marker to 2 or 3 while keeping projectionOnly is refused.
        for downgraded in [2u64, 3u64] {
            let mut bad = v.clone();
            bad["format"] = downgraded.into();
            assert!(matches!(
                decode(&serde_json::to_vec(&bad).unwrap(), |_| Ok(Some(
                    b"{}".to_vec()
                ))),
                ManagedState::Unavailable {
                    repairable: false,
                    ..
                }
            ));
        }
        // projectionOnly naming an unlisted or unprotected graph is refused.
        let mut unlisted = v.clone();
        unlisted["owners"]["evidence"]["projectionOnly"] = serde_json::json!(["http://e/missing"]);
        assert!(matches!(
            decode(&serde_json::to_vec(&unlisted).unwrap(), |_| Ok(Some(
                b"{}".to_vec()
            ))),
            ManagedState::Unavailable {
                repairable: false,
                ..
            }
        ));
        let mut unprotected = v.clone();
        unprotected["owners"]["evidence"]["protections"]
            .as_object_mut()
            .unwrap()
            .remove("http://e/proj");
        assert!(matches!(
            decode(&serde_json::to_vec(&unprotected).unwrap(), |_| Ok(Some(
                b"{}".to_vec()
            ))),
            ManagedState::Unavailable {
                repairable: false,
                ..
            }
        ));
        // Only the evidence owner may carry projectionOnly graphs.
        let mut non_evidence = v.clone();
        non_evidence["owners"]["test"] = non_evidence["owners"]["evidence"].clone();
        non_evidence["owners"]["evidence"]
            .as_object_mut()
            .unwrap()
            .remove("projectionOnly");
        assert!(matches!(
            decode(&serde_json::to_vec(&non_evidence).unwrap(), |_| Ok(Some(
                b"{}".to_vec()
            ))),
            ManagedState::Unavailable {
                repairable: false,
                ..
            }
        ));
        // Unknown higher versions are refused cleanly.
        for higher in [5u64, 99u64] {
            let mut future = v.clone();
            future["format"] = higher.into();
            assert!(matches!(
                decode(&serde_json::to_vec(&future).unwrap(), |_| Ok(Some(
                    b"{}".to_vec()
                ))),
                ManagedState::Unavailable {
                    repairable: false,
                    ..
                }
            ));
        }
    }

    #[test]
    fn graph_lists_are_checked() {
        assert!(check_graphs(&["http://e/g".into()]).is_ok());
        assert!(check_graphs(&["not an iri".into()]).is_err());
        assert!(check_graphs(&["http://e/g".into(), "http://e/g".into()]).is_err());
    }
}
