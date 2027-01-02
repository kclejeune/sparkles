//! An atomic run has exactly one publication key. Dataset manifests live inside
//! it, so even an Object Lock repository cannot expose half a run. Datasets
//! have independent commit streams. Each member records its own writer cut.

use crate::{BackupError, Code, Manifest, Result, layout};
use serde_json::{Value, json};
use sparkles_core::{
    formats,
    store::{CapturedFile, FileKind, FileSource},
};
use std::{collections::HashSet, fs, path::Path};

pub(crate) const KIND: &str = formats::BACKUP_RUN.id;
pub(crate) const FORMAT: u32 = formats::BACKUP_RUN.writes;
const SERVER_FILES: &[&str] = &[
    "models.json",
    "notifications.json",
    "watches.json",
    "resources.json",
    "source-grants.json",
    "source-state.json",
    "governance.json",
    "connections.json",
    "outbound.json",
    "registries.json",
    "auth/tokens.json",
    "backup/repositories.json",
    "backup/policies.json",
];

fn plain_name(name: &str, max: usize) -> bool {
    !name.is_empty()
        && name.len() <= max
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn storage_pin(path: &str) -> bool {
    path.strip_prefix("backup/repositories.json.")
        .and_then(|p| p.strip_suffix(".storage.json"))
        .is_some_and(layout::valid_repo_name)
}

fn secret(path: &str) -> bool {
    path.strip_prefix("secrets/")
        .is_some_and(|name| plain_name(name, 128) && !name.starts_with('-'))
}

pub(crate) fn check_version(m: &Manifest) -> Result<()> {
    if !formats::BACKUP_RUN.reads(m.format)
        || m.requires
            .iter()
            .any(|f| f != crate::manifest::GENERATION && f != crate::provenance::FEATURE)
    {
        return Err(BackupError::new(
            Code::IncompatibleFormat,
            "unsupported backup run version or required feature",
        ));
    }
    crate::manifest::check_generations(m)?;
    if m.members.iter().any(|ds| {
        ds.kind != layout::MANIFEST_KIND
            || !ds.members.is_empty()
            || !formats::BACKUP_MANIFEST.reads.contains(&ds.format)
    }) {
        return Err(BackupError::invalid_backup(
            "members",
            "unsupported dataset manifest in run",
        ));
    }
    Ok(())
}

pub(crate) fn validate(m: &Manifest, piece: u64, formats: &[u32], ctl: &crate::Ctl) -> Result<()> {
    check_version(m)?;
    let server = m.dataset.kind == "server";
    if !layout::valid_backup_name(&m.name)
        || m.dataset.name != m.dataset.kind
        || m.run.as_ref() != Some(&m.name)
        || (!server && (m.dataset.kind != "multi" || m.members.is_empty()))
        || !m.retained.is_empty()
        || m.dataset.branch.is_some()
        || m.dataset.id != m.id
        || m.id.is_nil()
    {
        return Err(BackupError::invalid_backup("run", "invalid run header"));
    }
    let mut names = HashSet::new();
    let mut ids = HashSet::new();
    for ds in &m.members {
        let name = ds.dataset.name.as_str();
        if !plain_name(name, 64)
            || name == "ui"
            || !names.insert(name)
            || !ids.insert(ds.dataset.id)
            || ds.dataset.branch.is_some()
            || ds.repository_id != m.repository_id
            || ds.encryption != m.encryption
            || ds.run != m.run
            || ds.name != m.name
            || !matches!(ds.dataset.kind.as_str(), "mem" | "persistent")
        {
            return Err(BackupError::invalid_backup(
                "members",
                "invalid or duplicate dataset in run",
            ));
        }
        crate::manifest::validate_controlled(ds, piece, formats, ctl)?;
    }
    let provenance = m.files.iter().any(|f| f.path == crate::provenance::PATH);
    if m.requires
        .iter()
        .filter(|r| *r == crate::provenance::FEATURE)
        .count()
        != usize::from(provenance)
    {
        return Err(BackupError::invalid_backup(
            "requires",
            "config-provenance/1 must match its run file",
        ));
    }
    let mut paths = HashSet::new();
    for f in &m.files {
        ctl.check()?;
        if !(f.path == "config.json"
            || (server
                && (SERVER_FILES.contains(&f.path.as_str())
                    // Legacy runs could include these two paths.
                    || matches!(f.path.as_str(), "auth/users.json" | "settings.json")
                    || (f.path == crate::provenance::PATH && f.size <= crate::provenance::LIMIT)
                    || storage_pin(&f.path)
                    || secret(&f.path))))
            || !paths.insert(f.path.as_str())
            || f.kind != FileKind::Meta
            || f.definition.is_some()
            || f.chunker.is_some()
            || !layout::valid_blob_id(&f.sha256)
            || f.blobs.is_empty()
            || f.blobs
                .iter()
                .any(|b| layout::blob_address(&b.id).is_none() || b.size > piece)
            || f.blobs.iter().try_fold(0_u64, |n, b| n.checked_add(b.size)) != Some(f.size)
        {
            return Err(BackupError::invalid_backup("files", "invalid server file"));
        }
    }
    if !paths.contains("config.json") {
        return Err(BackupError::invalid_backup("files", "missing catalog"));
    }
    Ok(())
}

fn document(path: &str, bytes: &[u8]) -> Result<Value> {
    let v: Value =
        serde_json::from_slice(bytes).map_err(|e| BackupError::invalid_backup(path, e))?;
    let file = path.rsplit('/').next().unwrap();
    if formats::settings_file(file).is_some() {
        formats::check_settings(file, &v)?;
    } else if let Some(version) = v.get("format")
        && version != 1
    {
        return Err(BackupError::invalid_backup(
            path,
            "unsupported settings version",
        ));
    }
    Ok(v)
}

fn check_file(path: &str, bytes: &[u8]) -> Result<()> {
    if secret(path) {
        if !bytes.starts_with(crate::SEALED_SECRET_PREFIX.as_bytes()) {
            return Err(BackupError::invalid_backup(
                path,
                "unsealed or unsupported secret",
            ));
        }
    } else if storage_pin(path) {
        crate::registration::decode(Path::new(path), bytes)?;
    } else {
        document(path, bytes)?;
    }
    Ok(())
}

// Only named regular files, never a directory walk of the data directory.
// In particular sessions, device grants, key material and temp files stay out.
#[cfg(unix)]
pub(crate) fn read(root: &Path, path: &str) -> Result<Option<Vec<u8>>> {
    use rustix::fs::{Mode, OFlags, open, openat};
    use std::io::Read;
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let mut fd =
        open(root, flags | OFlags::DIRECTORY, Mode::empty()).map_err(std::io::Error::from)?;
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        let flags = if parts.peek().is_some() {
            flags | OFlags::DIRECTORY
        } else {
            flags
        };
        fd = match openat(&fd, part, flags, Mode::empty()) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR) => {
                return Err(BackupError::invalid_backup(
                    path,
                    "use regular files under the data directory and mount declarations separately. Symbolic links are not supported",
                ));
            }
            Err(e) => return Err(std::io::Error::from(e).into()),
        };
    }
    let mut file = fs::File::from(fd);
    if !file.metadata()?.is_file() {
        return Err(BackupError::invalid_backup(
            path,
            "expected a regular settings file",
        ));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

#[cfg(not(unix))]
pub(crate) fn read(root: &Path, path: &str) -> Result<Option<Vec<u8>>> {
    let mut p = root.to_path_buf();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        p.push(part);
        let meta = match fs::symlink_metadata(&p) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        if !(if parts.peek().is_some() {
            meta.is_dir()
        } else {
            meta.is_file()
        }) {
            return Err(BackupError::invalid_backup(
                path,
                "unexpected server file type",
            ));
        }
    }
    Ok(Some(fs::read(p)?))
}

