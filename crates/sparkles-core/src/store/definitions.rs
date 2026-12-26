//! Dataset-managed definitions that backups and clones capture with the data (spec F05,
//! "Recovery of managed definitions"): the kinds of [`crate::formats::DEFINITIONS`],
//! such as the views' `views/NAME/view.json`.
//!
//! A capture reads the definitions while it holds the store's writer lock, so the
//! definitions it records were current when the captured commit was the head. The
//! lock order is the store's writer lock, then the registry of [`DefinitionSource`]s,
//! then each source's own snapshot lock. A source's snapshot lock is a leaf: it is held
//! only to clone the current revision, and its owner changes it while holding nothing
//! that waits for the writer lock. No network transfer runs under any of these locks.
//!
//! A store whose definitions no live source manages, such as a stopped database opened
//! for an offline backup, reads them from its directory under the writer lock. Its
//! process lock keeps other writers out of the directory.

use super::Store;
use crate::error::{Error, Result};
use crate::formats::{DefinitionKind, MAX_DEFINITION_BYTES};
use crate::guard::SettingsFiles;
use crate::view_contract::views;
use std::path::Path;
use std::sync::{Arc, Weak};

/// One captured definition: its kind, its path relative to the dataset root, the
/// version of the definition file and its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefinitionFile {
    pub kind: &'static str,
    pub path: String,
    pub format: u32,
    pub bytes: Arc<[u8]>,
}

/// Who keeps the current definitions of one kind in memory, such as a dataset's view
/// runtime. [`Store::register_definitions`] makes the store capture through it.
pub trait DefinitionSource: Send + Sync {
    /// The kind, an id of [`crate::formats::DEFINITIONS`].
    fn kind(&self) -> &'static str;

    /// The definitions current now, in a stable order. It is called with the store's
    /// writer lock held, so it must not wait for anything but a leaf lock. An error
    /// refuses the capture, since definitions are never silently left out.
    fn capture_definitions(&self) -> Result<Vec<DefinitionFile>>;
}

/// The registered sources of a store, the views and settings files a memory clone holds
/// for the dataset that adopts it, and the stored queries of the store's dataset.
#[derive(Default)]
pub(super) struct Sources(
    parking_lot::Mutex<Vec<Weak<dyn DefinitionSource>>>,
    parking_lot::Mutex<Vec<StoredView>>,
    parking_lot::Mutex<SettingsFiles>,
    parking_lot::Mutex<Weak<crate::stored::Catalog>>,
);

/// The settings that a clone captures under the same writer lock as its snapshot.
#[derive(Default)]
pub(super) struct CapturedSettings {
    pub files: SettingsFiles,
    /// An in-memory source refuses writes for want of its guard, or has a required guard
    /// that no file describes. Its clone refuses writes too.
    pub guard_missing: bool,
    /// why that guard could not be installed
    pub reason: Option<String>,
}

impl Store {
    /// Prepare the definitions captured with the RDF cut for the first runtime
    /// that adopts this memory clone. Failed definitions remain opaque.
    pub(super) fn seed_cloned_views(&self, files: &[DefinitionFile]) -> Result<()> {
        let mut seed = self.definitions.1.lock();
        let kind = crate::formats::definition_kind("view").expect("view definition kind");
        for file in files
            .iter()
            .filter(|f| matches!(f.kind, "view" | FAILED_VIEW))
        {
            check_all(std::slice::from_ref(file))?;
            let name = kind
                .name_of(&file.path)
                .ok_or_else(|| Error::invalid("invalid view path"))?;
            let parsed = views::parse(&file.path, &file.bytes);
            let newer = match &parsed {
                Err(e @ Error::Unsupported(_)) => Some(e.to_string()),
                _ => None,
            };
            let unreadable = parsed.as_ref().err().map(|e| unreadable(&file.path, e));
            let def = if file.kind == FAILED_VIEW {
                parsed
                    .ok()
                    .map(|(d, _)| d)
                    .filter(|d| d.check().is_err())
                    .unwrap_or_default()
            } else {
                parsed?.0
            };
            seed.push(StoredView {
                name: name.to_owned(),
                def,
                paused: Some(Paused::now("cloned")),
                newer,
                unreadable,
                file: file.clone(),
            });
        }
        Ok(())
    }

