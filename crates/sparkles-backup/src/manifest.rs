//! Reading and validating manifests. A manifest comes from storage that someone else
//! may control: [`validate`] runs before anything is written for a restore.

mod pages;
use crate::cache::version_of;
use crate::error::Result;
use crate::layout::{
    MANIFEST_KIND, MAX_MANIFEST_BYTES, manifest_key, valid_backup_name, valid_backup_path,
    valid_blob_id, valid_generation,
};
use crate::{BackupError, Code, Manifest, Repository};
use futures::TryStreamExt;
use object_store::{GetOptions, ObjectMeta, ObjectStore};
pub(crate) use pages::encode;
use std::collections::{HashMap, HashSet};

pub(crate) const GENERATION: &str = "blob-generation/1";

pub(crate) fn generated(files: &[crate::FileEntry]) -> bool {
    files
        .iter()
        .flat_map(|f| &f.blobs)
        .any(|b| b.id.contains(".v1."))
}

pub(crate) fn check_generations(m: &Manifest) -> Result<()> {
    if generated(&m.files) != m.requires.iter().any(|f| f == GENERATION) {
        return Err(BackupError::invalid_backup(
            "requires",
            "blob-generation/1 must match the blob addresses",
        ));
    }
    Ok(())
}

/// Parse a plaintext manifest. Legacy JSON is bounded by [`MAX_MANIFEST_BYTES`].
/// Larger objects use SPKM version 1 framing, with the same inner format
/// checks for dataset manifests and runs. Does not run [`validate`].
pub fn parse(bytes: &[u8]) -> Result<Manifest> {
    if bytes.starts_with(pages::MAGIC) {
        return pages::decode(bytes, None, &Default::default());
    }
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(BackupError::invalid_backup(
            "manifest",
            format!("larger than {MAX_MANIFEST_BYTES} bytes"),
        ));
    }
    let m: Manifest =
        serde_json::from_slice(bytes).map_err(|e| BackupError::invalid_backup("manifest", e))?;
    check_version(m)
}

fn check_version(m: Manifest) -> Result<Manifest> {
    if m.is_run() {
        crate::run::check_version(&m)?;
        return Ok(m);
    }
    if !m.members.is_empty() {
        return Err(BackupError::invalid_backup(
            "members",
            "unexpected run members",
        ));
    }
    if m.kind != MANIFEST_KIND {
        return Err(BackupError::invalid_backup(
            "kind",
            format!("{:?} is not {MANIFEST_KIND}", m.kind),
        ));
    }
    if !sparkles_core::formats::BACKUP_MANIFEST
        .reads
        .contains(&m.format)
    {
        return Err(BackupError::invalid_backup(
            "format",
            format!("{} is not 1 or 2", m.format),
        ));
    }
    Ok(m)
}

/// Whether a configuration generation's or imported source descriptor's
/// content-addressed name agrees with its digest. Other paths have no
/// name-derived digest and always agree.
pub(crate) fn generation_name_matches(path: &str, sha256: &str) -> bool {
    if !crate::layout::configuration_history_path(path) {
        return true;
    }
    if let Some(rest) = path.strip_prefix("evidence-history/imports/")
        && let Some((digest, "origin.json")) = rest.split_once('/')
    {
        return digest == sha256;
    }
    path.rsplit_once("/generations/")
        .is_none_or(|(_, file)| file.strip_suffix(".json") == Some(sha256))
}

pub(crate) fn validate_for_repo(
    m: &Manifest,
    marker: &crate::layout::Marker,
    index_formats: &[u32],
    ctl: &crate::Ctl,
) -> Result<()> {
    validate_controlled(m, marker.piece_bytes, index_formats, ctl)?;
    if marker.chunking.is_none()
        && m.datasets()
            .iter()
            .any(|ds| ds.requires.iter().any(|f| f == crate::chunking::FEATURE))
    {
        return Err(BackupError::new(
            Code::IncompatibleFormat,
            "a content-defined backup requires a repository with vocabulary chunking enabled",
        ));
    }
    Ok(())
}

