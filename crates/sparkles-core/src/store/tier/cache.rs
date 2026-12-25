//! The cache stays exclusively locked until the last store,
//! snapshot or in-flight fill releases this backend.
use super::{
    flight::{Checked, Flight, Outcome, POLL, TIERS, Waiter},
    *,
};
use parking_lot::Condvar;
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    format: u32,
    #[serde(deserialize_with = "format6::uuid")]
    backend: Uuid,
}

pub struct SegmentTier {
    pub(super) backend: Arc<dyn SegmentBackend>,
    pub(super) id: Uuid,
    root: PathBuf,
    _lock: File,
    #[cfg(windows)]
    _legacy_lock: File,
    capacity: u64,
    cache: Mutex<Cache>,
    /// Downloads in progress, at most [`MAX_FILLS`].
    active: Mutex<usize>,
    freed: Condvar,
    deferred: AtomicBool,
    fills: AtomicU64,
    cancelled: AtomicU64,
    failed: AtomicU64,
    #[cfg(any(test, feature = "failpoints"))]
    hooks: Mutex<HashMap<&'static str, CacheHook>>,
}

#[cfg(any(test, feature = "failpoints"))]
type CacheHook = Arc<dyn Fn() + Send + Sync>;

/// A cache file that a reader uses or waits for. The gate serializes local verification,
/// and the download it names runs without the gate.
#[derive(Default)]
struct Entry(Mutex<Option<Arc<Flight>>>);

#[derive(Default)]
struct Cache {
    keys: HashMap<String, Weak<Entry>>,
    reserved: u64,
}

/// What a segment cache holds, and what its downloads came to since it was opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheStatus {
    pub backend: Uuid,
    pub capacity_bytes: u64,
    pub used_bytes: u64,
    /// The bytes of the downloads in progress.
    pub reserved_bytes: u64,
    pub files: u64,
    /// Downloads begun.
    pub fills: u64,
    /// Downloads that stopped because every reader had left.
    pub cancelled: u64,
    pub failed: u64,
}

/// Downloads at a time, each of which has a thread of its own. A reader waits for its turn
/// before it starts one. A read from inside a backend call uses only what the cache holds.
const MAX_FILLS: usize = 16;

/// The turn of one download.
struct Turn(Arc<SegmentTier>);

impl Drop for Turn {
    fn drop(&mut self) {
        *self.0.active.lock() -= 1;
        self.0.freed.notify_one();
    }
}

/// Room held for one download.
struct Reservation {
    tier: Arc<SegmentTier>,
    bytes: u64,
}

impl Reservation {
    /// Give the room to the finished file under one lock, so that no other download can
    /// take it in between.
    fn persist(mut self, file: tempfile::NamedTempFile, path: &Path) -> Result<()> {
        let bytes = std::mem::take(&mut self.bytes);
        let mut cache = self.tier.cache.lock();
        cache.reserved -= bytes;
        file.persist_noclobber(path).map_err(|e| e.error)?;
        super::super::sync_dir(&self.tier.root)
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if self.bytes != 0 {
            self.tier.cache.lock().reserved -= self.bytes;
        }
    }
}

impl Drop for SegmentTier {
    fn drop(&mut self) {
        TIERS.fetch_sub(1, Ordering::Relaxed);
    }
}

impl std::fmt::Debug for SegmentTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SegmentTier")
            .field("id", &self.id)
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

fn entry(name: &str) -> bool {
    name.strip_suffix(".dat")
        .and_then(|s| s.split_once('-'))
        .is_some_and(|(sha, n)| {
            sha.len() == 64
                && sha.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
                && n.parse::<u64>().is_ok()
        })
}

