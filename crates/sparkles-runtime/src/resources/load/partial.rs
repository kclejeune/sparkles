//! Raw prefixes of interrupted downloads. The data directory belongs to one server
//! process, so the registry of active transfers lives in memory.
use super::cache::{Grant, full, private_dir, regular};
use super::*;
use std::io::Seek;

/// Prefixes become durable, and a resumed transfer continues, at multiples of this.
pub(super) const PART: u64 = 512 << 10;
/// Quota is granted in larger steps than frames, since each grant scans the directory.
const GRANT: u64 = 8 << 20;

const PARTIALS: &str = ".source-partials";

/// The transfers and stores of this process.
#[derive(Default)]
pub(in crate::resources) struct Transfers {
    /// The bytes that each active prefix holds or may still write.
    pub(super) active: parking_lot::Mutex<BTreeMap<PathBuf, u64>>,
    /// The bytes in each store whose orphans are gone. A store is absent until its first
    /// install in this process, and while an install changes it.
    pub(super) stores: parking_lot::Mutex<BTreeMap<PathBuf, u64>>,
    /// The digests that running operations need in the store until they end, with the
    /// number of operations.
    needed: parking_lot::Mutex<BTreeMap<String, usize>>,
}

/// Keeps digests from eviction until it is dropped.
pub(super) struct Needed<'a>(&'a Transfers, BTreeSet<String>);

impl Drop for Needed<'_> {
    fn drop(&mut self) {
        let mut needed = self.0.needed.lock();
        for digest in &self.1 {
            if let Some(n) = needed.get_mut(digest) {
                *n -= 1;
                if *n == 0 {
                    needed.remove(digest);
                }
            }
        }
    }
}

/// The saved prefixes of a data directory.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::resources) struct Held {
    pub files: u64,
    pub bytes: u64,
    /// The transfers that run now.
    pub active: u64,
}

impl Transfers {
    pub(super) fn need(&self, digests: BTreeSet<String>) -> Needed<'_> {
        let mut needed = self.needed.lock();
        for digest in &digests {
            *needed.entry(digest.clone()).or_default() += 1;
        }
        Needed(self, digests)
    }

    pub(super) fn needed(&self) -> BTreeSet<String> {
        self.needed.lock().keys().cloned().collect()
    }

    pub(super) fn held(&self, data: &Path, opts: &WriteOptions) -> ApiResult<Held> {
        let dir = data.join(PARTIALS);
        let mut held = Held {
            active: lock_checked(&self.active, opts)?
                .keys()
                .filter(|p| p.parent() == Some(dir.as_path()))
                .count() as u64,
            ..Default::default()
        };
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(held),
            Err(e) => return Err(fetch_error(e)),
        };
        for entry in entries {
            opts.check()?;
            let entry = entry.map_err(fetch_error)?;
            if entry.path().extension().is_none_or(|ext| ext != "part") {
                continue;
            }
            match entry.metadata() {
                Ok(meta) => {
                    held.files += 1;
                    held.bytes += meta.len();
                }
                // a finished transfer moves its file away
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(fetch_error(e)),
            }
        }
        Ok(held)
    }

    /// Admit `need` more bytes for `path`, evicting the oldest inactive prefixes.
    fn grant(&self, path: &Path, need: u64, limit: u64, opts: &WriteOptions) -> ApiResult<u64> {
        let dir = path.parent().expect("partial directory");
        // Opening a prefix takes the same lock, so an eviction never races a new owner.
        let mut active = lock_checked(&self.active, opts)?;
        let mut used = active
            .iter()
            .filter(|(p, _)| p.parent() == Some(dir))
            .fold(0, |n: u64, (_, b)| n.saturating_add(*b));
        let mut idle = BTreeSet::new();
        for entry in fs::read_dir(dir).map_err(fetch_error)? {
            opts.check()?;
            let entry = entry.map_err(fetch_error)?;
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "part") || active.contains_key(&path) {
                continue;
            }
            let meta = entry.metadata().map_err(fetch_error)?;
            if !meta.is_file() {
                return Err(fetch_error("invalid partial source entry"));
            }
            used = used.saturating_add(meta.len());
            idle.insert((meta.modified().map_err(fetch_error)?, path, meta.len()));
        }
        while used.saturating_add(need) > limit {
            let (_, victim, len) = idle.pop_first().ok_or_else(full)?;
            fs::remove_file(victim).map_err(fetch_error)?;
            sparkles::fsutil::sync_dir(dir).map_err(fetch_error)?;
            used -= len;
        }
        let bytes = GRANT.min(limit - used).max(need);
        *active.get_mut(path).expect("active transfer") += bytes;
        Ok(bytes)
    }
}

/// A successful write extends a contiguous raw prefix. There is no bitmap
/// whose progress can get ahead of the bytes it describes. The value owns its
/// digest, URL and access class until it is dropped.
pub(super) struct Partial<'a> {
    pub file: File,
    pub path: PathBuf,
    available: u64,
    limit: u64,
    _owner: Owner<'a>,
}

struct Owner<'a>(&'a Transfers, PathBuf);

impl Drop for Owner<'_> {
    fn drop(&mut self) {
        self.0.active.lock().remove(&self.1);
    }
}