/// The manifest format of a backup of branch `name` (`None` for `main`): 2 for a
/// hierarchical name such as `git/<remote>/<ref>`, which older releases cannot read, and
/// 1 otherwise.
pub(crate) fn manifest_format(branch: Option<&str>) -> u32 {
    if branch.is_some_and(|n| n.contains('/')) {
        2
    } else {
        1
    }
}

/// Everything a restore checks before writing (`422 invalid-backup` naming the field;
/// `422 incompatible-format` for `indexFormat != index_format`):
/// * every `path` passes `layout::valid_backup_path`, without duplicates, and the only
///   generation directory named is `generation`;
/// * `size` is the sum of the blob sizes, every blob is at most `piece_bytes`, and
///   every blob id is valid (`layout::blob_address`);
/// * `dataset.id` and `commit` are well formed (`commit.generation` is `generation` or
///   an earlier one, `commit.ref == "commit:<seq>"`), `encryption` is null.
///
/// The content checks that need the downloaded files (`CURRENT` names `generation`;
/// `gen-NNNN/commit.json` has the dataset id and `baseSeq <= commit.seq`) are the
/// restore's.
pub fn validate(m: &Manifest, piece_bytes: u64, index_formats: &[u32]) -> Result<()> {
    validate_controlled(m, piece_bytes, index_formats, &crate::Ctl::default())
}

