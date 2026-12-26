//! Immutable, version-addressed `partitioned` permutation data. A backend must
//! provide conditional creation and retention of both objects and receipts.
//! No list or delete operation is required or permitted.
use crate::{
    Error, Result, commit,
    format6::{self, File as Descriptor, Origin, Range, bad},
    formats,
    guard::WriteOptions,
    index::Perm,
    task::{Cancellation, Control},
};
use parking_lot::{Mutex, MutexGuard};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, OnceLock, Weak},
};
use uuid::Uuid;

#[cfg(windows)]
use crate::fsutil::windows::unlink_mapped;
#[cfg(not(windows))]
use std::fs::remove_file as unlink_mapped;

mod cache;
mod flight;
pub use cache::{CacheStatus, SegmentTier};
use flight::{Checked, POLL};
pub(crate) use flight::{Policy, Waiter, Waiting, needs_own_pool, whole_query};

pub const READER: u32 = 16;
const LIMIT: u64 = 8192;

/// An immutable namespace dedicated to one backend UUID. Implementations must
/// enforce retention and bound network timeouts. A retry after an ambiguous
/// create must resolve the existing version, never replace it.
pub trait SegmentBackend: Send + Sync {
    fn id(&self) -> Uuid;
    /// Create only if absent and return the immutable version, including for
    /// an existing key. The caller independently verifies its complete bytes.
    fn create(&self, key: &str, bytes: u64, body: &mut dyn Read) -> Result<String>;
    /// [`create`](Self::create) for a transfer that `cancel` ends early. The body already
    /// ends when `cancel` does, so only a backend that can interrupt a blocked request
    /// needs its own implementation. An interrupted create can still take effect, which a
    /// later create of the same key resolves.
    fn create_cancellable(
        &self,
        key: &str,
        bytes: u64,
        body: &mut dyn Read,
        cancel: &Cancellation,
    ) -> Result<String> {
        let _ = cancel;
        self.create(key, bytes, body)
    }
    /// Open the exact version or fail. Never substitute the current version.
    fn get(&self, key: &str, version: &str) -> Result<Box<dyn Read + Send>>;
    /// [`get`](Self::get) for a download that `cancel` ends early. The caller checks
    /// `cancel` between reads, so only a backend that can interrupt a blocked request needs
    /// its own implementation.
    fn get_cancellable(
        &self,
        key: &str,
        version: &str,
        cancel: &Cancellation,
    ) -> Result<Box<dyn Read + Send>> {
        let _ = cancel;
        self.get(key, version)
    }
}

#[derive(Deserialize)]
struct Header {
    format: u32,
}

fn decode<T: serde::de::DeserializeOwned>(kind: &formats::FileKind, bytes: &[u8]) -> Result<T> {
    if bytes.len() as u64 > LIMIT {
        return Err(bad("oversize tier record"));
    }
    let header: Header = serde_json::from_slice(bytes).map_err(|_| bad("tier record version"))?;
    kind.check(kind.files, header.format, None)?;
    serde_json::from_slice(bytes).map_err(|_| bad("invalid tier record"))
}

fn record(path: &Path) -> Result<Vec<u8>> {
    Ok(open_record(path, File::options().read(true))?.1)
}

fn open_record(path: &Path, options: &fs::OpenOptions) -> Result<(File, Vec<u8>)> {
    let md = path.symlink_metadata()?;
    if !md.is_file() || md.len() > LIMIT {
        return Err(bad("tier record type or length"));
    }
    let file = options.open(path)?;
    let mut buf = Vec::new();
    (&file).take(LIMIT + 1).read_to_end(&mut buf)?;
    Ok((file, buf))
}

fn install(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().ok_or_else(|| bad("tier record parent"))?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".tier-")
        .suffix(".tmp")
        .tempfile_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(path).map_err(|e| e.error)?;
    super::sync_dir(dir)
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    format: u32,
    #[serde(deserialize_with = "format6::uuid")]
    backend: Uuid,
    owner: Origin,
    permutation: String,
    dat: Descriptor,
    meta: Descriptor,
    seg: Descriptor,
    version: String,
}

impl Receipt {
    fn new(backend: Uuid, perm: Perm, r: &Range, version: String) -> Result<Self> {
        if perm == Perm::Spo || version.is_empty() || version.len() > 1024 {
            return Err(bad("invalid tier permutation or version"));
        }
        Ok(Self {
            format: formats::TIER_RECEIPT.writes,
            backend,
            owner: r.owner.clone(),
            permutation: perm.name().into(),
            dat: r.dat.clone(),
            meta: r.meta.clone(),
            seg: r.seg.clone(),
            version,
        })
    }
    fn key(&self) -> String {
        format!(
            "v1/receipts/{}/{}/{}/{}/{:08x}.json",
            self.backend, self.owner.dataset, self.owner.build, self.permutation, self.owner.slot
        )
    }
    fn parse(bytes: &[u8], backend: Uuid, perm: Perm, r: &Range) -> Result<Self> {
        let found: Self = decode(&formats::TIER_RECEIPT, bytes)?;
        if found != Self::new(backend, perm, r, found.version.clone())? {
            return Err(bad("tier receipt disagrees with physical range"));
        }
        Ok(found)
    }
}

