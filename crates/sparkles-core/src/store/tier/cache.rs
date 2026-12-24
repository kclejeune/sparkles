//! The cache stays exclusively locked until the last store,
//! snapshot or in-flight fill releases this backend.
use super::*;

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
}

#[derive(Default)]
struct Cache {
    keys: HashMap<String, Weak<Mutex<()>>>,
    reserved: u64,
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
        Ok(Arc::new(Self {
            backend,
            id,
            root,
            _lock: lock,
            #[cfg(windows)]
            _legacy_lock: legacy_lock,
            capacity,
            cache: Mutex::default(),
        }))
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

    pub(super) fn with_file<T>(
        &self,
        receipt: &Receipt,
        no_wait: bool,
        use_file: impl FnOnce(&Path) -> Result<T>,
    ) -> Result<T> {
        let dat = &receipt.dat;
        if dat.bytes > self.capacity {
            return Err(Error::invalid("segment cache capacity exceeded"));
        }
        let name = format!("{}-{}.dat", dat.sha256, dat.bytes);
        let path = self.root.join(&name);
        let gate = {
            let mut cache = self.cache.lock();
            if cache.keys.len() >= cache.keys.capacity() {
                cache.keys.retain(|_, v| v.strong_count() != 0);
            }
            let weak = cache.keys.entry(name).or_default();
            weak.upgrade().unwrap_or_else(|| {
                let lock = Arc::new(Mutex::new(()));
                *weak = Arc::downgrade(&lock);
                lock
            })
        };
        // A backend can probe writer admission from inside get(). Its
        // no-wait pins must never queue behind the very fill it is serving.
        let _fill = if no_wait {
            gate.try_lock().ok_or(Error::WriterBusy)?
        } else if LocalOnly::active() {
            gate.try_lock().ok_or_else(|| {
                Error::invalid("cold range fill in progress during local-only operation")
            })?
        } else {
            gate.lock()
        };
        match path.symlink_metadata() {
            Ok(md) => {
                if !md.is_file() {
                    return Err(bad("non-file segment cache entry"));
                }
                if md.len() == dat.bytes && Descriptor::read(&path, || Ok(()))? == *dat {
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
        {
            let mut cache = self.cache.lock();
            allow_remote()?;
            self.make_room(&cache, dat.bytes)?;
            cache.reserved += dat.bytes;
        }
        let result: Result<tempfile::NamedTempFile> = (|| {
            let mut tmp = tempfile::Builder::new()
                .prefix(".tier-")
                .suffix(".tmp")
                .tempfile_in(&self.root)?;
            let _call = BackendCall::enter();
            let mut remote = self.backend.get(&object(dat), &receipt.version)?;
            transfer(&mut remote, &mut tmp, dat)?;
            tmp.as_file().sync_all()?;
            Ok(tmp)
        })();
        {
            let mut cache = self.cache.lock();
            cache.reserved -= dat.bytes;
            let tmp: tempfile::NamedTempFile = result?;
            tmp.persist_noclobber(&path).map_err(|e| e.error)?;
            super::super::sync_dir(&self.root)?;
        }
        use_file(&path)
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
        use sha2::{Digest, Sha256};
        let dat = Descriptor {
            bytes: DATA.len() as u64,
            sha256: format6::key_hex(&Sha256::digest(DATA)),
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
            version: "pinned".to_string(),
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