pub(crate) fn validate_controlled(
    m: &Manifest,
    piece_bytes: u64,
    index_formats: &[u32],
    ctl: &crate::Ctl,
) -> Result<()> {
    ctl.check()?;
    let bad = |field: &str, msg: String| Err(BackupError::invalid_backup(field, msg));
    if m.is_run() {
        return crate::run::validate(m, piece_bytes, index_formats, ctl);
    }
    if !m.members.is_empty() {
        return bad("members", "unexpected run members".into());
    }
    if m.kind != MANIFEST_KIND {
        return bad("kind", format!("{:?} is not {MANIFEST_KIND}", m.kind));
    }
    // format 2 marks, and only marks, a branch backup with a hierarchical name
    if m.format != manifest_format(m.dataset.branch.as_ref().map(|b| b.name.as_str())) {
        return bad(
            "format",
            format!(
                "{} is not the format of this backup's branch name",
                m.format
            ),
        );
    }
    // a backup restores as written when its index format is inside the window, and the
    // restored dataset then opens under the same rules as a database
    if !index_formats.contains(&m.index_format) {
        let reads = index_formats
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let remedy = if index_formats.iter().all(|&f| m.index_format > f) {
            "restore it with that release or a later one".to_string()
        } else {
            format!(
                "restore it with Sparkles {}, dump the dataset there and load the dump here",
                m.server.version
            )
        };
        return Err(BackupError::new(
            Code::IncompatibleFormat,
            format!(
                "backup uses index format {}, written by Sparkles {}; this build reads {reads}: {remedy}",
                m.index_format, m.server.version
            ),
        ));
    }
    // a feature of the generation that this build does not read, by name
    if let Err(e) =
        sparkles_core::builder::check_features("backup", &m.index_features, Some(&m.server.version))
    {
        return Err(BackupError::new(Code::IncompatibleFormat, e.to_string()));
    }
    if let Some(encryption) = m.encryption.as_ref().filter(|e| !e.is_null()) {
        #[cfg(feature = "encryption")]
        let supported = encryption.as_object().is_some_and(|e| e.len() == 2)
            && encryption
                .get("scheme")
                .and_then(|e| e.as_str())
                .is_some_and(|name| crate::crypto::objects::Scheme::parse(name).is_some())
            && encryption
                .get("epoch")
                .and_then(|e| e.as_u64())
                .is_some_and(|e| (1..=u32::MAX as u64).contains(&e));
        #[cfg(not(feature = "encryption"))]
        let supported = {
            let _ = encryption;
            false
        };
        if !supported {
            return bad(
                "encryption",
                "unsupported backup encryption metadata".into(),
            );
        }
    }
    if !valid_backup_name(&m.name) {
        return bad("name", format!("{:?} is not a valid backup name", m.name));
    }
    if m.dataset.id.is_nil() {
        return bad("dataset.id", "the nil UUID".into());
    }
    if m.dataset
        .next_ordinal
        .is_some_and(|n| !(1..=65536).contains(&n))
    {
        return bad("dataset.nextOrdinal", "invalid ordinal reservation".into());
    }
    if let Some(b) = &m.dataset.branch
        && (b.id != m.dataset.id
            || b.dataset_id.is_nil()
            || b.id == b.dataset_id
            || !sparkles_core::branch::valid_name(&b.name)
            || b.name == "main"
            || !(2..=65536).contains(&b.next_ordinal))
    {
        return bad(
            "dataset.branch",
            "invalid branch identity or ordinal reservation".into(),
        );
    }
    if m.dataset.name.is_empty() || m.dataset.name.chars().any(char::is_control) {
        return bad(
            "dataset.name",
            format!("{:?} is not a dataset name", m.dataset.name),
        );
    }
    if !valid_generation(&m.generation) {
        return bad(
            "generation",
            format!("{:?} is not a generation directory", m.generation),
        );
    }
    let c = &m.commit;
    // the head commit was recorded in `generation`, or in an earlier one when the
    // database was compacted after its last commit
    let number = |g: &str| g.strip_prefix("gen-").and_then(|d| d.parse::<u64>().ok());
    if !valid_generation(&c.generation) || number(&c.generation) > number(&m.generation) {
        return bad(
            "commit.generation",
            format!(
                "{:?} is not {:?} or an earlier generation",
                c.generation, m.generation
            ),
        );
    }
    if c.reference != format!("commit:{}", c.seq) {
        return bad(
            "commit.ref",
            format!("{:?} does not name commit {}", c.reference, c.seq),
        );
    }
    if c.parent != c.seq.checked_sub(1) {
        return bad(
            "commit.parent",
            format!("{:?} is not the parent of commit {}", c.parent, c.seq),
        );
    }
    if chrono::DateTime::parse_from_rfc3339(&c.timestamp).is_err() {
        return bad(
            "commit.timestamp",
            format!("{:?} is not an RFC 3339 time", c.timestamp),
        );
    }
    if m.files.is_empty() {
        return bad("files", "empty".into());
    }
    // Reuse the path index for both closure checks and duplicate detection.
    // Reject an impossible inventory before sizing the generation index.
    if m.retained.len() > m.files.len() / 2 {
        return bad("retained", "missing generation files".into());
    }
    let mut seen = HashSet::new();
    let mut has_text = false;
    for (i, f) in m.files.iter().enumerate() {
        ctl.check()?;
        if !seen.insert(f.path.as_str()) {
            return bad(
                &format!("files[{i}].path"),
                format!("{:?} appears twice", f.path),
            );
        }
        has_text |= crate::history::text_settings(&f.path);
    }
    if (m.index_format == 7) != m.index_features.iter().any(|f| f == "delta-runs-v1")
        || (m.index_format == 7 && !m.requires.iter().any(|f| f == "delta-runs/1"))
    {
        return bad(
            "indexFormat",
            "inconsistent lsm feature requirements".into(),
        );
    }
    if matches!(m.index_format, 6 | 7) {
        for name in ["meta.json", "stats.json"] {
            let path = format!("{}/{name}", m.generation);
            if !seen.contains(path.as_str()) {
                return bad("files", format!("missing {path}"));
            }
        }
    }
    // a feature this build does not know changes what the backup means: refused
    let retained = crate::history::validate(m, &seen, has_text, ctl)?;
    let features = sparkles_core::formats::BACKUP_MANIFEST_FEATURES;
    if let Some(f) = m.requires.iter().find(|f| !features.contains(&f.as_str())) {
        return Err(BackupError::new(
            Code::IncompatibleFormat,
            format!(
                "backup requires the manifest feature {f:?}, written by Sparkles {}; this build reads {}: restore it with that release or a later one",
                m.server.version,
                features.join(", ")
            ),
        ));
    }
    check_generations(m)?;
    let config = m
        .files
        .iter()
        .any(|f| crate::dataset_config::included(&f.path));
    if m.requires
        .iter()
        .filter(|r| *r == crate::dataset_config::FEATURE)
        .count()
        != usize::from(config)
    {
        return bad(
            "requires",
            "dataset-config/1 must match the dataset settings".into(),
        );
    }
    if seen.contains("rdfs-schema.nt") && !seen.contains("rdfs.json") {
        return bad("files", "rdfs-schema.nt needs rdfs.json".into());
    }
    let definitions = m.requires.iter().any(|r| r == "definitions");
    let mut total = 0u64;
    let history_v2 = m
        .requires
        .iter()
        .any(|feature| feature == "evidence-configuration-history/2");
    let history_required = history_v2
        || m.requires
            .iter()
            .any(|feature| feature == "evidence-configuration-history/1");
    let mut history_files = false;
    let mut imported_source_files = false;
    let chunker_required = m.requires.iter().any(|f| f == crate::chunking::FEATURE);
    let mut chunked_files = false;
    for (i, f) in m.files.iter().enumerate() {
        ctl.check()?;
        let field = |k: &str| format!("files[{i}].{k}");
        if let Some(crate::chunking::Chunker::Unknown(name)) = &f.chunker {
            return Err(BackupError::new(
                Code::IncompatibleFormat,
                format!("unsupported chunker {name:?}"),
            ));
        }
        if f.path == "git-sync.json" && f.size > sparkles_core::formats::GIT_SYNC_MAX_BYTES as u64 {
            return bad(&field("size"), "oversized git-sync.json".into());
        }
        if crate::dataset_config::included(&f.path)
            && (f.kind != sparkles_core::store::FileKind::Meta || f.definition.is_some())
        {
            return bad(&field("path"), "expected dataset settings metadata".into());
        }
        if f.chunker.is_some() {
            chunked_files = true;
            if !chunker_required
                || !crate::chunking::eligible(&f.path, f.kind)
                || f.definition.is_some()
                || !crate::chunking::valid_sizes(&f.blobs)
            {
                return bad(&field("chunker"), "invalid FastCDC vocabulary file".into());
            }
        }
        if f.path == sparkles_core::store::INDEX_SETTINGS_FILE
            && (f.kind != sparkles_core::store::FileKind::Meta
                || f.size > piece_bytes
                || f.definition.is_some())
        {
            return bad(
                &field("path"),
                "index settings must be a metadata file within the piece limit".into(),
            );
        }
        let history = crate::layout::configuration_history_path(&f.path);
        let imported = crate::layout::imported_configuration_history_path(&f.path);
        if history {
            history_files = true;
            if f.path.starts_with("evidence-history/imports/") {
                imported_source_files = true;
            }
            if imported && !history_v2 {
                return bad(
                    &field("path"),
                    "imported configuration history needs evidence-configuration-history/2".into(),
                );
            }
            if !history_required {
                return bad(
                    &field("path"),
                    "configuration history needs evidence-configuration-history/1".into(),
                );
            }
            if f.definition.is_some() || f.kind != sparkles_core::store::FileKind::Immutable {
                return bad(
                    &field("path"),
                    "configuration history must be immutable primary data".into(),
                );
            }
            if !generation_name_matches(&f.path, &f.sha256) {
                return bad(
                    &field("sha256"),
                    "configuration generation name differs from its digest".into(),
                );
            }
        }
        let source_manifest = crate::layout::source_manifest_seq(&f.path);
        if let Some(seq) = source_manifest
            && (seq > m.commit.seq
                || f.definition.is_some()
                || f.kind != sparkles_core::store::FileKind::Immutable)
        {
            return bad(
                &field("path"),
                "source manifest must be immutable data at the backup cut".into(),
            );
        }
        if let Some(d) = &f.definition {
            check_definition(m, i, f, d, definitions)?;
        } else if !(valid_backup_path(&f.path)
            || (crate::history::text_settings(&f.path)
                && f.size <= crate::history::MAX_TEXT_SETTINGS
                && !m.retained.is_empty()
                && f.kind == sparkles_core::store::FileKind::Meta)
            || (f.path == "history.json"
                && !m.retained.is_empty()
                && f.kind == sparkles_core::store::FileKind::Meta))
        {
            return bad(&field("path"), format!("{:?} is not allowed", f.path));
        } else if !history
            && source_manifest.is_none()
            && let Some((dir, _)) = f.path.split_once('/')
            && dir != m.generation
            && !retained.contains(dir)
        {
            return bad(
                &field("path"),
                format!("{:?} is outside the generation {}", f.path, m.generation),
            );
        }
        if !valid_blob_id(&f.sha256) {
            return bad(&field("sha256"), format!("{:?} is not a SHA-256", f.sha256));
        }
        if f.blobs.is_empty() {
            return bad(&field("blobs"), "empty".into());
        }
        let mut sum = 0u64;
        for (j, b) in f.blobs.iter().enumerate() {
            if j.is_multiple_of(1024) {
                ctl.check()?;
            }
            if crate::layout::blob_address(&b.id).is_none() {
                return bad(
                    &format!("files[{i}].blobs[{j}].id"),
                    format!("{:?} is not a blob id", b.id),
                );
            }
            if b.size > piece_bytes {
                return bad(
                    &format!("files[{i}].blobs[{j}].size"),
                    format!("{} is larger than a piece ({piece_bytes})", b.size),
                );
            }
            sum = sum
                .checked_add(b.size)
                .ok_or_else(|| BackupError::invalid_backup(&field("blobs"), "sizes overflow"))?;
        }
        if sum != f.size {
            return bad(
                &field("size"),
                format!("{} is not the sum of its blob sizes ({sum})", f.size),
            );
        }
        total = total
            .checked_add(f.size)
            .ok_or_else(|| BackupError::invalid_backup("files", "sizes overflow"))?;
    }
    if chunker_required && !chunked_files {
        return bad(
            "requires",
            "FastCDC requires a chunked vocabulary file".into(),
        );
    }
    if !seen.contains("CURRENT") {
        return bad("files", "no CURRENT".into());
    }
    if history_required && (!history_files || !seen.contains("managed.json")) {
        return bad(
            "files",
            "configuration history needs its primary closure and managed.json".into(),
        );
    }
    if history_v2 && (!seen.contains("evidence-history/origin.json") || !imported_source_files) {
        return bad(
            "files",
            "evidence-configuration-history/2 requires evidence-history/origin.json and evidence-history/imports/".into(),
        );
    }
    // The control closure (spec C26 §7.3): the feature and the jobs settings each need
    // the checkpoint, and the checkpoint needs the feature. Its content is checked
    // against the dataset before the restore reidentifies or publishes it.
    let control_required = m.requires.iter().any(|feature| feature == "control/1");
    let checkpoint = seen.contains(sparkles_core::control::CHECKPOINT_FILE);
    if (control_required || seen.contains(sparkles_core::jobs::FILE)) && !checkpoint {
        return bad(
            "files",
            "the control feature and the jobs settings need control.bin".into(),
        );
    }
    if checkpoint && !control_required {
        return bad("requires", "control.bin needs the feature control/1".into());
    }
    Ok(())
}