    /// Prepare the write-time validation files and the stored queries of a memory clone
    /// for the first dataset that adopts it, replacing what an earlier call prepared.
    ///
    /// The store itself has no validator. A configuration that asks for validation
    /// therefore makes it refuse writes until the adopting dataset installs the guard,
    /// as a persistent clone does.
    #[doc(hidden)]
    pub fn seed_cloned_settings(&self, files: SettingsFiles) -> Result<()> {
        if let Some((_, bytes)) = files.iter().find(|(name, _)| name == crate::stored::FILE) {
            // nobody could repair a file that an in-memory dataset does not have
            crate::stored::Catalog::from_settings(bytes)?;
        }
        let required = files
            .iter()
            .find(|(name, _)| name == crate::guard::config::CONFIG_FILE)
            .is_some_and(|(_, bytes)| !crate::guard::config::is_off(bytes));
        self.set_guard_required(required);
        *self.definitions.2.lock() = files;
        Ok(())
    }

    /// The settings that an in-memory store passes to an in-memory clone: those it holds
    /// for the dataset that has yet to adopt it, or else the configuration of its
    /// installed guard and the stored queries of its dataset. Callers hold the writer
    /// lock, under which guards are installed and removed.
    pub(super) fn capture_memory_settings(&self) -> Result<CapturedSettings> {
        let files = self.definitions.2.lock().clone();
        if !files.is_empty() {
            // a configuration among the files makes the clone require its guard
            let config = crate::guard::config::CONFIG_FILE;
            let guard_missing = self.guard_required() && files.iter().all(|(f, _)| f != config);
            return Ok(CapturedSettings {
                files,
                guard_missing,
                reason: self.guard_missing_reason().filter(|_| guard_missing),
            });
        }
        let guard = match self.guard() {
            Some(guard) => guard.settings_files()?,
            None => None,
        };
        let guard_missing = guard.is_none() && self.guard_required();
        let mut files = guard.unwrap_or_default();
        let queries = self.definitions.3.lock().upgrade();
        if let Some(queries) = queries
            && let Some(bytes) = queries.settings_bytes()?
        {
            files.push((crate::stored::FILE.into(), bytes));
        }
        Ok(CapturedSettings {
            files,
            guard_missing,
            reason: self.guard_missing_reason().filter(|_| guard_missing),
        })
    }

    /// Capture the stored queries of an in-memory store from `catalog`, which its dataset
    /// owns. A capture waits only for the catalog's own lock, and a catalog never waits
    /// for a store.
    #[doc(hidden)]
    pub fn register_queries(&self, catalog: Weak<crate::stored::Catalog>) {
        *self.definitions.3.lock() = catalog;
    }

    /// Transfer the copied settings files into the adopting dataset.
    #[doc(hidden)]
    pub fn take_cloned_settings(&self) -> SettingsFiles {
        std::mem::take(&mut *self.definitions.2.lock())
    }

    /// Transfer paused definitions into the adopting dataset's view runtime.
    pub fn take_cloned_views(&self) -> Vec<StoredView> {
        std::mem::take(&mut *self.definitions.1.lock())
    }

    /// Capture the definitions of `source`'s kind through it from now on, instead of
    /// reading them from the store's directory. The store holds it weakly: once it is
    /// dropped, captures read the directory again.
    pub fn register_definitions(&self, source: Weak<dyn DefinitionSource>) {
        let mut v = self.definitions.0.lock();
        v.retain(|w| w.strong_count() > 0);
        v.push(source);
    }

    /// The definitions of every kind, as of now. Callers hold the writer lock.
    pub(super) fn capture_definitions(&self) -> Result<Vec<DefinitionFile>> {
        let live: Vec<Arc<dyn DefinitionSource>> = self
            .definitions
            .0
            .lock()
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        let mut out = Vec::new();
        for kind in crate::formats::DEFINITIONS {
            if kind.id == super::merge_requests::KIND && self.root.is_none() {
                if !matches!(self.branching.set, super::branching::SetRef::Owner(_)) {
                    continue;
                }
                for r in self.merge_requests()? {
                    out.push(DefinitionFile {
                        kind: kind.id,
                        path: kind.path(&r.id.to_string()),
                        format: 1,
                        bytes: serde_json::to_vec(r.as_ref())
                            .map_err(|e| Error::invalid(e.to_string()))?
                            .into(),
                    });
                }
                continue;
            }
            match live.iter().find(|s| s.kind() == kind.id) {
                Some(s) => out.extend(s.capture_definitions()?),
                None => {
                    if kind.id == "view" {
                        out.extend(self.definitions.1.lock().iter().map(|v| v.file.clone()));
                    }
                    if let Some(root) = &self.root {
                        out.extend(read_dir(root, kind)?);
                    }
                }
            }
        }
        Ok(out)
    }
}

