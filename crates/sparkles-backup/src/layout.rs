//! The repository layout (format 1), the repository marker, and the name grammars.
//!
//! ```text
//! <prefix>/
//!   sparkles-repo.json            marker, created once (conditional create)
//!   blobs/<hh>/<address>          immutable content, keyed by digest and generation
//!   backups/<name>.json           manifests, immutable, created last (conditional create)
//!   locks/<uuid>.json             lease objects
//!   probe/<uuid>                  connection-test objects
//!   gc/publishing/v1/<uuid>.<name>.json   in-flight manifest claim
//!   gc/retired/<digest>/v1.<n>   permanent retirement of one physical address
//!   gc/last.json                  the last GC report (overwritten)
//! ```
//!
//! Keys here are relative to the repository root; the backend wraps the store so that
//! they land under the configured prefix.

use crate::error::{BackupError, Code, Result};
use object_store::path::Path as Key;
use serde::{Deserialize, Serialize};
use serde_json::Value as J;
use uuid::Uuid;

/// The default repository and manifest format.
pub const FORMAT: u32 = 1;
const CONFIGURED_FORMAT: u32 = sparkles_core::formats::BACKUP_LAYOUT.writes;
/// `kind` of the marker.
pub const MARKER_KIND: &str = "sparkles-backup-repository";
/// `kind` of a manifest.
pub const MANIFEST_KIND: &str = "sparkles-backup";
/// The marker object.
pub const MARKER: &str = "sparkles-repo.json";
pub const BLOBS: &str = "blobs";
pub const BACKUPS: &str = "backups";
pub const LOCKS: &str = "locks";
pub const PROBE: &str = "probe";
pub const GC_LAST: &str = "gc/last.json";

/// Piece size of new repositories (fixed in the marker at initialization).
pub const PIECE_BYTES: u64 = 32 << 20;
/// Largest manifest a reader accepts.
pub const MAX_MANIFEST_BYTES: u64 = 16 << 20;
/// Segments of an append-only file before it is stored from scratch.
pub const MAX_SEGMENTS: usize = 64;

pub fn marker_key() -> Key {
    Key::from(MARKER)
}

/// `blobs/<hh>/<id>` (`id` must be a valid blob id).
pub fn blob_key(id: &str) -> Key {
    Key::from(format!("{BLOBS}/{}/{id}", &id[..2]))
}

/// The blob id of a `blobs/<hh>/<id>` key, if it is one.
pub fn blob_id_of(key: &Key) -> Option<&str> {
    let s = key.as_ref().strip_prefix(BLOBS)?.strip_prefix('/')?;
    let (hh, id) = s.split_once('/')?;
    (hh.len() == 2 && id.starts_with(hh) && blob_address(id).is_some()).then_some(id)
}

/// `backups/<name>.json` (`name` must be a valid backup name).
pub fn manifest_key(name: &str) -> Key {
    Key::from(format!("{BACKUPS}/{name}.json"))
}

/// The backup name of a `backups/<name>.json` key, if it is one.
pub fn backup_name_of(key: &Key) -> Option<&str> {
    let s = key.as_ref().strip_prefix(BACKUPS)?.strip_prefix('/')?;
    let name = s.strip_suffix(".json")?;
    valid_backup_name(name).then_some(name)
}

pub(crate) const PUBLISHING: &str = "gc/publishing";

/// Each attempt gets its own claim, including concurrent copies of the same manifest.
pub(crate) fn publication_key(name: &str) -> Key {
    Key::from(format!("{PUBLISHING}/v1/{}.{name}.json", Uuid::new_v4()))
}

pub(crate) fn publication_name(key: &Key) -> Result<&str> {
    let parse = || {
        let path = key
            .as_ref()
            .strip_prefix(PUBLISHING)?
            .strip_prefix("/v1/")?;
        let (attempt, file) = path.split_once('.')?;
        Uuid::parse_str(attempt).ok()?;
        file.strip_suffix(".json")
            .filter(|name| valid_backup_name(name))
    };
    parse().ok_or_else(|| {
        BackupError::new(
            Code::IncompatibleFormat,
            format!("unsupported publication claim {key}"),
        )
    })
}

/// `locks/<id>.json`
pub fn lock_key(id: &str) -> Key {
    Key::from(format!("{LOCKS}/{id}.json"))
}

/// The lock id of a `locks/<id>.json` key, if it is one.
pub fn lock_id_of(key: &Key) -> Option<&str> {
    let s = key.as_ref().strip_prefix(LOCKS)?.strip_prefix('/')?;
    let id = s.strip_suffix(".json")?;
    (!id.is_empty() && !id.contains('/')).then_some(id)
}