fn object(dat: &Descriptor) -> String {
    format!("v1/objects/{}", dat.sha256)
}

/// Stream at most one byte beyond the manifest length. A short read, trailing
/// byte or wrong digest invalidates the entire transfer.
fn transfer(input: &mut dyn Read, mut output: impl Write, dat: &Descriptor) -> Result<()> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    let mut remaining = dat.bytes;
    let mut buf = [0; 16384];
    while remaining != 0 {
        let n = remaining.min(buf.len() as u64) as usize;
        input.read_exact(&mut buf[..n])?;
        hash.update(&buf[..n]);
        output.write_all(&buf[..n])?;
        remaining -= n as u64;
    }
    if input.read(&mut buf[..1])? != 0 || format6::key_hex(&hash.finalize()) != dat.sha256 {
        return Err(bad("tier object length or SHA-256"));
    }
    Ok(())
}

// All sealed, linked and controlled opens identify the base by canonical
// directory. Only a live store may authorize its backend. Retired readers
// keep the exact receipt and cache independently of this registration.
pub(super) struct Binding {
    root: PathBuf,
    tier: Arc<SegmentTier>,
}
static ROOTS: LazyLock<Mutex<HashMap<PathBuf, Weak<Binding>>>> = LazyLock::new(Default::default);

impl Binding {
    /// Whether a scheduler transfers what a compaction wrote.
    pub(super) fn deferred(&self) -> bool {
        self.tier.deferred()
    }

    pub(super) fn register(root: &Path, tier: &Arc<SegmentTier>) -> Result<Arc<Self>> {
        let root = root.canonicalize()?;
        let mut roots = ROOTS.lock();
        roots.retain(|_, v| v.strong_count() != 0);
        if let Some(old) = roots.get(&root).and_then(Weak::upgrade) {
            if !Arc::ptr_eq(tier, &old.tier) {
                return Err(bad("conflicting tier registration"));
            }
            return Ok(old);
        }
        let binding = Arc::new(Self {
            root: root.clone(),
            tier: tier.clone(),
        });
        roots.insert(root, Arc::downgrade(&binding));
        Ok(binding)
    }
}

fn floor(root: &Path) -> Result<()> {
    if commit::read_dataset_versions(root)?.is_none_or(|v| v.minimum_reader < READER) {
        return Err(bad("tier receipt requires dataset reader 16"));
    }
    Ok(())
}

fn check_metadata(path: &Path, r: &Range, check: impl Fn() -> Result<()>) -> Result<()> {
    for (ext, descriptor) in [("meta", &r.meta), ("seg", &r.seg)] {
        let file = path.with_extension(ext);
        let md = file.symlink_metadata()?;
        if !md.is_file()
            || md.len() != descriptor.bytes
            || Descriptor::read(&file, &check)? != *descriptor
        {
            return Err(bad("tier metadata digest"));
        }
    }
    Ok(())
}

struct Evidence {
    tier: Arc<SegmentTier>,
    receipt: Receipt,
}

impl Evidence {
    fn local(path: &Path, perm: Perm, r: &Range) -> Result<Self> {
        let bytes = record(&path.with_extension("tier"))?;
        // Refuse unknown versions even without backend credentials.
        let _: Receipt = decode(&formats::TIER_RECEIPT, &bytes)?;
        let dir = path
            .parent()
            .ok_or_else(|| bad("range parent"))?
            .canonicalize()?;
        let root = dir.parent().ok_or_else(|| bad("tier root"))?;
        floor(root)?;
        let family = if super::branching::read_branch_file(root)?.is_some() {
            let family = root
                .parent()
                .and_then(Path::parent)
                .ok_or_else(|| bad("branch family"))?;
            floor(family)?;
            Some(family)
        } else {
            None
        };
        let b = {
            let roots = ROOTS.lock();
            roots
                .get(root)
                .and_then(Weak::upgrade)
                .or_else(|| family.and_then(|f| roots.get(f)).and_then(Weak::upgrade))
                .ok_or_else(|| Error::invalid("cold range requires a configured segment tier"))?
        };
        let receipt = Receipt::parse(&bytes, b.tier.id, perm, r)?;
        check_metadata(path, r, || Ok(()))?;
        Ok(Self {
            tier: b.tier.clone(),
            receipt,
        })
    }
}

// Serialize only the local transition. Neither an upload nor a cache wait
// holds this lock. A slot belongs to one logical generation's pathname.
#[derive(Default)]
pub(crate) struct Slot {
    local: Mutex<()>,
    evidence: OnceLock<Evidence>,
}
static SLOTS: LazyLock<Mutex<HashMap<PathBuf, Weak<Slot>>>> = LazyLock::new(Default::default);

fn slot(path: &Path) -> Arc<Slot> {
    let mut slots = SLOTS.lock();
    if slots.len() >= slots.capacity() {
        slots.retain(|_, v| v.strong_count() != 0);
    }
    let weak = slots.entry(path.to_owned()).or_default();
    weak.upgrade().unwrap_or_else(|| {
        let new = Arc::new(Slot::default());
        *weak = Arc::downgrade(&new);
        new
    })
}