/// A failed definition is opaque. Its format describes this representation,
/// independently of the version, if any, inside the original bytes.
pub const FAILED_VIEW: &str = "failed-view";
const ORIGINAL: &str = "view.failed.json";

pub(super) fn read(file: &Path, max: u64) -> Result<Option<Vec<u8>>> {
    use std::{fs, io::Read};
    match fs::symlink_metadata(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Ok(m) if m.is_file() => {}
        Ok(_) => {
            return Err(Error::Invalid(format!(
                "{} is not a regular file",
                file.display()
            )));
        }
        Err(e) => return Err(e.into()),
    }
    let mut bytes = Vec::new();
    fs::File::open(file)?
        .take(max + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(Error::Invalid(format!(
            "{} exceeds the definition size limit",
            file.display()
        )));
    }
    Ok(Some(bytes))
}

// Format 2 already fences readers that cannot pause a view. The failedView
// reference has its own version, independent of the opaque original's format.
const FAILED_VIEW_FORMAT: u32 = 1;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FailedView {
    format: u32,
    original_sha256: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FailedPlaceholder {
    format: u32,
    paused: Paused,
    failed_view: FailedView,
}

fn paused_bytes(bytes: &[u8], pause: &Paused) -> Result<Vec<u8>> {
    let marker = FailedPlaceholder {
        format: views::PAUSED_FORMAT,
        paused: pause.clone(),
        failed_view: FailedView {
            format: FAILED_VIEW_FORMAT,
            original_sha256: crate::managed::settings_digest(bytes),
        },
    };
    serde_json::to_vec_pretty(&marker).map_err(|e| Error::Invalid(e.to_string()))
}

fn read_original(file: &Path, value: serde_json::Value) -> Result<(Vec<u8>, Paused)> {
    let marker: FailedPlaceholder = serde_json::from_value(value)
        .map_err(|e| Error::Corrupt(format!("{}: failedView: {e}", file.display())))?;
    if marker.format != views::PAUSED_FORMAT || marker.failed_view.format != FAILED_VIEW_FORMAT {
        return Err(Error::Unsupported(format!(
            "{}: unknown failed view format {} with failedView version {}",
            file.display(),
            marker.format,
            marker.failed_view.format
        )));
    }
    let original = file.with_file_name(ORIGINAL);
    let bytes = read(&original, MAX_DEFINITION_BYTES)?
        .ok_or_else(|| Error::Corrupt(format!("{} is missing", original.display())))?;
    if crate::managed::settings_digest(&bytes) != marker.failed_view.original_sha256 {
        return Err(Error::Corrupt(format!(
            "{}: SHA-256 mismatch",
            original.display()
        )));
    }
    Ok((bytes, marker.paused))
}

/// Bounded reads supply both the runtime and its backup snapshot. A future
/// format remains protected against edits even when backup can copy it.
pub struct StoredView {
    pub name: String,
    pub def: views::ViewDef,
    pub paused: Option<Paused>,
    pub newer: Option<String>,
    /// why the file could not be parsed, in which case `def` is only a placeholder
    pub unreadable: Option<String>,
    pub file: DefinitionFile,
}

/// Why a view whose definition at `path` failed to parse with `e` does not run. Callers
/// of the server read it in the view's status, so it leaves out the file, which the log
/// names.
fn unreadable(path: &str, e: &Error) -> String {
    tracing::warn!(target: "sparkles::store::definitions", "view definition {path}: {e}");
    let file = format!("{path}: ");
    match e {
        // its display speaks of a corrupt index
        Error::Corrupt(m) => format!("invalid-view: {}", m.replace(&file, "")),
        e => format!("{}: {}", e.code(), e.to_string().replace(&file, "")),
    }
}

/// Visit each stored view in name order without retaining the whole set of
/// parsed definitions during an offline capture.
pub fn read_views(root: &Path, visit: impl FnMut(StoredView)) -> Result<()> {
    visit_views(root, false, visit)
}

/// The public view reader rejects unparseable definitions and future formats.
/// Backup and the live registry retain those bytes with a write fence for newer files.
pub(crate) fn read_views_strict(root: &Path, visit: impl FnMut(StoredView)) -> Result<()> {
    visit_views(root, true, visit)
}

fn visit_views(root: &Path, strict: bool, mut visit: impl FnMut(StoredView)) -> Result<()> {
    use std::fs;
    let kind = crate::formats::definition_kind("view").unwrap();
    let base = root.join(kind.dir);
    match fs::symlink_metadata(&base) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Err(Error::Invalid("views is not a plain directory".into())),
        Err(e) => return Err(e.into()),
    }
    let mut names = Vec::new();
    for dir in fs::read_dir(base)? {
        let dir = dir?;
        let Ok(name) = dir.file_name().into_string() else {
            continue;
        };
        if !views::valid_name(&name) {
            continue;
        }
        let ty = dir.file_type()?;
        if ty.is_symlink() {
            return Err(Error::Invalid(format!(
                "{} is not a plain directory",
                dir.path().display()
            )));
        }
        if ty.is_dir() {
            names.push(name);
        }
    }
    names.sort();
    for name in names {
        let path = kind.path(&name);
        let file = root.join(&path);
        let Some(mut bytes) = read(&file, 2 * MAX_DEFINITION_BYTES)? else {
            continue;
        };
        let value = serde_json::from_slice::<serde_json::Value>(&bytes)
            .map_err(|e| Error::Corrupt(format!("{path}: {e}")));
        let mut format = value
            .as_ref()
            .ok()
            .and_then(|v| crate::formats::check_settings(kind.file, v).ok())
            .unwrap_or(1);
        // A recognized reference must resolve. Never reclassify a damaged
        // placeholder as another opaque original.
        let (parsed, bound_pause) = match value {
            Ok(v) if v.get("failedView").is_some() => {
                let (original, pause) = read_original(&file, v)?;
                bytes = original;
                (views::parse(&path, &bytes), Some(pause))
            }
            other => (other.and_then(|v| views::parse_value(&path, v)), None),
        };
        let mut newer = None;
        let mut reason = None;
        let (mut def, mut paused) = match parsed {
            Ok(parsed) => parsed,
            Err(err) => {
                if strict && (bound_pause.is_none() || matches!(err, Error::Unsupported(_))) {
                    return Err(err);
                }
                if matches!(err, Error::Unsupported(_)) {
                    newer = Some(err.to_string());
                }
                reason = Some(unreadable(&path, &err));
                (views::ViewDef::default(), None)
            }
        };
        let failed = bound_pause.is_some() || def.check().is_err();
        if bound_pause.is_some() {
            // Even a valid original supplied as a failed entry must never run.
            if def.check().is_ok() {
                def = views::ViewDef::default();
            }
            paused = bound_pause;
        } else if paused.is_some() && !failed {
            bytes = views::to_bytes(&def, None)?;
            format = views::running_format(&def);
        }
        if bytes.len() as u64 > MAX_DEFINITION_BYTES {
            return Err(Error::Invalid(format!(
                "{path} exceeds the definition size limit"
            )));
        }
        let file = DefinitionFile {
            kind: if failed { FAILED_VIEW } else { kind.id },
            path,
            format: if failed { 1 } else { format },
            bytes: bytes.into(),
        };
        visit(StoredView {
            name,
            def,
            paused,
            newer,
            unreadable: reason,
            file,
        });
    }
    Ok(())
}

