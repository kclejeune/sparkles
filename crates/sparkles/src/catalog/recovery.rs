//! Desktop wipe transactions. A synced decision separates reversible
//! quarantining from irreversible deletion. Only names from the validated
//! registry are ever used as path components.
use super::{
    CONFIG_FILE, DatasetKind,
    delete::{self, LockedDeleteDir},
    delete_fs::{Kind, RecoveryDir},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub const JOURNAL: &str = ".desktop-recovery.json";
pub const OWNER: &str = ".desktop-owner.json";
const STAGE: &str = ".desktop-quarantine";
const OLD: &str = ".desktop-config";
const DB: &str = "databases";

pub(super) fn check_pending(dir: &Path) -> crate::Result<()> {
    let path = dir.join(JOURNAL);
    if path.is_symlink() || path.try_exists()? {
        return Err(crate::Error::Corrupt(format!(
            "pending Desktop recovery at {}",
            path.display()
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity(u64, u64);

pub fn identity(path: &Path) -> Result<Identity> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() || meta.is_dir(),
        "unsafe workspace entry {}",
        path.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            meta.uid() == rustix::process::geteuid().as_raw()
                && (meta.is_dir() || meta.nlink() == 1),
            "foreign or shared entry {}",
            path.display()
        );
        Ok(Identity(meta.dev(), meta.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::{
            fs::{MetadataExt, OpenOptionsExt},
            io::AsRawHandle,
        };
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            GetFileInformationByHandle,
        };
        ensure!(meta.file_attributes() & 0x400 == 0, "reparse point");
        let f = fs::File::options()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: f owns a live handle and info is writable for one complete record.
        if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        ensure!(
            info.dwFileAttributes & 0x400 == 0 && (meta.is_dir() || info.nNumberOfLinks == 1),
            "unsafe workspace entry"
        );
        Ok(Identity(
            info.dwVolumeSerialNumber.into(),
            (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        ))
    }
}

pub fn same_mount(parent: &Path, path: &Path) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{AtFlags, CWD, StatxFlags, statx};
        let mount = |p: &Path| -> Result<u64> {
            let s = statx(CWD, p, AtFlags::SYMLINK_NOFOLLOW, StatxFlags::MNT_ID)?;
            ensure!(
                s.stx_mask & StatxFlags::MNT_ID.bits() != 0,
                "cannot verify mount"
            );
            Ok(s.stx_mnt_id)
        };
        ensure!(
            mount(parent)? == mount(path)?,
            "mount crossing at {}",
            path.display()
        );
    }
    #[cfg(not(target_os = "linux"))]
    ensure!(
        identity(parent)?.0 == identity(path)?.0,
        "mount crossing at {}",
        path.display()
    );
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stamp {
    id: Identity,
    hash: Option<[u8; 32]>,
}

fn stamp(dir: &RecoveryDir, name: &str) -> Result<Stamp> {
    fingerprint(dir, name, true, None)
}

// Only live snapshots supply logical file lengths. Offline revalidation and
// recovery always hash the entire file, after the engine has trimmed padding.
type Ends = BTreeMap<PathBuf, u64>;

fn fingerprint(dir: &RecoveryDir, name: &str, contents: bool, end: Option<u64>) -> Result<Stamp> {
    let path = dir.path().join(name);
    let id = identity(&path)?;
    same_mount(dir.path(), &path)?;
    let hash = match dir.entry(name.as_ref())?.kind {
        Kind::Directory => None,
        Kind::File => {
            let mut file = dir.open_file(name.as_ref(), false)?;
            #[cfg(unix)]
            dir.verify_entry(name.as_ref(), &file)?;
            let mut h = Sha256::new();
            if contents && !matches!(name, "catalog.lock" | "sparkles.lock") {
                let mut buf = [0u8; 32768];
                let mut remaining = end.unwrap_or(u64::MAX);
                loop {
                    let n = file.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    let used = remaining.min(n as u64) as usize;
                    h.update(&buf[..used]);
                    remaining -= used as u64;
                    ensure!(
                        buf[used..n].iter().all(|b| *b == 0),
                        "nonzero store padding"
                    );
                }
                ensure!(end.is_none() || remaining == 0, "truncated store file");
            }
            Some(h.finalize().into())
        }
        Kind::Other => bail!("unsafe entry"),
    };
    ensure!(identity(&path)? == id, "changed entry");
    Ok(Stamp { id, hash })
}

type Tree = BTreeMap<PathBuf, Stamp>;
fn scan(
    dir: &RecoveryDir,
    rel: &Path,
    files: &mut Tree,
    contents: bool,
    ends: &Ends,
) -> Result<()> {
    ensure!(rel.components().count() < 32, "unexpected nesting");
    for entry in dir.names()? {
        let name = entry?
            .into_string()
            .map_err(|_| anyhow::anyhow!("non-UTF8 entry"))?;
        let key = rel.join(&name);
        let item = fingerprint(
            dir,
            &name,
            contents,
            ends.get(&dir.path().join(&name)).copied(),
        )?;
        ensure!(
            recognized(rel, &name, item.hash.is_none()),
            "unexpected dataset entry {}",
            key.display()
        );
        if item.hash.is_none() {
            let child = dir.child(name.as_ref())?;
            scan(&child, &key, files, contents, ends)?;
            dir.verify_child(name.as_ref(), &child)?;
        }
        files.insert(key, item);
    }
    Ok(())
}

fn recognized(rel: &Path, name: &str, dir: bool) -> bool {
    use sparkles_core::formats::{Scope, settings_file};
    if rel == Path::new("changes") {
        return !dir
            && name.split_once('.').is_some_and(|(seq, ext)| {
                seq.len() == 20
                    && seq.bytes().all(|b| b.is_ascii_digit())
                    && seq.parse::<u64>().is_ok()
                    && matches!(ext, "log" | "idx")
            });
    }
    if rel == Path::new("branches") {
        return dir && Uuid::parse_str(name).is_ok();
    }
    if let Ok(path) = rel.strip_prefix("branches") {
        let mut parts = path.components();
        if parts.next().is_some() {
            return recognized(parts.as_path(), name, dir);
        }
    }
    if rel == Path::new("") {
        if dir {
            return matches!(
                name,
                "changes" | "text" | "views" | "branches" | "evidence-history" | "graphrag"
            ) || name
                .strip_prefix("gen-")
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
        }
        return matches!(
            name,
            "sparkles.lock"
                | "dataset.json"
                | "CURRENT"
                | "commits.bin"
                | "merges.bin"
                | "prefixes.json"
                | "text.dirty"
        ) || settings_file(name).is_some_and(|s| s.scope == Scope::Dataset);
    }
    if !rel
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.starts_with("gen-"))
    {
        return false;
    }
    !dir && (matches!(
        name,
        "meta.json"
            | "commit.json"
            | "delta.vocab"
            | "wal.log"
            | "vocab.off"
            | "vocab.dat"
            | "vocab.idx"
            | "vocab.num"
            | "stats.bin"
            | "stats.json"
            | "patterns.bin"
    ) || matches!(
        name.split_once('.'),
        Some((
            "spo" | "sop" | "pso" | "pos" | "osp" | "ops" | "gspo",
            "dat" | "meta" | "seg"
        ))
    ))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Dataset {
    id: Uuid,
    dir: Identity,
    files: Tree,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inventory {
    root: Identity,
    db: Identity,
    owner: Stamp,
    lock: Stamp,
    registry: Stamp,
    datasets: BTreeMap<String, Dataset>,
}
impl Inventory {
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.datasets.keys().map(String::as_str)
    }
}

fn names(dir: &RecoveryDir) -> Result<BTreeSet<String>> {
    dir.names()?
        .map(|n| {
            n?.into_string()
                .map_err(|_| anyhow::anyhow!("invalid filename"))
        })
        .collect()
}

/// Capability discovery checks the tree without streaming index contents.
pub fn eligible(path: &Path) -> bool {
    inventory(path, false, &Ends::new()).is_ok()
}

pub fn inspect(path: &Path) -> Result<Inventory> {
    inventory(path, true, &Ends::new())
}

pub fn inspect_live(path: &Path, catalog: &crate::Catalog) -> Result<Inventory> {
    let mut ends = Ends::new();
    for row in catalog.list() {
        super::check_name(&row.name)?;
        let expected = path.join(DB).join(&row.name);
        ensure!(
            !row.attached && row.path.as_ref() == Some(&expected),
            "not a managed dataset"
        );
        let dataset = catalog.get(&row.name).context("dataset changed")?;
        ends.extend(dataset.store().recovery_file_ends()?);
    }
    inventory(path, true, &ends)
}

fn inventory(path: &Path, contents: bool, ends: &Ends) -> Result<Inventory> {
    let root = RecoveryDir::open(path)?;
    let db = root.child(DB.as_ref())?;
    ensure!(
        names(&root)?
            .iter()
            .all(|n| matches!(n.as_str(), OWNER | "catalog.lock" | DB | CONFIG_FILE)),
        "unexpected workspace contents"
    );
    same_mount(path, db.path())?;
    let registry = stamp(&root, CONFIG_FILE)?;
    let rows = super::read_registry_identities(&root)?.context("missing registry")?;
    let mut datasets = BTreeMap::new();
    for row in rows.datasets {
        super::check_name(&row.name)?;
        ensure!(row.kind == DatasetKind::Persistent, "nonpersistent dataset");
        let id = row.id.context("missing id")?;
        let dir = db.child(row.name.as_ref())?;
        let entry = stamp(&db, &row.name)?;
        ensure!(
            delete::dataset_id(&dir)? == Some(id),
            "dataset identity changed"
        );
        let mut files = Tree::new();
        scan(&dir, Path::new(""), &mut files, contents, ends)?;
        ensure!(
            files.contains_key(Path::new("sparkles.lock"))
                && files.contains_key(Path::new("CURRENT")),
            "incomplete active store"
        );
        db.verify_child(row.name.as_ref(), &dir)?;
        datasets.insert(
            row.name,
            Dataset {
                id,
                dir: entry.id,
                files,
            },
        );
    }
    ensure!(
        names(&db)? == datasets.keys().cloned().collect(),
        "unregistered dataset"
    );
    Ok(Inventory {
        root: identity(path)?,
        db: identity(db.path())?,
        owner: stamp(&root, OWNER)?,
        lock: stamp(&root, "catalog.lock")?,
        registry,
        datasets,
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    inventory: Inventory,
    stage: Option<Identity>,
    committed: bool,
    removing: Option<String>,
}

impl Manifest {
    fn publish(&self, root: &RecoveryDir, first: bool) -> Result<()> {
        let tmp = tempfile::NamedTempFile::new_in(root.path())?;
        serde_json::to_writer(&tmp, self)?;
        tmp.as_file().sync_all()?;
        let path = root.path().join(JOURNAL);
        if first {
            tmp.persist_noclobber(path)?;
        } else {
            tmp.persist(path)?;
        }
        root.sync()?;
        Ok(())
    }
}

struct Lease {
    name: String,
    id: Uuid,
    dir: LockedDeleteDir,
    staged: bool,
}
impl Lease {
    fn transfer(&mut self, from: &RecoveryDir, to: &RecoveryDir) -> Result<()> {
        self.dir.move_to(from, to, &self.name)?;
        self.staged = !self.staged;
        self.dir.ensure_locked(self.id)?;
        to.verify_child(self.name.as_ref(), self.dir.dir())?;
        self.dir.verify_lease(self.id)?;
        from.sync()?;
        to.sync()?;
        Ok(())
    }
}

/// Acquire *all* live and staged store leases before changing any entry.
/// After commit a subset of the files may already have been reclaimed.
fn leases(db: &RecoveryDir, stage: Option<&RecoveryDir>, m: &Manifest) -> Result<Vec<Lease>> {
    let mut live = names(db)?;
    let mut staged = stage.map(names).transpose()?.unwrap_or_default();
    if stage.is_some() {
        live.remove(STAGE);
    }
    let mut leases = vec![];
    for (name, ds) in &m.inventory.datasets {
        super::check_name(name)?;
        let moved = staged.remove(name);
        let present = live.remove(name);
        ensure!(
            !present || (!m.committed && !moved),
            "unexpected live dataset"
        );
        if !present && !moved {
            ensure!(m.committed, "missing dataset");
            continue;
        }
        let parent = if moved {
            stage.context("missing quarantine")?
        } else {
            db
        };
        let dir = parent.child(name.as_ref())?;
        ensure!(
            stamp(parent, name)?.id == ds.dir,
            "dataset directory changed"
        );
        let mut files = Tree::new();
        scan(&dir, Path::new(""), &mut files, true, &Ends::new())?;
        let partial = m.committed && moved && m.removing.as_ref() == Some(name);
        ensure!(
            files == ds.files || partial && files.iter().all(|(k, v)| ds.files.get(k) == Some(v)),
            "dataset changed"
        );
        let dir = LockedDeleteDir::resume(dir, ds.id, partial)?;
        parent.verify_child(name.as_ref(), dir.dir())?;
        leases.push(Lease {
            name: name.clone(),
            id: ds.id,
            dir,
            staged: moved,
        });
    }
    ensure!(
        live.is_empty() && staged.is_empty(),
        "unrecognized recovery entries"
    );
    Ok(leases)
}

// Only remove entries matched to the preview. Never recursively remove
// a new directory that appeared after the verification walk.
fn clear(dir: &RecoveryDir, rel: &Path, expected: &Tree) -> Result<()> {
    for name in names(dir)? {
        if rel.as_os_str().is_empty() && name == "sparkles.lock" {
            continue;
        }
        let key = rel.join(&name);
        let item = expected.get(&key).context("unexpected staged entry")?;
        ensure!(stamp(dir, &name)? == *item, "staged file changed");
        if item.hash.is_none() {
            let child = dir.child(name.as_ref())?;
            clear(&child, &key, expected)?;
            dir.verify_child(name.as_ref(), &child)?;
            dir.remove_empty_child(&child)?;
        } else {
            dir.remove_file(name.as_ref())?;
        }
    }
    dir.sync()?;
    Ok(())
}

fn finish(
    root: &RecoveryDir,
    db: &RecoveryDir,
    stage: Option<&RecoveryDir>,
    m: &mut Manifest,
    leases: Vec<Lease>,
) -> Result<()> {
    let entries = names(root)?;
    let old = entries.contains(OLD);
    let current = entries.contains(CONFIG_FILE);
    ensure!(
        if m.committed {
            !current
        } else {
            old != current
        },
        "unexpected registry state"
    );
    if old || current {
        ensure!(
            stamp(root, if old { OLD } else { CONFIG_FILE })? == m.inventory.registry,
            "registry changed"
        );
    }
    if let Some(stage) = stage {
        db.verify_child(STAGE.as_ref(), stage)?;
        for mut lease in leases {
            if lease.staged {
                if m.committed {
                    let ds = &m.inventory.datasets[&lease.name];
                    ensure!(
                        identity(lease.dir.path())? == ds.dir,
                        "changed staged directory"
                    );
                    m.removing = Some(lease.name.clone());
                    m.publish(root, false)?;
                    lease
                        .dir
                        .remove_verified(stage, |dir| clear(dir, Path::new(""), &ds.files))?;
                    stage.sync()?;
                } else {
                    lease.transfer(stage, db)?;
                }
            }
        }
        db.verify_child(STAGE.as_ref(), stage)?;
        db.remove_empty_child(stage)?;
        db.sync()?;
    }
    if old {
        if m.committed {
            root.remove_file(OLD.as_ref())?;
        } else {
            root.rename_file(OLD.as_ref(), CONFIG_FILE.as_ref())?;
        }
    }
    root.sync()?;
    root.remove_file(JOURNAL.as_ref())?;
    root.sync()?;
    Ok(())
}

fn verify(root: &RecoveryDir, db: &RecoveryDir, inv: &Inventory) -> Result<()> {
    ensure!(
        identity(root.path())? == inv.root
            && identity(db.path())? == inv.db
            && stamp(root, OWNER)? == inv.owner
            && stamp(root, "catalog.lock")? == inv.lock,
        "workspace identity changed"
    );
    root.verify_child(DB.as_ref(), db)?;
    same_mount(root.path(), db.path())?;
    Ok(())
}

/// Only the owning Desktop may resume an interrupted operation. Other
/// openers return an error rather than interpreting this private journal.
pub fn recover(path: &Path) -> Result<()> {
    identity(&path.join("catalog.lock"))?;
    identity(&path.join(JOURNAL))?;
    let _lock = super::recovery_lock(path)?;
    let root = RecoveryDir::open(path)?;
    let db = root.child(DB.as_ref())?;
    let mut m: Manifest = serde_json::from_reader(root.open_file(JOURNAL.as_ref(), false)?)?;
    ensure!(m.version == 1, "unsupported Desktop recovery version");
    verify(&root, &db, &m.inventory)?;
    let stage = delete::child_if_present(&db, STAGE.as_ref())?;
    if let Some(stage) = &stage {
        same_mount(db.path(), stage.path())?;
        ensure!(
            Some(identity(stage.path())?) == m.stage
                || m.stage.is_none() && !m.committed && names(stage)?.is_empty(),
            "quarantine changed"
        );
    }
    let leases = leases(&db, stage.as_ref(), &m)?;
    // A failed marker sync may have left a visible but unsynced decision.
    root.sync()?;
    finish(&root, &db, stage.as_ref(), &mut m, leases)
}

pub fn offline<T>(
    path: &Path,
    inventory: &Inventory,
    action: impl FnOnce() -> Result<T>,
) -> Result<T> {
    ensure!(
        identity(&path.join("catalog.lock"))? == inventory.lock.id,
        "catalog lock changed"
    );
    let lock = super::recovery_lock(path)?;
    check_pending(path)?;
    let root = RecoveryDir::open(path)?;
    #[cfg(unix)]
    root.verify_entry("catalog.lock".as_ref(), &lock)?;
    ensure!(
        &inspect(path)? == inventory,
        "workspace changed since preview"
    );
    let result = action();
    drop(lock);
    result
}

pub fn wipe(path: &Path, inventory: &Inventory, ready: impl FnOnce() -> Result<()>) -> Result<()> {
    offline(path, inventory, || {
        wipe_locked(path, inventory, ready, |_| Ok(()))
    })
}

fn wipe_locked(
    path: &Path,
    inventory: &Inventory,
    ready: impl FnOnce() -> Result<()>,
    mut boundary: impl FnMut(usize) -> Result<()>,
) -> Result<()> {
    let root = RecoveryDir::open(path)?;
    let db = root.child(DB.as_ref())?;
    let mut m = Manifest {
        version: 1,
        inventory: inventory.clone(),
        committed: false,
        removing: None,
        stage: None,
    };
    let mut held = leases(&db, None, &m)?;
    ensure!(
        &inspect(path)? == inventory,
        "workspace changed under lease"
    );
    ready()?;
    m.publish(&root, true)?;
    boundary(0)?;
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(db.path().join(STAGE))?;
    let stage = db.child(STAGE.as_ref())?;
    same_mount(db.path(), stage.path())?;
    m.stage = Some(identity(stage.path())?);
    db.sync()?;
    m.publish(&root, false)?;
    let moved = (|| -> Result<()> {
        for (index, lease) in held.iter_mut().enumerate() {
            lease.transfer(&db, &stage)?;
            boundary(index + 1)?;
        }
        verify(&root, &db, inventory)?;
        ensure!(
            stamp(&root, CONFIG_FILE)? == inventory.registry,
            "registry changed"
        );
        root.rename_file(CONFIG_FILE.as_ref(), OLD.as_ref())?;
        root.sync()?;
        boundary(held.len() + 1)?;
        db.verify_child(STAGE.as_ref(), &stage)?;
        for lease in &held {
            stage.verify_child(lease.name.as_ref(), lease.dir.dir())?;
            lease.dir.verify_lease(lease.id)?;
        }
        Ok(())
    })();
    if let Err(e) = moved {
        finish(&root, &db, Some(&stage), &mut m, held)?;
        return Err(e);
    }
    m.committed = true;
    if let Err(error) = m.publish(&root, false) {
        // A failed directory sync can leave the new decision visible. Never
        // roll back across it. Recovery will sync it before any deletion.
        let disk: Manifest = serde_json::from_reader(root.open_file(JOURNAL.as_ref(), false)?)?;
        if disk.version == 1
            && !disk.committed
            && disk.inventory == *inventory
            && disk.stage == m.stage
        {
            m.committed = false;
            finish(&root, &db, Some(&stage), &mut m, held)?;
        }
        return Err(error);
    }
    boundary(held.len() + 2)?;
    finish(&root, &db, Some(&stage), &mut m, held)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Catalog, store::Store};

    #[test]
    fn change_log_allows_only_numbered_segments_and_zero_preallocation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let changes = dir.path().join("changes");
        fs::create_dir(&changes)?;
        let log = changes.join("00000000000000000001.log");
        let mut bytes = vec![0; 32];
        bytes[..8].copy_from_slice(b"SPKCHGL\0");
        bytes[8] = 1;
        bytes.extend([2, 0, 0, 0, 1, 2, 3, 4, 9, 0]);
        fs::write(&log, &bytes)?;
        let ends = Ends::from([(log.clone(), bytes.len() as u64)]);
        let scan_dir = || -> Result<Tree> {
            let mut entries = Tree::new();
            scan(
                &RecoveryDir::open(dir.path())?,
                Path::new(""),
                &mut entries,
                true,
                &ends,
            )?;
            Ok(entries)
        };
        let original = scan_dir()?;
        bytes.extend([0; 256]);
        fs::write(&log, &bytes)?;
        assert_eq!(scan_dir()?, original);
        bytes.push(1);
        fs::write(&log, &bytes)?;
        assert!(scan_dir().is_err());
        bytes.pop();
        fs::write(&log, &bytes)?;
        fs::write(changes.join("notes.log"), b"keep")?;
        assert!(scan_dir().is_err());
        Ok(())
    }

    fn fixture() -> Result<tempfile::TempDir> {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join(OWNER), b"private")?;
        let catalog = Catalog::open(dir.path(), Default::default())?;
        for name in ["main", "second"] {
            catalog.create(name, &Default::default())?;
        }
        Ok(dir)
    }

    #[test]
    fn live_preview_survives_only_padding_trims_on_shutdown() -> Result<()> {
        let dir = fixture()?;
        let path = dir.path();
        let catalog = Catalog::open(path, Default::default())?;
        let empty = inspect_live(path, &catalog)?;
        let main = catalog.get("main").unwrap();
        main.update("INSERT DATA { <urn:resident> <urn:p> 1 }")?;
        let before = inspect_live(path, &catalog)?;
        assert_ne!(before, empty);
        drop(main);
        drop(catalog);
        assert_eq!(before, inspect(path)?);
        assert!(wipe(path, &empty, || Ok(())).is_err());
        assert!(!path.join(JOURNAL).exists());
        wipe(path, &before, || Ok(()))?;
        assert!(Catalog::open(path, Default::default())?.list().is_empty());
        Ok(())
    }

    #[test]
    fn direct_writer_and_second_catalog_block_before_prepare() -> Result<()> {
        let dir = fixture()?;
        let p = dir.path();
        let inventory = inspect(p)?;
        let catalog = Catalog::open(p, Default::default())?;
        assert!(wipe(p, &inventory, || Ok(())).is_err());
        drop(catalog);
        let store = Store::open(&p.join("databases/second"), Default::default())?;
        let before = inspect(p)?;
        let error = wipe(p, &before, || Ok(())).unwrap_err();
        assert!(matches!(
            error.downcast_ref::<crate::Error>(),
            Some(crate::Error::Locked { .. })
        ));
        assert!(!p.join(JOURNAL).exists() && !p.join(DB).join(STAGE).exists());
        assert_eq!(inspect(p)?, before);
        drop(store);
        wipe(p, &before, || Ok(()))?;
        assert!(p.join("catalog.lock").exists() && p.join(OWNER).exists());
        assert!(Catalog::open(p, Default::default())?.list().is_empty());
        Ok(())
    }

    fn crash(p: &Path, point: usize) -> Result<Inventory> {
        let before = inspect(p)?;
        let _lock = super::super::lock_dir(p)?;
        let interrupted = std::panic::catch_unwind(|| {
            wipe_locked(
                p,
                &before,
                || Ok(()),
                |n| {
                    assert_ne!(n, point, "simulated process exit");
                    Ok(())
                },
            )
        });
        assert!(interrupted.is_err());
        Ok(before)
    }

    #[test]
    fn crash_at_each_boundary_uses_only_the_durable_decision() -> Result<()> {
        for point in 0..=4 {
            let dir = fixture()?;
            let p = dir.path();
            let before = crash(p, point)?;
            assert!(Catalog::open(p, Default::default()).is_err());
            let missing = p.join(DB).join("missing");
            assert!(Store::open(&missing, Default::default()).is_err());
            assert!(!missing.exists());
            recover(p)?;
            assert!(!p.join(JOURNAL).exists());
            if point == 4 {
                assert!(Catalog::open(p, Default::default())?.list().is_empty());
            } else {
                assert_eq!(inspect(p)?, before);
            }
        }
        Ok(())
    }

    #[test]
    fn busy_staged_store_blocks_rollback_and_cleanup() -> Result<()> {
        for point in [2, 4] {
            let dir = fixture()?;
            let p = dir.path();
            crash(p, point)?;
            let stage = p.join(DB).join(STAGE);
            let busy = fs::File::options()
                .write(true)
                .read(true)
                .open(stage.join("second/sparkles.lock"))?;
            busy.try_lock()?;
            assert!(recover(p).is_err());
            assert!(stage.join("main/dataset.json").exists() && p.join(JOURNAL).exists());
            drop(busy);
            recover(p)?;
        }
        Ok(())
    }

    #[test]
    fn errors_before_commit_restore_the_original_inventory() -> Result<()> {
        for point in 1..=3 {
            let dir = fixture()?;
            let p = dir.path();
            let before = inspect(p)?;
            let _lock = super::super::lock_dir(p)?;
            assert!(
                wipe_locked(
                    p,
                    &before,
                    || Ok(()),
                    |n| {
                        ensure!(n != point, "move failure");
                        Ok(())
                    }
                )
                .is_err()
            );
            assert_eq!(inspect(p)?, before);
        }
        Ok(())
    }

    #[test]
    fn unknown_version_and_swapped_file_preserve_evidence() -> Result<()> {
        let dir = fixture()?;
        let p = dir.path();
        crash(p, 4)?;
        let journal = p.join(JOURNAL);
        let original = fs::read(&journal)?;
        let mut j: Manifest = serde_json::from_slice(&original)?;
        j.version = 2;
        fs::write(&journal, serde_json::to_vec(&j)?)?;
        assert!(recover(p).is_err());
        fs::write(&journal, original)?;
        let file = p.join(DB).join(STAGE).join("second/CURRENT");
        fs::write(&file, "other")?;
        assert!(recover(p).is_err());
        assert!(file.exists() && journal.exists());
        Ok(())
    }
}
