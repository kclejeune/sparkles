//! A configured vector index has one publication point per generation,
//! with an immutable, digest-addressed raw companion for version 3.
//! Section 3 in v3 holds the SHA-256 digest of the little-endian f32
//! companion. The hot file is published only after syncing the companion.
//! Earlier versions keep their raw data in
//! `gen-NNNN/vectors/<name>.spkv`, holding the packed base vectors and the HNSW graph, so
//! that opening a store maps them instead of parsing every literal and building the graph
//! again.
//!
//! The layout is little-endian, every section starting at a multiple of 64 bytes:
//!
//! ```text
//! header   0  magic  b"SPKVEC\0\x01"
//!          8  u32    file format version (FILE_VERSION_V1, _V2 or _V3)
//!         12  u32    sections
//!         16  u64    rows
//!         24  u64    VectorIndexConfig::build_hash of the configuration it was built for
//!         32  u64    the generation's base commit (`seq`)
//!         40  u64    the generation's quad count
//!         48  u64    the generation's term count
//!         56  u32    CRC-32 of bytes 0..56
//!         60  u32    reserved (0)
//! table       (u64 offset, u64 length) per section
//! sections    meta (u64 words), ids ([s, o, g] u64 per row), norms (f32 per row),
//!             data (f32, dim per row), then for an index with a graph: the graph's node
//!             rows (u32), layer 0 (u32), and per upper layer its nodes and links (u32)
//! footer   0  u32    CRC-32 of the header, table, meta and ids
//!          4  u32    CRC-32 of the other sections
//!          8  u64    file length
//!         16  u64    rows (again)
//!         24  magic  b"SPKVECF\x01"
//! ```
//!
//! A file is used only when the magic, version, configuration hash, base commit, quad and
//! term counts, row count, file length and the first checksum match; the second one is
//! verified by `sparkles check --full`. Anything else is deleted and the index is built
//! again. Files are written to `*.tmp`, synced and renamed, never changed in place, so a
//! mapping stays valid whatever later builds or compactions do.

use crate::error::Result;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const DIR: &str = "vectors";
pub const EXT: &str = "spkv";
pub const MAGIC: [u8; 8] = *b"SPKVEC\0\x01";
pub const FOOTER_MAGIC: [u8; 8] = *b"SPKVECF\x01";
/// v1 format: packed segment and optional HNSW graph (no persisted quantization sections).
pub const FILE_VERSION_V1: u32 = 1;
/// v2 format: v1 layout plus optional persisted quantization metadata and payload sections.
pub const FILE_VERSION_V2: u32 = 2;
pub(super) const FILE_VERSION_V3: u32 = 3;
/// Base format version (v1); retained for compatibility with callers and v1 config hashes.
pub const FILE_VERSION: u32 = FILE_VERSION_V1;
const HEADER: usize = 64;
const FOOTER: usize = 32;
const ALIGN: usize = 64;

/// Files are read in place only on little-endian targets.
pub(crate) const SUPPORTED: bool = cfg!(target_endian = "little");

mod sealed {
    pub trait Sealed {}
    impl Sealed for u8 {}
    impl Sealed for u16 {}
    impl Sealed for u32 {}
    impl Sealed for u64 {}
    impl Sealed for f32 {}
    impl Sealed for [u64; 3] {}
    impl Sealed for [f64; 3] {}
}

/// Plain values a section can hold.
pub trait Pod: sealed::Sealed + Copy + Send + Sync + 'static {}
impl Pod for u8 {}
impl Pod for u16 {}
impl Pod for u32 {}
impl Pod for u64 {}
impl Pod for f32 {}
impl Pod for [u64; 3] {}
impl Pod for [f64; 3] {}

/// An immutable view into shared storage. Only `Mapped::slice` can create
/// file-backed views, after validating bounds, alignment and endianness.
pub struct MappedSlice<T: Pod>(Backing<T>);

enum Backing<T: Pod> {
    File {
        raw: Option<Arc<std::fs::File>>,
        map: Arc<memmap2::Mmap>,
        off: usize,
        len: usize,
    },
    Retained {
        values: Vec<T>,
        _lease: Arc<sparkles_budget::MemoryLease>,
    },
}

/// A slice of values in memory or in a mapped file.
pub enum Slice<T: Pod> {
    Owned(Vec<T>),
    /// A shared view. Use [`Slice::is_mapped`] to check for a file mapping.
    Mapped(MappedSlice<T>),
}