/// Capture definitions in stable order, with failed files retained verbatim.
pub fn read_dir(root: &Path, kind: &DefinitionKind) -> Result<Vec<DefinitionFile>> {
    match kind.id {
        super::merge_requests::KIND => super::merge_requests::files(root),
        "view" => {
            let mut files = Vec::new();
            read_views(root, |v| files.push(v.file))?;
            Ok(files)
        }
        other => Err(Error::Invalid(format!("unknown definition kind {other:?}"))),
    }
}

fn check_failed(path: &str, format: u32, bytes: &[u8]) -> Result<()> {
    if format != 1
        || bytes.len() as u64 > MAX_DEFINITION_BYTES
        || crate::formats::definition_kind("view")
            .unwrap()
            .name_of(path)
            .is_none()
    {
        return Err(Error::Invalid("invalid failed view entry".into()));
    }
    Ok(())
}

/// The version of definition file `bytes` at `path`, once it is checked: at most
/// [`MAX_DEFINITION_BYTES`](crate::formats::MAX_DEFINITION_BYTES), a version this
/// build reads, and the schema of its kind with options this release supports
/// (`Error::Corrupt`, `Error::Unsupported` or `Error::Invalid`, naming `path`). The
/// references a definition makes, such as a view's principal and stored query, are
/// resolved when it runs, not here.
pub fn check(kind: &DefinitionKind, path: &str, bytes: &[u8]) -> Result<u32> {
    let max = crate::formats::MAX_DEFINITION_BYTES;
    let too_large = || Error::Invalid(format!("{path} is larger than {max} bytes"));
    // a paused file is a little larger than the definition it holds
    if bytes.len() as u64 > 2 * max {
        return Err(too_large());
    }
    match kind.id {
        super::merge_requests::KIND => Ok(super::merge_requests::decode(path, bytes)?.format),
        "view" => {
            let value = serde_json::from_slice(bytes)
                .map_err(|e| Error::Corrupt(format!("{path}: {e}")))?;
            let format = crate::formats::check_settings(kind.file, &value)?;
            let (def, paused) = views::parse_value(path, value)?;
            if paused.is_some() && format == views::EXTENDED_FORMAT {
                return Err(Error::Invalid(format!(
                    "{path}: a capture cannot contain a paused view"
                )));
            }
            def.check()
                .map_err(|e| Error::Invalid(format!("{path}: {e}")))?;
            let running = match paused {
                Some(_) => crate::view_contract::views::to_bytes(&def, None)?.len(),
                None => bytes.len(),
            };
            if running as u64 > max {
                return Err(too_large());
            }
            Ok(format)
        }
        other => Err(Error::Invalid(format!("unknown definition kind {other:?}"))),
    }
}