/// `probe/<uuid>`
pub fn probe_key(id: Uuid) -> Key {
    Key::from(format!("{PROBE}/{id}"))
}

pub fn gc_last_key() -> Key {
    Key::from(GC_LAST)
}

// --------------------------------------------------------------------- grammars ------

/// Repository and policy names: `[a-z0-9][a-z0-9_-]{0,63}`.
pub fn valid_repo_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
}

/// Backup names: `[A-Za-z0-9][A-Za-z0-9._-]{0,63}` (the named-snapshot grammar).
pub fn valid_backup_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

/// Physical addresses use the content digest until its first retirement.
pub fn blob_address(id: &str) -> Option<(&str, u64)> {
    let (digest, generation) = match id.split_once(".v1.") {
        None => (id, 0),
        Some((digest, n)) => (digest, generation_number(n).filter(|&n| n != 0)?),
    };
    valid_blob_id(digest).then_some((digest, generation))
}

pub(crate) fn generation_number(n: &str) -> Option<u64> {
    let number = n.parse::<u64>().ok()?;
    (number.to_string() == n).then_some(number)
}

/// Extract the content id of an already validated physical address.
pub(crate) fn content_id(id: &str) -> &str {
    id.split_once(".v1.").map_or(id, |(digest, _)| digest)
}

