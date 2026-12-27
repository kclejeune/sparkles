//! Shared leases for immutable `partitioned` members. A basename includes kind,
//! physical build UUID, local slot and suffix. A lease has no open descriptor.
//! Only permutation data have a warm cache. The infallible fence and vocabulary
//! APIs pin their local directories and tables for the lifetime of the reader.
use super::{File, Result, bad};
use memmap2::Mmap;
use parking_lot::Mutex;
use std::{
    collections::{HashMap, VecDeque},
    fs,
    path::Path,
    sync::{Arc, LazyLock, Weak},
};

static POOL: LazyLock<Mutex<Pool>> = LazyLock::new(|| Mutex::new(Pool::host()));

struct Entry {
    map: Weak<Mmap>,
    descriptor: File,
    inode: Identity,
}
#[derive(PartialEq, Eq)]
struct Identity(u64, u64);
fn identity(md: &fs::Metadata) -> Identity {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Identity(md.dev(), md.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = md;
        Identity(0, 0)
    }
}

struct Pool {
    entries: HashMap<String, Entry>,
    warm: VecDeque<Arc<Mmap>>,
    count: usize,
    descriptors: u64,
    bytes: u64,
    used: u64,
    heap: u64,
    reserved: u64,
}
fn limit(name: &str) -> Option<u64> {
    fs::read_to_string("/proc/self/limits")
        .ok()?
        .lines()
        .find_map(|s| {
            s.strip_prefix(name)?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
}
fn number(path: &str) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}
fn kib(path: &str, key: &str) -> Option<u64> {
    fs::read_to_string(path).ok()?.lines().find_map(|line| {
        line.strip_prefix(key)?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()?
            .checked_mul(1024)
    })
}
fn refused(limit: u64, requested: u64) -> crate::Error {
    crate::Error::BudgetExceeded(crate::Budget {
        kind: crate::BudgetKind::Memory,
        limit,
        requested,
    })
}
impl Pool {
    fn host() -> Self {
        // Leave half the initial headroom for other mappings, heaps and threads.
        let maps = number("/proc/sys/vm/max_map_count").unwrap_or(65530);
        let current = fs::read_to_string("/proc/self/maps").map_or(0, |s| s.lines().count() as u64);
        let address = limit("Max address space").unwrap_or((usize::MAX as u64).min(1 << 47));
        let vm = kib("/proc/self/status", "VmSize:").unwrap_or(0);
        let ram = crate::builder::memory::capacity().unwrap_or(8 << 30);
        Self {
            entries: HashMap::new(),
            warm: VecDeque::new(),
            descriptors: limit("Max open files").unwrap_or(u64::MAX),
            count: (maps.saturating_sub(current) / 2) as usize,
            bytes: address.saturating_sub(vm) / 2,
            used: 0,
            heap: ram / 2,
            reserved: 0,
        }
    }
    fn charge(bytes: u64) -> u64 {
        // Round conservatively for systems with 64 KiB pages.
        bytes.checked_next_multiple_of(65536).unwrap_or(u64::MAX)
    }
    fn reap(&mut self) {
        self.entries.retain(|_, e| {
            if e.map.strong_count() == 0 {
                self.used -= Self::charge(e.descriptor.bytes);
                false
            } else {
                true
            }
        });
    }
    fn admit(&mut self, bytes: u64) -> Result<()> {
        if self.entries.len() >= self.entries.capacity()
            || self.entries.len() >= self.count
            || bytes > self.bytes - self.used
        {
            self.reap();
        }
        if self.entries.len() >= self.count || bytes > self.bytes - self.used {
            // Dropping cache references cannot invalidate a reader's lease.
            self.warm.clear();
            self.reap();
        }
        if self.entries.len() >= self.count {
            return Err(refused(self.count as u64, self.entries.len() as u64 + 1));
        }
        if bytes > self.bytes - self.used {
            return Err(refused(self.bytes, self.used.saturating_add(bytes)));
        }
        Ok(())
    }
    fn acquire(&mut self, path: &Path, descriptor: &File, warm: bool) -> Result<(Arc<Mmap>, bool)> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| bad("member basename"))?;
        let md = path.symlink_metadata()?;
        // Opening and mapping are serialized. The descriptor is closed before
        // the next admission. Leave an eighth of the soft limit for other I/O.
        if self.descriptors != u64::MAX
            && let Ok(fds) = fs::read_dir("/proc/self/fd")
        {
            let open = fds.count() as u64;
            let limit = self.descriptors - self.descriptors / 8;
            if open >= limit {
                return Err(refused(limit, open + 1));
            }
        }
        if !md.is_file() || md.len() != descriptor.bytes {
            return Err(bad("mapped member size or type"));
        }
        let inode = identity(&md);
        if let Some(entry) = self.entries.get(name) {
            if let Some(map) = entry.map.upgrade() {
                if entry.descriptor != *descriptor {
                    return Err(bad("inconsistent shared member digest or size"));
                }
                return Ok((map, !cfg!(unix) || entry.inode != inode));
            }
            self.used -= Self::charge(entry.descriptor.bytes);
            self.entries.remove(name);
        }
        self.admit(Self::charge(md.len()))?;
        let file = fs::File::open(path)?;
        let opened = file.metadata()?;
        if opened.len() != md.len() || identity(&opened) != inode {
            return Err(bad("mapping source changed"));
        }
        let map = Arc::new(crate::index::map_random(&file)?);
        self.entries.insert(
            name.to_owned(),
            Entry {
                map: Arc::downgrade(&map),
                descriptor: descriptor.clone(),
                inode,
            },
        );
        self.used += Self::charge(md.len());
        if warm {
            if self.warm.len() >= 64 {
                self.warm.pop_front();
            }
            self.warm.push_back(map.clone());
        }
        Ok((map, false))
    }
}