impl Slot {
    pub(crate) fn open(path: &Path, perm: Perm, r: &Range) -> Result<Arc<Self>> {
        let s = slot(path);
        {
            let _guard = s.local.lock();
            if !path.try_exists()? {
                let evidence = Evidence::local(path, perm, r)?;
                if let Err(new) = s.evidence.set(evidence)
                    && s.evidence
                        .get()
                        .is_none_or(|old| old.receipt != new.receipt)
                {
                    return Err(bad("conflicting remote range"));
                }
            }
        }
        Ok(s)
    }

    /// Wait for a reader that holds the local file, under a transfer's controls.
    fn lock(&self, control: &Control) -> Result<MutexGuard<'_, ()>> {
        loop {
            control.check()?;
            if let Some(guard) = self.local.try_lock_for(POLL) {
                return Ok(guard);
            }
        }
    }

    pub(crate) fn cold(&self) -> bool {
        self.evidence.get().is_some()
    }
    pub(crate) fn with_file<T>(
        &self,
        path: &Path,
        no_wait: bool,
        use_file: impl FnOnce(&Path) -> Result<T>,
    ) -> Result<T> {
        let guard = if no_wait {
            self.local.try_lock().ok_or(Error::WriterBusy)?
        } else {
            self.local.lock()
        };
        let Some(e) = self.evidence.get() else {
            return use_file(path);
        };
        drop(guard);
        e.tier.with_file(&e.receipt, no_wait, use_file)
    }

    /// Run `use_file` on the file that this generation itself holds, or return `None` when the
    /// range is cold or changing. Publication takes the same lock to remove the file, so the
    /// range cannot turn cold in between, and nothing here waits or reaches the tier.
    pub(crate) fn with_local_file<T>(
        &self,
        path: &Path,
        use_file: impl FnOnce(&Path) -> Option<T>,
    ) -> Option<T> {
        let _guard = self.local.try_lock()?;
        if self.cold() {
            return None;
        }
        use_file(path)
    }
}

thread_local! {
    static LOCAL_ONLY: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static IN_BACKEND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A backend callback can probe admission while holding a connection or
/// lock shared by different objects. Keep the marker through body reads.
struct BackendCall(bool);

impl BackendCall {
    fn enter() -> Self {
        Self::set(true)
    }

    fn set(inside: bool) -> Self {
        Self(IN_BACKEND.replace(inside))
    }
}

impl Drop for BackendCall {
    fn drop(&mut self) {
        IN_BACKEND.set(self.0);
    }
}

/// Scoped to a thread-affine writer guard or a synchronous planning call.
pub(crate) struct LocalOnly;
impl LocalOnly {
    pub(crate) fn active() -> bool {
        LOCAL_ONLY.with(|n| n.get() != 0)
    }

    /// A waiting Rayon worker may run another request. Clear the entire
    /// nesting depth and the mark of a backend call while joining, restoring
    /// them even on unwind. Callers capture the policy first and apply it only
    /// to their own leaf reads.
    pub(crate) fn parallel<T>(run: impl FnOnce() -> T) -> T {
        struct Restore(usize);
        impl Drop for Restore {
            fn drop(&mut self) {
                LOCAL_ONLY.set(self.0);
            }
        }
        let _restore = Restore(LOCAL_ONLY.replace(0));
        let _call = BackendCall::set(false);
        let _waiting = Waiting::enter(None);
        run()
    }

    pub(crate) fn enter() -> Self {
        LOCAL_ONLY.with(|n| n.set(n.get() + 1));
        Self
    }
}
impl Drop for LocalOnly {
    fn drop(&mut self) {
        LOCAL_ONLY.with(|n| n.set(n.get() - 1));
    }
}

/// Run validation chunks under the caller's tier policy. Both pool
/// installation and the parallel join can service unrelated jobs.
#[doc(hidden)]
pub fn validation_chunks<I: Sync, T: Send>(
    pool: Option<&rayon::ThreadPool>,
    items: &[I],
    size: usize,
    check: impl Fn(&[I]) -> T + Sync,
) -> Vec<T> {
    use rayon::prelude::*;
    let policy = Policy::capture();
    let run = || {
        items
            .par_chunks(size)
            .map(|chunk| {
                let _policy = policy.enter();
                check(chunk)
            })
            .collect()
    };
    LocalOnly::parallel(|| match pool {
        Some(pool) => pool.install(run),
        None => run(),
    })
}

pub(crate) fn allow_remote() -> Result<()> {
    if LocalOnly::active() {
        return Err(Error::invalid(
            "cold range unavailable in local-only operation",
        ));
    }
    Ok(())
}

fn range<'a>(d: &'a format6::Directory, name: &str) -> Option<(Perm, &'a Range)> {
    let (stem, _) = name.rsplit_once('.')?;
    let kind = stem.split_once('-')?.0;
    let perm = Perm::ALL.into_iter().find(|p| p.name() == kind)?;
    d.permutations
        .get(perm)
        .iter()
        .find(|r| r.owner.stem(perm.name()) == stem)
        .map(|r| (perm, r))
}