/// Content ids: 64 lowercase hex digits.
pub fn valid_blob_id(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// Files at the database root that a backup may hold.
pub const ROOT_FILES: [&str; 37] = [
    sparkles_core::store::source_manifests::CURRENT,
    "CURRENT",
    "dataset.json",
    "commits.bin",
    "annotations.bin",
    "prefixes.json",
    "prefixes-removed.json",
    "describe.json",
    sparkles_core::store::INDEX_SETTINGS_FILE,
    "aggregate-errors.json",
    "text.json",
    "geo.json",
    "vector.json",
    "reasoning.json",
    "reasoning-imports.json",
    "origin.json",
    "validation.json",
    "validation-shapes.ttl",
    "validation-schema.shex",
    "validation-schema.json",
    "validation-log-shacl.jsonl",
    "validation-log-shex.jsonl",
    "validation-backfill-shacl.jsonl",
    "validation-backfill-shex.jsonl",
    "queries.json",
    "dashboards.json",
    "mappings.json",
    "algo.json",
    "graphql.json",
    "cypher.json",
    "gate.json",
    "managed.json",
    "evidence.json",
    "jobs.json",
    sparkles_core::view_contract::graphs::FILE,
    sparkles_core::mirror::FILE,
    "control.bin",
];

/// A manifest path can name a root file, a configuration history file, a source
/// manifest, or `gen-NNNN/<file>` with 4 to 8 digits
/// and a file name of `[A-Za-z0-9._-]{1,64}` other than `.` and `..`. Anything else
/// (absolute paths, `..`, more levels) is refused before a path is joined.
pub fn valid_backup_path(p: &str) -> bool {
    if ROOT_FILES.contains(&p)
        || crate::dataset_config::included(p)
        || configuration_history_path(p)
        || source_manifest_seq(p).is_some()
    {
        return true;
    }
    let Some((dir, file)) = p.split_once('/') else {
        return false;
    };
    valid_generation(dir)
        && !file.is_empty()
        && file.len() <= 64
        && file != "."
        && file != ".."
        && file
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

/// The commit of a source manifest at its canonical backup path.
pub(crate) fn source_manifest_seq(path: &str) -> Option<u64> {
    use sparkles_core::store::source_manifests::{DIRECTORY, file_seq};
    let (dir, file) = path.split_once('/')?;
    (dir == DIRECTORY).then(|| file_seq(file)).flatten()
}

/// Primary configuration history has a closed path grammar. In particular, a
/// required feature never grants access to arbitrary nested dataset files.
pub fn configuration_history_path(path: &str) -> bool {
    if imported_configuration_history_path(path) {
        return true;
    }
    let canonical_uuid = |value: &str| {
        Uuid::parse_str(value).is_ok_and(|id| !id.is_nil() && id.to_string() == value)
    };
    let mut parts = path.split('/');
    if parts.next() != Some("evidence-history") {
        return false;
    }
    let Some(lineage) = parts.next() else {
        return false;
    };
    if !canonical_uuid(lineage) {
        return false;
    }
    match (parts.next(), parts.next(), parts.next()) {
        (Some("coverage.json"), None, None) => true,
        (Some("generations"), Some(file), None) => {
            file.strip_suffix(".json").is_some_and(valid_blob_id)
        }
        _ => false,
    }
}

/// Closed path grammar for imported provenance closures carried by backups of
/// cloned or new-identity-restored activated stores (`evidence-configuration-history/2`).
pub fn imported_configuration_history_path(path: &str) -> bool {
    if path == "evidence-history/origin.json" {
        return true;
    }
    let Some(rest) = path.strip_prefix("evidence-history/imports/") else {
        return false;
    };
    let Some((digest, member)) = rest.split_once('/') else {
        return false;
    };
    if !valid_blob_id(digest) {
        return false;
    }
    if member == "origin.json" {
        return true;
    }
    let Some(source_rel) = member.strip_prefix("source/") else {
        return false;
    };
    imported_source_member_path(source_rel)
}

fn imported_source_member_path(path: &str) -> bool {
    let canonical_uuid = |value: &str| {
        Uuid::parse_str(value).is_ok_and(|id| !id.is_nil() && id.to_string() == value)
    };
    let primary_meta = |p: &str| {
        p.split_once('/').is_some_and(|(dir, file)| {
            valid_generation(dir) && matches!(file, "commit.json" | "meta.json")
        })
    };
    if let Some(rest) = path.strip_prefix("branches/") {
        let Some((id, member)) = rest.split_once('/') else {
            return false;
        };
        return canonical_uuid(id)
            && (matches!(
                member,
                "CURRENT" | "dataset.json" | "branch.json" | "history.json" | "origin.json"
            ) || primary_meta(member));
    }
    if let Some(rest) = path.strip_prefix("evidence-history/") {
        if rest == "origin.json" {
            return true;
        }
        let Some((lineage, member)) = rest.split_once('/') else {
            return false;
        };
        return canonical_uuid(lineage)
            && (member == "coverage.json"
                || member
                    .strip_prefix("generations/")
                    .and_then(|file| file.strip_suffix(".json"))
                    .is_some_and(valid_blob_id));
    }
    matches!(
        path,
        "CURRENT"
            | "dataset.json"
            | "family-dataset.json"
            | "managed.json"
            | "branches.json"
            | "branch.json"
            | "history.json"
            | "origin.json"
            | "prefixes.json"
            | "evidence.json"
            | "jobs.json"
            | "view-graphs.json"
            | "mirror.json"
    ) || primary_meta(path)
}

/// A generation directory name: `gen-` and 4 to 8 digits.
pub fn valid_generation(s: &str) -> bool {
    s.strip_prefix("gen-")
        .is_some_and(|d| (4..=8).contains(&d.len()) && d.bytes().all(|c| c.is_ascii_digit()))
}

/// `YYYYMMDDtHHMMSSz` of an instant (UTC), as used in default and template names.
pub fn time_tag(t: chrono::DateTime<chrono::Utc>) -> String {
    t.format("%Y%m%dt%H%M%Sz").to_string()
}

/// The default name of a backup of `dataset` at `t`: `{dataset}-{time}`, with the
/// dataset part shortened (and characters outside the grammar replaced) so the name
/// stays valid.
pub fn default_backup_name(dataset: &str, t: chrono::DateTime<chrono::Utc>) -> String {
    let tag = time_tag(t);
    let room = 64 - tag.len() - 1;
    let mut ds: String = dataset
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .take(room)
        .collect();
    if !ds.starts_with(|c: char| c.is_ascii_alphanumeric()) {
        ds.insert(0, 'b');
        ds.truncate(room);
    }
    format!("{ds}-{tag}")
}

// ----------------------------------------------------------------------- marker ------

/// `sparkles-repo.json`: the repository identity and required layout settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Marker {
    pub format: u32,
    pub kind: String,
    pub id: Uuid,
    pub created: String,
    /// `sparkles <version>`
    pub created_by: String,
    /// `sha256`
    pub hash: String,
    pub piece_bytes: u64,
    /// Optional client encryption descriptor; plaintext repositories store `null`.
    #[serde(default)]
    pub encryption: Option<J>,
    /// Repository-wide parameters for vocabulary chunking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunking: Option<crate::chunking::Chunking>,
    /// S3 placement and retention settings for immutable objects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s3_policy: Option<crate::S3WritePolicy>,
}

impl Marker {
    /// The marker of a new repository.
    pub fn new(id: Uuid, created: String) -> Marker {
        Marker {
            format: FORMAT,
            kind: MARKER_KIND.to_string(),
            id,
            created,
            created_by: format!("sparkles {}", env!("CARGO_PKG_VERSION")),
            hash: "sha256".to_string(),
            piece_bytes: PIECE_BYTES,
            encryption: None,
            chunking: None,
            s3_policy: None,
        }
    }

    /// Parse a stored marker and check that this build can use the repository
    /// (`422 incompatible-repository` otherwise).
    pub fn parse(bytes: &[u8]) -> Result<Marker> {
        let m: Marker = serde_json::from_slice(bytes).map_err(|e| {
            BackupError::new(
                Code::IncompatibleRepository,
                format!("{MARKER} does not parse: {e}"),
            )
        })?;
        m.check()?;
        Ok(m)
    }

    pub fn check(&self) -> Result<()> {
        let bad = |msg: String| Err(BackupError::new(Code::IncompatibleRepository, msg));
        if self.kind != MARKER_KIND {
            return bad(format!(
                "{MARKER}: kind {:?} is not {MARKER_KIND}",
                self.kind
            ));
        }
        let formats = sparkles_core::formats::BACKUP_LAYOUT.reads;
        if !formats.contains(&self.format) {
            return bad(format!(
                "repository format {} is unsupported; this build reads {formats:?}",
                self.format
            ));
        }
        if (self.format == CONFIGURED_FORMAT)
            != (self.chunking.is_some() || self.s3_policy.is_some())
        {
            return bad("repository format and layout settings disagree".into());
        }
        if self
            .chunking
            .as_ref()
            .is_some_and(|c| *c != crate::chunking::V1 || self.piece_bytes < 16 << 20)
        {
            return bad("unsupported repository chunking settings".into());
        }
        if self.s3_policy.as_ref().is_some_and(|p| !p.valid()) {
            return bad("invalid S3 storage policy".into());
        }
        if self.encryption.as_ref().is_some_and(|e| !e.is_null()) {
            #[cfg(feature = "encryption")]
            {
                let descriptor = crate::crypto::slots::Descriptor::parse(
                    self.encryption.as_ref().expect("checked"),
                )?;
                if self.id.is_nil()
                    || chrono::DateTime::parse_from_rfc3339(&self.created).is_err()
                    || self.hash != descriptor.ids
                    || self.piece_bytes == 0
                    || self.piece_bytes > crate::crypto::objects::MAX_PIECE_BYTES
                {
                    return bad("invalid encrypted repository hash or piece size".into());
                }
                return Ok(());
            }
            #[cfg(not(feature = "encryption"))]
            return bad("the repository is encrypted; this build cannot read it".into());
        }
        if self.hash != "sha256" {
            return bad(format!("unsupported blob hash {:?}", self.hash));
        }
        if self.piece_bytes == 0 || self.piece_bytes > 5 << 30 {
            return bad(format!("invalid pieceBytes {}", self.piece_bytes));
        }
        Ok(())
    }

    pub(crate) fn configure(&mut self, options: &crate::RepositoryOptions) {
        if options.content_defined_chunking {
            self.format = CONFIGURED_FORMAT;
            self.chunking = Some(crate::chunking::V1);
        }
        if let Some(policy) = &options.s3_policy {
            self.format = CONFIGURED_FORMAT;
            self.s3_policy = Some(policy.clone());
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec_pretty(self).expect("a marker serializes")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        let id = "ab".repeat(32);
        let k = blob_key(&id);
        assert_eq!(k.as_ref(), format!("blobs/ab/{id}"));
        assert_eq!(blob_id_of(&k), Some(id.as_str()));
        assert_eq!(blob_id_of(&Key::from(format!("blobs/cd/{id}"))), None);
        assert_eq!(blob_id_of(&Key::from("blobs/ab/xyz")), None);
        let m = manifest_key("b1.x");
        assert_eq!(m.as_ref(), "backups/b1.x.json");
        assert_eq!(backup_name_of(&m), Some("b1.x"));
        assert_eq!(backup_name_of(&Key::from("backups/.json")), None);
        assert_eq!(backup_name_of(&Key::from("backups/a/b.json")), None);
        assert_eq!(lock_id_of(&lock_key("x")), Some("x"));
        assert_eq!(
            probe_key(Uuid::nil()).as_ref(),
            format!("probe/{}", Uuid::nil())
        );
        assert_eq!(gc_last_key().as_ref(), "gc/last.json");
        assert_eq!(marker_key().as_ref(), "sparkles-repo.json");
    }

    #[test]
    fn grammars() {
        assert!(valid_repo_name("s3-main") && valid_repo_name("0_x"));
        for bad in ["", "S3", "-a", "a.b", &"a".repeat(65)] {
            assert!(!valid_repo_name(bad), "{bad}");
        }
        assert!(valid_backup_name("wiki-20260930t140311z") && valid_backup_name("B.1_x"));
        for bad in ["", ".a", "a/b", "a b", &"a".repeat(65)] {
            assert!(!valid_backup_name(bad), "{bad}");
        }
        assert!(valid_blob_id(&"0f".repeat(32)));
        assert!(!valid_blob_id(&"0F".repeat(32)) && !valid_blob_id("ABC"));
    }

    #[test]
    fn backup_paths() {
        assert!(valid_backup_path("dashboards.json"));
        assert!(!valid_backup_path("other-dashboards.json"));
        assert!(!valid_backup_path("dashboards.json/secret"));
        for ok in [
            "CURRENT",
            "commits.bin",
            "source-current.json",
            "source-manifests/0.json",
            "source-manifests/135.json",
            "validation-shapes.ttl",
            "validation-schema.shex",
            "validation-schema.json",
            "gen-0001/spo.dat",
            "gen-12345678/wal.log",
            "gen-0001/.hidden",
        ] {
            assert!(valid_backup_path(ok), "{ok}");
        }
        for bad in [
            "../x",
            "/etc/passwd",
            "gen-0001/../../x",
            "gen-0001/..",
            "gen-0001/.",
            "gen-001/spo.dat",
            "gen-0001/a/b",
            "gen-0001/",
            "sparkles.lock",
            "text/meta.json",
            "history.json",
            "CURRENT/x",
            "source-manifests/00.json",
            ".source-credentials/token.bearer",
            ".source-partials/download.part",
        ] {
            assert!(!valid_backup_path(bad), "{bad}");
        }
    }

    #[test]
    fn configuration_history_paths_are_closed_and_canonical() {
        let lineage = "0b6e5c1a-0000-4000-8000-000000000001";
        let generation = format!(
            "evidence-history/{lineage}/generations/{}.json",
            "ab".repeat(32)
        );
        for path in [
            format!("evidence-history/{lineage}/coverage.json"),
            generation.clone(),
            "evidence-history/origin.json".into(),
        ] {
            assert!(configuration_history_path(&path), "{path}");
            assert!(valid_backup_path(&path), "{path}");
        }
        for path in [
            generation.replace("ab", "AB"),
            generation.replace(lineage, "00000000-0000-0000-0000-000000000000"),
            generation.replace(lineage, &lineage.to_uppercase()),
            format!("evidence-history/{lineage}/generations/../coverage.json"),
            format!(
                "evidence-history/{lineage}/generations/{}.json/extra",
                "ab".repeat(32)
            ),
            format!("evidence-history/{lineage}/other.json"),
            format!("evidence-history/{lineage}/coverage.json/"),
            "evidence-history/origin.json/extra".into(),
            "evidence-history/../managed.json".into(),
        ] {
            assert!(!valid_backup_path(&path), "{path}");
        }
    }

    #[test]
    fn default_names_are_valid() {
        let t = chrono::DateTime::parse_from_rfc3339("2026-09-30T14:03:11.482Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        assert_eq!(time_tag(t), "20260930t140311z");
        assert_eq!(default_backup_name("wiki", t), "wiki-20260930t140311z");
        for ds in ["x".repeat(64), "_a".into(), "a b".into()] {
            let n = default_backup_name(&ds, t);
            assert!(valid_backup_name(&n), "{n}");
        }
    }

    #[test]
    fn marker_checks() {
        let m = Marker::new(Uuid::nil(), "2026-09-30T14:00:00.000Z".into());
        let back = Marker::parse(&m.to_bytes()).unwrap();
        assert_eq!(back, m);
        let v = serde_json::to_value(&m).unwrap();
        assert_eq!(v["pieceBytes"], 33_554_432);
        assert!(v["encryption"].is_null());
        let with = |k: &str, val: J| {
            let mut v = v.clone();
            v[k] = val;
            Marker::parse(&serde_json::to_vec(&v).unwrap())
        };
        assert_eq!(
            with("format", 2.into()).unwrap_err().code(),
            Code::IncompatibleRepository
        );
        assert!(with("encryption", serde_json::json!({"scheme": "age"})).is_err());
        assert!(with("kind", "other".into()).is_err());
        assert!(with("unknownField", 1.into()).is_ok());
        assert!(Marker::parse(b"{").is_err());
    }
}