impl SegmentTier {
    /// Open a private cache root. Unknown markers and foreign namespaces are
    /// rejected before any attempt to clean interrupted downloads.
    pub fn open(root: &Path, backend: Arc<dyn SegmentBackend>, capacity: u64) -> Result<Arc<Self>> {
        let id = backend.id();
        if id.is_nil() || capacity == 0 {
            return Err(Error::invalid("invalid segment cache configuration"));
        }
        fs::create_dir_all(root)?;
        let root = root.canonicalize()?;
        #[cfg(not(windows))]
        let lock = {
            let lock = File::open(&root)?;
            lock.try_lock().map_err(|e| Error::Io(e.into()))?;
            lock
        };
        // Older Windows openers request FILE_ADD_FILE but share only reads.
        // Keep the same access for the cache lifetime to exclude them in
        // either opening order. Share writes so child renames can proceed.
        #[cfg(windows)]
        let legacy_lock = {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_ADD_FILE, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE,
            };
            File::options()
                .access_mode(FILE_ADD_FILE)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(&root)?
        };
        let marker = root.join("cache.json");
        let fresh = fs::read_dir(&root)?.next().is_none();
        if fresh {
            let bytes = serde_json::to_vec(&Marker {
                format: formats::SEGMENT_CACHE.writes,
                backend: id,
            })
            .unwrap();
            install(&marker, &bytes)?;
            if let Some(parent) = root.parent() {
                super::super::sync_dir(parent)?;
            }
        }
        // Current Windows openers can share the directory handle. Only the
        // exclusive marker owner may clean up or fill the cache. Concurrent
        // initializers cannot replace the marker (install uses persist_noclobber).
        #[cfg(windows)]
        let (lock, bytes) = {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
            open_record(
                &marker,
                File::options()
                    .read(true)
                    .share_mode(0)
                    .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT),
            )?
        };
        if !fresh || cfg!(windows) {
            #[cfg(not(windows))]
            let bytes = record(&marker)?;
            let m: Marker = decode(&formats::SEGMENT_CACHE, &bytes)?;
            if m.backend != id {
                return Err(bad("segment cache backend mismatch"));
            }
        }
        for file in fs::read_dir(&root)? {
            let file = file?;
            let name = file.file_name();
            let n = name.to_string_lossy();
            if n.starts_with(".tier-") && n.ends_with(".tmp") && file.file_type()?.is_file() {
                fs::remove_file(file.path())?;
            }
        }
        TIERS.fetch_add(1, Ordering::Relaxed);
        Ok(Arc::new(Self {
            backend,
            id,
            root,
            _lock: lock,
            #[cfg(windows)]
            _legacy_lock: legacy_lock,
            capacity,
            cache: Mutex::default(),
            active: Mutex::new(0),
            freed: Condvar::new(),
            deferred: AtomicBool::new(false),
            fills: AtomicU64::new(0),
            cancelled: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            #[cfg(any(test, feature = "failpoints"))]
            hooks: Mutex::default(),
        }))
    }

    /// Run `hook` whenever a download reaches the point `name`.
    #[cfg(any(test, feature = "failpoints"))]
    #[doc(hidden)]
    pub fn set_failpoint(&self, name: &'static str, hook: Arc<dyn Fn() + Send + Sync>) {
        self.hooks.lock().insert(name, hook);
    }

    #[cfg(any(test, feature = "failpoints"))]
    fn failpoint(&self, name: &'static str) {
        let hook = self.hooks.lock().get(name).cloned();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Whether the cache can hold the data of a range. A larger one stays local.
    pub(super) fn fits(&self, dat: &Descriptor) -> bool {
        dat.bytes <= self.capacity
    }

    /// Leave transfers to a scheduler that calls
    /// [`Store::tier_current_with`](crate::store::Store::tier_current_with). A compaction
    /// then returns without transferring what it wrote.
    pub fn defer_transfers(&self) {
        self.deferred.store(true, Ordering::Relaxed);
    }

    pub(super) fn deferred(&self) -> bool {
        self.deferred.load(Ordering::Relaxed)
    }

    /// The cache's use. It reads the cache directory and never contacts the backend.
    pub fn status(&self) -> Result<CacheStatus> {
        let (mut files, mut used_bytes) = (0, 0u64);
        for f in fs::read_dir(&self.root)? {
            let f = f?;
            if !entry(&f.file_name().to_string_lossy()) {
                continue;
            }
            // an eviction can remove a file between the listing and here
            if let Ok(md) = f.path().symlink_metadata() {
                files += 1;
                used_bytes = used_bytes.saturating_add(md.len());
            }
        }
        Ok(CacheStatus {
            backend: self.id,
            capacity_bytes: self.capacity,
            used_bytes,
            reserved_bytes: self.cache.lock().reserved,
            files,
            fills: self.fills.load(Ordering::Relaxed),
            cancelled: self.cancelled.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
        })
    }

    /// Remove idle cache names. A live mmap continues to own the old inode.
    pub fn evict(&self) -> Result<()> {
        let cache = self.cache.lock();
        self.make_room(&cache, self.capacity)?;
        super::super::sync_dir(&self.root)
    }

    fn make_room(&self, cache: &Cache, bytes: u64) -> Result<()> {
        let mut used = cache
            .reserved
            .checked_add(bytes)
            .ok_or_else(|| bad("segment cache size"))?;
        if used > self.capacity {
            return Err(Error::invalid("segment cache capacity exceeded"));
        }
        let mut candidates = Vec::new();
        for f in fs::read_dir(&self.root)? {
            let f = f?;
            let name = f.file_name().to_string_lossy().into_owned();
            if !entry(&name) {
                continue;
            }
            let md = f.path().symlink_metadata()?;
            if !md.is_file() {
                return Err(bad("non-file segment cache entry"));
            }
            used = used
                .checked_add(md.len())
                .ok_or_else(|| bad("segment cache size"))?;
            if cache.keys.get(&name).is_none_or(|k| k.strong_count() == 0) {
                candidates.push((md.modified().ok(), md.len(), f.path()));
            }
        }
        candidates.sort_unstable();
        for (_, len, path) in candidates {
            if used <= self.capacity {
                break;
            }
            unlink_mapped(&path)?;
            used -= len;
        }
        if used > self.capacity {
            return Err(Error::invalid("segment cache busy"));
        }
        Ok(())
    }

    /// Run `use_file` on a verified copy, downloading it first when the cache lacks it.
    /// Readers of the same file share one download, and each stops waiting when its own
    /// [`Waiter`] ends.
    pub(super) fn with_file<T>(
        self: &Arc<Self>,
        receipt: &Receipt,
        no_wait: bool,
        use_file: impl FnOnce(&Path) -> Result<T>,
    ) -> Result<T> {
        let dat = &receipt.dat;
        if !self.fits(dat) {
            return Err(Error::invalid(format!(
                "segment cache capacity exceeded: a cold range of {} bytes needs a larger cache than {} bytes",
                dat.bytes, self.capacity
            )));
        }
        let name = format!("{}-{}.dat", dat.sha256, dat.bytes);
        let path = self.root.join(&name);
        // The strong entry keeps the file from eviction until `use_file` returns.
        let entry = {
            let mut cache = self.cache.lock();
            if cache.keys.len() >= cache.keys.capacity() {
                cache.keys.retain(|_, v| v.strong_count() != 0);
            }
            let weak = cache.keys.entry(name).or_default();
            weak.upgrade().unwrap_or_else(|| {
                let new = Arc::new(Entry::default());
                *weak = Arc::downgrade(&new);
                new
            })
        };
        let busy = || Error::invalid("cold range fill in progress during local-only operation");
        let reentered = || Error::invalid("segment cache busy during a backend call");
        let waiter = Waiter::current();
        let mut turn = None;
        loop {
            // A backend can probe writer admission from inside get(). Its
            // no-wait pins must never queue behind the very fill it is serving.
            let mut gate = if no_wait {
                entry.0.try_lock().ok_or(Error::WriterBusy)?
            } else if LocalOnly::active() {
                entry.0.try_lock().ok_or_else(busy)?
            } else {
                entry.0.lock()
            };
            if let Some(flight) = gate.clone()
                && !flight.ended()
            {
                if no_wait {
                    return Err(Error::WriterBusy);
                }
                if LocalOnly::active() {
                    return Err(busy());
                }
                // This read may serve that very download, or one that waits for this read.
                if IN_BACKEND.get() {
                    return Err(reentered());
                }
                drop(gate);
                turn = None;
                if let Some(seat) = flight.join() {
                    seat.wait(waiter.as_deref())?;
                    return use_file(&path);
                }
                flight.settle(waiter.as_deref())?;
                continue;
            }
            *gate = None;
            match path.symlink_metadata() {
                Ok(md) => {
                    if !md.is_file() {
                        return Err(bad("non-file segment cache entry"));
                    }
                    if md.len() == dat.bytes && Descriptor::read(&path, || Ok(()))? == *dat {
                        drop(turn.take());
                        return use_file(&path);
                    }
                    unlink_mapped(&path)?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
            // The outer fill may be for another permutation with a different gate.
            if no_wait && IN_BACKEND.get() {
                return Err(Error::WriterBusy);
            }
            if let Some(w) = &waiter {
                w.check()?;
            }
            allow_remote()?;
            // The backend may need the resources of the outer call to serve another one.
            if IN_BACKEND.get() {
                return Err(reentered());
            }
            let Some(turn) = turn.take().or_else(|| self.try_turn()) else {
                drop(gate);
                if no_wait {
                    return Err(Error::WriterBusy);
                }
                turn = self.wait_turn(&entry, waiter.as_deref())?;
                continue;
            };
            let (flight, seat) = Flight::start();
            self.fill(receipt, path.clone(), entry.clone(), flight.clone(), turn)?;
            *gate = Some(flight);
            drop(gate);
            seat.wait(waiter.as_deref())?;
            return use_file(&path);
        }
    }

    /// Take a turn if one is free.
    fn try_turn(self: &Arc<Self>) -> Option<Turn> {
        let mut active = self.active.lock();
        (*active < MAX_FILLS).then(|| {
            *active += 1;
            Turn(self.clone())
        })
    }

    /// Wait for a turn under the reader's own controls, or return without one when another
    /// reader has started the download of `entry`.
    fn wait_turn(self: &Arc<Self>, entry: &Entry, waiter: Option<&Waiter>) -> Result<Option<Turn>> {
        loop {
            if let Some(w) = waiter {
                w.check()?;
            }
            if entry.0.try_lock().is_some_and(|flight| flight.is_some()) {
                return Ok(None);
            }
            if let Some(turn) = self.try_turn() {
                return Ok(Some(turn));
            }
            let mut active = self.active.lock();
            if *active >= MAX_FILLS {
                self.freed.wait_for(&mut active, POLL);
            }
        }
    }

    /// Reserve room for the file and download it on a thread of its own.
    fn fill(
        self: &Arc<Self>,
        receipt: &Receipt,
        path: PathBuf,
        entry: Arc<Entry>,
        flight: Arc<Flight>,
        turn: Turn,
    ) -> Result<()> {
        let dat = receipt.dat.clone();
        let version = receipt.version.clone();
        {
            let mut cache = self.cache.lock();
            self.make_room(&cache, dat.bytes)?;
            cache.reserved += dat.bytes;
        }
        let room = Reservation {
            tier: self.clone(),
            bytes: dat.bytes,
        };
        self.fills.fetch_add(1, Ordering::Relaxed);
        std::thread::Builder::new()
            .name("sparkles-segment-fill".into())
            .spawn(move || {
                crate::threads::started();
                let tier = room.tier.clone();
                let result = catch_unwind(AssertUnwindSafe(|| {
                    tier.download(&dat, &version, &path, room, &flight)
                }));
                let outcome = match result {
                    Ok(Ok(())) => Outcome::Done,
                    _ if flight.cancelled() => Outcome::Cancelled,
                    Ok(Err(e)) => {
                        let message = e.to_string();
                        Outcome::Failed(Some(e), message)
                    }
                    Err(payload) => Outcome::Panicked(Some(payload)),
                };
                match &outcome {
                    Outcome::Done => (),
                    Outcome::Cancelled => {
                        tier.cancelled.fetch_add(1, Ordering::Relaxed);
                    }
                    _ => {
                        tier.failed.fetch_add(1, Ordering::Relaxed);
                    }
                }
                // A reader that sees the outcome may evict the file, or drop the cache
                // and open its directory again.
                drop((entry, tier, turn));
                flight.finish(outcome);
            })?;
        Ok(())
    }

    fn download(
        &self,
        dat: &Descriptor,
        version: &str,
        path: &Path,
        room: Reservation,
        flight: &Flight,
    ) -> Result<()> {
        let mut tmp = tempfile::Builder::new()
            .prefix(".tier-")
            .suffix(".tmp")
            .tempfile_in(&self.root)?;
        {
            let _call = BackendCall::enter();
            let cancel = Cancellation::from_flags([flight.cancel_flag().clone()]);
            let remote = self
                .backend
                .get_cancellable(&object(dat), version, &cancel)?;
            let mut remote = Checked(remote, || flight.cancelled());
            transfer(&mut remote, &mut tmp, dat)?;
        }
        tmp.as_file().sync_all()?;
        #[cfg(any(test, feature = "failpoints"))]
        self.failpoint("tier-cache-staged");
        if flight.cancelled() {
            return Err(Error::Cancelled);
        }
        room.persist(tmp, path)?;
        #[cfg(any(test, feature = "failpoints"))]
        self.failpoint("tier-cache-installed");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering::SeqCst},
    };

    struct Mock(Uuid, AtomicUsize);

    const DATA: &[u8] = b"verified complete range bytes";
    impl SegmentBackend for Mock {
        fn id(&self) -> Uuid {
            self.0
        }
        fn create(&self, _: &str, _: u64, _: &mut dyn Read) -> Result<String> {
            unreachable!()
        }
        fn get(&self, _: &str, version: &str) -> Result<Box<dyn Read + Send>> {
            assert_eq!(version, "pinned");
            self.1.fetch_add(1, SeqCst);
            Ok(Box::new(DATA))
        }
    }

    fn receipt(id: Uuid) -> Receipt {
        receipt_of(id, DATA, "pinned")
    }

    fn receipt_of(id: Uuid, data: &[u8], version: &str) -> Receipt {
        use sha2::{Digest, Sha256};
        let dat = Descriptor {
            bytes: data.len() as u64,
            sha256: format6::key_hex(&Sha256::digest(data)),
        };
        Receipt {
            format: 1,
            backend: id,
            owner: Origin {
                dataset: Uuid::new_v4(),
                generation: 1,
                build: Uuid::new_v4(),
                slot: 0,
            },
            permutation: "sop".to_string(),
            dat: dat.clone(),
            meta: dat.clone(),
            seg: dat,
            version: version.to_string(),
        }
    }

    /// Serves the version's own name as its bytes, or `DATA` for the usual version, once
    /// `open` is set, and stops when the download is cancelled.
    struct Held {
        id: Uuid,
        open: Arc<AtomicBool>,
        gets: AtomicUsize,
    }

    struct HeldBody {
        open: Arc<AtomicBool>,
        cancel: Cancellation,
        data: std::io::Cursor<Vec<u8>>,
    }

    impl Read for HeldBody {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            while !self.open.load(SeqCst) {
                if self.cancel.check().is_err() {
                    return Err(std::io::Error::other("interrupted"));
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            self.data.read(buf)
        }
    }

    impl SegmentBackend for Held {
        fn id(&self) -> Uuid {
            self.id
        }
        fn create(&self, _: &str, _: u64, _: &mut dyn Read) -> Result<String> {
            unreachable!()
        }
        fn get(&self, _: &str, _: &str) -> Result<Box<dyn Read + Send>> {
            unreachable!("a cache fill passes its cancellation flag")
        }
        fn get_cancellable(
            &self,
            _: &str,
            version: &str,
            cancel: &Cancellation,
        ) -> Result<Box<dyn Read + Send>> {
            self.gets.fetch_add(1, SeqCst);
            let data = match version {
                "pinned" => DATA,
                other => other.as_bytes(),
            };
            Ok(Box::new(HeldBody {
                open: self.open.clone(),
                cancel: cancel.clone(),
                data: std::io::Cursor::new(data.to_vec()),
            }))
        }
    }

    fn held() -> Arc<Held> {
        Arc::new(Held {
            id: Uuid::new_v4(),
            open: Arc::default(),
            gets: AtomicUsize::new(0),
        })
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while !done() {
            assert!(std::time::Instant::now() < end, "timed out: {what}");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// The readers waiting for the one download in progress.
    fn waiting(cache: &SegmentTier) -> usize {
        let entry = cache.cache.lock().keys.values().find_map(Weak::upgrade);
        entry.map_or(0, |e| e.0.lock().as_ref().map_or(0, |f| f.waiters()))
    }

    fn staged(root: &Path) -> usize {
        fs::read_dir(root)
            .unwrap()
            .filter(|f| {
                let name = f.as_ref().unwrap().file_name();
                name.to_string_lossy().ends_with(".tmp")
            })
            .count()
    }

    fn read_as(cache: &Arc<SegmentTier>, proof: &Receipt, waiter: Waiter) -> Result<Vec<u8>> {
        let _waiting = Waiting::enter(Some(Arc::new(waiter)));
        cache.with_file(proof, false, |p| Ok(fs::read(p)?))
    }

    #[test]
    fn a_reader_leaves_a_shared_fill_without_ending_it() {
        let root = tempfile::tempdir().unwrap();
        let backend = held();
        let cache = SegmentTier::open(root.path(), backend.clone(), 128).unwrap();
        let proof = receipt(backend.id);
        let leave = Arc::new(AtomicBool::new(false));
        std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                read_as(
                    &cache,
                    &proof,
                    Waiter {
                        cancel: Some(leave.clone()),
                        ..Default::default()
                    },
                )
            });
            until("the first reader", || waiting(&cache) == 1);
            let second = scope.spawn(|| read_as(&cache, &proof, Waiter::default()));
            until("the second reader", || waiting(&cache) == 2);
            leave.store(true, SeqCst);
            assert!(matches!(first.join().unwrap(), Err(Error::Cancelled)));
            assert_eq!(waiting(&cache), 1);
            backend.open.store(true, SeqCst);
            assert_eq!(second.join().unwrap().unwrap(), DATA);
        });
        let status = cache.status().unwrap();
        assert_eq!((status.fills, status.cancelled, status.failed), (1, 0, 0));
        assert_eq!((status.files, status.reserved_bytes), (1, 0));
        assert_eq!(status.used_bytes, DATA.len() as u64);
    }

    #[test]
    fn the_last_reader_cancels_the_fill_and_a_later_one_starts_again() {
        let root = tempfile::tempdir().unwrap();
        let backend = held();
        // room for one copy, so a leaked reservation refuses the second download
        let cache = SegmentTier::open(root.path(), backend.clone(), DATA.len() as u64).unwrap();
        let proof = receipt(backend.id);
        let leave = Arc::new(AtomicBool::new(false));
        std::thread::scope(|scope| {
            let by_flag = scope.spawn(|| {
                read_as(
                    &cache,
                    &proof,
                    Waiter {
                        cancel: Some(leave.clone()),
                        ..Default::default()
                    },
                )
            });
            until("the first reader", || waiting(&cache) == 1);
            let by_deadline = scope.spawn(|| {
                read_as(
                    &cache,
                    &proof,
                    Waiter {
                        deadline: Some(
                            std::time::Instant::now() + std::time::Duration::from_millis(50),
                        ),
                        ..Default::default()
                    },
                )
            });
            assert!(matches!(by_deadline.join().unwrap(), Err(Error::Timeout)));
            assert_eq!(cache.status().unwrap().cancelled, 0);
            leave.store(true, SeqCst);
            assert!(matches!(by_flag.join().unwrap(), Err(Error::Cancelled)));
        });
        until("the cancelled download", || {
            cache.status().unwrap().cancelled == 1
        });
        until("its reservation", || {
            cache.status().unwrap().reserved_bytes == 0
        });
        assert_eq!(staged(root.path()), 0);
        assert_eq!(cache.status().unwrap().files, 0);
        backend.open.store(true, SeqCst);
        assert_eq!(read_as(&cache, &proof, Waiter::default()).unwrap(), DATA);
        assert_eq!(backend.gets.load(SeqCst), 2);
        assert_eq!(cache.status().unwrap().failed, 0);
    }

    #[test]
    fn downloads_past_the_limit_wait_without_a_thread() {
        let root = tempfile::tempdir().unwrap();
        let backend = held();
        let cache = SegmentTier::open(root.path(), backend.clone(), 1 << 20).unwrap();
        let proofs: Vec<_> = (0..MAX_FILLS + 2)
            .map(|i| {
                let version = format!("version {i}");
                receipt_of(backend.id, version.as_bytes(), &version)
            })
            .collect();
        let read = |i: usize, waiter| read_as(&cache, &proofs[i], waiter);
        std::thread::scope(|scope| {
            let running: Vec<_> = (0..MAX_FILLS)
                .map(|i| scope.spawn(move || read(i, Waiter::default())))
                .collect();
            until("every turn", || backend.gets.load(SeqCst) == MAX_FILLS);
            // One more reader waits for a turn, and its own deadline ends the wait.
            let soon = std::time::Instant::now() + std::time::Duration::from_millis(50);
            let late = read(
                MAX_FILLS,
                Waiter {
                    deadline: Some(soon),
                    ..Default::default()
                },
            );
            assert!(matches!(late, Err(Error::Timeout)), "{late:?}");
            let leave = Arc::new(AtomicBool::new(false));
            let leaving = {
                let cancel = Some(leave.clone());
                scope.spawn(move || {
                    read(
                        MAX_FILLS,
                        Waiter {
                            cancel,
                            ..Default::default()
                        },
                    )
                })
            };
            leave.store(true, SeqCst);
            assert!(matches!(leaving.join().unwrap(), Err(Error::Cancelled)));
            let no_wait = cache.with_file(&proofs[MAX_FILLS], true, |_| Ok(()));
            assert!(matches!(no_wait, Err(Error::WriterBusy)));
            assert_eq!(*cache.active.lock(), MAX_FILLS);
            assert_eq!(cache.status().unwrap().fills, MAX_FILLS as u64);
            // A read that a backend call makes neither waits for that call nor adds a thread.
            {
                let _call = BackendCall::enter();
                let nested = read(MAX_FILLS, Waiter::default());
                assert!(
                    matches!(&nested, Err(e) if e.to_string().contains("busy")),
                    "{nested:?}"
                );
            }
            assert_eq!(*cache.active.lock(), MAX_FILLS);
            assert_eq!(cache.status().unwrap().fills, MAX_FILLS as u64);
            // Two readers of one more file share its download once a turn is free.
            let last: Vec<_> = (0..2)
                .map(|_| scope.spawn(move || read(MAX_FILLS + 1, Waiter::default())))
                .collect();
            backend.open.store(true, SeqCst);
            for (i, reader) in running.into_iter().enumerate() {
                let version = format!("version {i}");
                assert_eq!(reader.join().unwrap().unwrap(), version.as_bytes());
            }
            for reader in last {
                let version = format!("version {}", MAX_FILLS + 1);
                assert_eq!(reader.join().unwrap().unwrap(), version.as_bytes());
            }
        });
        assert_eq!(*cache.active.lock(), 0);
        assert_eq!(backend.gets.load(SeqCst), MAX_FILLS + 1);
    }

    /// Reads the given range through the cache while it serves its first download, in place
    /// and on a Rayon worker.
    struct Reentrant {
        id: Uuid,
        read: Mutex<Option<(Weak<SegmentTier>, Arc<Receipt>)>>,
        nested: Mutex<Vec<Result<Vec<u8>>>>,
    }

    impl SegmentBackend for Reentrant {
        fn id(&self) -> Uuid {
            self.id
        }
        fn create(&self, _: &str, _: u64, _: &mut dyn Read) -> Result<String> {
            unreachable!()
        }
        fn get(&self, _: &str, _: &str) -> Result<Box<dyn Read + Send>> {
            if let Some((cache, proof)) = self.read.lock().take() {
                let cache = cache.upgrade().unwrap();
                let read = || {
                    // ends the test if the read waits for a download
                    let soon = std::time::Instant::now() + std::time::Duration::from_secs(5);
                    let deadline = Some(soon);
                    let waiter = Waiter {
                        deadline,
                        ..Default::default()
                    };
                    read_as(&cache, &proof, waiter)
                };
                let pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(1)
                    .build()
                    .unwrap();
                let mut nested = vec![read()];
                nested.extend(validation_chunks(Some(&pool), &[0], 1, |_| read()));
                *self.nested.lock() = nested;
            }
            Ok(Box::new(DATA))
        }
    }

    #[test]
    fn a_backend_reads_no_uncached_range_during_a_call() {
        let id = Uuid::new_v4();
        let proof = Arc::new(receipt(id));
        // the range being downloaded, and another one while turns and room are free
        let other = Arc::new(receipt_of(id, b"another range", "pinned"));
        for inner in [proof.clone(), other] {
            let root = tempfile::tempdir().unwrap();
            let backend = Arc::new(Reentrant {
                id,
                read: Mutex::default(),
                nested: Mutex::default(),
            });
            let cache = SegmentTier::open(root.path(), backend.clone(), 1 << 20).unwrap();
            *backend.read.lock() = Some((Arc::downgrade(&cache), inner));
            assert_eq!(read_as(&cache, &proof, Waiter::default()).unwrap(), DATA);
            let nested = std::mem::take(&mut *backend.nested.lock());
            assert_eq!(nested.len(), 2);
            for result in nested {
                assert!(
                    matches!(&result, Err(e) if e.to_string().contains("busy during a backend call")),
                    "{result:?}"
                );
            }
            let status = cache.status().unwrap();
            assert_eq!((status.fills, status.cancelled, status.failed), (1, 0, 0));
            assert_eq!(*cache.active.lock(), 0);
        }
    }

    #[test]
    fn single_fill_and_live_mapping_survives_unlink_and_refill() {
        let root = tempfile::tempdir().unwrap();
        let backend = Arc::new(Mock(Uuid::new_v4(), AtomicUsize::new(0)));
        let cache = SegmentTier::open(root.path(), backend.clone(), 128).unwrap();
        let proof = receipt(backend.id());
        let start = Barrier::new(5);
        let mapped = Barrier::new(5);
        let evicted = Barrier::new(5);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    start.wait();
                    let map = cache
                        .with_file(&proof, false, |p| {
                            format6::mappings::acquire(p, &proof.dat, false)
                        })
                        .unwrap();
                    mapped.wait();
                    evicted.wait();
                    assert_eq!(&map[..], DATA);
                });
            }
            start.wait();
            mapped.wait();
            let calls = backend.1.load(SeqCst);
            let result = cache.evict();
            let entries = fs::read_dir(root.path()).unwrap().count();
            let refill = cache.with_file(&proof, false, |p| Ok(fs::read(p)?));
            evicted.wait();
            result.unwrap();
            assert_eq!(calls, 1);
            assert_eq!(entries, 1);
            assert_eq!(refill.unwrap(), DATA);
            assert_eq!(backend.1.load(SeqCst), 2);
        });
    }

    #[cfg(windows)]
    #[test]
    fn legacy_directory_lock_excludes_marker_owner_in_both_orders() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ADD_FILE, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ,
        };

        let root = tempfile::tempdir().unwrap();
        let backend = Arc::new(Mock(Uuid::new_v4(), AtomicUsize::new(0)));
        let open = || SegmentTier::open(root.path(), backend.clone(), 128);
        let legacy = || {
            File::options()
                .access_mode(FILE_ADD_FILE)
                .share_mode(FILE_SHARE_READ)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(root.path())
        };
        drop(open().unwrap());
        let owner = legacy().unwrap();
        let download = root.path().join(".tier-active.tmp");
        fs::write(&download, b"in flight").unwrap();
        assert!(open().is_err());
        assert_eq!(fs::read(&download).unwrap(), b"in flight");
        drop(owner);

        let owner = open().unwrap();
        assert!(!download.exists());
        assert!(legacy().is_err());
        drop(owner);
        drop(legacy().unwrap());
    }

    #[test]
    fn restart_rechecks_existing_bytes_and_rejects_foreign_roots_before_cleanup() {
        let root = tempfile::tempdir().unwrap();
        let backend = Arc::new(Mock(Uuid::new_v4(), AtomicUsize::new(0)));
        let proof = receipt(backend.id());
        let orphan = root.path().join(".tier-a.tmp");
        fs::write(&orphan, b"incomplete").unwrap();
        let open = |cap| SegmentTier::open(root.path(), backend.clone(), cap);
        assert!(open(128).is_err());
        assert!(orphan.exists());
        fs::remove_file(&orphan).unwrap();
        assert!(
            open(1)
                .unwrap()
                .with_file(&proof, false, |_| Ok(()))
                .is_err()
        );
        assert_eq!(backend.1.load(SeqCst), 0);
        fs::write(&orphan, b"partial").unwrap();
        assert!(
            SegmentTier::open(
                root.path(),
                Arc::new(Mock(Uuid::new_v4(), AtomicUsize::new(0))),
                128
            )
            .is_err()
        );
        assert!(orphan.exists());
        let name = format!("{}-{}.dat", proof.dat.sha256, proof.dat.bytes);
        fs::write(root.path().join(name), vec![0; DATA.len()]).unwrap();
        let cache = open(128).unwrap();
        assert!(!orphan.exists());
        fs::write(&orphan, b"in flight").unwrap();
        assert!(open(128).is_err(), "a live cache owns its directory");
        assert_eq!(fs::read(&orphan).unwrap(), b"in flight");
        {
            let _local = LocalOnly::enter();
            assert!(cache.with_file(&proof, false, |_| Ok(())).is_err());
            assert_eq!(backend.1.load(SeqCst), 0);
        }
        assert_eq!(
            cache
                .with_file(&proof, false, |p| Ok(fs::read(p)?))
                .unwrap(),
            DATA
        );
        let _local = LocalOnly::enter();
        assert_eq!(
            cache
                .with_file(&proof, false, |p| Ok(fs::read(p)?))
                .unwrap(),
            DATA
        );
        assert_eq!(backend.1.load(SeqCst), 1);
        drop(cache);
        let _reopened = open(128).unwrap();
        assert!(!orphan.exists());
    }
}