/// A verified physical reference held across the writer cut. The backend
/// retains the immutable version even if the generation is collected.
#[doc(hidden)]
pub struct PinnedRange(Evidence);
impl PinnedRange {
    pub fn open(&self) -> Result<File> {
        self.0
            .tier
            .with_file(&self.0.receipt, false, |path| Ok(File::open(path)?))
    }
}

pub(crate) fn verify_evidence(
    d: &format6::Directory,
    dir: &Path,
    name: &str,
) -> Result<PinnedRange> {
    let (perm, r) = range(d, name).ok_or_else(|| bad("undeclared tier receipt"))?;
    Evidence::local(&dir.join(name), perm, r).map(PinnedRange)
}

/// Resolve a declared cold member for a checked copy or capture. A caller
/// takes its own descriptor before the cache pin is released.
pub(crate) fn with_member<T>(
    d: &format6::Directory,
    dir: &Path,
    name: &str,
    f: impl FnOnce(&Path) -> Result<T>,
) -> Result<T> {
    let path = dir.canonicalize()?.join(name);
    if name.ends_with(".dat") && !name.starts_with("v-") {
        let (perm, r) = range(d, name).ok_or_else(|| bad("undeclared cold member"))?;
        return Slot::open(&path, perm, r)?.with_file(&path, false, f);
    }
    f(&path)
}

/// A failed candidate leaves the source independently recoverable. Only
/// local evidence and local metadata participate in this hand-off.
pub(super) fn reuse(
    store: &super::Store,
    source: &Path,
    dest: &Path,
    perm: Perm,
    r: &Range,
    link: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let name = r.owner.stem(perm.name());
    let path = source.canonicalize()?.join(&name).with_extension("dat");
    let s = slot(&path);
    // Check membership before taking the slot. Forced deletion takes
    // table then publication fence, and tier publication takes fence then
    // slot. Neither the data link nor the receipt may re-enter the table.
    let reuse_local = || {
        let _guard = s.local.lock();
        if perm == Perm::Sop {
            store.failpoint("partial-sop-slot");
        }
        if path.try_exists()? {
            return link();
        }
        let e = Evidence::local(&path, perm, r)?;
        if store
            .tier_binding
            .as_ref()
            .is_none_or(|b| b.tier.id != e.tier.id)
        {
            return Err(bad("incompatible candidate tier"));
        }
        let bytes = record(&path.with_extension("tier"))?;
        if Receipt::parse(&bytes, e.tier.id, perm, r)? != e.receipt {
            return Err(bad("changed tier receipt"));
        }
        store.require_tier()?;
        install(&dest.join(name).with_extension("tier"), &bytes)?;
        super::sync_dir(dest.parent().ok_or_else(|| bad("candidate parent"))?)?;
        store.failpoint("tier-receipt-reused");
        Ok(())
    };
    if store.is_branch() {
        store
            .with_sidecar_write_fence(|_| reuse_local())?
            .ok_or(Error::Cancelled)
    } else {
        reuse_local()
    }
}

/// Only this phase talks to the backend. Its inputs are immutable metadata
/// and an already pinned file. It has no store, writer or publication guard.
/// `control` ends it between two reads of a body, and within a request when the backend
/// can interrupt one.
fn upload(
    tier: &SegmentTier,
    perm: Perm,
    r: &Range,
    file: &mut File,
    control: &Control,
) -> Result<(Receipt, Vec<u8>)> {
    allow_remote()?;
    let cancel = {
        let control = control.clone();
        Cancellation::from_check(move || control.check().is_err())
    };
    let stop = || control.check().is_err();
    let key = object(&r.dat);
    // Never poison an immutable content-addressed key with a damaged local copy.
    transfer(&mut Checked(&mut *file, stop), std::io::sink(), &r.dat)?;
    std::io::Seek::rewind(file)?;
    let _call = BackendCall::enter();
    let version = tier.backend.create_cancellable(
        &key,
        r.dat.bytes,
        &mut Checked(&mut *file, stop),
        &cancel,
    )?;
    let receipt = Receipt::new(tier.id, perm, r, version)?;
    control.check()?;
    let body = tier
        .backend
        .get_cancellable(&key, &receipt.version, &cancel)?;
    transfer(&mut Checked(body, stop), std::io::sink(), &r.dat)?;
    let bytes = serde_json::to_vec(&receipt).map_err(|_| bad("tier receipt encoding"))?;
    if bytes.len() as u64 > LIMIT {
        return Err(bad("oversize tier receipt"));
    }
    let key = receipt.key();
    control.check()?;
    let version = tier.backend.create_cancellable(
        &key,
        bytes.len() as u64,
        &mut Checked(&bytes[..], stop),
        &cancel,
    )?;
    if version.is_empty() {
        return Err(bad("missing receipt version"));
    }
    control.check()?;
    let body = tier.backend.get_cancellable(&key, &version, &cancel)?;
    let mut proof = Vec::new();
    Checked(body, stop)
        .take(LIMIT + 1)
        .read_to_end(&mut proof)?;
    Receipt::parse(&proof, tier.id, perm, r)?;
    if proof != bytes {
        return Err(bad("remote receipt bytes"));
    }
    control.check()?;
    Ok((receipt, proof))
}