/// Check every definition before publication. Runnable definitions must be in
/// their running format. A failed view is bounded opaque metadata and can
/// only be restored paused.
pub fn check_all(defs: &[DefinitionFile]) -> Result<()> {
    for d in defs {
        if d.kind == FAILED_VIEW {
            check_failed(&d.path, d.format, &d.bytes)?;
            continue;
        }
        let kind = crate::formats::definition_kind(d.kind)
            .ok_or_else(|| Error::Invalid(format!("unknown definition kind {:?}", d.kind)))?;
        if kind.name_of(&d.path).is_none() {
            return Err(Error::Invalid(format!(
                "{:?} is not a definition path",
                d.path
            )));
        }
        let found = check(kind, &d.path, &d.bytes)?;
        if !kind.running_format(found) {
            return Err(Error::Invalid(format!(
                "{} has format {found}, which is not a running definition",
                d.path
            )));
        }
        if found != d.format {
            return Err(Error::Invalid(format!(
                "{} has format {found}, not {}",
                d.path, d.format
            )));
        }
    }
    Ok(())
}

/// The bytes of definition `bytes` at `path`, paused with `paused` or running.
fn rewrite(
    kind: &DefinitionKind,
    path: &str,
    bytes: &[u8],
    paused: Option<&Paused>,
) -> Result<Vec<u8>> {
    match kind.id {
        super::merge_requests::KIND => {
            check(kind, path, bytes)?;
            Ok(bytes.to_vec())
        }
        "view" => {
            let (def, _) = crate::view_contract::views::parse(path, bytes)?;
            crate::view_contract::views::to_bytes(&def, paused)
        }
        other => Err(Error::Invalid(format!("unknown definition kind {other:?}"))),
    }
}

/// Why a restored or cloned definition does not run, kept inside its paused file
/// (format [`DefinitionKind::paused`]). Releases that do not know pauses refuse that
/// version, so they never run it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Paused {
    /// `restored` or `cloned`
    pub reason: String,
    /// when the definition arrived (RFC 3339)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
}

impl Paused {
    pub fn now(reason: &str) -> Paused {
        Paused {
            reason: reason.to_string(),
            time: Some(crate::builder::now_rfc3339()),
        }
    }
}

