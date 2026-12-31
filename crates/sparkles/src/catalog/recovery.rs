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
    file_identity(path, true)
}

/// Retained inputs may be shared and administered by a different user.
pub fn input_identity(path: &Path) -> Result<Identity> {
    file_identity(&path.canonicalize()?, false)
}

fn file_identity(path: &Path, private: bool) -> Result<Identity> {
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
            !private
                || meta.uid() == rustix::process::geteuid().as_raw()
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
            info.dwFileAttributes & 0x400 == 0
                && (!private || meta.is_dir() || info.nNumberOfLinks == 1),
            "unsafe workspace entry"
        );
        Ok(Identity(
            info.dwVolumeSerialNumber.into(),
            (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        ))
    }
}

fn lock_identity(lock: &fs::File) -> Result<Identity> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = lock.metadata()?;
        Ok(Identity(meta.dev(), meta.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the caller owns this live lock and info is a complete record.
        if unsafe { GetFileInformationByHandle(lock.as_raw_handle(), &mut info) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(Identity(
            info.dwVolumeSerialNumber.into(),
            (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        ))
    }
}

pub(super) fn opened(root: &RecoveryDir, lock: &fs::File) -> Result<(Identity, Identity)> {
    let path = root.path().join("catalog.lock");
    let ids = (identity(root.path())?, identity(&path)?);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = root.file.metadata()?;
        ensure!(
            ids.0 == Identity(meta.dev(), meta.ino()),
            "catalog directory changed"
        );
        root.verify_entry("catalog.lock".as_ref(), lock)?;
    }
    #[cfg(windows)]
    ensure!(ids.1 == lock_identity(lock)?, "catalog lock changed");
    Ok(ids)
}

pub fn verify_open(path: &Path, catalog: &crate::Catalog) -> Result<()> {
    ensure!(
        catalog.inner.opened == Some((identity(path)?, identity(&path.join("catalog.lock"))?)),
        "opened catalog changed"
    );
    Ok(())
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
            let relative = parts.as_path();
            if name == "link.json" {
                return !dir
                    && relative
                        .file_name()
                        .and_then(|s| s.to_str())
                        .is_some_and(|s| s.starts_with("gen-"));
            }
            return !matches!(name, "branches" | "branches.json")
                && recognized(relative, name, dir);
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
pub fn eligible(path: &Path, catalog: &crate::Catalog) -> bool {
    live(path, catalog, false).is_ok()
}

pub fn inspect(path: &Path) -> Result<Inventory> {
    inventory(path, true, &Ends::new())
}

pub fn inspect_live(path: &Path, catalog: &crate::Catalog) -> Result<Inventory> {
    live(path, catalog, true)
}

fn live(path: &Path, catalog: &crate::Catalog, contents: bool) -> Result<Inventory> {
    verify_open(path, catalog)?;
    let mut ids = BTreeMap::new();
    let mut ends = Ends::new();
    for row in catalog.list() {
        super::check_name(&row.name)?;
        let expected = path.join(DB).join(&row.name);
        ensure!(
            !row.attached && row.path.as_ref() == Some(&expected),
            "not a managed dataset"
        );
        if contents {
            let dataset = catalog.get(&row.name).context("dataset changed")?;
            ends.extend(dataset.store().recovery_file_ends()?);
        }
        ids.insert(row.name, row.id);
    }
    let inv = inventory(path, contents, &ends)?;
    ensure!(
        catalog.inner.opened == Some((inv.root, inv.lock.id))
            && ids.len() == inv.datasets.len()
            && inv
                .datasets
                .iter()
                .all(|(name, ds)| ids.get(name) == Some(&ds.id)),
        "registry differs from the open catalog"
    );
    Ok(inv)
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
        let mut members = sparkles_core::store::recovery_branches(dir.path(), id)?;
        if let Some(branches) = delete::child_if_present(&dir, "branches".as_ref())? {
            for member in names(&branches)? {
                ensure!(members.remove(&member), "unregistered nested store");
                let child = branches.child(member.as_ref())?;
                ensure!(
                    delete::dataset_id(&child)? == Some(Uuid::parse_str(&member)?),
                    "branch store identity changed"
                );
            }
        }
        ensure!(members.is_empty(), "missing branch store");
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
    cleanup_version: u32,
    inventory: Inventory,
    stage: Option<Identity>,
    committed: bool,
    // One-based position in cleanup order. All earlier removals are synced.
    // Only this one entry may be either present or absent after a crash.
    removing: Option<usize>,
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
    remaining: Vec<PathBuf>,
    lock_id: Identity,
}

#[cfg(test)]
type BeforeResumeHook = fn(&Path) -> Result<()>;

#[cfg(test)]
thread_local! {
    static BEFORE_RESUME: std::cell::Cell<Option<BeforeResumeHook>> = const { std::cell::Cell::new(None) };
    static FAIL_RELOCK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
impl Lease {
    fn verify_lock(&self) -> Result<()> {
        ensure!(
            lock_identity(self.dir.verified_lock()?)? == self.lock_id
                && identity(&self.dir.path().join("sparkles.lock"))? == self.lock_id,
            "lease identity changed"
        );
        Ok(())
    }

    fn relock(&mut self) -> Result<()> {
        #[cfg(test)]
        ensure!(!FAIL_RELOCK.get(), "injected lease contention");
        let lock = self.dir.path().join("sparkles.lock");
        ensure!(identity(&lock)? == self.lock_id, "lease identity changed");
        self.dir.ensure_locked(self.id)?;
        self.verify_lock()?;
        self.dir.verify_lease(self.id)?;
        Ok(())
    }

    fn transfer(&mut self, from: &RecoveryDir, to: &RecoveryDir) -> Result<()> {
        self.dir.move_to(from, to, &self.name)?;
        self.staged = !self.staged;
        #[cfg(test)]
        if FAIL_RELOCK.get() {
            self.dir.release_for_test();
        }
        self.relock()?;
        to.verify_child(self.name.as_ref(), self.dir.dir())?;
        self.dir.verify_lease(self.id)?;
        from.sync()?;
        to.sync()?;
        Ok(())
    }
}

// Reverse path order removes children before their parent. The store lock
// comes last, followed by the dataset directory, quarantine and old registry.
fn removal_order(files: &Tree) -> impl Iterator<Item = &PathBuf> {
    let lock = Path::new("sparkles.lock");
    files
        .keys()
        .rev()
        .filter(move |p| *p != lock)
        .chain(files.get_key_value(lock).map(|(key, _)| key))
}

/// Acquire all leases and validate the entire remaining suffix before cleanup.
fn leases(
    root: &RecoveryDir,
    db: &RecoveryDir,
    stage: Option<&RecoveryDir>,
    m: &Manifest,
) -> Result<(Vec<Lease>, usize)> {
    let mut live = names(db)?;
    let mut staged = stage.map(names).transpose()?.unwrap_or_default();
    if stage.is_some() {
        live.remove(STAGE);
    }
    ensure!(
        if m.committed {
            m.stage.is_some()
        } else {
            m.removing.is_none() && (m.stage.is_none() || stage.is_some())
        },
        "invalid recovery state"
    );
    let mut position = 0;
    let mut done = 0;
    let mut check = |present: bool| -> Result<()> {
        position += 1;
        if present {
            ensure!(
                m.removing.is_none_or(|n| n <= position),
                "removed entry reappeared"
            );
        } else {
            ensure!(
                m.removing.is_some_and(|n| n >= position),
                "unexpected missing recovery entry"
            );
            done += 1;
        }
        Ok(())
    };
    let mut leases = vec![];
    for (name, ds) in &m.inventory.datasets {
        super::check_name(name)?;
        let lock_id = ds
            .files
            .get(Path::new("sparkles.lock"))
            .context("incomplete lease inventory")?
            .id;
        let moved = staged.remove(name);
        let present = live.remove(name);
        ensure!(
            !present || (!m.committed && !moved),
            "unexpected live dataset"
        );
        if !present && !moved {
            for _ in 0..=ds.files.len() {
                check(false)?;
            }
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
        ensure!(
            files.iter().all(|(k, v)| ds.files.get(k) == Some(v)),
            "dataset changed"
        );
        for key in removal_order(&ds.files) {
            check(files.contains_key(key))?;
        }
        // A crash can follow an unlink but precede the parent sync. Sync
        // the surviving parents before advancing beyond that removal.
        if m.removing.is_some() && files.len() < ds.files.len() {
            dir.sync()?;
            for (key, item) in &files {
                if item.hash.is_none() {
                    RecoveryDir::open(&dir.path().join(key))?.sync()?;
                }
            }
        }
        check(true)?;
        let dir = if files.is_empty() && m.committed {
            LockedDeleteDir::empty(dir)
        } else {
            ensure!(
                files.contains_key(Path::new("sparkles.lock")),
                "missing lease"
            );
            #[cfg(test)]
            if let Some(inject) = BEFORE_RESUME.get() {
                inject(dir.path())?;
            }
            LockedDeleteDir::resume(
                dir,
                ds.id,
                m.committed && !files.contains_key(Path::new("dataset.json")),
            )?
        };
        parent.verify_child(name.as_ref(), dir.dir())?;
        leases.push(Lease {
            name: name.clone(),
            id: ds.id,
            dir,
            staged: moved,
            remaining: removal_order(&files).cloned().collect(),
            lock_id,
        });
    }
    if m.committed {
        if let Some(stage) = stage {
            stage.sync()?;
        }
        db.sync()?;
        check(stage.is_some())?;
        check(names(root)?.contains(OLD))?;
    }
    ensure!(
        m.removing.is_none_or(|n| (1..=position).contains(&n)),
        "invalid cleanup progress"
    );
    ensure!(
        live.is_empty() && staged.is_empty(),
        "unrecognized recovery entries"
    );
    Ok((leases, done))
}

// Walk only paths from the verified scan, through pinned directory handles.
fn remove_entry(dir: &RecoveryDir, key: &Path, files: &Tree) -> Result<()> {
    let mut parent = dir;
    let mut child;
    let mut rel = PathBuf::new();
    for part in key.parent().context("missing parent")? {
        rel.push(part);
        let next = parent.child(part)?;
        ensure!(
            identity(next.path())? == files[&rel].id,
            "changed staged directory"
        );
        parent.verify_child(part, &next)?;
        child = next;
        parent = &child;
    }
    let name = key
        .file_name()
        .and_then(|s| s.to_str())
        .context("invalid entry")?;
    let item = &files[key];
    ensure!(stamp(parent, name)? == *item, "staged file changed");
    if item.hash.is_none() {
        let child = parent.child(name.as_ref())?;
        parent.verify_child(name.as_ref(), &child)?;
        parent.remove_empty_child(&child)?;
    } else {
        parent.remove_file(name.as_ref())?;
    }
    parent.sync()?;
    Ok(())
}

fn finish(
    root: &RecoveryDir,
    db: &RecoveryDir,
    stage: Option<&RecoveryDir>,
    m: &mut Manifest,
    (mut leases, mut done): (Vec<Lease>, usize),
    mut boundary: impl FnMut() -> Result<()>,
) -> Result<()> {
    let entries = names(root)?;
    let old = entries.contains(OLD);
    let current = entries.contains(CONFIG_FILE);
    ensure!(
        if m.committed {
            let total = m
                .inventory
                .datasets
                .values()
                .map(|ds| ds.files.len() + 1)
                .sum::<usize>()
                + 2;
            !current && old == (done < total)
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
    let mut authorize = |m: &mut Manifest| -> Result<()> {
        done += 1;
        m.removing = Some(done);
        m.publish(root, false)
    };
    if let Some(stage) = stage {
        db.verify_child(STAGE.as_ref(), stage)?;
        if let Some(expected) = m.stage {
            ensure!(identity(stage.path())? == expected, "quarantine changed");
        }
    }
    // Check the entire set before advancing the journal or removing a file.
    // A resumed lock may have been replaced between the scan and acquisition.
    // Only an already emptied directory has no surviving lease.
    for lease in &mut leases {
        if !m.committed {
            // Windows releases each file handle for the rename. Restore
            // exclusion for the whole set before undo.
            lease.relock()
        } else if !lease.remaining.is_empty() {
            lease.verify_lock()
        } else {
            Ok(())
        }
        .context("Desktop recovery pending until all leases are available")?;
        let parent = if lease.staged {
            stage.context("missing quarantine")?
        } else {
            db
        };
        parent.verify_child(lease.name.as_ref(), lease.dir.dir())?;
        ensure!(
            identity(lease.dir.path())? == m.inventory.datasets[&lease.name].dir,
            "dataset moved"
        );
    }
    if let Some(stage) = stage {
        for mut lease in leases {
            if !lease.staged {
                continue;
            }
            if !m.committed {
                lease.transfer(stage, db)?;
                continue;
            }
            let (dir, lock) = lease.dir.into_removal()?;
            let name = &lease.name;
            ensure!(
                identity(dir.path())? == m.inventory.datasets[name].dir,
                "changed staged directory"
            );
            for key in lease.remaining {
                let path = dir.path().join(&key);
                ensure!(
                    identity(&path)? == m.inventory.datasets[name].files[&key].id,
                    "staged entry changed"
                );
                authorize(m)?;
                if key == Path::new("sparkles.lock") {
                    dir.verify_lock(lock.as_ref().context("missing lease")?)?;
                    #[cfg(not(unix))]
                    drop(lock);
                    remove_entry(&dir, &key, &m.inventory.datasets[name].files)?;
                    boundary()?;
                    break;
                }
                remove_entry(&dir, &key, &m.inventory.datasets[name].files)?;
                boundary()?;
            }
            dir.sync()?;
            stage.verify_child(name.as_ref(), &dir)?;
            authorize(m)?;
            stage.remove_empty_child(&dir)?;
            stage.sync()?;
            boundary()?;
        }
        stage.sync()?;
        db.verify_child(STAGE.as_ref(), stage)?;
        if m.committed {
            authorize(m)?;
        } else {
            m.stage = None;
            m.publish(root, false)?;
        }
        db.remove_empty_child(stage)?;
        boundary()?;
    }
    db.sync()?;
    if old {
        if m.committed {
            ensure!(
                stamp(root, OLD)? == m.inventory.registry,
                "registry changed"
            );
            authorize(m)?;
            root.remove_file(OLD.as_ref())?;
            boundary()?;
        } else {
            root.rename_file(OLD.as_ref(), CONFIG_FILE.as_ref())?;
        }
    }
    root.sync()?;
    root.remove_file(JOURNAL.as_ref())?;
    boundary()?;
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
    let lock = super::recovery_lock(path)?;
    let root = RecoveryDir::open(path)?;
    opened(&root, &lock)?;
    let db = root.child(DB.as_ref())?;
    let mut m: Manifest = serde_json::from_reader(root.open_file(JOURNAL.as_ref(), false)?)?;
    ensure!(
        m.version == 1 && m.cleanup_version == 1,
        "unsupported Desktop recovery version"
    );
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
    let leases = leases(&root, &db, stage.as_ref(), &m)?;
    // A failed marker sync may have left a visible but unsynced decision.
    root.sync()?;
    finish(&root, &db, stage.as_ref(), &mut m, leases, || Ok(()))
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
    opened(&root, &lock)?;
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
        cleanup_version: 1,
        inventory: inventory.clone(),
        committed: false,
        removing: None,
        stage: None,
    };
    let (mut held, _) = leases(&root, &db, None, &m)?;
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
        finish(&root, &db, Some(&stage), &mut m, (held, 0), || Ok(()))?;
        return Err(e);
    }
    m.committed = true;
    if let Err(error) = m.publish(&root, false) {
        // A failed directory sync can leave the new decision visible. Never
        // roll back across it. Recovery will sync it before any deletion.
        let disk: Manifest = serde_json::from_reader(root.open_file(JOURNAL.as_ref(), false)?)?;
        if disk.version == 1
            && disk.cleanup_version == 1
            && !disk.committed
            && disk.inventory == *inventory
            && disk.stage == m.stage
        {
            m.committed = false;
            finish(&root, &db, Some(&stage), &mut m, (held, 0), || Ok(()))?;
        }
        return Err(error);
    }
    boundary(held.len() + 2)?;
    let mut point = held.len() + 2;
    finish(&root, &db, Some(&stage), &mut m, (held, 0), || {
        point += 1;
        boundary(point)
    })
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
    fn unrelated_store_under_branches_survives_with_its_own_lease() -> Result<()> {
        let dir = fixture()?;
        let path = dir.path();
        let inventory = inspect(path)?;
        let main = path.join("databases/main");
        let nested = main.join("branches").join(Uuid::new_v4().to_string());
        let _writer = Store::open(&nested, Default::default())?;
        let snapshot = || -> Result<Tree> {
            let mut files = Tree::new();
            scan(
                &RecoveryDir::open(&main)?,
                Path::new(""),
                &mut files,
                true,
                &Ends::new(),
            )?;
            Ok(files)
        };
        let before = snapshot()?;
        let error = inspect(path).unwrap_err();
        assert!(
            error.to_string().contains("unregistered nested store"),
            "{error:#}"
        );
        assert!(wipe(path, &inventory, || Ok(())).is_err());
        assert!(!path.join(JOURNAL).exists() && !path.join(DB).join(STAGE).exists());
        assert_eq!(snapshot()?, before);
        Ok(())
    }

    #[test]
    fn only_verified_branch_members_are_eligible() -> Result<()> {
        let dir = fixture()?;
        let path = dir.path();
        let main = path.join("databases/main");
        let store = Store::open(&main, Default::default())?;
        let branch = store.create_branch("child", &Default::default())?;
        drop(store);
        inspect(path)?;
        let file = main
            .join("branches")
            .join(branch.id.to_string())
            .join("branch.json");
        let mut descriptor: serde_json::Value = serde_json::from_slice(&fs::read(&file)?)?;
        descriptor["datasetId"] = serde_json::json!(Uuid::new_v4());
        fs::write(&file, serde_json::to_vec(&descriptor)?)?;
        assert!(inspect(path).is_err());
        Ok(())
    }

    #[test]
    fn live_inventory_rejects_replaced_catalog_lock_root_and_registry() -> Result<()> {
        let dir = fixture()?;
        let path = dir.path();
        let mut catalog = Catalog::open(path, Default::default())?;
        let (root, lock) = catalog.inner.opened.unwrap();
        let other = tempfile::tempdir()?;
        let donor = Catalog::open(other.path(), Default::default())?;
        donor.create("third", &Default::default())?;
        let (other_root, other_lock) = donor.inner.opened.unwrap();
        drop(donor);

        // Vary one recorded identity at a time without moving any open files.
        for ids in [(root, other_lock), (other_root, lock)] {
            std::sync::Arc::get_mut(&mut catalog.inner).unwrap().opened = Some(ids);
            assert!(!eligible(path, &catalog));
            assert_eq!(
                inspect_live(path, &catalog).unwrap_err().to_string(),
                "opened catalog changed"
            );
        }
        std::sync::Arc::get_mut(&mut catalog.inner).unwrap().opened = Some((root, lock));
        assert!(eligible(path, &catalog));
        inspect_live(path, &catalog)?;

        // Install a valid registry with a closed store unknown to the live catalog.
        let mut registry = crate::catalog::read_registry(path)?;
        registry
            .datasets
            .extend(crate::catalog::read_registry(other.path())?.datasets);
        fs::rename(
            other.path().join(DB).join("third"),
            path.join(DB).join("third"),
        )?;
        crate::catalog::write_registry(path, &registry)?;
        inspect(path)?;
        assert!(!eligible(path, &catalog));
        assert_eq!(
            inspect_live(path, &catalog).unwrap_err().to_string(),
            "registry differs from the open catalog"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn live_inventory_rejects_renaming_open_catalog_files() -> Result<()> {
        let dir = fixture()?;
        let path = dir.path();
        let catalog = Catalog::open(path, Default::default())?;
        assert!(eligible(path, &catalog));
        let check = || {
            assert!(!eligible(path, &catalog));
            assert!(inspect_live(path, &catalog).is_err());
        };
        let other = fixture()?;
        let lock = path.join("catalog.lock");
        let saved = other.path().join("saved.lock");
        fs::rename(&lock, &saved)?;
        fs::write(&lock, b"other")?;
        check();
        fs::remove_file(&lock)?;
        fs::rename(saved, &lock)?;
        let outside = tempfile::tempdir()?;
        for name in [DB, CONFIG_FILE] {
            fs::rename(path.join(name), outside.path().join(name))?;
            fs::rename(other.path().join(name), path.join(name))?;
        }
        inspect(path)?;
        check();
        for name in [DB, CONFIG_FILE] {
            fs::rename(path.join(name), other.path().join(name))?;
            fs::rename(outside.path().join(name), path.join(name))?;
        }
        assert!(eligible(path, &catalog));
        fs::rename(path, outside.path().join("original"))?;
        fs::create_dir(path)?;
        for entry in fs::read_dir(outside.path().join("original"))? {
            let entry = entry?;
            fs::rename(entry.path(), path.join(entry.file_name()))?;
        }
        check();
        Ok(())
    }

    #[test]
    fn failed_post_rename_relock_leaves_pending_recovery() -> Result<()> {
        let dir = fixture()?;
        let path = dir.path();
        let before = inspect(path)?;
        FAIL_RELOCK.set(true);
        let error = wipe(path, &before, || Ok(())).unwrap_err();
        FAIL_RELOCK.set(false);
        assert!(error.to_string().contains("recovery pending"), "{error:#}");
        assert!(path.join(JOURNAL).exists());
        assert!(path.join(DB).join(STAGE).join("main/CURRENT").exists());
        assert!(path.join(DB).join("second/CURRENT").exists());
        recover(path)?;
        assert_eq!(inspect(path)?, before);
        Ok(())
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
    fn committed_cleanup_rejects_lock_replaced_after_scan_before_any_removal() -> Result<()> {
        let dir = fixture()?;
        let path = dir.path();
        let before = crash(path, 4)?;
        let stage = path.join(DB).join(STAGE);
        let journal = path.join(JOURNAL);
        let original = (identity(&journal)?, fs::read(&journal)?);
        BEFORE_RESUME.set(Some(|dir| {
            if dir.ends_with("second") {
                // Keep the original inode alive while resume creates a new lock.
                fs::rename(
                    dir.join("sparkles.lock"),
                    dir.parent().unwrap().join("saved"),
                )?;
            }
            Ok(())
        }));
        let result = recover(path);
        BEFORE_RESUME.set(None);
        let error = result.unwrap_err();
        assert_eq!(identity(&journal)?, original.0);
        assert_eq!(fs::read(&journal)?, original.1);
        assert!(error.to_string().contains("recovery pending"), "{error:#}");
        let lock = stage.join("second/sparkles.lock");
        assert_ne!(identity(&lock)?, identity(&stage.join("saved"))?);
        fs::remove_file(lock)?;
        fs::rename(stage.join("saved"), stage.join("second/sparkles.lock"))?;
        for (name, ds) in before.datasets {
            let dir = RecoveryDir::open(&stage.join(name))?;
            let mut files = Tree::new();
            scan(&dir, Path::new(""), &mut files, true, &Ends::new())?;
            assert_eq!(files, ds.files);
        }
        recover(path)?;
        Ok(())
    }

    #[test]
    fn committed_cleanup_refuses_unexpected_disappearance() -> Result<()> {
        for missing in ["main", "second", "stage", "registry", "file"] {
            let dir = fixture()?;
            let p = dir.path();
            let first = inspect(p)?.datasets["main"].files.len();
            let point = match missing {
                "second" => 4 + first + 1,
                "file" => 5,
                _ => 4,
            };
            crash(p, point)?;
            let stage = p.join(DB).join(STAGE);
            let target = match missing {
                "stage" => stage.clone(),
                "registry" => p.join(OLD),
                "file" => stage.join("main/CURRENT"),
                name => stage.join(name),
            };
            fs::rename(&target, p.join("displaced"))?;
            let journal = fs::read(p.join(JOURNAL))?;
            assert!(recover(p).is_err(), "{missing}");
            assert_eq!(fs::read(p.join(JOURNAL))?, journal);
            fs::rename(p.join("displaced"), target)?;
            recover(p)?;
        }
        Ok(())
    }

    #[test]
    fn cleanup_resumes_after_file_lock_directory_and_journal_removal() -> Result<()> {
        let dir = fixture()?;
        let inv = inspect(dir.path())?;
        let first = inv.datasets["main"].files.len();
        let last = 4 + inv
            .datasets
            .values()
            .map(|ds| ds.files.len() + 1)
            .sum::<usize>();
        for point in [5, 4 + first, 5 + first, last, last + 1, last + 2, last + 3] {
            let dir = fixture()?;
            let p = dir.path();
            crash(p, point)?;
            if point != last + 3 {
                assert!(p.join(JOURNAL).exists());
                recover(p)?;
            }
            assert!(!p.join(JOURNAL).exists());
            assert!(Catalog::open(p, Default::default())?.list().is_empty());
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
        j.version = 99;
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