struct Target<'a> {
    store: &'a super::Store,
    binding: &'a Binding,
    generation: &'a super::Generation,
    dir: PathBuf,
    control: &'a Control,
}

impl Target<'_> {
    /// The writer lock, waited for under the transfer's controls.
    fn lock_writer(&self) -> Result<super::WriterGuard<'_>> {
        let w = self.store.lock_writer_writable(&WriteOptions {
            cancel: Some(self.control.cancel.flag()),
            deadline: self.control.deadline,
            ..Default::default()
        })?;
        if w.poisoned {
            return Err(Error::Poisoned);
        }
        Ok(w)
    }

    /// Whether the transfer may still change the generation. The caller holds the writer
    /// lock, which a change of the store's own role takes too. The guard keeps the role of
    /// a branch's dataset until the change is complete.
    fn check_current(&self) -> Result<Option<super::replication::MainRole>> {
        self.store.check_writable_role()?;
        let main = self.store.hold_main_role()?;
        self.store.check_branch_writable()?;
        if self.store.snapshot().generation.uid != self.generation.uid
            || fs::read_to_string(self.binding.root.join("CURRENT"))?.trim() != self.generation.name
            || self.dir.join("BUILDING").try_exists()?
        {
            return Err(Error::Conflict("tier generation superseded".into()));
        }
        Ok(main)
    }

    // Pin the switched inode and release all guards before the first PUT.
    fn pin(&self, path: &Path, s: &Slot, perm: Perm, r: &Range) -> Result<Option<File>> {
        let _w = self.lock_writer()?;
        let _main = self.check_current()?;
        let _guard = s.lock(self.control)?;
        if !path.try_exists()? {
            Evidence::local(path, perm, r)?;
            return Ok(None);
        }
        if !path.symlink_metadata()?.is_file() {
            return Err(bad("tier source type"));
        }
        Ok(Some(File::open(path)?))
    }

    // All remote work has completed. Recheck the same generation and inode
    // before publishing the already verified bytes or removing a local name.
    // `moved` counts the range as soon as its local name is gone, whatever follows.
    fn publish(
        &self,
        path: &Path,
        s: &Slot,
        file: File,
        receipt: Receipt,
        proof: &[u8],
        moved: &mut Moved,
    ) -> Result<()> {
        let _w = self.lock_writer()?;
        let _fence = self
            .store
            .lock_branch_publish_fence_with(POLL, || self.control.check())?;
        self.store.failpoint("tier-publish-fenced");
        let _main = self.check_current()?;
        let _guard = s.lock(self.control)?;
        if !path.try_exists()? {
            return Ok(());
        }
        if !path.symlink_metadata()?.is_file()
            || same_file::Handle::from_file(file)? != same_file::Handle::from_path(path)?
        {
            return Err(bad("tier source replaced"));
        }
        // The last chance to stop. The steps below run to their end.
        self.control.check()?;
        self.store.require_tier()?;
        self.store.failpoint("tier-reader-raised");
        let local = path.with_extension("tier");
        if local.try_exists()? {
            if record(&local)? != proof {
                return Err(bad("conflicting tier evidence"));
            }
            crate::fsutil::sync_file(&local)?;
            super::sync_dir(&self.dir)?;
        } else {
            install(&local, proof)?;
        }
        super::sync_dir(&self.binding.root)?;
        self.store.failpoint("tier-receipt-installed");
        let bytes = receipt.dat.bytes;
        unlink_mapped(path)?;
        moved.ranges += 1;
        moved.bytes += bytes;
        self.store.failpoint("tier-data-unlinked");
        let _ = s.evidence.set(Evidence {
            tier: self.binding.tier.clone(),
            receipt,
        });
        super::sync_dir(&self.dir)?;
        self.store.quota.invalidate();
        Ok(())
    }
}