pub(crate) fn release_warm(map: &Weak<Mmap>) {
    if map.strong_count() != 0 {
        POOL.lock()
            .warm
            .retain(|m| !std::ptr::eq(m.as_ref(), map.as_ptr()));
    }
}

pub(crate) fn acquire(path: &Path, descriptor: &File, warm: bool) -> Result<Arc<Mmap>> {
    let (map, verify) = POOL.lock().acquire(path, descriptor, warm)?;
    // An independently copied file does not carry inode identity. Check
    // both byte streams outside the process-wide admission lock.
    if verify {
        use sha2::{Digest, Sha256};
        if File::read(path, || Ok(()))? != *descriptor
            || super::key_hex(&Sha256::digest(&map[..])) != descriptor.sha256
        {
            return Err(bad("copied member digest"));
        }
    }
    Ok(map)
}

/// [`acquire`] for a read hint, which must stay cheap: `None` when another thread holds the
/// pool, or when the file cannot be mapped or is a copy whose bytes would have to be
/// verified first. Its reader does any of these.
pub(crate) fn acquire_for_hint(path: &Path, descriptor: &File) -> Option<Arc<Mmap>> {
    hint_from(&POOL, path, descriptor)
}

fn hint_from(pool: &Mutex<Pool>, path: &Path, descriptor: &File) -> Option<Arc<Mmap>> {
    match pool.try_lock()?.acquire(path, descriptor, true) {
        Ok((map, false)) => Some(map),
        _ => None,
    }
}

#[derive(Default)]
pub(crate) struct Metadata(u64);
impl Metadata {
    pub(crate) fn bytes(&self) -> u64 {
        self.0
    }

    pub(crate) fn reserve(&mut self, bytes: u64) -> Result<()> {
        let mut pool = POOL.lock();
        if bytes > pool.heap - pool.reserved {
            return Err(refused(pool.heap, pool.reserved.saturating_add(bytes)));
        }
        pool.reserved += bytes;
        self.0 += bytes;
        Ok(())
    }
}
impl Drop for Metadata {
    fn drop(&mut self) {
        if self.0 != 0 {
            POOL.lock().reserved -= self.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn format6_shared_copy_requires_matching_bytes() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let name = format!("v-{}-00000000.dat", uuid::Uuid::new_v4().simple());
        let src = a.path().join(&name);
        let dst = b.path().join(&name);
        fs::write(&src, b"source").unwrap();
        let descriptor = File::read(&src, || Ok(())).unwrap();
        let map = acquire(&src, &descriptor, false).unwrap();
        fs::write(&dst, b"change").unwrap();
        assert!(acquire(&dst, &descriptor, false).is_err());
        fs::copy(&src, &dst).unwrap();
        assert!(Arc::ptr_eq(
            &map,
            &acquire(&dst, &descriptor, false).unwrap()
        ));
    }

    #[test]
    fn a_hint_neither_waits_for_the_pool_nor_checks_a_copy() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let (src, dst) = (a.path().join("spo.dat"), b.path().join("spo.dat"));
        fs::write(&src, b"source").unwrap();
        fs::copy(&src, &dst).unwrap();
        let descriptor = File::read(&src, || Ok(())).unwrap();
        // a pool of its own, since other tests hold the shared one now and then
        let pool = Mutex::new(Pool::host());
        let busy = pool.lock();
        assert!(hint_from(&pool, &src, &descriptor).is_none());
        drop(busy);
        let map = hint_from(&pool, &src, &descriptor).unwrap();
        assert!(Arc::ptr_eq(
            &map,
            &hint_from(&pool, &src, &descriptor).unwrap()
        ));
        #[cfg(unix)]
        assert!(hint_from(&pool, &dst, &descriptor).is_none());
    }

    #[test]
    fn format6_lease_limit_evicts_only_unpinned_maps() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join("spo-a.dat");
        let b = root.path().join("spo-b.dat");
        let c = root.path().join("spo-c.dat");
        for file in [&a, &b, &c] {
            fs::write(file, b"payload").unwrap();
        }
        let file = File::read(&a, || Ok(())).unwrap();
        let mut pool = Pool::host();
        pool.count = 2;
        let (first, _) = pool.acquire(&a, &file, true).unwrap();
        let (other, _) = pool.acquire(&a, &file, true).unwrap();
        assert!(Arc::ptr_eq(&first, &other));
        let (second, _) = pool.acquire(&b, &file, true).unwrap();
        assert!(pool.acquire(&c, &file, true).is_err());
        drop(second);
        let (third, _) = pool.acquire(&c, &file, true).unwrap();
        assert_eq!(&third[..], b"payload");
        assert_eq!(&first[..], b"payload");
        let mut corrupt = file.clone();
        corrupt.sha256 = "0".repeat(64);
        assert!(pool.acquire(&a, &corrupt, true).is_err());
        pool.bytes = pool.used;
        pool.count = 3;
        assert!(pool.acquire(&b, &file, false).is_err());
        drop((first, other));
        assert!(pool.acquire(&b, &file, false).is_ok());
    }
}