impl<'a> Partial<'a> {
    /// Wait for another transfer of the same digest, URL and access class, then own its
    /// prefix. The class is part of the name, so bytes that needed a credential or came
    /// under restricted terms never continue as a public fetch, or the other way round.
    pub(super) fn open(
        transfers: &'a Transfers,
        data: &Path,
        digest: &str,
        grant: &Grant,
        limit: u64,
        opts: &WriteOptions,
    ) -> ApiResult<Self> {
        let dir = private_dir(data, PARTIALS).map_err(fetch_error)?;
        let class = if grant.public { "public" } else { "bound" };
        let path = dir.join(format!("{digest}-{}.{class}.part", grant.url));
        let mut open = File::options();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        open.read(true).write(true).create(true).truncate(false);
        let (file, owner) = loop {
            let mut active = lock_checked(&transfers.active, opts)?;
            if !active.contains_key(&path) {
                // A grant skips active prefixes in its scan, so the bytes this one already
                // holds must count from the moment it is active.
                regular(&path).map_err(fetch_error)?;
                let file = open.open(&path).map_err(fetch_error)?;
                let len = file.metadata().map_err(fetch_error)?.len();
                active.insert(path.clone(), len);
                break (file, Owner(transfers, path.clone()));
            }
            drop(active);
            std::thread::sleep(poll_interval(opts));
        };
        sparkles::fsutil::sync_dir(&dir).map_err(fetch_error)?;
        Ok(Self {
            file,
            path,
            available: 0,
            limit,
            _owner: owner,
        })
    }

    /// Drop the bytes from `to` on, which their digest has not confirmed.
    pub(super) fn truncate(&mut self, to: u64) -> ApiResult<()> {
        let len = self.file.metadata().map_err(fetch_error)?.len();
        self.available += len.saturating_sub(to);
        self.file.set_len(to).map_err(fetch_error)?;
        self.file
            .seek(io::SeekFrom::Start(to))
            .map_err(fetch_error)?;
        Ok(())
    }

    pub(super) fn reserve(&mut self, bytes: u64, opts: &WriteOptions) -> ApiResult<()> {
        if let Some(need) = bytes.checked_sub(self.available).filter(|n| *n > 0) {
            self.available += self._owner.0.grant(&self.path, need, self.limit, opts)?;
        }
        self.available -= bytes;
        Ok(())
    }

    /// Append at the end of the prefix. Each completed block is durable before the next
    /// one starts, so a power loss can only damage the bytes after the last boundary.
    pub(super) fn append(&mut self, ctx: &mut Context<'_>, mut bytes: &[u8]) -> ApiResult<()> {
        while !bytes.is_empty() {
            ctx.opts.check()?;
            let room = PART - ctx.size % PART;
            let (block, rest) = bytes.split_at(bytes.len().min(room as usize));
            self.reserve(block.len() as u64, ctx.opts)?;
            ctx.stage(block, &mut self.file)?;
            if ctx.size.is_multiple_of(PART) {
                self.file.sync_data().map_err(fetch_error)?;
            }
            bytes = rest;
        }
        Ok(())
    }

    /// Forget a prefix that holds nothing worth resuming.
    pub(super) fn discard(self) -> ApiResult<()> {
        fs::remove_file(&self.path).map_err(fetch_error)
    }
}

impl Context<'_> {
    /// Hash the saved prefix. Returns whether it is already the whole verified file,
    /// which a crash between verification and installation leaves. Otherwise only the
    /// blocks up to the last boundary are kept.
    pub(super) fn resume(&mut self, dest: &mut Partial<'_>, digest: &str) -> ApiResult<bool> {
        let len = dest.file.metadata().map_err(fetch_error)?.len();
        if len == 0 {
            return Ok(false);
        }
        if len > DOWNLOAD_LIMIT || self.pinned.is_some_and(|n| len > n) {
            dest.truncate(0)?;
            return Ok(false);
        }
        let aligned = len / PART * PART;
        self.copy((&mut dest.file).take(aligned), None)?;
        let prefix = self.digest.clone();
        self.copy((&mut dest.file).take(len - aligned), None)?;
        if self.verify(digest).is_ok() {
            return Ok(true);
        }
        if aligned == 0 || (aligned == len && self.pinned == Some(len)) {
            self.rewind(dest, 0, Sha256::new())?;
        } else {
            self.rewind(dest, aligned, prefix)?;
        }
        Ok(false)
    }

    pub(super) fn restart(&mut self, dest: &mut Partial<'_>) -> ApiResult<()> {
        self.expected = self.pinned;
        if self.size == 0 {
            return Ok(());
        }
        self.progress.resumed(0);
        self.rewind(dest, 0, Sha256::new())
    }

    /// Return to the first `to` bytes. Discarded bytes no longer count as uploaded.
    fn rewind(&mut self, dest: &mut Partial<'_>, to: u64, digest: Sha256) -> ApiResult<()> {
        dest.truncate(to)?;
        self.digest = digest;
        self.size = to;
        self.disk = BodyBudget::new(self.limits);
        let mut charged = DOWNLOAD_LIMIT - self.remaining + to;
        while charged > 0 {
            let n = charged.min(usize::MAX as u64);
            self.disk.read(n as usize)?;
            charged -= n;
        }
        Ok(())
    }

    /// Refuse an answer with another entity tag than the one that names the prefix, so
    /// that a file without a known digest never joins two representations.
    pub(super) fn represents(
        &mut self,
        dest: &mut Partial<'_>,
        tag: Option<&str>,
    ) -> ApiResult<()> {
        if self.tag.is_none() || self.tag.as_deref() == tag {
            return Ok(());
        }
        self.restart(dest)?;
        Err(fetch_error("the source changed after its check"))
    }

    /// Learn the total length that the origin reports.
    pub(super) fn expect(&mut self, n: u64) -> ApiResult<()> {
        if self.expected.is_some_and(|pinned| n != pinned) || n < self.size {
            return Err(fetch_error("source did not match its pinned size"));
        }
        self.check_size(n)?;
        self.expected = Some(n);
        Ok(())
    }
}
