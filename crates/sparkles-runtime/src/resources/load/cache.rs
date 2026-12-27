//! The content-addressed source store, format 2. Object manifests are the only durable
//! truth. A file is split into zstd chunks that several objects can share. Nothing holds a
//! list of all chunks in memory, since a full store has millions. An eviction finds the
//! chunks still in use by streaming the other manifests.
use super::partial::Transfers;
use super::*;
use sparkles::chunking::{Boundaries, HKDF_SHA256, Profile, Source as Chunker, gear_table};
use sparkles::formats::SOURCE_STORE;
use std::collections::HashSet;
use std::io::{BufRead, BufReader, BufWriter};

mod accounting;
pub(in crate::resources) use accounting::{Stored, Totals};

pub(super) const STORE: &str = ".source-store";
const FAMILY: &str = "sparkles-source-store ";
const OBJECTS: &str = "objects";
const CHUNKS: &str = "chunks";
const MAX_ACCESS_BYTES: u64 = 64 << 10;
const MAX_URLS: usize = 256;
const MANIFEST: &str = "manifest";
/// The charge for one digest in a set that can be growing.
const ENTRY: usize = 128;
/// Digests are charged, and new chunks synced, in groups of this many.
const GROUP: usize = 1024;

pub(super) fn private_dir(data: &Path, name: &str) -> io::Result<PathBuf> {
    let path = data.join(name);
    match private_builder().create(&path) {
        Ok(()) => sparkles::fsutil::sync_dir(data)?,
        Err(e)
            if e.kind() == io::ErrorKind::AlreadyExists
                && fs::symlink_metadata(&path)?.is_dir() => {}
        Err(e) => return Err(e),
    }
    Ok(path)
}

fn private_builder() -> fs::DirBuilder {
    #[allow(unused_mut)]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
}