impl super::Store {
    /// A multi-operation request can select any permutation, including
    /// after an earlier operation changes its inputs. Hold maps across the
    /// transaction, even if another writer tiers a linked base in the meantime.
    #[doc(hidden)]
    pub fn pattern_writer(
        &self,
        kind: commit::CommitKind,
        opts: crate::guard::WriteOptions,
    ) -> Result<super::WriteTxn<'_>> {
        self.check_writable_role()?;
        self.try_write_inner(kind, opts, true)
    }

    /// Serialize guard settings checks without pinning data, even when
    /// a previous guard is still installed. Release before pinning the head.
    #[doc(hidden)]
    pub fn guard_settings_lock(&self) -> Result<impl Sized + '_> {
        self.lock_writer(&Default::default())
    }

    /// Guard setup needs a stable, fully pinned head even before a guard
    /// exists. Like write_as, allow loading settings on replicas. Any
    /// attempt to commit data still checks the writable role.
    #[doc(hidden)]
    pub fn guard_config_writer(&self) -> Result<super::WriteTxn<'_>> {
        self.try_write_inner(commit::CommitKind::Transaction, Default::default(), true)
    }

    /// Pin before admission, including before preconditions that read the
    /// candidate base. A guard can be installed while we wait for the writer,
    /// and compaction can replace the generation whose maps we hold.
    pub(super) fn admit_writer<'a>(
        &'a self,
        opts: &crate::guard::WriteOptions,
        pattern: bool,
        acquire: impl Fn() -> Result<super::WriterGuard<'a>>,
    ) -> Result<super::WriterGuard<'a>> {
        if self.tier_binding.is_none() {
            return acquire();
        }
        loop {
            if !pattern && self.guard.read().is_none() {
                let writer = acquire()?;
                if self.guard.read().is_none() {
                    return Ok(writer);
                }
                drop(writer);
            }
            opts.check()?;
            if opts.no_wait {
                // Refuse contention before any GET. Release both the family and
                // writer permits before pinning, then recheck at admission.
                let writer = self.raw_writer(opts)?;
                if writer.poisoned {
                    return Err(Error::Poisoned);
                }
                if let Some(group) = &self.group {
                    group.check_idle()?;
                }
            }
            let snap = self.snapshot();
            let mut pins = Vec::new();
            // A cancelled or timed out write leaves the downloads it waits for.
            let _waiting = Waiting::enter(Some(Arc::new(Waiter::of(opts))));
            for perm in Perm::ALL {
                if perm != Perm::Spo {
                    snap.perm(perm).pin_for_update(&mut pins, opts)?;
                }
            }
            let mut writer = acquire()?;
            if Arc::ptr_eq(&snap.generation, &self.current.load().generation) {
                writer.range_pins = pins;
                return Ok(writer);
            }
        }
    }

    pub(super) fn require_tier(&self) -> Result<()> {
        let family = self
            .managed_root()
            .ok_or_else(|| bad("missing tier family"))?;
        commit::require_reader(&family, READER)?;
        floor(&family)?;
        if self.is_branch() {
            let root = self.root().ok_or_else(|| bad("missing tier branch"))?;
            commit::require_reader(root, READER)?;
            floor(root)?;
        }
        Ok(())
    }

    /// Transfer the current, durably switched `partitioned` base. Each range is
    /// independently retryable. A failure leaves the affected data local.
    pub fn tier_current(&self) -> Result<usize> {
        let mut moved = Moved::default();
        self.tier_current_with(&Control::none(), &mut moved)?;
        Ok(moved.ranges as usize)
    }

    /// [`tier_current`](Self::tier_current) with cancellation, a deadline and progress by
    /// bytes. `moved` adds up the ranges that moved, which stay moved when the transfer
    /// then fails. A replica or a demoted dataset moves nothing, nor does a branch of one,
    /// and a range larger than the segment cache stays local, since no reader could fetch it.
    pub fn tier_current_with(&self, control: &Control, moved: &mut Moved) -> Result<()> {
        allow_remote()?;
        let Some(binding) = &self.tier_binding else {
            return Err(Error::invalid("no segment tier configured"));
        };
        let snap = self.snapshot();
        let generation = &snap.generation;
        let (Some(d), None) = (
            generation.meta.directory.as_deref(),
            tier_blocker(generation),
        ) else {
            return Ok(());
        };
        let target = Target {
            store: self,
            binding,
            generation,
            dir: binding.root.join(&generation.name),
            control,
        };
        let mut ranges = Vec::new();
        for (perm, r) in movable(d) {
            let path = range_path(&target.dir, perm, r);
            if binding.tier.fits(&r.dat) && path.try_exists()? {
                ranges.push((perm, r, path));
            }
        }
        let total: u64 = ranges.iter().map(|(_, r, _)| r.dat.bytes).sum();
        let mut bytes = 0u64;
        for (i, (perm, r, path)) in ranges.iter().enumerate() {
            control.check()?;
            control.progress.report(
                bytes as f32 / total.max(1) as f32,
                &format!("transferring range {} of {}", i + 1, ranges.len()),
            );
            bytes += r.dat.bytes;
            let s = slot(path);
            let Some(mut file) = target.pin(path, &s, *perm, r)? else {
                continue;
            };
            check_metadata(path, r, || control.check())?;
            let (receipt, proof) = upload(&binding.tier, *perm, r, &mut file, control)
                .map_err(|e| control.check().err().unwrap_or(e))?;
            self.failpoint("tier-before-publish");
            target.publish(path, &s, file, receipt, &proof, moved)?;
        }
        Ok(())
    }

    /// What [`tier_current`](Self::tier_current) has transferred of the current generation
    /// and what it still can. It looks at the generation's directory and never contacts
    /// the backend.
    pub fn tier_status(&self) -> Result<TierStatus> {
        let snap = self.snapshot();
        let generation = &snap.generation;
        let mut status = TierStatus {
            generation: generation.name.clone(),
            blocker: tier_blocker(generation),
            ..Default::default()
        };
        let Some(binding) = &self.tier_binding else {
            status.blocker = Some(match self.root() {
                None => TierBlocker::Memory,
                Some(_) => TierBlocker::Unconfigured,
            });
            return Ok(status);
        };
        let (Some(d), None) = (generation.meta.directory.as_deref(), status.blocker) else {
            return Ok(status);
        };
        let dir = binding.root.join(&generation.name);
        for (perm, r) in movable(d) {
            if !range_path(&dir, perm, r).try_exists()? {
                status.tiered_ranges += 1;
                status.tiered_bytes += r.dat.bytes;
            } else if !binding.tier.fits(&r.dat) {
                status.oversized_ranges += 1;
                status.oversized_bytes += r.dat.bytes;
            } else {
                status.pending_ranges += 1;
                status.pending_bytes += r.dat.bytes;
            }
        }
        Ok(status)
    }
}

