//! The file of a kept projection (spec U11, item 142), so that a restart does not compute
//! it again.
//!
//! A persistent store keeps one file per index and method,
//! `gen-NNNN/vectors/<index>.<method>.spkp`, beside the index's own file. It holds term ids,
//! which only its generation can read, so it goes away with the generation at a compaction.
//! It is derived data. Backups and replicas leave the `vectors` directory out, and a file
//! that cannot be used means that the projection is computed again.
//!
//! The layout is little-endian and has no padding:
//!
//! ```text
//! 0   magic  b"SPKPROJ\0"
//! 8   u32    file format version (FILE_VERSION)
//! 12  u32    length of the header
//! 16  JSON   the header (`Header`)
//!     u64    the subject of each point, strictly increasing
//!     f32    x and y per point
//!     u32    class index per point, NO_CLASS for none
//!     u32    sampling priority per point
//!     u64    the classes
//!     u64    points per class
//!     u32    CRC-32 of every byte before it
//! ```
//!
//! [`load`] refuses an unknown version before it looks at anything after it, and checks
//! the file's length against the header's counts before it allocates. A file is written to
//! a temporary name, synced and renamed.

use super::Metric;
use super::projection::{NO_CLASS, Projection, ProjectionMethod};
use crate::store::Snapshot;
use serde::{Deserialize, Serialize};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

pub const EXT: &str = "spkp";
pub const MAGIC: [u8; 8] = *b"SPKPROJ\0";
pub const FILE_VERSION: u32 = 1;
/// The longest header read.
const MAX_HEADER: u64 = 1 << 20;

/// The state a projection was read from. Every member must match for a file to be used:
/// sequence numbers repeat between branches, clones and restored copies, and a commit lost
/// in a crash leaves its number to the next one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Identity {
    pub dataset: uuid::Uuid,
    pub branch: uuid::Uuid,
    pub generation: String,
    pub commit: u64,
    pub timestamp_ms: i64,
    pub inserted: u64,
    pub deleted: u64,
    pub quads: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Header {
    identity: Identity,
    index: String,
    method: ProjectionMethod,
    predicate: String,
    metric: Metric,
    dimension: usize,
    vectors: u64,
    points: u64,
    classes: u64,
    /// the bits of the two `f64` shares, which JSON numbers need not keep
    explained: [u64; 2],
    built_ms: f64,
}

/// What the index must be for a file to be used.
pub struct Expect<'a> {
    pub identity: &'a Identity,
    pub index: &'a str,
    pub method: ProjectionMethod,
    pub predicate: &'a str,
    pub metric: Metric,
    pub dimension: usize,
}

/// Why a file is not used.
#[derive(Debug, PartialEq, Eq)]
pub enum Problem {
    Missing,
    /// written by a version of the format this build does not know
    Version(u32),
    /// of another state or index configuration
    Other,
    Damaged(String),
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Problem::Missing => f.write_str("missing"),
            Problem::Version(v) => {
                write!(f, "format version {v} (this build reads {FILE_VERSION})")
            }
            Problem::Other => f.write_str("made for another state or configuration"),
            Problem::Damaged(m) => f.write_str(m),
        }
    }
}

impl From<std::io::Error> for Problem {
    fn from(e: std::io::Error) -> Problem {
        match e.kind() {
            std::io::ErrorKind::NotFound => Problem::Missing,
            std::io::ErrorKind::UnexpectedEof => Problem::Damaged("truncated".into()),
            _ => Problem::Damaged(format!("cannot be read: {e}")),
        }
    }
}

/// The file of index `index`'s projection by `method` in a `vectors` directory.
pub fn file_of(dir: &Path, index: &str, method: ProjectionMethod) -> PathBuf {
    dir.join(format!("{index}.{}.{EXT}", method.name()))
}

/// Remove the projections of index `index`.
pub fn remove(dir: &Path, index: &str) {
    for m in [ProjectionMethod::Pca, ProjectionMethod::Neighbours] {
        let _ = std::fs::remove_file(file_of(dir, index, m));
    }
}

/// Adds every byte that passes to a CRC-32.
struct Summed<T> {
    inner: T,
    crc: flate2::Crc,
}

impl<W: Write> Write for Summed<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.crc.update(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

impl<R: Read> Read for Summed<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.crc.update(&buf[..n]);
        Ok(n)
    }
}