pub(super) fn regular(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(true),
        Ok(_) => Err(io::Error::other("invalid source store entry")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

pub(super) fn full() -> crate::http::ApiError {
    err_code(
        StatusCode::INSUFFICIENT_STORAGE,
        "source-quota",
        "source storage quota exceeded",
    )
}

/// Nothing in a refused store is read, replaced or removed.
fn refused(detail: impl std::fmt::Display) -> crate::http::ApiError {
    err_code(
        StatusCode::SERVICE_UNAVAILABLE,
        "source-store-unreadable",
        format!("the source store cannot be used: {detail}"),
    )
}

fn damaged(digest: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("the source store entry {digest} is damaged"),
    )
}

fn is_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The digest that names an entry `<digest>.<extension>`.
fn entry_digest<'a>(path: &'a Path, extension: &str) -> Option<&'a str> {
    path.extension().filter(|ext| *ext == extension)?;
    path.file_stem()?.to_str().filter(|s| is_digest(s))
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Points where the tests stop an install or an eviction as a crash would.
fn failpoint(_name: &str) {
    #[cfg(test)]
    if CRASH.with(|c| c.get() == Some(_name)) {
        CRASH.with(|c| c.set(None));
        panic!("failpoint");
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static CRASH: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

type Digest32 = [u8; 32];

fn parse_digest(s: &str) -> Option<Digest32> {
    let mut out = [0; 32];
    if !is_digest(s) {
        return None;
    }
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

/// The first line of an object manifest. Each further line is a chunk in file order, as
/// its raw digest, raw size and stored size.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    format: u32,
    chunker: String,
    /// `wire`: the chunks hold the bytes as the origin sent them.
    encoding: String,
    size: u64,
    sha256: String,
}

struct Chunk {
    id: Digest32,
    size: u64,
    stored: u64,
}

/// Reads a manifest without holding its chunk list.
struct Chunks {
    lines: BufReader<File>,
    digest: String,
    line: String,
    left: u64,
    last: bool,
    /// The manifest of a running install, which can end before its last chunk.
    pending: bool,
}

impl Chunks {
    /// Without a digest this reads the manifest of a running install.
    fn open(path: &Path, digest: Option<&str>) -> io::Result<Self> {
        let pending = digest.is_none();
        let digest = digest.unwrap_or("being installed");
        let mut chunks = Self {
            lines: BufReader::with_capacity(64 << 10, File::open(path)?),
            digest: digest.to_owned(),
            line: String::new(),
            left: 0,
            last: false,
            pending,
        };
        chunks.next_line(1024)?;
        let header: Header = serde_json::from_str(&chunks.line).map_err(|_| damaged(digest))?;
        if header.format != 1 || header.chunker != Chunker::NAME || header.encoding != "wire" {
            return Err(io::Error::other(format!(
                "the source store entry {digest} uses a format this build does not read"
            )));
        }
        if !pending && header.sha256 != digest {
            return Err(damaged(digest));
        }
        chunks.left = header.size;
        Ok(chunks)
    }

    /// Returns whether there was a line.
    fn next_line(&mut self, limit: u64) -> io::Result<bool> {
        self.line.clear();
        let n = (&mut self.lines)
            .take(limit)
            .read_line(&mut self.line)
            .map_err(|e| match e.kind() {
                io::ErrorKind::InvalidData => damaged(&self.digest),
                _ => e,
            })?;
        if n > 0 && self.line.pop() != Some('\n') {
            return Err(damaged(&self.digest));
        }
        Ok(n > 0)
    }

    fn next(&mut self) -> io::Result<Option<Chunk>> {
        if !self.next_line(128)? {
            return if self.left == 0 || self.pending {
                Ok(None)
            } else {
                Err(damaged(&self.digest))
            };
        }
        let number = |s: &str| s.parse::<u64>().ok().filter(|n| n.to_string() == s);
        let mut fields = self.line.split(' ');
        let chunk = (|| {
            let chunk = Chunk {
                id: parse_digest(fields.next()?)?,
                size: number(fields.next()?)?,
                stored: number(fields.next()?)?,
            };
            fields.next().is_none().then_some(chunk)
        })()
        .filter(|c| {
            // Only the last chunk of a file can be short.
            !self.last
                && (1..=Chunker::MAX as u64).contains(&c.size)
                && (1..=2 * Chunker::MAX as u64).contains(&c.stored)
                && c.size <= self.left
        })
        .ok_or_else(|| damaged(&self.digest))?;
        self.last = chunk.size < Chunker::MIN as u64;
        self.left -= chunk.size;
        Ok(Some(chunk))
    }
}

/// The quota of an install and the digests that it may not evict. They are asked for under
/// the exclusive lock of the store once something has to go, so that they include what was
/// pinned during the transfer.
pub(super) struct Room<'a> {
    pub limit: u64,
    pub pins: &'a dyn Fn() -> ApiResult<BTreeSet<String>>,
}

/// The manifest of a running install. Its lines protect the chunks it already uses.
struct Pending {
    out: BufWriter<File>,
    path: tempfile::TempPath,
    bytes: u64,
    /// The answer of [`Room::pins`], which holds while the store stays locked.
    pins: Option<BTreeSet<String>>,
}

impl Pending {
    fn write(&mut self, line: &str, context: &mut Context<'_>) -> ApiResult<()> {
        context.disk.disk(context.dir, line.len() + 1)?;
        writeln!(self.out, "{line}").map_err(fetch_error)?;
        self.bytes += line.len() as u64 + 1;
        Ok(())
    }
}

/// Which catalog URLs may read an object without fetching it themselves.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Access {
    format: u32,
    public: bool,
    /// SHA-256 digests of exact distribution URLs, oldest first.
    urls: Vec<String>,
}

/// What a completed fetch proves about its bytes: anyone can have them, or this URL
/// serves them.
pub(super) struct Grant {
    pub public: bool,
    pub url: String,
}

impl Access {
    fn allows(&self, url: &str) -> bool {
        self.public || self.urls.iter().any(|u| u == url)
    }