fn meta(path: &str, bytes: Vec<u8>) -> CapturedFile {
    CapturedFile {
        path: path.into(),
        kind: FileKind::Meta,
        len: bytes.len() as u64,
        src: FileSource::Bytes(bytes.into()),
    }
}

/// Keep both server metadata reads on one side of an online secrets rotation.
/// Dataset capture and uploads do not hold this guard.
pub fn secrets_guard() -> std::sync::MutexGuard<'static, ()> {
    static GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    GATE.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Keep the catalog row (including its revision) only for captured datasets.
/// Memory datasets, like individual memory backups, restore as persistent.
pub(crate) fn capture(
    root: Option<&Path>,
    members: &[(&str, uuid::Uuid)],
    config: impl Fn() -> crate::RunConfig,
) -> Result<Vec<CapturedFile>> {
    if let Some(root) = root {
        crate::restore::check_directory(root)?;
    }
    let before = root.map(|_| config());
    // Rotation takes the settings lock before this guard. Both config
    // samples need that lock, so keep them outside the guarded reads.
    let guard = secrets_guard();
    let mut files = capture_once(root, members)?;
    // Settings writers replace individual files atomically. Reject a changing
    // set instead of mixing revisions across a registration and its policy.
    if root.is_some() {
        let check = capture_once(root, members)?;
        if files.len() != check.len() || files.iter().zip(check).any(|(a,b)| {
            a.path != b.path || !matches!((&a.src, &b.src), (FileSource::Bytes(x), FileSource::Bytes(y)) if x == y)
        }) {
            return Err(BackupError::new(Code::InvalidRequest, "server settings changed during capture, retry"));
        }
    }
    drop(guard);
    if let Some(before) = before {
        let after = config();
        if before.effective != after.effective || before.key_set() != after.key_set() {
            return Err(BackupError::new(
                Code::InvalidRequest,
                "server configuration changed during capture, retry",
            ));
        }
        let bytes = crate::provenance::encode(before, &files)?;
        files.push(meta(crate::provenance::PATH, bytes));
    }
    Ok(files)
}