/// Write `p` to `path` durably. The directory must exist, so that a write never brings
/// back the directory of a removed generation.
pub fn write(path: &Path, identity: &Identity, p: &Projection) -> crate::error::Result<()> {
    let header = serde_json::to_vec(&Header {
        identity: identity.clone(),
        index: p.index.clone(),
        method: p.method,
        predicate: p.predicate.clone(),
        metric: p.metric,
        dimension: p.dimension,
        vectors: p.vectors,
        points: p.len() as u64,
        classes: p.class_ids.len() as u64,
        explained: p.explained.map(f64::to_bits),
        built_ms: p.built_ms,
    })
    .map_err(|e| crate::error::Error::invalid(format!("projection header: {e}")))?;
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut tmp = tempfile::Builder::new()
        .prefix(".projection-")
        .suffix(".tmp")
        .tempfile_in(dir)?;
    {
        let mut w = Summed {
            inner: BufWriter::with_capacity(1 << 20, tmp.as_file_mut()),
            crc: flate2::Crc::new(),
        };
        w.write_all(&MAGIC)?;
        w.write_all(&FILE_VERSION.to_le_bytes())?;
        w.write_all(&(header.len() as u32).to_le_bytes())?;
        w.write_all(&header)?;
        for s in &p.subjects {
            w.write_all(&s.to_le_bytes())?;
        }
        for [x, y] in &p.xy {
            w.write_all(&x.to_le_bytes())?;
            w.write_all(&y.to_le_bytes())?;
        }
        for v in p.classes.iter().chain(&p.priority) {
            w.write_all(&v.to_le_bytes())?;
        }
        for v in p.class_ids.iter().chain(&p.class_counts) {
            w.write_all(&v.to_le_bytes())?;
        }
        let sum = w.crc.sum();
        w.inner.write_all(&sum.to_le_bytes())?;
        w.inner.flush()?;
    }
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    crate::store::sync_dir(dir)
}

/// Why [`load`] answers no projection: the file cannot be used, or the caller stopped the
/// read, by a refusal of its bytes, a cancellation or a deadline.
#[derive(Debug)]
pub enum Failure {
    File(Problem),
    Stopped(crate::error::Error),
}

impl From<Problem> for Failure {
    fn from(p: Problem) -> Failure {
        Failure::File(p)
    }
}

impl From<std::io::Error> for Failure {
    fn from(e: std::io::Error) -> Failure {
        Failure::File(e.into())
    }
}

/// Stops a long read with its error, between two pieces of a column.
type Check<'a> = &'a (dyn Fn() -> crate::error::Result<()> + Sync);

/// The most values of a column decoded at once.
pub const PIECE: usize = 8192;

/// Pass `n` values of `N` bytes to `each` in pieces of at most [`PIECE`], so that the
/// reader itself holds one piece. `check` is called before every piece.
fn pieces<const N: usize, T>(
    r: &mut impl Read,
    n: usize,
    check: Check<'_>,
    of: impl Fn([u8; N]) -> T,
    mut each: impl FnMut(T),
) -> Result<(), Failure> {
    let mut buf = vec![0u8; N * n.min(PIECE)];
    let mut left = n;
    while left > 0 {
        check().map_err(Failure::Stopped)?;
        let k = left.min(PIECE);
        r.read_exact(&mut buf[..k * N])?;
        for c in buf[..k * N].as_chunks::<N>().0 {
            each(of(*c));
        }
        left -= k;
    }
    Ok(())
}

struct Opened {
    file: Summed<BufReader<std::fs::File>>,
    header: Header,
}

/// Open `path` as far as its header, and check its length against the header's counts.
fn open(path: &Path) -> Result<Opened, Problem> {
    let file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let mut r = Summed {
        inner: BufReader::with_capacity(1 << 20, file),
        crc: flate2::Crc::new(),
    };
    let mut start = [0u8; 16];
    r.read_exact(&mut start)?;
    if start[..8] != MAGIC {
        return Err(Problem::Damaged("not a projection file".into()));
    }
    let u32_at = |i: usize| u32::from_le_bytes(start[i..i + 4].try_into().expect("four bytes"));
    if u32_at(8) != FILE_VERSION {
        return Err(Problem::Version(u32_at(8)));
    }
    let hl = u64::from(u32_at(12));
    if hl > MAX_HEADER || hl > len {
        return Err(Problem::Damaged("header out of bounds".into()));
    }
    let mut header = vec![0u8; hl as usize];
    r.read_exact(&mut header)?;
    let header: Header = serde_json::from_slice(&header)
        .map_err(|e| Problem::Damaged(format!("damaged header: {e}")))?;
    let body = header
        .points
        .checked_mul(super::projection::BYTES_PER_POINT)
        .and_then(|b| b.checked_add(header.classes.checked_mul(16)?))
        .and_then(|b| b.checked_add(16 + hl + 4));
    if body != Some(len) {
        return Err(Problem::Damaged("truncated or extended".into()));
    }
    Ok(Opened { file: r, header })
}

/// The columns of a file, kept as they are read.
struct Columns {
    subjects: Vec<u64>,
    xy: Vec<[f32; 2]>,
    classes: Vec<u32>,
    priority: Vec<u32>,
    class_ids: Vec<u64>,
    class_counts: Vec<u64>,
}

impl Columns {
    fn of(points: usize, classes: usize) -> Columns {
        Columns {
            subjects: Vec::with_capacity(points),
            xy: Vec::with_capacity(points),
            classes: Vec::with_capacity(points),
            priority: Vec::with_capacity(points),
            class_ids: Vec::with_capacity(classes),
            class_counts: Vec::with_capacity(classes),
        }
    }
}