    /// Returns whether the record changed.
    fn add(&mut self, grant: &Grant) -> bool {
        if self.allows(&grant.url) && (self.public || !grant.public) {
            return false;
        }
        if grant.public {
            self.public = true;
        } else {
            if self.urls.len() >= MAX_URLS {
                self.urls.remove(0);
            }
            self.urls.push(grant.url.clone());
        }
        true
    }
}

pub(super) struct Cache {
    dir: PathBuf,
    marker: File,
    id: [u8; 16],
}

struct Locked<'a>(&'a File);

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        if let Err(e) = self.0.unlock() {
            tracing::warn!(target: "sparkles::resources", error = %e, "cannot unlock the source store");
        }
    }
}

impl Cache {
    /// Open the store of a data directory, creating it when there is none.
    pub(super) fn open(data: &Path, staging: &Path) -> ApiResult<Self> {
        let dir = data.join(STORE);
        if !dir.try_exists().map_err(refused)? {
            Self::create(data, staging, &dir).map_err(refused)?;
        }
        if !fs::symlink_metadata(&dir).map_err(refused)?.is_dir() {
            return Err(refused("it is not a directory"));
        }
        let marker = dir.join("FORMAT");
        if !regular(&marker).map_err(refused)? {
            return Err(refused("its format marker is missing"));
        }
        let mut marker = File::options()
            .read(true)
            .write(true)
            .open(&marker)
            .map_err(refused)?;
        let mut text = Vec::new();
        (&mut marker)
            .take(64)
            .read_to_end(&mut text)
            .map_err(refused)?;
        let version = std::str::from_utf8(&text)
            .ok()
            .and_then(|t| t.strip_prefix(FAMILY)?.strip_suffix('\n'))
            .and_then(|v| v.parse::<u32>().ok().filter(|n| n.to_string() == v))
            .ok_or_else(|| refused("its format marker is malformed"))?;
        if !SOURCE_STORE.reads(version) {
            return Err(refused(format!(
                "it has format {version} and this build reads format {}. It holds only copies \
                 of upstream files, so stop the server, move {STORE} out of the data directory \
                 and load again to fetch them, or run the release that wrote it",
                SOURCE_STORE.writes
            )));
        }
        let id = dir.join("ID");
        if !regular(&id).map_err(refused)? {
            return Err(refused("its identifier is missing"));
        }
        let mut bytes = Vec::new();
        File::open(id)
            .map_err(refused)?
            .take(17)
            .read_to_end(&mut bytes)
            .map_err(refused)?;
        let id = bytes
            .try_into()
            .map_err(|_| refused("its identifier is malformed"))?;
        for name in [OBJECTS, CHUNKS] {
            if !fs::symlink_metadata(dir.join(name)).is_ok_and(|m| m.is_dir()) {
                return Err(refused(format!("its {name} directory is missing")));
            }
        }
        Ok(Self { dir, marker, id })
    }

    /// Publish the marker, the identifier and the empty directories together.
    fn create(data: &Path, staging: &Path, dir: &Path) -> io::Result<()> {
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let temp = builder.tempdir_in(staging)?;
        for name in [OBJECTS, CHUNKS] {
            private_builder().create(temp.path().join(name))?;
        }
        let marker = format!("{FAMILY}{}\n", SOURCE_STORE.writes);
        sparkles::fsutil::write_synced(&temp.path().join("FORMAT"), marker.as_bytes())?;
        sparkles::fsutil::write_synced(&temp.path().join("ID"), Uuid::new_v4().as_bytes())?;
        sparkles::fsutil::sync_dir(temp.path())?;
        // Another load can have published its own store meanwhile.
        if let Err(e) = fs::rename(temp.path(), dir)
            && !dir.try_exists()?
        {
            return Err(e);
        }
        sparkles::fsutil::sync_dir(data)
    }