impl<T: Pod> Default for Slice<T> {
    fn default() -> Self {
        Slice::Owned(Vec::new())
    }
}

impl<T: Pod> std::ops::Deref for Slice<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        match self {
            Slice::Owned(v) | Slice::Mapped(MappedSlice(Backing::Retained { values: v, .. })) => v,
            // SAFETY: the private `Backing::File` is constructed only by
            // `Mapped::slice::<T>`: `Mapped::open` validated section byte bounds within the
            // non-empty mapping and little-endian support (`SUPPORTED`), and `Mapped::slice`
            // validated `T` alignment and byte-length divisibility by `size_of::<T>()`.
            // `T: Pod` is sealed to plain numeric types/arrays with no invalid bit patterns,
            // and the mapping lives as long as `map`; relies on the standard `memmap2`
            // assumption that neither external writers nor other writers in this process
            // modify or truncate the backing file while the mapping is live.
            Slice::Mapped(MappedSlice(Backing::File { map, off, len, .. })) => unsafe {
                std::slice::from_raw_parts(map.as_ptr().add(*off).cast::<T>(), *len)
            },
        }
    }
}

impl<T: Pod> Slice<T> {
    pub(super) fn retain(&mut self, lease: &Arc<sparkles_budget::MemoryLease>) {
        if let Slice::Owned(values) = self {
            *self = Slice::Mapped(MappedSlice(Backing::Retained {
                values: std::mem::take(values),
                _lease: lease.clone(),
            }));
        }
    }

    pub fn is_mapped(&self) -> bool {
        matches!(self, Slice::Mapped(MappedSlice(Backing::File { .. })))
    }

    /// Bytes held in memory (0 when mapped).
    pub fn heap_bytes(&self) -> u64 {
        match self {
            Slice::Owned(v) | Slice::Mapped(MappedSlice(Backing::Retained { values: v, .. })) => {
                (v.capacity() * size_of::<T>()) as u64
            }
            Slice::Mapped(_) => 0,
        }
    }
}

fn bytes_of<T: Pod>(v: &[T]) -> &[u8] {
    // SAFETY: `Pod` is sealed to `u32`, `u64`, `f32`, and `[u64; 3]`, which have no
    // uninitialized padding bytes; `v` is a live slice of `size_of_val(v)` bytes.
    unsafe { std::slice::from_raw_parts(v.as_ptr().cast::<u8>(), std::mem::size_of_val(v)) }
}

/// CRC-32 (IEEE) of the concatenated parts.
fn crc32(parts: &[&[u8]]) -> u32 {
    let mut c = flate2::Crc::new();
    for p in parts {
        c.update(p);
    }
    c.sum()
}

/// What a file must match to be used: the configuration's build hash and the
/// generation's base commit, quad and term counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    pub config_hash: u64,
    pub base_seq: u64,
    pub quads: u64,
    pub terms: u64,
}

impl Identity {
    /// The identity of the generation in `dir` (base commit from its `commit.json`, 0
    /// without one).
    pub fn of(dir: &Path, quads: u64, terms: u64, config_hash: u64) -> Identity {
        let base_seq = crate::commit::read_gen_commit(dir)
            .ok()
            .flatten()
            .map_or(0, |(_, c, _)| c.seq);
        Identity {
            config_hash,
            base_seq,
            quads,
            terms,
        }
    }
}

/// The directory of a generation's vector index files.
pub fn dir_of(gen_dir: &Path) -> PathBuf {
    gen_dir.join(DIR)
}

/// The file of index `name` in `dir`.
pub fn file_of(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.{EXT}"))
}

/// Why a file cannot be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    Missing,
    Unusable(String),
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Problem::Missing => f.write_str("missing"),
            Problem::Unusable(m) => f.write_str(m),
        }
    }
}

/// A section to write: its bytes.
pub struct Out<'a>(pub &'a [u8]);