/// Write `defs` under `root`, which is not published yet: paused with `reason`, or as
/// they are without one. Failed views always stay paused. Every directory is created here, and a path that already
/// exists or is not a plain directory is refused, so nothing is written through a
/// link. The files and every directory up to `root` are synced.
pub fn write_all(root: &Path, defs: &[DefinitionFile], reason: Option<&str>) -> Result<()> {
    check_all(defs)?;
    let paused = reason.map(Paused::now);
    let mut dirs = std::collections::BTreeSet::new();
    for d in defs {
        if d.kind == FAILED_VIEW {
            check_failed(&d.path, d.format, &d.bytes)?;
            let file = stage_file(root, &d.path)?;
            let pause = paused.clone().unwrap_or_else(|| Paused::now("restored"));
            write_new(&file.with_file_name(ORIGINAL), &d.bytes)?;
            write_new(&file, &paused_bytes(&d.bytes, &pause)?)?;
        } else {
            let kind = crate::formats::definition_kind(d.kind)
                .ok_or_else(|| Error::Invalid(format!("unknown definition kind {:?}", d.kind)))?;
            if kind.name_of(&d.path).is_none() {
                return Err(Error::Invalid(format!(
                    "{:?} is not a definition path",
                    d.path
                )));
            }
            let file = stage_file(root, &d.path)?;
            match &paused {
                Some(p) => write_new(&file, &rewrite(kind, &d.path, &d.bytes, Some(p))?)?,
                None => write_new(&file, &d.bytes)?,
            }
        }
        let file = root.join(&d.path);
        let mut dir = file.parent();
        while let Some(x) = dir.filter(|x| x.starts_with(root) && *x != root) {
            dirs.insert(x.to_path_buf());
            dir = x.parent();
        }
    }
    // deepest first, so that each entry is durable before its parent's
    for d in dirs.iter().rev() {
        super::sync_dir(d)?;
    }
    if !defs.is_empty() {
        super::sync_dir(root)?;
    }
    Ok(())
}

/// Keep a verified failed entry inert even if its original bytes are valid JSON.
pub fn pause_failed_view(root: &Path, path: &str, bytes: &[u8]) -> Result<()> {
    check_failed(path, 1, bytes)?;
    let file = stage_file(root, path)?;
    let paused = paused_bytes(bytes, &Paused::now("restored"))?;
    write_new(&file.with_file_name(ORIGINAL), bytes)?;
    super::write_atomic(&file, &paused)
}

/// Pause the definition at `path` under `root`, which is not published yet: rewrite it
/// atomically as its paused version with `reason`.
pub fn pause(root: &Path, path: &str, reason: &str) -> Result<()> {
    let kind = crate::formats::DEFINITIONS
        .iter()
        .find(|k| k.name_of(path).is_some())
        .ok_or_else(|| Error::Invalid(format!("{path:?} is not a definition path")))?;
    let file = root.join(path);
    let bytes = std::fs::read(&file)?;
    let paused = rewrite(kind, path, &bytes, Some(&Paused::now(reason)))?;
    super::write_atomic(&file, &paused)
}