fn capture_once(root: Option<&Path>, members: &[(&str, uuid::Uuid)]) -> Result<Vec<CapturedFile>> {
    let mut files = Vec::new();
    let mut catalog = json!({"datasets":[]});
    if let Some(root) = root {
        if let Some(bytes) = read(root, "config.json")? {
            catalog = document("config.json", &bytes)?;
        }
        for path in SERVER_FILES {
            if let Some(bytes) = read(root, path)? {
                check_file(path, &bytes)?;
                files.push(meta(path, bytes));
            }
        }
        let backup = root.join("backup");
        if backup.try_exists()? {
            for entry in fs::read_dir(&backup)? {
                let path = format!("backup/{}", entry?.file_name().to_string_lossy());
                if storage_pin(&path)
                    && let Some(bytes) = read(root, &path)?
                {
                    check_file(&path, &bytes)?;
                    files.push(meta(&path, bytes));
                }
            }
        }
        let dir = root.join("secrets");
        match fs::symlink_metadata(&dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
            Ok(m) if !m.is_dir() => {
                return Err(BackupError::invalid_backup("secrets", "not a directory"));
            }
            Ok(_) => {
                for entry in fs::read_dir(dir)? {
                    let path = format!("secrets/{}", entry?.file_name().to_string_lossy());
                    if secret(&path)
                        && let Some(bytes) = read(root, &path)?
                        && bytes.starts_with(formats::SEALED_SECRET_FAMILY.as_bytes())
                    {
                        check_file(&path, &bytes)?;
                        files.push(meta(&path, bytes));
                    }
                }
            }
        }
    }
    let rows = catalog
        .get_mut("datasets")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| BackupError::invalid_backup("config.json", "invalid catalog"))?;
    let original = std::mem::take(rows);
    let mut names = HashSet::new();
    let mut ids = HashSet::new();
    for &(name, id) in members {
        if !plain_name(name, 64)
            || name == "ui"
            || !names.insert(name)
            || id.is_nil()
            || !ids.insert(id)
        {
            return Err(BackupError::new(
                Code::InvalidRequest,
                "invalid or duplicate dataset in run",
            ));
        }
        let mut row = original
            .iter()
            .find(|v| v["name"] == name)
            .cloned()
            .unwrap_or_else(|| json!({"name":name}));
        if !row["id"].is_null() && row["id"] != id.to_string() {
            return Err(BackupError::invalid_backup(
                "config.json",
                "catalog identity changed during capture",
            ));
        }
        row["id"] = json!(id);
        row["type"] = json!("persistent");
        rows.push(row);
    }
    formats::stamp_settings("config.json", &mut catalog);
    files.push(meta(
        "config.json",
        serde_json::to_vec_pretty(&catalog).expect("JSON value"),
    ));
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