    fn lock(&self, shared: bool, opts: &WriteOptions) -> ApiResult<Locked<'_>> {
        loop {
            opts.check()?;
            let result = if shared {
                self.marker.try_lock_shared()
            } else {
                self.marker.try_lock()
            };
            match result {
                Ok(()) => return Ok(Locked(&self.marker)),
                Err(fs::TryLockError::WouldBlock) => std::thread::sleep(poll_interval(opts)),
                Err(fs::TryLockError::Error(e)) => return Err(fetch_error(e)),
            }
        }
    }

    /// Run `f` while nothing can be evicted. An eviction that waits for it sees what `f`
    /// pinned, and one that ended before removed nothing that `f` had pinned.
    pub(super) fn unevicted<T>(&self, opts: &WriteOptions, f: impl FnOnce() -> T) -> ApiResult<T> {
        let _lock = self.lock(true, opts)?;
        Ok(f())
    }

    fn object_path(&self, digest: &str) -> PathBuf {
        self.dir.join(OBJECTS).join(format!("{digest}.{MANIFEST}"))
    }

    fn access_path(&self, digest: &str) -> PathBuf {
        self.dir.join(OBJECTS).join(format!("{digest}.access"))
    }

    fn chunk_path(&self, digest: &str) -> PathBuf {
        self.dir
            .join(CHUNKS)
            .join(&digest[..2])
            .join(format!("{digest}.zst"))
    }

    fn chunks(&self, digest: &str) -> io::Result<Chunks> {
        Chunks::open(&self.object_path(digest), Some(digest))
    }

    /// Decode one stored chunk, held to both of its sizes and to its frame's checksum.
    fn decode(&self, chunk: &Chunk) -> io::Result<Vec<u8>> {
        let id = recipe::hex(&chunk.id);
        let path = self.chunk_path(&id);
        if !regular(&path)? {
            return Err(damaged(&id));
        }
        let file = File::open(path)?;
        if file.metadata()?.len() != chunk.stored {
            return Err(damaged(&id));
        }
        let mut frame = Vec::with_capacity(chunk.stored as usize);
        file.take(chunk.stored).read_to_end(&mut frame)?;
        zstd::bulk::decompress(&frame, chunk.size as usize)
            .ok()
            .filter(|raw| raw.len() as u64 == chunk.size)
            .ok_or_else(|| damaged(&id))
    }

    /// `Ok(None)` is a record of a format this build does not know, which stays as it is.
    /// A missing or damaged record grants nothing.
    fn access(&self, digest: &str) -> io::Result<Option<Access>> {
        let none = Access {
            format: 1,
            public: false,
            urls: Vec::new(),
        };
        let path = self.access_path(digest);
        if !regular(&path)? {
            return Ok(Some(none));
        }
        let mut bytes = Vec::new();
        File::open(path)?
            .take(MAX_ACCESS_BYTES)
            .read_to_end(&mut bytes)?;
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return Ok(Some(none));
        };
        if value["format"].is_u64() && value["format"] != 1 {
            return Ok(None);
        }
        Ok(Some(serde_json::from_value(value).unwrap_or(none)))
    }

    fn bind(&self, digest: &str, grant: &Grant) -> ApiResult<()> {
        let Some(mut access) = self.access(digest).map_err(fetch_error)? else {
            return Ok(());
        };
        if access.add(grant) {
            let bytes = serde_json::to_vec(&access).map_err(fetch_error)?;
            sparkles::fsutil::write_atomic(&self.access_path(digest), &bytes)
                .map_err(fetch_error)?;
        }
        Ok(())
    }

    /// The raw bytes of an object that `url` may read, under a shared lock.
    pub(super) fn reader(
        &self,
        digest: &str,
        url: &str,
        meter: &Meter,
        opts: &WriteOptions,
    ) -> ApiResult<Option<ObjectReader<'_>>> {
        let lock = self.lock(true, opts)?;
        if !regular(&self.object_path(digest)).map_err(fetch_error)? {
            return Ok(None);
        }
        let Some(access) = self
            .access(digest)
            .map_err(fetch_error)?
            .filter(|a| a.allows(url))
        else {
            return Ok(None);
        };
        Ok(Some(ObjectReader {
            cache: self,
            public: access.public,
            chunks: self.chunks(digest).map_err(fetch_error)?,
            current: io::Cursor::new(Vec::new()),
            _credit: meter.reserve(2 << 20).map_err(|_| staging_busy())?,
            _lock: lock,
        }))
    }

    /// Keep a verified raw file, or record that `grant` also reaches a kept one.
    pub(super) fn install(
        &self,
        transfers: &Transfers,
        digest: &str,
        raw: &Path,
        grant: &Grant,
        room: &Room<'_>,
        context: &mut Context<'_>,
    ) -> ApiResult<()> {
        let _lock = self.lock(false, context.opts)?;
        // The entry returns once the store is whole again.
        let known = transfers.stores.lock().remove(&self.dir);
        let mut used = match known {
            Some(used) => used,
            None => self.sweep(context.meter, context.opts)?,
        };
        let result = if regular(&self.object_path(digest)).map_err(fetch_error)? {
            self.bind(digest, grant)
        } else {
            self.add(digest, raw, grant, room, &mut used, context)
        };
        if result.is_err() {
            // The load may be over its deadline, and the cleanup still has to finish. A
            // cleanup that fails is left to the next install.
            match self.sweep(context.meter, &WriteOptions::default()) {
                Ok(swept) => used = swept,
                Err(_) => return result,
            }
        }
        transfers.stores.lock().insert(self.dir.clone(), used);
        result
    }

    /// The digest of every object, in directory order and without holding the list.
    fn objects(&self) -> io::Result<impl Iterator<Item = io::Result<String>>> {
        Ok(fs::read_dir(self.dir.join(OBJECTS))?.filter_map(|entry| {
            entry
                .map(|e| entry_digest(&e.path(), MANIFEST).map(str::to_owned))
                .transpose()
        }))
    }

    /// The object installed first among those that `pins` does not name.
    fn oldest(&self, pins: &BTreeSet<String>) -> io::Result<Option<String>> {
        let mut oldest: Option<(std::time::SystemTime, String)> = None;
        for digest in self.objects()? {
            let digest = digest?;
            if pins.contains(&digest) {
                continue;
            }
            let path = self.object_path(&digest);
            regular(&path)?;
            let entry = (fs::metadata(&path)?.modified()?, digest);
            if oldest.as_ref().is_none_or(|o| entry < *o) {
                oldest = Some(entry);
            }
        }
        Ok(oldest.map(|(_, digest)| digest))
    }

    /// Read a manifest to its end, which also proves that its sizes add up.
    fn validate(&self, digest: &str, opts: &WriteOptions) -> ApiResult<()> {
        regular(&self.object_path(digest)).map_err(fetch_error)?;
        let mut chunks = self.chunks(digest).map_err(fetch_error)?;
        let mut n = 0usize;
        while chunks.next().map_err(fetch_error)?.is_some() {
            n += 1;
            if n.is_multiple_of(GROUP) {
                opts.check()?;
            }
        }
        Ok(())
    }

    /// Remove what a crash or a failed install left, which is chunks that no manifest
    /// names, access records without a manifest and unfinished access records. Returns
    /// the stored bytes that remain. Every manifest is read to its end before anything is
    /// removed. One that is damaged refuses the sweep, since its chunks could not be told
    /// from orphans.
    fn sweep(&self, meter: &Meter, opts: &WriteOptions) -> ApiResult<u64> {
        for digest in self.objects().map_err(fetch_error)? {
            opts.check()?;
            self.validate(&digest.map_err(fetch_error)?, opts)?;
        }
        let objects = self.dir.join(OBJECTS);
        let mut used = 0;
        for entry in fs::read_dir(&objects).map_err(fetch_error)? {
            opts.check()?;
            let path = entry.map_err(fetch_error)?.path();
            let orphan = match entry_digest(&path, "access") {
                Some(d) => !regular(&self.object_path(d)).map_err(fetch_error)?,
                None => entry_digest(&path, "tmp").is_some(),
            };
            if orphan {
                remove(&path).map_err(fetch_error)?;
            } else if entry_digest(&path, MANIFEST).is_some() {
                used += fs::metadata(&path).map_err(fetch_error)?.len();
            }
        }
        sparkles::fsutil::sync_dir(&objects).map_err(fetch_error)?;
        let mut fans = Vec::new();
        for fan in fs::read_dir(self.dir.join(CHUNKS)).map_err(fetch_error)? {
            let fan = fan.map_err(fetch_error)?.path();
            if fs::symlink_metadata(&fan).map_err(fetch_error)?.is_dir() {
                fans.push(fan);
            }
        }
        let mut stored = 0;
        let freed = {
            let mut entries: Option<fs::ReadDir> = None;
            let mut next = || -> io::Result<Option<Digest32>> {
                loop {
                    let Some(entry) = entries.as_mut().and_then(Iterator::next) else {
                        let Some(fan) = fans.pop() else {
                            return Ok(None);
                        };
                        entries = Some(fs::read_dir(fan)?);
                        continue;
                    };
                    let path = entry?.path();
                    if let Some(id) = entry_digest(&path, "zst").and_then(parse_digest) {
                        stored += fs::symlink_metadata(&path)?.len();
                        return Ok(Some(id));
                    }
                }
            };
            self.release(&mut next, None, meter, opts)?
        };
        Ok(used + (stored - freed))
    }

    /// Remove the candidates that no manifest names, and return their stored bytes. Each
    /// group of candidates costs one pass over all manifests, and its size follows the
    /// memory that is available.
    fn release(
        &self,
        next: &mut dyn FnMut() -> io::Result<Option<Digest32>>,
        pending: Option<&Path>,
        meter: &Meter,
        opts: &WriteOptions,
    ) -> ApiResult<u64> {
        let mut freed = 0;
        loop {
            opts.check()?;
            let mut credit = meter.reserve(GROUP * ENTRY).map_err(|_| staging_busy())?;
            let most = credit.limit() as usize / 4;
            let mut room = GROUP;
            let mut ids = HashSet::new();
            loop {
                if ids.len() == room {
                    if credit.bytes() + GROUP * ENTRY > most || credit.grow(GROUP * ENTRY).is_err()
                    {
                        break;
                    }
                    room += GROUP;
                }
                match next().map_err(fetch_error)? {
                    Some(id) => ids.insert(id),
                    None => break,
                };
            }
            if ids.is_empty() {
                return Ok(freed);
            }
            let mut strike = |mut chunks: Chunks| -> ApiResult<()> {
                let mut n = 0usize;
                while !ids.is_empty()
                    && let Some(chunk) = chunks.next().map_err(fetch_error)?
                {
                    ids.remove(&chunk.id);
                    n += 1;
                    if n.is_multiple_of(GROUP) {
                        opts.check()?;
                    }
                }
                Ok(())
            };
            for digest in self.objects().map_err(fetch_error)? {
                let digest = digest.map_err(fetch_error)?;
                strike(self.chunks(&digest).map_err(fetch_error)?)?;
            }
            if let Some(path) = pending {
                strike(Chunks::open(path, None).map_err(fetch_error)?)?;
            }
            let mut fans = BTreeSet::new();
            for id in ids {
                let id = recipe::hex(&id);
                let path = self.chunk_path(&id);
                // A file can name a chunk twice, in different groups.
                if regular(&path).map_err(fetch_error)? {
                    freed += fs::metadata(&path).map_err(fetch_error)?.len();
                    remove(&path).map_err(fetch_error)?;
                    fans.insert(self.dir.join(CHUNKS).join(&id[..2]));
                }
            }
            for fan in fans {
                sparkles::fsutil::sync_dir(&fan).map_err(fetch_error)?;
            }
        }
    }

    /// Store the chunks first, then the manifest, then the access record. A crash in
    /// between leaves orphans or an object that nothing may read yet.
    fn add(
        &self,
        digest: &str,
        raw: &Path,
        grant: &Grant,
        room: &Room<'_>,
        used: &mut u64,
        context: &mut Context<'_>,
    ) -> ApiResult<()> {
        let _credit = context.meter.reserve(3 << 20).map_err(|_| staging_busy())?;
        let mut raw = File::open(raw).map_err(fetch_error)?;
        let size = raw.metadata().map_err(fetch_error)?.len();
        let gear = gear_table(
            HKDF_SHA256,
            &self.id,
            &self.id,
            b"sparkles/c30/fastcdc-2016-64k/1/gear",
        )?;
        let (file, path) = tempfile::NamedTempFile::new_in(context.dir)
            .map_err(fetch_error)?
            .into_parts();
        let mut pending = Pending {
            out: BufWriter::new(file),
            path,
            bytes: 0,
            pins: None,
        };
        let header = serde_json::to_string(&Header {
            format: 1,
            chunker: Chunker::NAME.into(),
            encoding: "wire".into(),
            size,
            sha256: digest.into(),
        })
        .map_err(fetch_error)?;
        pending.write(&header, context)?;

        let mut encoder = zstd::bulk::Compressor::new(1).map_err(fetch_error)?;
        encoder.include_checksum(true).map_err(fetch_error)?;
        let mut boundaries = Boundaries::<Chunker>::default();
        let mut chunk = Vec::with_capacity(Chunker::MAX);
        let mut unsynced = Vec::new();
        let mut done = 0;
        let mut buf = [0; 64 << 10];
        loop {
            context.opts.check()?;
            let n = raw.read(&mut buf).map_err(fetch_error)?;
            let mut rest = &buf[..n];
            loop {
                let (taken, cut) = boundaries.take(rest, &gear);
                chunk.extend_from_slice(&rest[..taken]);
                rest = &rest[taken..];
                if cut || (n == 0 && !chunk.is_empty()) {
                    let new = self.put(&chunk, &mut encoder, &mut pending, room, used, context)?;
                    unsynced.extend(new);
                    if unsynced.len() == GROUP {
                        sync_chunks(&mut unsynced).map_err(fetch_error)?;
                    }
                    done += chunk.len() as u64;
                    chunk.clear();
                }
                if rest.is_empty() {
                    break;
                }
            }
            if n == 0 {
                break;
            }
        }
        if done != size {
            return Err(fetch_error(
                "the staged source changed during its installation",
            ));
        }
        sync_chunks(&mut unsynced).map_err(fetch_error)?;
        failpoint("chunks-published");

        self.admit(used, pending.bytes, &mut pending, room, context)?;
        let Pending {
            out, path, bytes, ..
        } = pending;
        out.into_inner()
            .map_err(fetch_error)?
            .sync_all()
            .map_err(fetch_error)?;
        context.opts.check()?;
        remove(&self.access_path(digest)).map_err(fetch_error)?;
        path.persist_noclobber(self.object_path(digest))
            .map_err(fetch_error)?;
        *used += bytes;
        sparkles::fsutil::sync_dir(&self.dir.join(OBJECTS)).map_err(fetch_error)?;
        self.bind(digest, grant)
    }

    /// Record one chunk and store it unless the store has it. Returns the path of a new
    /// chunk, which is not durable yet.
    fn put(
        &self,
        raw: &[u8],
        encoder: &mut zstd::bulk::Compressor<'_>,
        pending: &mut Pending,
        room: &Room<'_>,
        used: &mut u64,
        context: &mut Context<'_>,
    ) -> ApiResult<Option<PathBuf>> {
        let id = recipe::hash(raw);
        let path = self.chunk_path(&id);
        let size = raw.len() as u64;
        if regular(&path).map_err(fetch_error)? {
            // The sweep left only chunks in use. A damaged one must not enter another
            // manifest with the sizes it has now.
            let stored = fs::metadata(&path).map_err(fetch_error)?.len();
            let known = Chunk {
                id: parse_digest(&id).expect("a SHA-256 digest"),
                size,
                stored,
            };
            if stored > 2 * Chunker::MAX as u64 || self.decode(&known).map_err(fetch_error)? != raw
            {
                return Err(fetch_error(damaged(&id)));
            }
            pending.write(&format!("{id} {size} {stored}"), context)?;
            return Ok(None);
        }
        let frame = encoder.compress(raw).map_err(fetch_error)?;
        let stored = frame.len() as u64;
        self.admit(used, stored, pending, room, context)?;
        private_dir(&self.dir.join(CHUNKS), &id[..2]).map_err(fetch_error)?;
        context.disk.disk(context.dir, frame.len())?;
        let mut temp = tempfile::NamedTempFile::new_in(context.dir).map_err(fetch_error)?;
        temp.write_all(&frame).map_err(fetch_error)?;
        temp.persist_noclobber(&path).map_err(fetch_error)?;
        *used += stored;
        pending.write(&format!("{id} {size} {stored}"), context)?;
        Ok(Some(path))
    }

    /// Make room for `need` bytes by evicting the objects installed first.
    fn admit(
        &self,
        used: &mut u64,
        need: u64,
        pending: &mut Pending,
        room: &Room<'_>,
        context: &Context<'_>,
    ) -> ApiResult<()> {
        if need > room.limit {
            return Err(full());
        }
        while *used > room.limit - need {
            context.opts.check()?;
            if pending.pins.is_none() {
                pending.pins = Some((room.pins)()?);
            }
            let pins = pending.pins.as_ref().expect("asked for above");
            let victim = self.oldest(pins).map_err(fetch_error)?.ok_or_else(full)?;
            pending.out.flush().map_err(fetch_error)?;
            *used -= self.evict(&victim, &pending.path, context)?;
        }
        Ok(())
    }

    /// Returns the bytes this freed. The manifest goes first, so a crash leaves orphan
    /// chunks and never an object without its chunks.
    fn evict(&self, digest: &str, pending: &Path, context: &Context<'_>) -> ApiResult<u64> {
        let path = self.object_path(digest);
        self.validate(digest, context.opts)?;
        // The open manifest stays readable after its removal.
        let mut chunks = self.chunks(digest).map_err(fetch_error)?;
        let len = fs::metadata(&path).map_err(fetch_error)?.len();
        remove(&self.access_path(digest)).map_err(fetch_error)?;
        remove(&path).map_err(fetch_error)?;
        sparkles::fsutil::sync_dir(&self.dir.join(OBJECTS)).map_err(fetch_error)?;
        failpoint("manifest-removed");
        let mut next = || -> io::Result<_> { Ok(chunks.next()?.map(|chunk| chunk.id)) };
        let freed = self.release(&mut next, Some(pending), context.meter, context.opts)?;
        Ok(len + freed)
    }
}

/// Make new chunks and their directory entries durable. Syncing them in groups lets the
/// file system write them together.
fn sync_chunks(paths: &mut Vec<PathBuf>) -> io::Result<()> {
    let mut fans = BTreeSet::new();
    for path in paths.iter() {
        File::options().write(true).open(path)?.sync_all()?;
        fans.extend(path.parent().map(Path::to_owned));
    }
    paths.clear();
    fans.iter()
        .try_for_each(|fan| sparkles::fsutil::sync_dir(fan))
}

/// Decodes one chunk at a time. The caller still verifies the digest of the whole file.
pub(super) struct ObjectReader<'a> {
    cache: &'a Cache,
    /// Whether every URL may read these bytes.
    pub public: bool,
    chunks: Chunks,
    current: io::Cursor<Vec<u8>>,
    _credit: Credit,
    _lock: Locked<'a>,
}

impl Read for ObjectReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let n = self.current.read(buf)?;
            if n > 0 || buf.is_empty() {
                return Ok(n);
            }
            let Some(chunk) = self.chunks.next()? else {
                return Ok(0);
            };
            self.current = io::Cursor::new(self.cache.decode(&chunk)?);
        }
    }
}