/// The largest definition file a reader accepts.
pub use sparkles_core::formats::MAX_DEFINITION_BYTES;

/// A definition entry (`files[i].definition`): announced by `requires`, a meta file of
/// at most [`MAX_DEFINITION_BYTES`] at its kind's path, and a file version this build
/// reads. An unknown kind is refused when it is required, and is skipped by the
/// restore otherwise, once its path is a plain relative one.
fn check_definition(
    m: &Manifest,
    i: usize,
    f: &crate::FileEntry,
    d: &crate::DefinitionRef,
    definitions: bool,
) -> Result<()> {
    let bad =
        |k: &str, msg: String| Err(BackupError::invalid_backup(&format!("files[{i}].{k}"), msg));
    if !definitions {
        return Err(BackupError::invalid_backup(
            "requires",
            format!(
                "{:?} is a definition, and `definitions` is not required",
                f.path
            ),
        ));
    }
    if f.kind != sparkles_core::store::FileKind::Meta {
        return bad(
            "kind",
            format!("definition {:?} is not a meta file", f.path),
        );
    }
    if f.size > MAX_DEFINITION_BYTES {
        return bad(
            "size",
            format!(
                "definition {:?} is larger than {MAX_DEFINITION_BYTES} bytes",
                f.path
            ),
        );
    }
    if d.kind == sparkles_core::store::definitions::FAILED_VIEW {
        if d.format != 1 {
            return Err(BackupError::new(
                Code::IncompatibleFormat,
                "unknown failed view entry format",
            ));
        }
        if !d.required
            || sparkles_core::formats::definition_kind("view")
                .unwrap()
                .name_of(&f.path)
                .is_none()
        {
            return bad("path", "invalid failed view path or optional entry".into());
        }
        return Ok(());
    }
    let Some(kind) = sparkles_core::formats::definition_kind(&d.kind) else {
        if d.required {
            return Err(BackupError::new(
                Code::IncompatibleFormat,
                format!(
                    "backup holds a definition of kind {:?} ({}), written by Sparkles {}, which this build does not know: restore it with that release or a later one",
                    d.kind, f.path, m.server.version
                ),
            ));
        }
        let plain = f.path.split('/').all(|p| {
            !p.is_empty()
                && p != "."
                && p != ".."
                && p.len() <= 64
                && p.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        });
        if !plain || f.path.split('/').count() > 4 {
            return bad("path", format!("{:?} is not allowed", f.path));
        }
        return Ok(());
    };
    if kind.name_of(&f.path).is_none() {
        return bad(
            "path",
            format!("{:?} is not a {} definition path", f.path, kind.id),
        );
    }
    if d.format == 0 {
        return bad("definition.format", "0 is not a version".into());
    }
    // an entry holds a definition as it runs: a paused file never leaves its dataset
    if !kind.running_format(d.format) {
        return Err(BackupError::new(
            Code::IncompatibleFormat,
            format!(
                "{} has {} format {}, written by Sparkles {}; this build reads up to {}: restore it with that release or a later one",
                f.path, kind.file, d.format, m.server.version, kind.writes
            ),
        ));
    }
    Ok(())
}

