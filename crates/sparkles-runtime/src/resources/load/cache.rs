//! One writer per data directory. Only complete verified zstd frames become
//! visible. The partial directory contains ordinary raw prefixes, as in Phase 2.
use super::*;
use std::io::Seek;

pub(super) const STORE: &str = ".source-store";
const VERSION: &[u8] = b"sparkles-source-store 1\n";

pub(super) fn private_dir(data: &Path, name: &str) -> io::Result<PathBuf> {
    let path = data.join(name);
    let builder = &mut fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(&path) {
        Ok(()) => sparkles::fsutil::sync_dir(data)?,
        Err(e)
            if e.kind() == io::ErrorKind::AlreadyExists
                && fs::symlink_metadata(&path)?.is_dir() => {}
        Err(e) => return Err(e),
    }
    Ok(path)
}

fn regular(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(true),
        Ok(_) => Err(io::Error::other("invalid source store entry")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

pub(super) struct Cache {
    dir: PathBuf,
    _lock: File,
}

impl Cache {
    pub(super) fn open(data: &Path, staging: &Path, opts: &WriteOptions) -> ApiResult<Self> {
        let dir = data.join(STORE);
        let marker = dir.join("FORMAT");
        let init = || -> io::Result<File> {
            if !dir.try_exists()? {
                let mut builder = tempfile::Builder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    builder.permissions(fs::Permissions::from_mode(0o700));
                }
                let temp = builder.tempdir_in(staging)?;
                sparkles::fsutil::write_atomic(&temp.path().join("FORMAT"), VERSION)?;
                if let Err(e) = fs::rename(temp.path(), &dir)
                    && !dir.try_exists()?
                {
                    return Err(e);
                }
                sparkles::fsutil::sync_dir(data)?;
            }
            if !fs::symlink_metadata(&dir)?.is_dir() || !regular(&marker)? {
                return Err(io::Error::other("invalid source store format marker"));
            }
            File::options().read(true).write(true).open(&marker)
        };
        let mut lock = init().map_err(fetch_error)?;
        loop {
            opts.check()?;
            match lock.try_lock() {
                Ok(()) => break,
                Err(fs::TryLockError::WouldBlock) => std::thread::sleep(poll_interval(opts)),
                Err(fs::TryLockError::Error(e)) => return Err(fetch_error(e)),
            }
        }
        let mut bytes = Vec::new();
        (&mut lock)
            .take(64)
            .read_to_end(&mut bytes)
            .map_err(fetch_error)?;
        if bytes != VERSION {
            return Err(fetch_error("unsupported source store format"));
        }
        Ok(Self { dir, _lock: lock })
    }

    fn blob(&self, digest: &str) -> PathBuf {
        self.dir.join(format!("{digest}.zst"))
    }

    pub(super) fn reader(
        &self,
        digest: &str,
        meter: &Meter,
    ) -> ApiResult<Option<(impl Read, Credit)>> {
        let path = self.blob(digest);
        if !regular(&path).map_err(fetch_error)? {
            return Ok(None);
        }
        let credit = meter.reserve(2 << 20).map_err(|_| staging_busy())?;
        let mut decoder = zstd::stream::read::Decoder::new(File::open(path).map_err(fetch_error)?)
            .map_err(fetch_error)?;
        decoder.window_log_max(20).map_err(fetch_error)?;
        Ok(Some((decoder, credit)))
    }

    pub(super) fn install(
        &self,
        digest: &str,
        raw: &Path,
        config: &SourceConfig,
        context: &mut Context<'_>,
    ) -> ApiResult<()> {
        let _credit = context.meter.reserve(3 << 20).map_err(|_| staging_busy())?;
        let mut temp = tempfile::NamedTempFile::new_in(context.dir).map_err(fetch_error)?;
        let mut encoder =
            zstd::stream::read::Encoder::new(File::open(raw).map_err(fetch_error)?, 1)
                .map_err(fetch_error)?;
        encoder.window_log(20).map_err(fetch_error)?;
        encoder.include_checksum(true).map_err(fetch_error)?;
        let mut buf = [0; 64 << 10];
        let mut size = 0;
        loop {
            context.opts.check()?;
            let n = encoder.read(&mut buf).map_err(fetch_error)?;
            if n == 0 {
                break;
            }
            size += n as u64;
            if size > config.source_store_bytes {
                return Err(full());
            }
            context.disk.disk(context.dir, n)?;
            temp.write_all(&buf[..n]).map_err(fetch_error)?;
        }
        temp.as_file().sync_all().map_err(fetch_error)?;
        make_room(
            &self.dir,
            "zst",
            config.source_store_bytes - size,
            &config.source_pin,
            context.opts,
        )?;
        context.opts.check()?;
        temp.persist_noclobber(self.blob(digest))
            .map_err(fetch_error)?;
        sparkles::fsutil::sync_dir(&self.dir).map_err(fetch_error)?;
        Ok(())
    }
}

fn full() -> crate::http::ApiError {
    err_code(
        StatusCode::INSUFFICIENT_STORAGE,
        "source-quota",
        "source storage quota exceeded",
    )
}

/// Scan only on admission. Keep constant memory even for a very large store.
fn make_room(
    dir: &Path,
    extension: &str,
    limit: u64,
    pins: &[String],
    opts: &WriteOptions,
) -> ApiResult<u64> {
    loop {
        let mut used = 0u64;
        let mut oldest = None;
        for entry in fs::read_dir(dir).map_err(fetch_error)? {
            opts.check()?;
            let entry = entry.map_err(fetch_error)?;
            let path = entry.path();
            if !path.extension().is_some_and(|ext| ext == extension) {
                continue;
            }
            let meta = entry.metadata().map_err(fetch_error)?;
            if !meta.is_file() {
                return Err(fetch_error("invalid source store entry"));
            }
            used = used.saturating_add(meta.len());
            if !pins
                .iter()
                .any(|p| path.file_stem().is_some_and(|s| s == p.as_str()))
            {
                let candidate = (meta.modified().map_err(fetch_error)?, path);
                if oldest.as_ref().is_none_or(|prev| candidate < *prev) {
                    oldest = Some(candidate);
                }
            }
        }
        if used <= limit {
            return Ok(limit - used);
        }
        let (_, victim) = oldest.ok_or_else(full)?;
        fs::remove_file(victim).map_err(fetch_error)?;
        sparkles::fsutil::sync_dir(dir).map_err(fetch_error)?;
    }
}

/// A successful write extends a contiguous raw prefix. There is no bitmap
/// whose progress can get ahead of the bytes it describes.
pub(super) struct Partial {
    pub file: File,
    pub path: PathBuf,
    available: u64,
    limit: u64,
    name: String,
}

impl Partial {
    pub(super) fn open(
        data: &Path,
        digest: &str,
        url: &str,
        limit: u64,
        opts: &WriteOptions,
    ) -> ApiResult<Self> {
        let dir = private_dir(data, ".source-partials").map_err(fetch_error)?;
        let name = format!("{digest}-{}", recipe::hash(url.as_bytes()));
        let path = dir.join(format!("{name}.part"));
        let available = make_room(&dir, "part", limit, &[], opts)?;
        regular(&path).map_err(fetch_error)?;
        let mut open = File::options();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let file = open
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(fetch_error)?;
        sparkles::fsutil::sync_dir(&dir).map_err(fetch_error)?;
        Ok(Self {
            file,
            path,
            available,
            limit,
            name,
        })
    }

    pub(super) fn reset(&mut self) -> ApiResult<()> {
        self.available += self.file.metadata().map_err(fetch_error)?.len();
        self.file.set_len(0).map_err(fetch_error)?;
        self.file.rewind().map_err(fetch_error)?;
        Ok(())
    }

    pub(super) fn reserve(&mut self, bytes: u64, opts: &WriteOptions) -> ApiResult<()> {
        if bytes > self.available {
            let dir = self.path.parent().expect("partial directory");
            let limit = self.limit.checked_sub(bytes).ok_or_else(full)?;
            self.available = make_room(dir, "part", limit, std::slice::from_ref(&self.name), opts)?;
        } else {
            self.available -= bytes;
        }
        Ok(())
    }
}