/// Create the directories of relative path `rel` under `root`, refusing any that exists
/// as a link or a file, and return the file's full path. `rel` has been checked
/// against its caller's closed path grammar, so it has no `.`, `..` or empty segments.
pub fn stage_file(root: &Path, rel: &str) -> Result<std::path::PathBuf> {
    let mut parts: Vec<&str> = rel.split('/').collect();
    let file = parts.pop().unwrap_or_default();
    if file.is_empty()
        || parts
            .iter()
            .any(|p| p.is_empty() || *p == "." || *p == "..")
    {
        return Err(Error::Invalid(format!("{rel:?} is not a relative path")));
    }
    let mut dir = root.to_path_buf();
    for p in parts {
        dir.push(p);
        match std::fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let m = std::fs::symlink_metadata(&dir)?;
                if !m.file_type().is_dir() {
                    return Err(Error::Invalid(format!(
                        "{} is not a plain directory",
                        dir.display()
                    )));
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(dir.join(file))
}

/// Write a new file (never one that exists, and never through a link) and sync it.
fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(name: &str, q: &str) -> DefinitionFile {
        let bytes = crate::view_contract::views::to_bytes(
            &crate::view_contract::views::ViewDef::table(q),
            None,
        )
        .unwrap();
        DefinitionFile {
            kind: "view",
            path: format!("views/{name}/view.json"),
            format: 1,
            bytes: bytes.into(),
        }
    }

    #[test]
    fn staged_definitions_read_back_paused() {
        let tmp = tempfile::tempdir().unwrap();
        let defs = vec![view("a", "SELECT * { ?s ?p ?o }"), view("b", "ASK {}")];
        write_all(tmp.path(), &defs, Some("restored")).unwrap();
        let kind = crate::formats::definition_kind("view").unwrap();
        // a capture holds them as they run, without the pause
        assert_eq!(read_dir(tmp.path(), kind).unwrap(), defs);
        let all = crate::view_contract::views::read_all(tmp.path()).unwrap();
        assert!(
            all.iter()
                .all(|(_, _, p)| p.as_ref().unwrap().reason == "restored")
        );
        let raw = std::fs::read(tmp.path().join("views/a/view.json")).unwrap();
        assert_eq!(check(kind, "views/a/view.json", &raw).unwrap(), kind.paused);
        // staging the same definition again never overwrites it
        assert!(write_all(tmp.path(), &defs[..1], Some("restored")).is_err());
        // a copy without a reason holds the bytes as captured
        let copy = tmp.path().join("copy");
        std::fs::create_dir(&copy).unwrap();
        write_all(&copy, &defs, None).unwrap();
        assert_eq!(
            std::fs::read(copy.join("views/b/view.json")).unwrap(),
            &*defs[1].bytes
        );
        // a restore pauses a downloaded definition in place
        pause(&copy, "views/b/view.json", "restored").unwrap();
        let raw = std::fs::read(copy.join("views/b/view.json")).unwrap();
        assert_eq!(check(kind, "views/b/view.json", &raw).unwrap(), kind.paused);
    }

    #[cfg(unix)]
    #[test]
    fn staging_refuses_links_and_bad_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("views")).unwrap();
        let e = write_all(&root, &[view("a", "ASK {}")], Some("restored")).unwrap_err();
        assert!(e.to_string().contains("not a plain directory"), "{e}");
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
        let mut bad = view("a", "ASK {}");
        bad.path = "views/../../x/view.json".into();
        assert!(write_all(tmp.path(), &[bad], Some("restored")).is_err());
        assert!(stage_file(tmp.path(), "a/../b").is_err());
    }

    #[test]
    fn a_newer_definition_is_kept_opaque_but_never_passes_the_running_check() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().join("views/a");
        std::fs::create_dir_all(&d).unwrap();
        let kind = crate::formats::definition_kind("view").unwrap();
        for bytes in [br#"{"format": 9, "query": "ASK {}"}"#.as_slice(), b"[]"] {
            std::fs::write(d.join("view.json"), bytes).unwrap();
            assert!(check(kind, "views/a/view.json", bytes).is_err());
            let defs = read_dir(tmp.path(), kind).unwrap();
            assert_eq!(defs[0].kind, FAILED_VIEW);
            assert_eq!(&*defs[0].bytes, bytes);
            check_all(&defs).unwrap();
        }
    }
    #[cfg(unix)]
    #[test]
    fn capture_refuses_a_symlinked_view_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("view.json"), b"{}").unwrap();
        std::fs::create_dir(tmp.path().join("views")).unwrap();
        std::os::unix::fs::symlink(outside.path(), tmp.path().join("views/link")).unwrap();
        let err = read_views(tmp.path(), |_| {}).unwrap_err();
        assert!(err.to_string().contains("views/link"), "{err}");
    }

    #[test]
    fn failed_view_binding_is_versioned_and_required() {
        let tmp = tempfile::tempdir().unwrap();
        let mut d = view("bad", "ASK {}");
        d.kind = FAILED_VIEW;
        d.bytes = b"not json".as_slice().into();
        write_all(tmp.path(), std::slice::from_ref(&d), Some("cloned")).unwrap();
        let path = tmp.path().join(&d.path);
        let original = path.with_file_name(ORIGINAL);
        let kind = crate::formats::definition_kind("view").unwrap();
        assert_eq!(read_dir(tmp.path(), kind).unwrap(), [d.clone()]);
        std::fs::remove_file(&original).unwrap();
        assert!(read_dir(tmp.path(), kind).is_err());
        std::fs::write(&original, b"also bad").unwrap();
        assert!(read_dir(tmp.path(), kind).is_err());
        std::fs::write(&original, &d.bytes).unwrap();
        let mut marker: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        marker["failedView"]["format"] = 99.into();
        std::fs::write(&path, marker.to_string()).unwrap();
        assert!(matches!(
            read_dir(tmp.path(), kind),
            Err(Error::Unsupported(_))
        ));
    }
}