pub(crate) fn check_download(
    root: &Path,
    m: &Manifest,
) -> Result<(Vec<String>, Option<crate::ConfigProvenance>)> {
    let mut provenance = None;
    let mut quarantined = Vec::new();
    for f in &m.files {
        let path = root.join(&f.path);
        let bytes = read(root, &f.path)?
            .ok_or_else(|| BackupError::invalid_backup(&f.path, "missing server file"))?;
        if f.path == crate::provenance::PATH {
            provenance = Some(crate::provenance::decode(&bytes)?);
            fs::remove_file(path)?;
            continue;
        }
        if f.path == "config.json" {
            let catalog = document(&f.path, &bytes)?;
            let rows = catalog["datasets"]
                .as_array()
                .ok_or_else(|| BackupError::invalid_backup("config.json", "invalid catalog"))?;
            if rows.len() != m.members.len()
                || rows.iter().zip(&m.members).any(|(r, ds)| {
                    r["type"] != "persistent"
                        || r["name"] != ds.dataset.name
                        || r["id"] != ds.dataset.id.to_string()
                })
            {
                return Err(BackupError::invalid_backup(
                    "config.json",
                    "catalog does not match run",
                ));
            }
        } else {
            check_file(&f.path, &bytes)?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        }
    }
    // Keep registrations and their storage pins together. The runtime only
    // loads the active paths. No startup probe, scheduler, or outbound worker
    // sees the originals until the operator explicitly reinstates them.
    for f in &m.files {
        if f.path.starts_with("backup/")
            || matches!(
                f.path.as_str(),
                "models.json" | "notifications.json" | "watches.json" | "connections.json"
            )
        {
            let paused = root.join("restore-paused").join(&f.path);
            fs::create_dir_all(paused.parent().expect("paused server file"))?;
            fs::rename(root.join(&f.path), paused)?;
            quarantined.push(format!("restore-paused/{}", f.path));
        }
    }
    Ok((quarantined, provenance))
}

/// Disable both direct URLs and named providers before opening any restored store.
/// Keep the original bytes for reinstatement and leave vector search available.
pub(crate) fn pause_embeddings(dir: &Path, original: &Path) -> Result<bool> {
    use sparkles_core::vector::{VectorConfigFile, config::CONFIG_FILE};
    let Some(bytes) = read(dir, CONFIG_FILE)? else {
        return Ok(false);
    };
    let mut config: VectorConfigFile =
        serde_json::from_slice(&bytes).map_err(|e| BackupError::invalid_backup(CONFIG_FILE, e))?;
    config
        .validate()
        .map_err(|e| BackupError::invalid_backup(CONFIG_FILE, e))?;
    if config
        .indexes
        .values()
        .all(|index| index.embedding.is_none())
    {
        return Ok(false);
    }
    for index in config.indexes.values_mut() {
        index.embedding = None;
    }
    fs::create_dir_all(original)?;
    let active = dir.join(CONFIG_FILE);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&active, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(&active, original.join(CONFIG_FILE))?;
    fs::write(
        active,
        serde_json::to_vec_pretty(&config).expect("vector settings serialize"),
    )?;
    Ok(true)
}