/// The files of `m` that a restore writes: every file but the definitions of a kind
/// this build does not know and that are not required.
pub fn restored_files(m: &Manifest) -> Vec<crate::FileEntry> {
    m.files
        .iter()
        .filter(|f| {
            f.definition.as_ref().is_none_or(|d| {
                d.kind == sparkles_core::store::definitions::FAILED_VIEW
                    || sparkles_core::formats::definition_kind(&d.kind).is_some()
            })
        })
        .cloned()
        .collect()
}

/// The total size of a manifest's files: the restored directory's size before the
/// store adds anything (from the file sizes, not the informational `stats`).
pub fn logical_size(m: &Manifest) -> u64 {
    m.files.iter().fold(0u64, |a, f| a.saturating_add(f.size))
}

/// Read the manifest of backup `name`: from the repository's manifest cache when `meta`
/// (a listing entry) matches a cached entry, else with a `GET` (then cached). Returns
/// the manifest, its object metadata, and whether it was fetched with a `GET`.
/// `404 no-such-backup` if it does not exist; `422 invalid-backup` if it is larger than
/// the storage framing allows or its manifest fails validation.
pub(crate) async fn fetch(
    repo: &Repository,
    name: &str,
    meta: Option<&ObjectMeta>,
) -> Result<(Manifest, ObjectMeta, bool)> {
    let security = repo.security().await?;
    fetch_with_security(repo, name, meta, &security).await
}