/// Read every column and verify the checksum and the columns' own rules. The values go to
/// `keep`. Without it, the read holds one piece of a column at a time.
fn columns(
    r: &mut Summed<BufReader<std::fs::File>>,
    header: &Header,
    check: Check<'_>,
    mut keep: Option<&mut Columns>,
) -> Result<(), Failure> {
    let (n, m) = (header.points as usize, header.classes as usize);
    let mut consistent = true;
    let mut last: Option<u64> = None;
    pieces(r, n, check, u64::from_le_bytes, |s| {
        consistent &= last.is_none_or(|l| l < s);
        last = Some(s);
        if let Some(k) = &mut keep {
            k.subjects.push(s);
        }
    })?;
    let point = |b: [u8; 8]| {
        let f = |i: usize| f32::from_le_bytes(b[i..i + 4].try_into().expect("four bytes"));
        [f(0), f(4)]
    };
    pieces(r, n, check, point, |p| {
        consistent &= p.iter().all(|v| v.is_finite());
        if let Some(k) = &mut keep {
            k.xy.push(p);
        }
    })?;
    pieces(r, n, check, u32::from_le_bytes, |c| {
        consistent &= c == NO_CLASS || (c as usize) < m;
        if let Some(k) = &mut keep {
            k.classes.push(c);
        }
    })?;
    pieces(r, n, check, u32::from_le_bytes, |v| {
        if let Some(k) = &mut keep {
            k.priority.push(v);
        }
    })?;
    pieces(r, m, check, u64::from_le_bytes, |v| {
        if let Some(k) = &mut keep {
            k.class_ids.push(v);
        }
    })?;
    pieces(r, m, check, u64::from_le_bytes, |v| {
        if let Some(k) = &mut keep {
            k.class_counts.push(v);
        }
    })?;
    let sum = r.crc.sum();
    let mut stored = [0u8; 4];
    r.inner.read_exact(&mut stored)?;
    // the checksum first: a changed byte is damage, whatever rule it also breaks
    if u32::from_le_bytes(stored) != sum {
        return Err(Problem::Damaged("checksum mismatch".into()).into());
    }
    if !consistent {
        return Err(Problem::Damaged("inconsistent columns".into()).into());
    }
    Ok(())
}

/// Load the projection of `path` when it is the one `expect` describes. `snap` must be the
/// state of `expect.identity`, since its dictionary names the points.
///
/// The file is opened once. `admit` hears the bytes that the projection holds in memory,
/// after the header proved to be the expected one and before a column is read, so a file of
/// another state is never paid for and one renamed over `path` meanwhile is never read.
/// `check` is called between the pieces of the columns.
pub fn load(
    path: &Path,
    expect: &Expect<'_>,
    snap: &Snapshot,
    admit: super::projection::Admit<'_>,
    check: Check<'_>,
) -> Result<Projection, Failure> {
    let Opened {
        mut file,
        header: h,
    } = open(path)?;
    if h.identity != *expect.identity
        || h.index != expect.index
        || h.method != expect.method
        || h.predicate != expect.predicate
        || h.metric != expect.metric
        || h.dimension != expect.dimension
    {
        return Err(Problem::Other.into());
    }
    check().map_err(Failure::Stopped)?;
    // `open` found the same sum in the file's length, so it does not overflow
    admit(h.points * super::projection::BYTES_PER_POINT + h.classes * 16)
        .map_err(Failure::Stopped)?;
    let mut c = Columns::of(h.points as usize, h.classes as usize);
    columns(&mut file, &h, check, Some(&mut c))?;
    let bounds = super::projection::bounds_of(&c.xy);
    check().map_err(Failure::Stopped)?;
    Ok(Projection {
        index: h.index,
        method: h.method,
        predicate: h.predicate,
        metric: h.metric,
        snapshot: snap.clone(),
        vectors: h.vectors,
        dimension: h.dimension,
        subjects: c.subjects,
        xy: c.xy,
        classes: c.classes,
        class_ids: c.class_ids,
        class_counts: c.class_counts,
        priority: c.priority,
        bounds,
        explained: h.explained.map(f64::from_bits),
        built_ms: h.built_ms,
        readable: Default::default(),
    })
}

/// Verify the whole of `path` without keeping its columns.
fn verify(path: &Path) -> Result<(), Problem> {
    let mut o = open(path)?;
    match columns(&mut o.file, &o.header, &|| Ok(()), None) {
        Ok(()) => Ok(()),
        Err(Failure::File(p)) => Err(p),
        Err(Failure::Stopped(e)) => Err(Problem::Damaged(e.to_string())),
    }
}

/// Check a generation's projection files (`sparkles check`): the header and length of each,
/// and with `full` the checksum and the columns, which are read in pieces and not kept.
/// Returns (file name, problem) per bad file.
pub fn check_files(gen_dir: &Path, full: bool) -> Vec<(String, String)> {
    let Ok(rd) = std::fs::read_dir(super::persist::dir_of(gen_dir)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != EXT) {
            continue;
        }
        let r = if full {
            verify(&p)
        } else {
            open(&p).map(|_| ())
        };
        if let Err(problem) = r {
            out.push((
                e.file_name().to_string_lossy().into_owned(),
                problem.to_string(),
            ));
        }
    }
    out.sort();
    out
}