/// Why the current generation has nothing to transfer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TierBlocker {
    /// The store has no segment tier.
    Unconfigured,
    /// The store is in memory.
    Memory,
    /// The generation is not in the `partitioned` format. Its next compaction in that
    /// format makes it transferable.
    Format,
    /// The branch reads its parent's base, which the parent transfers.
    Linked,
    /// The generation holds LSM runs that a fold has yet to merge.
    Runs,
}

impl TierBlocker {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unconfigured => "unconfigured",
            Self::Memory => "memory",
            Self::Format => "format",
            Self::Linked => "linked",
            Self::Runs => "runs",
        }
    }
}

/// The transfer state of one store's current generation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TierStatus {
    pub generation: String,
    /// `None` when the generation's ranges can move.
    pub blocker: Option<TierBlocker>,
    pub tiered_ranges: u64,
    pub tiered_bytes: u64,
    pub pending_ranges: u64,
    pub pending_bytes: u64,
    /// Local ranges larger than the segment cache, which stay local.
    pub oversized_ranges: u64,
    pub oversized_bytes: u64,
}

/// What a transfer has moved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Moved {
    pub ranges: u64,
    pub bytes: u64,
}

fn tier_blocker(generation: &super::Generation) -> Option<TierBlocker> {
    let Some(d) = generation.meta.directory.as_deref() else {
        return Some(TierBlocker::Format);
    };
    if generation.linked().is_some() {
        return Some(TierBlocker::Linked);
    }
    d.layout
        .as_ref()
        .is_some_and(|l| !l.runs.is_empty())
        .then_some(TierBlocker::Runs)
}

/// The ranges that may leave the local directory. SPO always stays.
fn movable(d: &format6::Directory) -> impl Iterator<Item = (Perm, &Range)> {
    Perm::ALL
        .into_iter()
        .filter(|&p| p != Perm::Spo)
        .flat_map(move |p| d.permutations.get(p).iter().map(move |r| (p, r)))
}