pub(crate) fn missing(repo: &Repository, name: &str) -> BackupError {
    BackupError::new(
        Code::NoSuchBackup,
        format!("no backup {name:?} in repository {}", repo.config.name),
    )
}

pub(crate) async fn fetch_with_security(
    repo: &Repository,
    name: &str,
    meta: Option<&ObjectMeta>,
    security: &crate::security::Security,
) -> Result<(Manifest, ObjectMeta, bool)> {
    if !valid_backup_name(name) {
        return Err(missing(repo, name));
    }
    if let Some(meta) = meta {
        if security.encrypted() {
            if let Some(bytes) = repo.cache.get_sealed(name, &version_of(meta), meta.size) {
                // Corrupted local caches are misses, not authoritative repository failures.
                if let Ok(m) = security.open_manifest(name, &bytes) {
                    return Ok((m, meta.clone(), false));
                }
            }
        } else if let Some(m) = repo.cache.get(name, &version_of(meta), meta.size) {
            return Ok((m, meta.clone(), false));
        }
    }
    let got = match repo
        .store
        .get_opts(&manifest_key(name), GetOptions::default())
        .await
    {
        Ok(g) => g,
        Err(object_store::Error::NotFound { .. }) => return Err(missing(repo, name)),
        Err(e) => return Err(e.into()),
    };
    let meta = got.meta.clone();
    let (m, bytes) = read_manifest(got, name, security).await?;
    // Never put a large manifest into the legacy cache.
    if bytes.starts_with(pages::MAGIC) {
        return Ok((m, meta, true));
    }
    if security.encrypted() {
        repo.cache
            .put_sealed(name, &version_of(&meta), meta.size, &bytes);
    } else {
        repo.cache.put(name, &version_of(&meta), meta.size, &m);
    }
    Ok((m, meta, true))
}