impl<'a> Out<'a> {
    pub fn of<T: Pod>(v: &'a [T]) -> Out<'a> {
        Out(bytes_of(v))
    }
}

fn pad(n: usize) -> usize {
    n.div_ceil(ALIGN) * ALIGN
}

/// Error returned by [`write_version_status`], distinguishing pre-rename failures
/// (`published == false`) from post-rename directory-sync failures (`published == true`).
#[derive(Debug)]
pub(crate) struct WriteError {
    pub(crate) err: crate::error::Error,
    pub(crate) published: bool,
}

/// Write `path` durably in v1 format (a synced temporary file renamed over it, then the
/// directory synced). The first two sections after `meta` (ids) are covered by the open
/// checksum.
pub fn write(path: &Path, ident: &Identity, rows: u64, sections: &[Out<'_>]) -> Result<()> {
    write_version(path, FILE_VERSION_V1, ident, rows, sections)
}

/// Write `path` durably with an explicit format `version` ([`FILE_VERSION_V1`] or
/// [`FILE_VERSION_V2`] or v3).
pub fn write_version(
    path: &Path,
    version: u32,
    ident: &Identity,
    rows: u64,
    sections: &[Out<'_>],
) -> Result<()> {
    write_version_status(path, version, ident, rows, sections).map_err(|e| e.err)
}

/// Write `path` durably with an explicit format `version`, reporting whether `rename`
/// already published the file before any error occurred.
pub(crate) fn write_version_status(
    path: &Path,
    version: u32,
    ident: &Identity,
    rows: u64,
    sections: &[Out<'_>],
) -> std::result::Result<(), WriteError> {
    let pre_err = |err: crate::error::Error| WriteError {
        err,
        published: false,
    };
    let n = sections.len();
    let table_end = HEADER + n * 16;
    let mut offsets = Vec::with_capacity(n);
    let mut at = pad(table_end);
    for s in sections {
        offsets.push((at as u64, s.0.len() as u64));
        at = pad(at + s.0.len());
    }
    let len = at + FOOTER;
    let mut header = [0u8; HEADER];
    header[0..8].copy_from_slice(&MAGIC);
    header[8..12].copy_from_slice(&version.to_le_bytes());
    header[12..16].copy_from_slice(&(n as u32).to_le_bytes());
    header[16..24].copy_from_slice(&rows.to_le_bytes());
    header[24..32].copy_from_slice(&ident.config_hash.to_le_bytes());
    header[32..40].copy_from_slice(&ident.base_seq.to_le_bytes());
    header[40..48].copy_from_slice(&ident.quads.to_le_bytes());
    header[48..56].copy_from_slice(&ident.terms.to_le_bytes());
    let hcrc = crc32(&[&header[0..56]]);
    header[56..60].copy_from_slice(&hcrc.to_le_bytes());
    let mut table = Vec::with_capacity(n * 16);
    for (o, l) in &offsets {
        table.extend_from_slice(&o.to_le_bytes());
        table.extend_from_slice(&l.to_le_bytes());
    }
    let head_crc = {
        let mut parts: Vec<&[u8]> = vec![&header, &table];
        parts.extend(sections.iter().take(2).map(|s| s.0));
        crc32(&parts)
    };
    let mut c = flate2::Crc::new();
    for s in sections.iter().skip(2) {
        c.update(s.0);
    }
    let rest_crc = c.sum();
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| pre_err(e.into()))?;
    }
    let tmp = path.with_extension(format!("{EXT}.tmp"));
    let r = (|| -> Result<()> {
        let f = std::fs::File::create(&tmp)?;
        let mut w = std::io::BufWriter::with_capacity(1 << 20, f);
        w.write_all(&header)?;
        w.write_all(&table)?;
        let mut pos = table_end;
        let zeros = [0u8; ALIGN];
        for (s, (o, _)) in sections.iter().zip(&offsets) {
            w.write_all(&zeros[..*o as usize - pos])?;
            w.write_all(s.0)?;
            pos = *o as usize + s.0.len();
        }
        w.write_all(&zeros[..pad(pos) - pos])?;
        let mut footer = [0u8; FOOTER];
        footer[0..4].copy_from_slice(&head_crc.to_le_bytes());
        footer[4..8].copy_from_slice(&rest_crc.to_le_bytes());
        footer[8..16].copy_from_slice(&(len as u64).to_le_bytes());
        footer[16..24].copy_from_slice(&rows.to_le_bytes());
        footer[24..32].copy_from_slice(&FOOTER_MAGIC);
        w.write_all(&footer)?;
        let f = w.into_inner().map_err(|e| e.into_error())?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = r {
        let _ = std::fs::remove_file(&tmp);
        return Err(pre_err(e));
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(pre_err(e.into()));
    }
    crate::store::sync_dir(path.parent().unwrap_or(Path::new("."))).map_err(|err| WriteError {
        err,
        published: true,
    })
}

fn raw_path(path: &Path, digest: &[u8]) -> PathBuf {
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    let key = digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    path.with_file_name(format!("{name}.{key}.spkv.raw"))
}

pub(super) fn publish_raw(path: &Path, values: &[f32]) -> Result<[u8; 32]> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let bytes = bytes_of(values);
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(raw_path(path, &digest)).map_err(|e| e.error)?;
    if let Err(e) = crate::store::sync_dir(dir) {
        discard_unpublished_raw(path, &digest);
        return Err(e);
    }
    Ok(digest)
}

impl Slice<f32> {
    pub(super) fn cold(&self) -> bool {
        matches!(
            self,
            Self::Mapped(MappedSlice(Backing::File { raw: Some(_), .. }))
        )
    }

    pub(super) fn read_row<'a>(
        &'a self,
        start: usize,
        len: usize,
        buf: &'a mut [f32],
    ) -> Result<&'a [f32]> {
        #[cfg(unix)]
        if let Self::Mapped(MappedSlice(Backing::File {
            raw: Some(file), ..
        })) = self
        {
            use std::os::unix::fs::FileExt;
            let row = &mut buf[..len];
            // SAFETY: all f32 bit patterns are valid. The exclusive byte
            // view covers exactly this initialized buffer. v3 is little endian.
            let bytes = unsafe {
                std::slice::from_raw_parts_mut(
                    row.as_mut_ptr().cast::<u8>(),
                    std::mem::size_of_val(row),
                )
            };
            file.read_exact_at(bytes, (start as u64) * 4)?;
            return Ok(row);
        }
        let _ = buf;
        Ok(&self[start..start + len])
    }
}

/// A mapped and checked file.
pub struct Mapped {
    pub(super) raw: Option<Slice<f32>>,
    map: Arc<memmap2::Mmap>,
    pub version: u32,
    pub rows: u64,
    table: Vec<(usize, usize)>,
}

/// Called under the publication lock. A failed rebuild may have restored
/// the very same companion that the existing hot file still references.
/// Leave it alone if we cannot establish what the old publication owns.
pub(super) fn discard_unpublished_raw(path: &Path, digest: &[u8; 32]) {
    match Mapped::file(path).and_then(|f| Mapped::open_hot(&f, None, false)) {
        Err(Problem::Missing) => {}
        Ok(hot) if hot.version != FILE_VERSION_V3 => {}
        Ok(hot)
            if hot
                .slice::<u8>(3)
                .is_some_and(|d| d.len() == 32 && &*d != digest) => {}
        _ => return,
    }
    let _ = std::fs::remove_file(raw_path(path, digest));
}

#[cfg(test)]
thread_local! {
    pub(super) static BEFORE_RAW_OPEN: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

impl Mapped {
    /// Map and check `path`; with `ident`, it must belong to that generation and
    /// configuration; with `verify_data`, every section's checksum is verified.
    pub fn open(
        path: &Path,
        ident: Option<&Identity>,
        verify_data: bool,
    ) -> std::result::Result<Mapped, Problem> {
        Self::open_file(path, &Self::file(path)?, ident, verify_data)
    }

    pub(super) fn file(path: &Path) -> std::result::Result<std::fs::File, Problem> {
        std::fs::File::open(path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => Problem::Missing,
            _ => Problem::Unusable(format!("cannot be read: {e}")),
        })
    }

    fn open_hot(
        f: &std::fs::File,
        ident: Option<&Identity>,
        verify_data: bool,
    ) -> std::result::Result<Mapped, Problem> {
        let bad = |m: &str| Problem::Unusable(m.to_string());
        // SAFETY: read-only mapping relying on the standard `memmap2` assumption that
        // neither external writers nor other writers in this process modify or truncate
        // the backing file while the mapping is live (`Mapped::open` does not prevent
        // concurrent modification; Sparkles-managed vector files satisfy its side by
        // staging to a temporary path and renaming once without in-place mutation).
        let map = unsafe { memmap2::Mmap::map(f) }
            .map_err(|e| Problem::Unusable(format!("cannot be mapped: {e}")))?;
        let n = map.len();
        if n < HEADER + FOOTER || !SUPPORTED {
            return Err(bad("truncated"));
        }
        let u32_at = |i: usize| u32::from_le_bytes(map[i..i + 4].try_into().unwrap());
        let u64_at = |i: usize| u64::from_le_bytes(map[i..i + 8].try_into().unwrap());
        if map[0..8] != MAGIC || u32_at(56) != crc32(&[&map[0..56]]) {
            return Err(bad("damaged header"));
        }
        let version = u32_at(8);
        if !(FILE_VERSION_V1..=FILE_VERSION_V3).contains(&version) {
            return Err(Problem::Unusable(format!(
                "format version {version} (this build reads {FILE_VERSION_V1}..={FILE_VERSION_V3})"
            )));
        }
        let f0 = n - FOOTER;
        if map[f0 + 24..n] != FOOTER_MAGIC {
            return Err(bad("damaged or missing footer (truncated?)"));
        }
        if u64_at(f0 + 8) != n as u64 {
            return Err(bad("truncated or extended"));
        }
        let rows = u64_at(16);
        if u64_at(f0 + 16) != rows {
            return Err(bad("header and footer disagree"));
        }
        let sections = u32_at(12) as usize;
        let table_end = HEADER + sections * 16;
        if table_end > f0 {
            return Err(bad("section table out of bounds"));
        }
        let mut table = Vec::with_capacity(sections);
        let mut spans: Vec<(usize, usize)> = Vec::with_capacity(sections);
        for i in 0..sections {
            let (Some(o), Some(l)) = (
                usize::try_from(u64_at(HEADER + i * 16)).ok(),
                usize::try_from(u64_at(HEADER + i * 16 + 8)).ok(),
            ) else {
                return Err(bad("section out of bounds"));
            };
            let Some(end) = o.checked_add(l) else {
                return Err(bad("section out of bounds"));
            };
            if !o.is_multiple_of(ALIGN) || o < table_end || end > f0 {
                return Err(bad("section out of bounds"));
            }
            table.push((o, l));
            spans.push((o, end));
        }
        spans.sort_unstable();
        if spans.windows(2).any(|w| w[0].1 > w[1].0) {
            return Err(bad("overlapping sections"));
        }
        let mut parts: Vec<&[u8]> = vec![&map[0..table_end]];
        parts.extend(table.iter().take(2).map(|&(o, l)| &map[o..o + l]));
        if crc32(&parts) != u32_at(f0) {
            return Err(bad("checksum mismatch"));
        }
        // Always verify v2 payload checksums on open so corrupted quantized payloads (PQ
        // codes/centroids, BQ means/codes/padding bits, F16 codes) are caught immediately.
        if verify_data || version >= FILE_VERSION_V2 {
            let rest: Vec<&[u8]> = table.iter().skip(2).map(|&(o, l)| &map[o..o + l]).collect();
            if crc32(&rest) != u32_at(f0 + 4) {
                return Err(bad("data checksum mismatch"));
            }
        }
        if let Some(id) = ident {
            if u64_at(24) != id.config_hash {
                return Err(bad("built for another configuration"));
            }
            if (u64_at(32), u64_at(40), u64_at(48)) != (id.base_seq, id.quads, id.terms) {
                return Err(bad("built for another generation"));
            }
        }
        Ok(Mapped {
            raw: None,
            map: Arc::new(map),
            version,
            rows,
            table,
        })
    }

    pub(super) fn open_file(
        path: &Path,
        file: &std::fs::File,
        ident: Option<&Identity>,
        verify_data: bool,
    ) -> std::result::Result<Mapped, Problem> {
        let mut hot = Self::open_hot(file, ident, verify_data)?;
        if hot.version == FILE_VERSION_V3 {
            let bad = |m: &str| Problem::Unusable(m.to_string());
            let table = &hot.table;
            let map = &hot.map;
            let &(meta, len) = table.first().ok_or_else(|| bad("missing v3 metadata"))?;
            let &(offset, 32) = table.get(3).ok_or_else(|| bad("missing raw digest"))? else {
                return Err(bad("bad raw digest length"));
            };
            if len < 8 {
                return Err(bad("short v3 metadata"));
            }
            let bytes = hot
                .rows
                .checked_mul(u64::from_le_bytes(map[meta..meta + 8].try_into().unwrap()))
                .and_then(|n| n.checked_mul(4))
                .filter(|n| *n != 0)
                .ok_or_else(|| bad("raw length overflow"))?;
            let digest = &map[offset..offset + 32];
            #[cfg(test)]
            if let Some(hook) = BEFORE_RAW_OPEN.take() {
                hook();
            }
            let file = std::fs::File::open(raw_path(path, digest))
                .map_err(|_| bad("missing raw companion"))?;
            if file
                .metadata()
                .map_err(|_| bad("unreadable raw companion"))?
                .len()
                != bytes
            {
                return Err(bad("wrong raw companion length"));
            }
            // SAFETY: as for the hot file, writers publish by rename and
            // never mutate or truncate this inode. Exact scans borrow the
            // mapping and ANN reranks pin the same descriptor for pread.
            let data = unsafe { memmap2::Mmap::map(&file) }
                .map_err(|_| bad("cannot map raw companion"))?;
            if Sha256::digest(&data[..])[..] != *digest {
                return Err(bad("raw companion checksum mismatch"));
            }
            #[cfg(unix)]
            let _ = data.advise(memmap2::Advice::Random);
            hot.raw = Some(Slice::Mapped(MappedSlice(Backing::File {
                raw: Some(Arc::new(file)),
                len: data.len() / 4,
                off: 0,
                map: Arc::new(data),
            })));
        }
        Ok(hot)
    }

    pub fn sections(&self) -> usize {
        self.table.len()
    }

    /// Bytes of the file.
    pub fn file_len(&self) -> u64 {
        self.map.len() as u64
    }

    /// Section `i` as values of `T` (`None`: out of range or misaligned).
    pub fn slice<T: Pod>(&self, i: usize) -> Option<Slice<T>> {
        let &(off, len) = self.table.get(i)?;
        let size = std::mem::size_of::<T>();
        if !len.is_multiple_of(size)
            || !(self.map.as_ptr() as usize + off).is_multiple_of(std::mem::align_of::<T>())
        {
            return None;
        }
        Some(Slice::Mapped(MappedSlice(Backing::File {
            raw: None,
            map: self.map.clone(),
            off,
            len: len / size,
        })))
    }
}

// Called under the same generation file lock as publication and removal.
// Only unlink companions for this exact name after the new hot file is
// durable. Open readers retain both their mapping and file descriptor.
pub(super) fn retire_raw(path: &Path, keep: Option<&[u8; 32]>) {
    let (Some(dir), Some(name)) = (path.parent(), path.file_stem().and_then(|n| n.to_str())) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let keep = keep.map(|digest| raw_path(path, digest));
    let prefix = format!("{name}.");
    for e in entries.flatten() {
        let file = e.file_name();
        let Some(hex) = file
            .to_str()
            .and_then(|n| n.strip_prefix(&prefix))
            .and_then(|n| n.strip_suffix(".spkv.raw"))
        else {
            continue;
        };
        if hex.len() == 64
            && hex.bytes().all(|b| b.is_ascii_hexdigit())
            && keep.as_ref() != Some(&e.path())
        {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Remove a generation's vector index files (all of them with `name` = `None`).
pub fn remove(dir: &Path, name: Option<&str>) {
    match name {
        Some(n) => {
            let path = file_of(dir, n);
            let absent = match std::fs::remove_file(&path) {
                Ok(()) => true,
                Err(e) => e.kind() == std::io::ErrorKind::NotFound,
            };
            if absent && crate::store::sync_dir(dir).is_ok() {
                retire_raw(&path, None);
            }
        }
        None => {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_damage() {
        let d = tempfile::tempdir().unwrap();
        let p = file_of(d.path(), "x");
        let id = Identity {
            config_hash: 7,
            base_seq: 3,
            quads: 10,
            terms: 20,
        };
        let meta = [1u64, 2, 3];
        let ids = [[1u64, 2, 3], [4, 5, 6]];
        let data = [1.0f32, 2.0, 3.0];
        write(&p, &id, 2, &[Out::of(&meta), Out::of(&ids), Out::of(&data)]).unwrap();
        let m = Mapped::open(&p, Some(&id), true).unwrap();
        assert_eq!(m.rows, 2);
        assert_eq!(&*m.slice::<[u64; 3]>(1).unwrap(), &ids);
        assert_eq!(&*m.slice::<f32>(2).unwrap(), &data);
        let other = Identity { base_seq: 4, ..id };
        assert!(matches!(
            Mapped::open(&p, Some(&other), false),
            Err(Problem::Unusable(_))
        ));
        // a flipped id byte fails the open checksum
        let mut b = std::fs::read(&p).unwrap();
        let (o, _) = m.table[1];
        b[o] ^= 1;
        std::fs::write(&p, &b).unwrap();
        assert!(Mapped::open(&p, None, false).is_err());
        b.truncate(b.len() - 3);
        std::fs::write(&p, &b).unwrap();
        assert!(Mapped::open(&p, None, false).is_err());
        assert_eq!(
            Mapped::open(&d.path().join("none"), None, false).err(),
            Some(Problem::Missing)
        );
    }

    #[test]
    fn v1_v2_and_unknown_version_refusal() {
        let d = tempfile::tempdir().unwrap();
        let id = Identity {
            config_hash: 11,
            base_seq: 2,
            quads: 5,
            terms: 9,
        };
        let meta = [1u64, 2, 3];
        let ids = [[1u64, 2, 3]];
        let bytes_sec = [10u8, 20, 30, 40];
        let u16_sec = [1u16, 2, 3, 4];

        let p1 = file_of(d.path(), "v1");
        write_version(
            &p1,
            FILE_VERSION_V1,
            &id,
            1,
            &[Out::of(&meta), Out::of(&ids)],
        )
        .unwrap();
        let m1 = Mapped::open(&p1, Some(&id), true).unwrap();
        assert_eq!(m1.version, FILE_VERSION_V1);

        let p2 = file_of(d.path(), "v2");
        write_version(
            &p2,
            FILE_VERSION_V2,
            &id,
            1,
            &[
                Out::of(&meta),
                Out::of(&ids),
                Out::of(&bytes_sec),
                Out::of(&u16_sec),
            ],
        )
        .unwrap();
        let m2 = Mapped::open(&p2, Some(&id), true).unwrap();
        assert_eq!(m2.version, FILE_VERSION_V2);
        assert_eq!(&*m2.slice::<u8>(2).unwrap(), &bytes_sec);
        assert_eq!(&*m2.slice::<u16>(3).unwrap(), &u16_sec);

        // Refuse unknown versions, including the largest u32, with a version error.
        for bad_ver in [0u32, 4, 99, u32::MAX] {
            let pb = file_of(d.path(), &format!("bad_{bad_ver}"));
            write_version(&pb, bad_ver, &id, 1, &[Out::of(&meta), Out::of(&ids)]).unwrap();
            // Only the store decides to rebuild. Both reader modes must
            // leave an unsupported sidecar untouched.
            let before = std::fs::read(&pb).unwrap();
            let err = Mapped::open(&pb, Some(&id), false).err().unwrap();
            assert_eq!(
                Mapped::open(&pb, Some(&id), true).err().as_ref(),
                Some(&err)
            );
            assert_eq!(std::fs::read(&pb).unwrap(), before);
            assert!(
                matches!(err, Problem::Unusable(ref s) if s.contains(&format!("format version {bad_ver}"))),
                "unexpected error for version {bad_ver}: {err:?}"
            );
        }

        // Overlapping sections (even with recomputed checksums) are cleanly refused.
        let mut raw = std::fs::read(&p2).unwrap();
        // Point section 3 at the exact same offset/len as section 2.
        let sec2_entry = raw[HEADER + 2 * 16..HEADER + 3 * 16].to_vec();
        raw[HEADER + 3 * 16..HEADER + 4 * 16].copy_from_slice(&sec2_entry);
        let table_end = HEADER + 4 * 16;
        let f0 = raw.len() - FOOTER;
        let s0_off = u64::from_le_bytes(raw[HEADER..HEADER + 8].try_into().unwrap()) as usize;
        let s0_len = u64::from_le_bytes(raw[HEADER + 8..HEADER + 16].try_into().unwrap()) as usize;
        let s1_off = u64::from_le_bytes(raw[HEADER + 16..HEADER + 24].try_into().unwrap()) as usize;
        let s1_len = u64::from_le_bytes(raw[HEADER + 24..HEADER + 32].try_into().unwrap()) as usize;
        let new_hcrc = crc32(&[
            &raw[0..table_end],
            &raw[s0_off..s0_off + s0_len],
            &raw[s1_off..s1_off + s1_len],
        ]);
        raw[f0..f0 + 4].copy_from_slice(&new_hcrc.to_le_bytes());
        let p_ov = file_of(d.path(), "overlap");
        std::fs::write(&p_ov, &raw).unwrap();
        assert!(matches!(
            Mapped::open(&p_ov, Some(&id), false),
            Err(Problem::Unusable(ref s)) if s.contains("overlapping")
        ));
    }
}