fn range_path(dir: &Path, perm: Perm, r: &Range) -> PathBuf {
    dir.join(r.owner.stem(perm.name())).with_extension("dat")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{CompactOptions, PartialMode, Store, StoreOptions};
    use std::sync::{
        Barrier,
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc,
    };

    #[derive(Default)]
    struct Backend {
        enabled: AtomicBool,
        objects: Mutex<HashMap<String, Vec<u8>>>,
    }
    impl SegmentBackend for Backend {
        fn id(&self) -> Uuid {
            Uuid::from_u128(1)
        }
        fn create(&self, key: &str, _: u64, data: &mut dyn Read) -> Result<String> {
            if !self.enabled.load(SeqCst) {
                return Err(Error::Cancelled);
            }
            let mut bytes = Vec::new();
            data.read_to_end(&mut bytes)?;
            self.objects.lock().insert(key.into(), bytes);
            Ok("1".into())
        }
        fn get(&self, key: &str, _: &str) -> Result<Box<dyn Read + Send>> {
            Ok(Box::new(std::io::Cursor::new(
                self.objects.lock()[key].clone(),
            )))
        }
    }

    #[test]
    fn validation_workers_inherit_and_restore_nested_local_reads() {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        for target in [None, Some(&pool)] {
            let check = || validation_chunks(target, &[0; 32], 1, |_| LocalOnly::active());
            assert!(check().iter().all(|x| !x));
            {
                let _outer = LocalOnly::enter();
                {
                    let _inner = LocalOnly::enter();
                    assert!(check().iter().all(|x| *x));
                }
                assert!(LocalOnly::active());
            }
            assert!(check().iter().all(|x| !x));
        }
    }

    #[test]
    fn a_read_hint_neither_waits_for_a_publication_nor_downloads() {
        let slot = Slot::default();
        let mapped = |slot: &Slot| slot.with_local_file(Path::new("x"), |_| Some(()));
        assert_eq!(mapped(&slot), Some(()));
        // publication holds this lock while it removes the file and marks the range cold
        let publishing = slot.local.lock();
        assert_eq!(mapped(&slot), None);
        drop(publishing);
        // and cannot start while a hint maps the file
        let inside = slot.with_local_file(Path::new("x"), |_| Some(slot.local.is_locked()));
        assert_eq!(inside, Some(true));

        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(Backend::default());
        backend.enabled.store(true, SeqCst);
        let tier = SegmentTier::open(&dir.path().join("cache"), backend, 1 << 20).unwrap();
        tier.defer_transfers();
        let options = StoreOptions {
            segment_tier: Some(tier.clone()),
            ..Default::default()
        };
        let store = Store::open(&dir.path().join("db"), options).unwrap();
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:s> <urn:p> <urn:o> }",
            &Default::default(),
        )
        .unwrap();
        store
            .compact_with(&CompactOptions {
                format6: true,
                partial: Some(PartialMode::Off),
                ..Default::default()
            })
            .unwrap();
        let snap = store.snapshot();
        assert_ne!(store.tier_current().unwrap(), 0);
        assert!(snap.has_cold_ranges());
        let fills = tier.status().unwrap().fills;
        for perm in &snap.generation.perms {
            perm.prefetch_segments(&snap.cache, 0, (0, 1), 0b1111);
            perm.prefetch(&snap.cache, 0, 0b1111);
        }
        assert_eq!(tier.status().unwrap().fills, fills);
    }

    #[test]
    fn a_range_that_turns_cold_during_a_query_keeps_the_querys_controls() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(Backend::default());
        backend.enabled.store(true, SeqCst);
        let tier = SegmentTier::open(&dir.path().join("cache"), backend, 1 << 20).unwrap();
        tier.defer_transfers();
        let store = Store::open(
            &dir.path().join("db"),
            StoreOptions {
                segment_tier: Some(tier),
                ..Default::default()
            },
        )
        .unwrap();
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:s> <urn:p> <urn:o> }",
            &Default::default(),
        )
        .unwrap();
        let full = CompactOptions {
            format6: true,
            partial: Some(PartialMode::Off),
            ..Default::default()
        };
        store.compact_with(&full).unwrap();
        let snap = store.snapshot();
        assert!(!snap.has_cold_ranges());
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        let ended = pool.install(|| {
            whole_query(needs_own_pool(&snap), || {
                // The transfer ends after the choice of a thread and before the first read.
                assert_ne!(store.tier_current().unwrap(), 0);
                assert!(snap.has_cold_ranges());
                let _waiting = Waiter::query(|| Waiter {
                    cancel: Some(Arc::new(AtomicBool::new(true))),
                    ..Default::default()
                });
                Waiter::current().map(|waiter| waiter.check())
            })
        });
        assert!(matches!(ended, Some(Err(Error::Cancelled))), "{ended:?}");
    }

    #[test]
    fn partial_reuse_releases_slot_while_publication_and_forced_delete_wait() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(Backend::default());
        let tier = SegmentTier::open(&dir.path().join("cache"), backend.clone(), 1 << 20).unwrap();
        let main = Store::open(
            &dir.path().join("db"),
            StoreOptions {
                segment_tier: Some(tier),
                ..Default::default()
            },
        )
        .unwrap();
        crate::sparql::update::update(
            &main,
            "INSERT DATA { <urn:s> <urn:p> <urn:o> }",
            &Default::default(),
        )
        .unwrap();
        main.create_branch("dev", &Default::default()).unwrap();
        let dev = main.branch("dev").unwrap();
        let opts = CompactOptions {
            format6: true,
            partial: Some(PartialMode::Always),
            ..Default::default()
        };
        dev.compact_with(&opts).unwrap();
        backend.enabled.store(true, SeqCst);
        // Let the uploader pin its source before the compactor locks SOP.
        // Release the compactor only once deletion holds the table and
        // publication holds its read fence. No timing assumptions are needed.
        let (tx, rx) = mpsc::channel();
        let pinned = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        for (store, name, wait) in [
            (&*dev, "tier-before-publish", Some(pinned.clone())),
            (&*dev, "partial-sop-slot", Some(release.clone())),
            (&*dev, "tier-publish-fenced", None),
            (&main, "branch-delete-table-locked", None),
        ] {
            let tx = tx.clone();
            store.set_failpoint(
                name,
                Some(Arc::new(move |s| {
                    s.set_failpoint(name, None);
                    tx.send(name).unwrap();
                    if let Some(wait) = &wait {
                        wait.wait();
                    }
                })),
            );
        }
        let event = || rx.recv_timeout(std::time::Duration::from_secs(15)).unwrap();
        std::thread::scope(|scope| {
            let tiering = scope.spawn(|| dev.tier_current());
            assert_eq!(event(), "tier-before-publish");
            let compact = scope.spawn(|| dev.compact_with(&opts));
            assert_eq!(event(), "partial-sop-slot");
            pinned.wait();
            assert_eq!(event(), "tier-publish-fenced");
            let delete = scope.spawn(|| main.delete_branch("dev", true));
            assert_eq!(event(), "branch-delete-table-locked");
            release.wait();
            delete.join().unwrap().unwrap();
            let _ = tiering.join().unwrap();
            assert!(compact.join().unwrap().is_err());
        });
        assert!(main.branch("dev").is_err());
    }
}