/// Finish LIST before any GET. The listing may hold the only store permit.
pub(crate) async fn publication_claims(repo: &Repository) -> Result<Vec<ObjectMeta>> {
    Ok(repo
        .store
        .list(Some(&object_store::path::Path::from(
            crate::layout::PUBLISHING,
        )))
        .try_collect()
        .await?)
}

/// Read a GC root without consulting the cache for the public manifest of
/// the same name. Cleanup may have completed between listing and GET.
/// Callers must scan visible manifests *after* checking pending publications.
pub(crate) async fn read_claim(
    repo: &Repository,
    key: &object_store::path::Path,
    security: &crate::security::Security,
) -> Result<Option<Manifest>> {
    let name = crate::layout::publication_name(key)?;
    let got = match repo.store.get_opts(key, GetOptions::default()).await {
        Ok(got) => got,
        Err(object_store::Error::NotFound { .. }) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let (manifest, _) = read_manifest(got, name, security).await?;
    Ok(Some(manifest))
}

/// Shared bounds and authentication for current and version-pinned reads.
pub(crate) async fn read_manifest(
    got: object_store::GetResult,
    name: &str,
    security: &crate::security::Security,
) -> Result<(Manifest, Vec<u8>)> {
    let size = got.meta.size;
    let legacy = security.manifest_limit();
    if size > pages::MAX_STORED {
        return Err(BackupError::invalid_backup(
            "manifest",
            "stored-size limit exceeded",
        ));
    }
    let mut stream = got.into_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.try_next().await? {
        if (bytes.len() as u64).saturating_add(chunk.len() as u64) > size {
            return Err(BackupError::invalid_backup(
                "manifest",
                "stored size differs from metadata",
            ));
        }
        if size > legacy && bytes.len() < pages::MAGIC.len() {
            let n = chunk.len().min(pages::MAGIC.len() - bytes.len());
            if pages::MAGIC[bytes.len()..bytes.len() + n] != chunk[..n] {
                return Err(BackupError::invalid_backup(
                    "manifest",
                    "legacy manifest exceeds size limit",
                ));
            }
        }
        let version = pages::MAGIC.len();
        if bytes.len() <= version
            && bytes.len() + chunk.len() > version
            && bytes
                .iter()
                .chain(chunk.iter())
                .take(version)
                .copied()
                .eq(*pages::MAGIC)
        {
            pages::check_version_byte(chunk[version - bytes.len()])?;
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.len() as u64 != size {
        return Err(BackupError::invalid_backup(
            "manifest",
            "truncated manifest",
        ));
    }
    let m = if bytes.starts_with(pages::MAGIC) {
        pages::decode(&bytes, Some(name), security)?
    } else {
        security.open_manifest(name, &bytes)?
    };
    Ok((m, bytes))
}

pub(crate) type GenerationFiles<'a> = HashMap<&'a str, &'a crate::FileEntry>;

/// Build one borrowed index per inventory. Each generation consumes its
/// own entries during the metadata check without rescanning other files.
pub(crate) fn generation_files<'a>(
    m: &'a Manifest,
    ctl: &crate::Ctl,
) -> Result<HashMap<&'a str, GenerationFiles<'a>>> {
    let mut generations = HashMap::<_, GenerationFiles<'_>>::new();
    for f in &m.files {
        ctl.check()?;
        if let Some((g, name)) = f.path.split_once('/')
            && g.starts_with("gen-")
        {
            generations.entry(g).or_default().insert(name, f);
        }
    }
    Ok(generations)
}

#[cfg(test)]
pub(crate) fn check_index(m: &Manifest, generation: &str, bytes: &[u8]) -> Result<()> {
    let ctl = crate::Ctl::default();
    let files = generation_files(m, &ctl)?
        .remove(generation)
        .unwrap_or_default();
    check_generation(m, generation, bytes, files, &ctl).map(|_| ())
}

pub(crate) fn check_reader(generation: &str, recorded: u32, required: u32) -> Result<()> {
    if recorded < required {
        return Err(BackupError::invalid_backup(
            "dataset.json",
            format!("dataset declares reader {recorded}, {generation} requires reader {required}"),
        ));
    }
    Ok(())
}

/// Bind F05's flat file list to the authenticated generation metadata before
/// publication and restore. Each retained directory has its own format.
pub(crate) fn check_generation(
    m: &Manifest,
    generation: &str,
    bytes: &[u8],
    mut files: GenerationFiles<'_>,
    ctl: &crate::Ctl,
) -> Result<u32> {
    ctl.check()?;
    let bad = |why: &str| BackupError::invalid_backup("files", format!("{generation}: {why}"));
    let meta = sparkles_core::builder::parse_index_meta(bytes, generation, Some(&m.server.version))
        .map_err(|e| match e {
            sparkles_core::Error::Unsupported(_) => {
                BackupError::new(Code::IncompatibleFormat, e.to_string())
            }
            _ => bad(&e.to_string()),
        })?;
    // A legacy `flat` manifest may omit its feature list. The generation
    // reader above still checks all features declared in meta.json.
    if generation == m.generation
        && (m.index_format != meta.format_version
            || (meta.directory.is_some() && m.index_features != meta.features))
    {
        return Err(bad("index metadata differs from manifest"));
    }
    if meta.format_version == 7 && !m.requires.iter().any(|f| f == "delta-runs/1") {
        return Err(bad("missing lsm backup requirement"));
    }
    let required = meta.required_reader(files.contains_key("stats.bin"));
    let Some(d) = meta.directory else {
        return Ok(required);
    };
    if files
        .remove("meta.json")
        .is_none_or(|f| f.sha256 != crate::blob::blob_id(bytes))
    {
        return Err(bad("meta.json digest mismatch"));
    }
    for (name, desc) in d.files() {
        ctl.check()?;
        if files
            .remove(name.as_str())
            .is_none_or(|f| f.size != desc.bytes || f.sha256 != desc.sha256 || f.chunker.is_some())
        {
            return Err(bad(&format!("missing or mismatched {name}")));
        }
    }
    if files
        .keys()
        .any(|name| !matches!(*name, "wal.log" | "delta.vocab" | "commit.json"))
    {
        return Err(bad("undeclared index file"));
    }
    Ok(required)
}
pub(crate) fn index_generations(m: &Manifest) -> impl Iterator<Item = &str> {
    std::iter::once(m.generation.as_str()).chain(
        m.retained
            .iter()
            .map(|g| g.name.as_str())
            .filter(|g| *g != m.generation),
    )
}

#[cfg(test)]
#[path = "manifest_tests.rs"]
mod tests;
