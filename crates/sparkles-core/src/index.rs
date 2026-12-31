//! Permutation indexes (QLever `CompressedRelation`-style).
//!
//! Every quad `(s, p, o, g)` is stored in several *permutations*, each a fully sorted
//! sequence of 4-column keys. A permutation file is a sequence of blocks of up to
//! [`BLOCK_ROWS`] rows. Each block stores its four columns separately
//! with LZ4-compressed delta varints or the optional `partitioned` BP01 codec. Block
//! metadata holds the first and last keys, row offset and byte range in memory.
//! A scan with a bound prefix touches only the blocks that can
//! contain it, and exact range counts need at most two block decodes.
//!
//! Since index format 3 a column is a run of independent frames, one per segment of
//! [`SEG_ROWS`] rows, and `<perm>.seg` holds each segment's first key and frame lengths
//! (spec X07 §6.5). A reader of a few rows of a block decodes only the segments that can
//! hold them, and a reader of whole blocks decodes every frame into one column. The
//! pre-release format 2, whose columns were one frame each without a `.seg` file, is no
//! longer opened, and the tests keep its writer as a reference decoder.

use crate::error::{Error, Result};
use crate::id::Id;
use crate::ioacct::IoFile;
use crate::vocab::{Bytes, write_varint};
use memmap2::Mmap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::Arc;

mod bp128;
mod patch;
pub(crate) mod ranges;
mod recipes;
pub const BLOCK_ROWS: usize = 32 * 1024;

/// Rows of a segment in the generations this build writes. The `.seg` header records the
/// size, and a reader accepts any size from [`MIN_SEG_ROWS`] to [`MAX_SEG_ROWS`] that
/// divides [`BLOCK_ROWS`].
pub const SEG_ROWS: usize = 2048;
const MIN_SEG_ROWS: usize = 512;
const MAX_SEG_ROWS: usize = 4096;

/// Whether a reader opens a segment directory of `n` rows per segment: from
/// [`MIN_SEG_ROWS`] to [`MAX_SEG_ROWS`], dividing [`BLOCK_ROWS`]. `check` uses the same rule.
pub(crate) fn supported_segment_rows(n: usize) -> bool {
    (MIN_SEG_ROWS..=MAX_SEG_ROWS).contains(&n) && BLOCK_ROWS.is_multiple_of(n)
}
const SEG_MAGIC: &[u8; 8] = b"SPKSEG01";
/// The segment header holds the magic, the segment size and the codec version.
/// Zero denotes legacy LZ4. Only `partitioned` permits the BP01 extension.
const SEG_HEADER: usize = 16;

pub(crate) fn parse_segment_header(bytes: &[u8], range: bool) -> Result<(usize, bool)> {
    if bytes.len() < SEG_HEADER || &bytes[..8] != SEG_MAGIC {
        return Err(Error::Corrupt("not a segment directory".into()));
    }
    let version = &bytes[12..16];
    if version != [0; 4] && (!range || version != bp128::VERSION) {
        return Err(Error::Corrupt(format!(
            "unsupported segment codec version {version:?}"
        )));
    }
    let rows = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    if !supported_segment_rows(rows) {
        return Err(Error::Corrupt(format!(
            "segment size {rows} is not supported"
        )));
    }
    Ok((rows, version == bp128::VERSION))
}

pub(crate) fn check_frame_codec(packed: bool, frame: &[u8]) -> Result<()> {
    if packed != bp128::tagged(frame) {
        return Err(Error::Corrupt(
            "unsupported or mismatched segment frame version".into(),
        ));
    }
    Ok(())
}

/// Bytes of one segment's directory entry: its first key and its frame length in each
/// column.
pub(crate) const SEG_ENTRY: usize = 32 + 16;
/// The most segments of a block a range read decodes one by one, as a share of the
/// block's segments. A range that spans more reads whole columns.
const SPARSE_SEGMENTS_DIV: usize = 4;
/// The segments of a block that readers decode one by one before they read it whole, as a
/// share of its segments.
const DENSE_SEGMENTS_DIV: usize = 4;

/// A full key to look up and the position of its answer in the caller's batch.
pub(crate) type KeyProbe = (Key, usize);
/// Probes of a sorted batch answered between two checks of its control.
pub(crate) const PROBE_CHECK_STRIDE: usize = 1024;

/// Read hints for the memory-mapped index and vocabulary files (on by default, `off` in
/// `SPARKLES_IO_HINTS` turns them off for a process).
///
/// Without hints, Linux answers a page fault on a file mapping by reading the
/// device's whole read-ahead window around the page, 128 KiB to several MiB. A point
/// lookup on a cold server faults on a few pages of a vocabulary of tens of MiB, and a
/// window around each of them, so a query that needs 30 terms read 40 MiB. With the
/// hints, the vocabulary data is mapped for random access, so a fault reads its page
/// alone, and the reads that cover many terms ask for their whole range ahead. An index
/// file is mapped for random access too, and a block column about to be decoded asks
/// the kernel for exactly its bytes and those of the block's later columns, in one
/// request, before the decoder touches them.
pub fn io_hints() -> bool {
    IO_HINTS.get()
}

/// Turn the read hints of [`io_hints`] on or off for files mapped from now on, and for
/// the ranges read from the files already mapped.
pub fn set_io_hints(on: bool) {
    IO_HINTS.set(on);
}

static IO_HINTS: EnvSwitch = EnvSwitch::new("SPARKLES_IO_HINTS");

/// A process-wide switch, on unless its environment variable says `off`, `0` or
/// `false`, and settable for tests and A/B runs.
pub(crate) struct EnvSwitch {
    var: &'static str,
    /// 0 = not read from the environment yet, 1 = on, 2 = off
    state: std::sync::atomic::AtomicU8,
}

impl EnvSwitch {
    pub(crate) const fn new(var: &'static str) -> EnvSwitch {
        EnvSwitch {
            var,
            state: std::sync::atomic::AtomicU8::new(0),
        }
    }
    pub(crate) fn get(&self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        match self.state.load(Relaxed) {
            0 => {
                let on = std::env::var(self.var).map_or(true, |v| {
                    !matches!(
                        v.trim().to_ascii_lowercase().as_str(),
                        "off" | "0" | "false"
                    )
                });
                self.set(on);
                on
            }
            v => v == 1,
        }
    }
    pub(crate) fn set(&self, on: bool) {
        self.state
            .store(if on { 1 } else { 2 }, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Map a whole file read-only for random access (see [`io_hints`]).
pub(crate) fn map_random(f: &File) -> std::io::Result<Mmap> {
    // SAFETY: Sparkles publishes index and vocabulary generation files once and never
    // modifies them in place. Assumes that no external process modifies or truncates the
    // file while mapped.
    let m = unsafe { sparkles_io::mapping::map_published(f)? };
    #[cfg(unix)]
    if io_hints() {
        // a hint only: a kernel that refuses it reads as before
        let _ = m.advise(memmap2::Advice::Random);
    }
    Ok(m)
}

#[cfg(test)]
type HintSpans = std::rc::Rc<std::cell::RefCell<Vec<(usize, usize)>>>;
#[cfg(test)]
type HintSink = (usize, HintSpans);
#[cfg(test)]
thread_local! {
    static HINT_TRACE: std::cell::RefCell<Option<HintSink>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) struct HintTrace {
    spans: HintSpans,
    previous: Option<HintSink>,
}
#[cfg(test)]
impl HintTrace {
    pub(crate) fn spans(&self) -> Vec<(usize, usize)> {
        self.spans.borrow().clone()
    }
}
#[cfg(test)]
impl Drop for HintTrace {
    fn drop(&mut self) {
        let _ = HINT_TRACE.try_with(|trace| {
            *trace.borrow_mut() = self.previous.take();
        });
    }
}

#[cfg(test)]
thread_local! {
    /// [`ReadAhead::before`] calls on this thread (for tests of warm-path overhead)
    static READ_AHEAD_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn read_ahead_fixture(blocks: usize) -> (tempfile::TempDir, PermIndex) {
    let dir = tempfile::tempdir().unwrap();
    let mut writer = PermWriter::create(dir.path(), Perm::Spo).unwrap();
    let mut random = 0x123456789abcdefu64;
    for i in 0..(blocks * BLOCK_ROWS) as u64 {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        let x = random;
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        writer.push([i, x, random, 0]).unwrap();
    }
    writer.finish(dir.path(), Perm::Spo).unwrap();
    let idx = PermIndex::open(dir.path(), Perm::Spo).unwrap();
    (dir, idx)
}

#[cfg(all(test, unix))]
pub(crate) fn read_ahead_reference(rows: usize) -> Vec<u64> {
    let mut random = 0x123456789abcdefu64;
    (0..rows)
        .map(|_| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            let value = random;
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            value
        })
        .collect()
}

/// Independent test oracle over raw attempted advice, without production coverage state.
#[cfg(test)]
pub(crate) fn advice_covers_span(spans: &[(usize, usize)], (from, to): (usize, usize)) -> bool {
    if from >= to {
        return true;
    }
    let mut sorted = spans.to_vec();
    sorted.sort_unstable();
    let mut through = from;
    for (start, end) in sorted {
        if end <= through {
            continue;
        }
        if start > through {
            return false;
        }
        through = end;
        if through >= to {
            return true;
        }
    }
    false
}

#[cfg(all(test, unix))]
pub(crate) fn advice_page_size() -> usize {
    rustix::param::page_size()
}

/// Ask the kernel to start reading `len` bytes of `m` at `off` (see [`io_hints`]).
#[inline]
pub(crate) fn will_need(file: IoFile, m: &Mmap, off: usize, len: usize) -> bool {
    #[cfg(unix)]
    if len > 0 && off <= m.len() && len <= m.len() - off && io_hints() {
        #[cfg(test)]
        let _ = HINT_TRACE.try_with(|trace| {
            if let Some((mapping, spans)) = &*trace.borrow()
                && *mapping == m.as_ptr() as usize
            {
                spans.borrow_mut().push((off, off + len));
            }
        });
        crate::ioacct::willneed(file, m.as_ptr(), off, len);
        // Linux caps a WILLNEED request's read-ahead. A single hint for an export's
        // tens of MiB leaves its tail to synchronous faults on a Random mapping.
        // Issue bounded requests so the entire requested range is covered.
        const WINDOW: usize = 256 << 10;
        for start in (off..off + len).step_by(WINDOW) {
            let _ = m.advise_range(
                memmap2::Advice::WillNeed,
                start,
                WINDOW.min(off + len - start),
            );
        }
        return true;
    }
    #[cfg(not(unix))]
    let _ = (file, m, off, len);
    false
}

pub type Key = [u64; 4];

/// Target compressed bytes requested ahead by one [`ReadAhead`] pass. Whole-block
/// progress may extend it through one next block and its coalesced gap.
pub const fn read_window() -> usize {
    4 << 20
}

/// Read-ahead of one pass over consecutive blocks of a permutation (spec X07 §5.3).
///
/// The files are mapped for random access (see [`io_hints`]), so the kernel reads nothing
/// ahead of a page fault. A pass asks for its own bytes in a window that runs ahead of it:
/// the first request covers about 1 MiB and each refill, made when the pass has used half of
/// what was requested, doubles up to [`read_window`]. A short range is read by the first
/// request alone, which overlaps the reads of its blocks as the plan-time prefetch does. A
/// long one keeps a window of reads in flight, as the kernel's read-ahead would have, and
/// a scan that stops early has requested at most the target plus one next-block extension,
/// including its coalesced gap. This counts requested bytes, not physical I/O completion.
/// The window belongs to the pass, so concurrent passes over one file share no state and the
/// mapping's advice never changes.
#[derive(Default)]
pub struct ReadAhead {
    /// Blocks before this one were examined, including decoded cache skips.
    requested: usize,
    /// Actual requested compressed byte union still ahead of this pass, as offsets in the
    /// permutation's files laid end to end.
    covered: std::collections::VecDeque<(usize, usize)>,
    /// request more when the pass reaches this block
    refill_at: usize,
    /// Target outstanding advice bytes, including existing unconsumed coverage.
    window: usize,
    #[cfg(test)]
    lookup_inspections: usize,
}

impl ReadAhead {
    const FIRST: usize = 1 << 20;

    /// The pass reads block `b` next, of the blocks up to `end`. `columns` gives the
    /// columns the pass reads of a block. Returns whether a cache miss needs current-block
    /// fallback advice. Such fallback never requests blocks beyond the one being reached.
    pub fn before(
        &mut self,
        idx: &PermIndex,
        cache: &BlockCache,
        b: usize,
        end: usize,
        columns: &dyn Fn(usize) -> ColMask,
    ) -> bool {
        #[cfg(test)]
        READ_AHEAD_CALLS.with(|n| n.set(n.get() + 1));
        if !io_hints() {
            return true;
        }
        let Some(block) = idx.blocks.get(b).filter(|_| idx.hintable()) else {
            return true;
        };
        let mut file = idx.data_file(b);
        let at = file.start + block.offset as usize;
        while self.covered.front().is_some_and(|&(_, z)| z <= at) {
            self.covered.pop_front();
        }
        if let Some((a, _)) = self.covered.front_mut() {
            *a = (*a).max(at);
        }
        if b >= self.refill_at && self.requested < end {
            self.window = if self.window == 0 {
                Self::FIRST
            } else {
                self.window.saturating_mul(2).min(read_window())
            };
            let mut used = self.covered.iter().map(|&(a, z)| z - a).sum::<usize>();
            let mut examined = 0usize;
            let mut blk = b.max(self.requested);
            // the run of bytes to ask for and the file that holds it
            let mut run: Option<(DataFile, usize, usize)> = None;
            const GAP: usize = 64 << 10;
            // Existing outstanding advice consumes the budget. The one addition that
            // crosses it may extend through one next block and a bridged gap, never
            // another full window. A separate traversal cap also bounds cached/empty
            // spans, each of which consumes at least one unit of examined work.
            while blk < end && used < self.window && examined < self.window {
                let mask = columns(blk);
                if blk >= file.end {
                    file = idx.data_file(blk);
                }
                let span = (idx.span(blk, mask)).map(|(a, z)| (file.start + a, file.start + z));
                examined = examined.saturating_add(span.map_or(1, |(a, z)| (z - a).max(1)));
                if let Some((from, to)) = span
                    && !cache.has_cols(idx, blk, mask)
                {
                    run = match run {
                        Some((f, a, z))
                            if f.start == file.start && from <= z.saturating_add(GAP) =>
                        {
                            used = used.saturating_add(to.saturating_sub(z));
                            Some((f, a, z.max(to)))
                        }
                        previous => {
                            if let Some((f, a, z)) = previous {
                                self.hint(idx, f, a, z);
                            }
                            used = used.saturating_add(to - from);
                            Some((file, from, to))
                        }
                    };
                }
                blk += 1;
            }
            if let Some((f, a, z)) = run {
                self.hint(idx, f, a, z);
            }
            self.requested = blk;
            self.refill_at = if blk >= end {
                usize::MAX
            } else {
                b.saturating_add(((blk.saturating_sub(b)) / 2).max(1))
            };
        }
        // A cached column skipped at look-ahead may have been evicted since. Only
        // actual advice, not the examined endpoint, can suppress miss-time fallback.
        let start = at - block.offset as usize;
        !idx.span(b, columns(b))
            .is_none_or(|(a, z)| self.covers(start + a, start + z))
    }

    fn covers(&mut self, from: usize, to: usize) -> bool {
        // Coverage is sorted and merged. A future interval cannot cover a hole
        // before its start, so do not walk the rest of the future window there.
        for &(start, end) in &self.covered {
            #[cfg(test)]
            {
                self.lookup_inspections += 1;
            }
            if start > from {
                return false;
            }
            if end >= to {
                return true;
            }
        }
        false
    }

    fn hint(&mut self, idx: &PermIndex, file: DataFile, from: usize, to: usize) {
        if idx.will_need(file.first, from - file.start, to - from) {
            if let Some((_, end)) = self.covered.back_mut()
                && from <= *end
            {
                *end = (*end).max(to);
            } else {
                self.covered.push_back((from, to));
            }
        }
    }
}

/// The data file that holds a block: one per permutation, or one per range of a
/// partitioned generation, whose block offsets count from the start of their own file.
#[derive(Clone, Copy)]
struct DataFile {
    /// the first block in the file, and the end of its blocks
    first: usize,
    end: usize,
    /// the bytes of the permutation's files before this one
    start: usize,
}

/// Position of each component in a quad array `[s, p, o, g]`.
pub const S: usize = 0;
pub const P: usize = 1;
pub const O: usize = 2;
pub const G: usize = 3;

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum Perm {
    Spo,
    Sop,
    Pso,
    Pos,
    Osp,
    Ops,
    Gspo,
}

impl Perm {
    pub const ALL: [Perm; 7] = [
        Perm::Spo,
        Perm::Sop,
        Perm::Pso,
        Perm::Pos,
        Perm::Osp,
        Perm::Ops,
        Perm::Gspo,
    ];

    /// Key column `i` holds quad component `order()[i]`.
    #[inline]
    pub const fn order(self) -> [usize; 4] {
        match self {
            Perm::Spo => [S, P, O, G],
            Perm::Sop => [S, O, P, G],
            Perm::Pso => [P, S, O, G],
            Perm::Pos => [P, O, S, G],
            Perm::Osp => [O, S, P, G],
            Perm::Ops => [O, P, S, G],
            Perm::Gspo => [G, S, P, O],
        }
    }

    pub const fn index(self) -> usize {
        self as usize
    }

    pub fn name(self) -> &'static str {
        match self {
            Perm::Spo => "spo",
            Perm::Sop => "sop",
            Perm::Pso => "pso",
            Perm::Pos => "pos",
            Perm::Osp => "osp",
            Perm::Ops => "ops",
            Perm::Gspo => "gspo",
        }
    }

    #[inline]
    pub fn to_key(self, quad: &[Id; 4]) -> Key {
        let o = self.order();
        [quad[o[0]].0, quad[o[1]].0, quad[o[2]].0, quad[o[3]].0]
    }

    #[inline]
    pub fn to_quad(self, key: &Key) -> [Id; 4] {
        let o = self.order();
        let mut q = [Id::UNDEF; 4];
        for i in 0..4 {
            q[o[i]] = Id(key[i]);
        }
        q
    }

    /// Which key column holds quad component `c`.
    #[inline]
    pub fn col_of(self, c: usize) -> usize {
        self.order().iter().position(|&x| x == c).unwrap()
    }
}

/// Set of key columns (bit `c` = column `c`) a reader needs from a block.
pub type ColMask = u8;
/// Every column.
pub const ALL_COLS: ColMask = 0b1111;

/// Mask of the leading key columns that decide whether a key lies in `[lo, hi]`: the
/// columns after them are bounded by 0 and `u64::MAX`, which every key satisfies.
pub fn bound_cols(lo: &Key, hi: &Key) -> ColMask {
    let n = (0..4)
        .rev()
        .find(|&c| lo[c] != 0 || hi[c] != u64::MAX)
        .map_or(0, |c| c + 1);
    ((1u16 << n) - 1) as ColMask
}

/// A decoded column, shared by the block cache and its readers.
///
/// The values live in an allocation of their own, apart from the reference count. A full
/// column is 256 KiB, and a shared slice with its counts in front would ask for 16 bytes
/// more, which mimalloc serves from its 320 KiB size class.
#[derive(Clone, Debug)]
pub struct Col(Arc<ColumnData>);

#[derive(Debug)]
struct ColumnData {
    values: Box<[u64]>,
    lease: Option<sparkles_budget::MemoryLease>,
}

impl PartialEq for Col {
    fn eq(&self, other: &Self) -> bool {
        self.0.values == other.0.values
    }
}
impl Eq for Col {}

impl Col {
    fn new(values: Box<[u64]>) -> Col {
        Col(Arc::new(ColumnData {
            values,
            lease: None,
        }))
    }
}

impl std::ops::Deref for Col {
    type Target = [u64];
    #[inline]
    fn deref(&self) -> &[u64] {
        &self.0.values
    }
}

impl From<Vec<u64>> for Col {
    fn from(values: Vec<u64>) -> Col {
        Col::new(values.into_boxed_slice())
    }
}

impl FromIterator<u64> for Col {
    fn from_iter<I: IntoIterator<Item = u64>>(iter: I) -> Col {
        Col::new(iter.into_iter().collect())
    }
}

/// A decoded block: four columns of equal length. Columns a reader did not ask for (see
/// [`BlockCache::get_cols`]) are empty and read as 0 through [`Block::key`].
#[derive(Clone)]
pub struct Block {
    pub cols: [Col; 4],
    rows: usize,
}

/// A handle on the columns of a [`Block`] that does not keep them in memory. A reader
/// that pauses inside a block keeps one between reads, so the block stays only while the
/// block cache or another reader holds it.
pub struct WeakBlock {
    cols: [std::sync::Weak<ColumnData>; 4],
    rows: usize,
}

impl WeakBlock {
    /// The block, if every one of its columns is still held elsewhere.
    pub fn upgrade(&self) -> Option<Block> {
        let [a, b, c, d] = &self.cols;
        Some(Block {
            cols: [
                Col(a.upgrade()?),
                Col(b.upgrade()?),
                Col(c.upgrade()?),
                Col(d.upgrade()?),
            ],
            rows: self.rows,
        })
    }
}

impl Block {
    /// A handle on the columns that does not keep them in memory.
    pub fn downgrade(&self) -> WeakBlock {
        WeakBlock {
            cols: std::array::from_fn(|c| Arc::downgrade(&self.cols[c].0)),
            rows: self.rows,
        }
    }

    /// The bytes of the decoded columns.
    pub fn decoded_bytes(&self) -> u64 {
        self.cols.iter().map(|c| c.len() as u64 * 8).sum()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.rows
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    #[inline]
    pub fn key(&self, i: usize) -> Key {
        let c = |c: usize| self.cols[c].get(i).copied().unwrap_or(0);
        [c(0), c(1), c(2), c(3)]
    }
    #[inline]
    fn cmp_prefix(&self, i: usize, prefix: &[u64]) -> std::cmp::Ordering {
        for (c, &v) in prefix.iter().enumerate() {
            match self.cols[c][i].cmp(&v) {
                std::cmp::Ordering::Equal => continue,
                o => return o,
            }
        }
        std::cmp::Ordering::Equal
    }
    /// Row range `[s, e)` whose keys lie in `[lo, hi]`; needs the columns of
    /// [`bound_cols`].
    pub fn key_range(&self, lo: &Key, hi: &Key) -> (usize, usize) {
        let n = self.len();
        let d = bound_cols(lo, hi).count_ones() as usize;
        if d == 2 && lo[..2] == hi[..2] {
            // A two-column prefix seek only needs the leading pair. On a miss or
            // a single match, avoid a second binary search over the rest of the block.
            let pair = (lo[0], lo[1]);
            let at = |i: usize| (self.cols[0][i], self.cols[1][i]);
            let start = partition(n, |i| at(i) < pair);
            if start == n || at(start) != pair {
                return (start, start);
            }
            let next = start + 1;
            if next == n || at(next) != pair {
                return (start, next);
            }
            let tail = next + 1;
            return (start, tail + partition(n - tail, |i| at(tail + i) == pair));
        }
        let lead = |i: usize| -> Key {
            let mut k = [0; 4];
            for (c, x) in k.iter_mut().enumerate().take(d) {
                *x = self.cols[c][i];
            }
            k
        };
        let (mut l, mut h) = ([0; 4], [0; 4]);
        l[..d].copy_from_slice(&lo[..d]);
        h[..d].copy_from_slice(&hi[..d]);
        let s = partition(n, |i| lead(i) < l);
        let e = s + partition(n - s, |i| lead(s + i) <= h);
        (s, e)
    }
    /// Row range `[lo, hi)` whose keys start with `prefix`.
    pub fn prefix_range(&self, prefix: &[u64]) -> (usize, usize) {
        if prefix.is_empty() {
            return (0, self.len());
        }
        let n = self.len();
        let (mut lo, mut hi) = (0, n);
        while lo < hi {
            let m = (lo + hi) / 2;
            if self.cmp_prefix(m, prefix).is_lt() {
                lo = m + 1
            } else {
                hi = m
            }
        }
        let start = lo;
        let mut hi = n;
        while lo < hi {
            let m = (lo + hi) / 2;
            if self.cmp_prefix(m, prefix).is_le() {
                lo = m + 1
            } else {
                hi = m
            }
        }
        (start, lo)
    }
    /// Set `found` at the position of each probe whose key is a row of the block. The keys
    /// ascend, so each search gallops forward from the row where the last one ended.
    fn contains_sorted<C: crate::budgeted::Control>(
        &self,
        probes: &[KeyProbe],
        found: &mut [bool],
        limit: &C,
        held: u64,
    ) -> Result<()> {
        let n = self.len();
        let mut row = 0;
        for run in probes.chunks(PROBE_CHECK_STRIDE) {
            limit.check(held)?;
            for (key, at) in run {
                let less = |i: usize| self.cmp_prefix(i, key).is_lt();
                let (mut end, mut step) = (row, 1);
                while end < n && less(end) {
                    row = end + 1;
                    end += step;
                    step *= 2;
                }
                let from = row;
                row = from + partition(end.min(n) - from, |i| less(from + i));
                if row == n {
                    // every later key is past the block too
                    return Ok(());
                }
                if self.cmp_prefix(row, key).is_eq() {
                    found[*at] = true;
                }
            }
        }
        Ok(())
    }
    /// A block of `rows` keys from its columns, each of which holds `rows` values or is
    /// empty, as a column a reader did not ask for is.
    pub(crate) fn from_cols(cols: [Vec<u64>; 4], rows: usize) -> Block {
        debug_assert!(cols.iter().all(|c| c.is_empty() || c.len() == rows));
        Block {
            cols: cols.map(Col::from),
            rows,
        }
    }
    /// Bytes of the decoded columns held.
    pub fn bytes(&self) -> usize {
        self.cols.iter().map(|c| c.len() * 8).sum()
    }
}

/// Number of leading indexes in `0..n` for which `pred` holds (`pred` must be monotone).
fn partition(n: usize, pred: impl Fn(usize) -> bool) -> usize {
    let (mut lo, mut hi) = (0, n);
    while lo < hi {
        let m = (lo + hi) / 2;
        if pred(m) { lo = m + 1 } else { hi = m }
    }
    lo
}

#[derive(Clone, Debug)]
pub struct BlockMeta {
    pub first: Key,
    pub last: Key,
    pub offset: u64,
    /// compressed byte length of each column
    pub col_len: [u32; 4],
    pub rows: u32,
    /// cumulative row number of the first row of this block
    pub row_start: u64,
}

/// Bytes of one block's metadata record in a `.meta` file.
pub(crate) const META_BYTES: usize = 8 * 4 * 2 + 8 + 4 * 4 + 4 + 8;

impl BlockMeta {
    fn write(&self, out: &mut Vec<u8>) {
        for v in self.first.iter().chain(self.last.iter()) {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&self.offset.to_le_bytes());
        for l in self.col_len {
            out.extend_from_slice(&l.to_le_bytes());
        }
        out.extend_from_slice(&self.rows.to_le_bytes());
        out.extend_from_slice(&self.row_start.to_le_bytes());
    }
    pub(crate) fn read(b: &[u8]) -> BlockMeta {
        let u64_at = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        let u32_at = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        BlockMeta {
            first: [u64_at(0), u64_at(8), u64_at(16), u64_at(24)],
            last: [u64_at(32), u64_at(40), u64_at(48), u64_at(56)],
            offset: u64_at(64),
            col_len: [u32_at(72), u32_at(76), u32_at(80), u32_at(84)],
            rows: u32_at(88),
            row_start: u64_at(92),
        }
    }
}

/// Append the differences of `values`, from 0, to `out` as zig-zag varints. The column
/// frames of the index and the run blocks of the builder share this step and
/// [`decode_varints_into`], and each adds its own compression framing.
#[inline]
pub(crate) fn encode_deltas(values: impl IntoIterator<Item = u64>, out: &mut Vec<u8>) {
    let mut prev = 0u64;
    for v in values {
        let d = v.wrapping_sub(prev) as i64;
        write_varint(out, ((d << 1) ^ (d >> 63)) as u64);
        prev = v;
    }
}

/// Encode `raw` varints as a size-prefixed LZ4 frame directly into `out`,
/// avoiding a fresh `Vec<u8>` allocation per segment.
#[inline]
pub(crate) fn append_lz4_column(raw: &[u8], out: &mut Vec<u8>) {
    let raw_len = u32::try_from(raw.len()).expect("column segment exceeds u32 length");
    out.extend_from_slice(&raw_len.to_le_bytes());
    let max = lz4_flex::block::get_maximum_output_size(raw.len());
    let start = out.len();
    out.resize(start + max, 0);
    let n = lz4_flex::block::compress_into(raw, &mut out[start..])
        .expect("lz4 max compressed size covers input");
    out.truncate(start + n);
}

pub(crate) fn encode_column(col: &[u64], scratch: &mut Vec<u8>) -> Vec<u8> {
    scratch.clear();
    encode_deltas(col.iter().copied(), scratch);
    let mut out = Vec::with_capacity(4 + lz4_flex::block::get_maximum_output_size(scratch.len()));
    append_lz4_column(scratch, &mut out);
    out
}

/// Encode `col` as one frame per `seg_rows` rows, each with its deltas restarting at 0,
/// appended to `out`. Pushes each frame's length to `lens`.
pub(crate) fn encode_segmented(
    col: &[u64],
    seg_rows: usize,
    scratch: &mut Vec<u8>,
    out: &mut Vec<u8>,
    lens: &mut Vec<u32>,
) {
    for part in col.chunks(seg_rows) {
        let from = out.len();
        scratch.clear();
        encode_deltas(part.iter().copied(), scratch);
        append_lz4_column(scratch, out);
        lens.push((out.len() - from) as u32);
    }
}

/// Decode one compressed column of `rows` values. Damaged input is an error, never a
/// panic: the size prefix must fit `rows` varints, and the values must use exactly the
/// decompressed bytes.
pub(crate) fn decode_column(bytes: &[u8], rows: usize) -> Result<Col> {
    // Allocated as the buffer the block cache keeps, so that nothing is copied after
    // decoding.
    let mut col: Box<[u64]> = vec![0u64; rows].into_boxed_slice();
    decode_frame_into(bytes, &mut col)?;
    Ok(Col::new(col))
}

thread_local! {
    static RAW: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}
#[cfg(all(test, unix))]
pub(crate) fn raw_capacity() -> usize {
    RAW.with(|v| v.borrow().capacity())
}

/// Decode a tagged BP01 frame or a size-prefixed legacy LZ4 frame into all
/// of `out`, with the checks of [`decode_column`].
pub(crate) fn decode_frame_into(bytes: &[u8], out: &mut [u64]) -> Result<()> {
    if bp128::tagged(bytes) {
        return bp128::decode(bytes, out);
    }
    // The varints are decompressed into a buffer each thread keeps. A fresh one per
    // column made every cold block decode fault in new pages, which was a tenth of a
    // cold point lookup. A thread keeps at most one column's varints, BLOCK_ROWS * 10
    // bytes and usually far less.
    // A store operation in another thread-local destructor can outlive RAW.
    RAW.try_with(|raw| decode_frame_with_scratch(bytes, out, &mut raw.borrow_mut()))
        .unwrap_or_else(|_| decode_frame_with_scratch(bytes, out, &mut Vec::new()))
}

/// A spill reader supplies its own admitted storage for up to ten bytes
/// per delta, so no thread-local allocation survives the frame charge.
pub(crate) fn decode_frame_with_scratch(
    bytes: &[u8],
    out: &mut [u64],
    raw: &mut Vec<u8>,
) -> Result<()> {
    let rows = out.len();
    let bad = |m: &str| Error::Corrupt(format!("block column: {m}"));
    let size = bytes
        .get(..4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize)
        .ok_or_else(|| bad("shorter than its size prefix"))?;
    // a varint takes at most 10 bytes: a larger size is damage (and would be allocated)
    if size > rows.saturating_mul(10) {
        return Err(bad(&format!(
            "decompressed size {size} is too large for {rows} rows"
        )));
    }
    if raw.len() < size {
        // a plain resize may double the buffer, which each reading thread then keeps
        raw.reserve_exact(size - raw.len());
        raw.resize(size, 0);
    }
    let raw = &mut raw[..size];
    let n = lz4_flex::block::decompress_into(&bytes[4..], raw)
        .map_err(|e| Error::Corrupt(format!("block decompression: {e}")))?;
    if n != size {
        return Err(Error::Corrupt(format!(
            "block decompression: {n} bytes instead of {size}"
        )));
    }
    decode_varints_into(raw, out)
}

/// Decode the same LZ4/zigzag-varint format with admitted local storage. The
/// ordinary fast decoder stays unchanged for callers without preparation limits.
fn decode_point_column_with<C: crate::budgeted::Control>(
    bytes: &[u8],
    rows: usize,
    scratch: &mut Vec<u8>,
    limit: &C,
    admitted: u64,
) -> Result<Col> {
    limit.check(admitted)?;
    if bp128::tagged(bytes) {
        let mut values = Vec::new();
        values
            .try_reserve_exact(rows)
            .map_err(|_| limit.refused())?;
        values.resize(rows, 0);
        bp128::decode(bytes, &mut values)?;
        limit.check(admitted)?;
        return Ok(Col::from(values));
    }
    let bad = |message: &str| Error::Corrupt(format!("block column: {message}"));
    let size = bytes
        .get(..4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize)
        .ok_or_else(|| bad("shorter than its size prefix"))?;
    if size > rows.saturating_mul(10) {
        return Err(bad("decompressed size is too large for the column rows"));
    }
    if size > scratch.capacity() {
        scratch
            .try_reserve_exact(size.saturating_sub(scratch.len()))
            .map_err(|_| limit.refused())?;
    }
    scratch.resize(size, 0);
    let actual = lz4_flex::block::decompress_into(&bytes[4..], scratch)
        .map_err(|error| Error::Corrupt(format!("block decompression: {error}")))?;
    if actual != size {
        return Err(bad("decompressed length differs from its prefix"));
    }
    let mut values = Vec::new();
    values
        .try_reserve_exact(rows)
        .map_err(|_| limit.refused())?;
    let (mut position, mut previous) = (0usize, 0u64);
    for row in 0..rows {
        if row.is_multiple_of(1024) {
            limit.check(admitted)?;
        }
        let value = read_varint_checked(scratch, &mut position)
            .ok_or_else(|| bad("holds fewer values than the column rows"))?;
        let difference = ((value >> 1) as i64) ^ -((value & 1) as i64);
        previous = previous.wrapping_add(difference as u64);
        values.push(previous);
    }
    if position != scratch.len() {
        return Err(bad("trailing bytes after the column values"));
    }
    limit.check(admitted)?;
    Ok(Col::from(values))
}

/// The `out.len()` zigzag-delta varints that make up all of `raw`, written to `out`, as
/// [`encode_deltas`] writes them.
pub(crate) fn decode_varints_into(raw: &[u8], out: &mut [u64]) -> Result<()> {
    decode_varints_strided::<1>(raw, out, out.len())
}

/// The `rows` zigzag-delta varints that make up all of `raw`, written to every `S`th
/// element of `out` from its first, so that `S = 4` fills one column of a slice of
/// [`Key`]s in place. `out` must reach the last of those elements. A stride outside 1 to
/// 16 does not compile, which keeps the window arithmetic below from overflowing: the
/// window starts at most at the last element, so it ends below `out.len() + 7 * S + 1`.
#[inline(always)]
pub(crate) fn decode_varints_strided<const S: usize>(
    raw: &[u8],
    out: &mut [u64],
    rows: usize,
) -> Result<()> {
    const { assert!(S >= 1 && S <= 16, "a stride of 1 to 16") };
    let bad = |m: &str| Error::Corrupt(format!("block column: {m}"));
    // the elements the values go to end at (rows - 1) * S, so the eight-value step below
    // takes a window of 7 * S + 1 elements only while eight values remain
    let out = match rows.checked_sub(1).map(|last| last.checked_mul(S)) {
        None => &mut out[..0],
        Some(Some(last)) if last < out.len() => &mut out[..=last],
        Some(_) => return Err(bad(&format!("{rows} values do not fit the output"))),
    };
    let mut pos = 0;
    let mut prev = 0u64;
    let mut i = 0;
    while i < rows {
        // Sorted key columns mostly hold deltas below 64, one byte each. Eight such
        // bytes in a row are decoded together, without a branch per value.
        if let (Some(dst), Some(s)) = (out.get_mut(i * S..i * S + 7 * S + 1), raw.get(pos..pos + 8))
        {
            let w = u64::from_le_bytes(s.try_into().unwrap());
            if w & 0x8080_8080_8080_8080 == 0 {
                // the window holds every Sth element, so chunks of S start at the values
                for (o, z) in dst.chunks_mut(S).zip(w.to_le_bytes()) {
                    let d = ((z >> 1) as i64) ^ -((z & 1) as i64);
                    prev = prev.wrapping_add(d as u64);
                    o[0] = prev;
                }
                pos += 8;
                i += 8;
                continue;
            }
        }
        // a varint takes at most 10 bytes: while 10 remain, read them without checking
        // for the end of the buffer at each byte
        let z = match raw.get(pos..pos + 10) {
            Some(s) => read_varint10(s.try_into().unwrap(), &mut pos),
            None => read_varint_checked(raw, &mut pos),
        }
        .ok_or_else(|| bad(&format!("holds fewer than {rows} values")))?;
        let d = ((z >> 1) as i64) ^ -((z & 1) as i64);
        prev = prev.wrapping_add(d as u64);
        out[i * S] = prev;
        i += 1;
    }
    if pos != raw.len() {
        return Err(bad(&format!(
            "{} bytes left after {rows} values",
            raw.len() - pos
        )));
    }
    Ok(())
}

/// [`read_varint_checked`] on a buffer known to hold the 10 bytes a varint can take.
#[inline(always)]
fn read_varint10(s: &[u8; 10], pos: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for (i, &b) in s[..9].iter().enumerate() {
        v |= ((b & 0x7F) as u64) << (7 * i);
        if b < 0x80 {
            *pos += i + 1;
            return Some(v);
        }
    }
    // The tenth byte can supply only bit 63 and must terminate the value.
    let high = s[9];
    if high > 1 {
        return None;
    }
    *pos += 10;
    Some(v | (u64::from(high) << 63))
}

/// [`read_varint`](crate::vocab::read_varint) that returns `None` at the end of `buf` or
/// on a value longer than 64 bits.
#[inline]
pub(crate) fn read_varint_checked(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    let mut shift = 0;
    loop {
        let b = *buf.get(*pos)?;
        *pos += 1;
        if shift == 63 && b > 1 {
            return None;
        }
        v |= ((b & 0x7F) as u64) << shift;
        if b < 0x80 {
            return Some(v);
        }
        shift += 7;
    }
}

/// Precomputed streaming digests of a finished [`PermWriter`].
pub(crate) struct PermDigests {
    pub dat: crate::format6::File,
    pub meta: crate::format6::File,
    pub seg: Option<crate::format6::File>,
}

/// Streaming writer for one permutation. Keys must arrive sorted and deduplicated.
pub struct PermWriter {
    pub(crate) shift: u8,
    packed: bool,
    data: BufWriter<crate::format6::HashingWriter<crate::disk::WritebackFile>>,
    /// the segment directory (`<perm>.seg`), `None` for an unsegmented (format 2) index
    seg: Option<BufWriter<crate::format6::HashingWriter<File>>>,
    meta: Vec<u8>,
    pos: u64,
    rows: u64,
    buf: [Vec<u64>; 4],
    last: Option<Key>,
    scratch: Vec<u8>,
    /// one block's encoded columns and their frame lengths, reused
    enc: Vec<u8>,
    lens: [Vec<u32>; 4],
}

impl PermWriter {
    pub(crate) fn codec(&self) -> crate::format6::Codec {
        if self.shift != 0 && self.packed {
            crate::format6::Codec::Bp01
        } else {
            crate::format6::Codec::Lz4
        }
    }

    /// A writer of a segmented permutation, the format this build writes.
    pub fn create(dir: &Path, perm: Perm) -> Result<PermWriter> {
        Self::create_format(dir, perm, true)
    }

    /// A writer of a segmented permutation or, with `segmented` false, of one in the
    /// whole-column layout of the pre-release format 2, which no store writes or opens
    /// any more and the tests keep as a reference decoder for the segmented one.
    fn create_format(dir: &Path, perm: Perm, segmented: bool) -> Result<PermWriter> {
        let seg = if segmented {
            let mut w = BufWriter::with_capacity(
                64 << 10,
                crate::format6::HashingWriter::new(File::create(
                    dir.join(format!("{}.seg", perm.name())),
                )?),
            );
            w.write_all(SEG_MAGIC)?;
            w.write_all(&(SEG_ROWS as u32).to_le_bytes())?;
            w.write_all(&[0u8; 4])?;
            Some(w)
        } else {
            None
        };
        Ok(PermWriter {
            shift: 0,
            packed: *bp128::WRITE,
            data: BufWriter::with_capacity(
                1 << 20,
                crate::format6::HashingWriter::new(crate::disk::WritebackFile::output(
                    dir,
                    File::create(dir.join(format!("{}.dat", perm.name())))?,
                )),
            ),
            seg,
            meta: Vec::new(),
            pos: 0,
            rows: 0,
            buf: Default::default(),
            last: None,
            scratch: Vec::new(),
            enc: Vec::new(),
            lens: Default::default(),
        })
    }

    /// Push a key; exact duplicates of the previous key are dropped.
    #[inline]
    pub fn push(&mut self, key: Key) -> Result<()> {
        if self.last == Some(key) {
            return Ok(());
        }
        debug_assert!(self.last.is_none_or(|l| l < key), "keys out of order");
        self.last = Some(key);
        for (col, v) in self.buf.iter_mut().zip(key) {
            col.push(v);
        }
        if self.buf[0].len() == BLOCK_ROWS {
            self.flush_block()?;
        }
        Ok(())
    }

    fn flush_block(&mut self) -> Result<()> {
        self.flush_reusing(None)
    }

    fn flush_reusing(&mut self, reuse: Option<patch::Reuse<'_>>) -> Result<()> {
        let n = self.buf[0].len();
        if n == 0 {
            return Ok(());
        }
        let first = [
            self.buf[0][0],
            self.buf[1][0],
            self.buf[2][0],
            self.buf[3][0],
        ];
        let last = [
            self.buf[0][n - 1],
            self.buf[1][n - 1],
            self.buf[2][n - 1],
            self.buf[3][n - 1],
        ];
        let mut col_len = [0u32; 4];
        let offset = self.pos;
        for (c, ((col, lens), len)) in self
            .buf
            .iter()
            .zip(&mut self.lens)
            .zip(&mut col_len)
            .enumerate()
        {
            self.enc.clear();
            lens.clear();
            if self.seg.is_some() {
                if self.shift != 0 || reuse.is_some() {
                    for (s, frame) in col.chunks(SEG_ROWS).enumerate() {
                        let from = self.enc.len();
                        if let Some(r) = &reuse
                            && r.mask & (1 << s) != 0
                        {
                            let bytes =
                                r.source.bounded_frame(&r.data, r.block, c, s, || Ok(()))?;
                            // A directory length is untrusted. Keep a raw
                            // copy inside the ordinary writer's frame bound.
                            if bytes.len()
                                > 4 + lz4_flex::block::get_maximum_output_size(SEG_ROWS * 10)
                            {
                                return Err(Error::Corrupt("oversized patch frame".into()));
                            }
                            self.enc.extend_from_slice(bytes);
                        } else if self.shift != 0 && self.packed {
                            bp128::encode(frame, self.shift, &mut self.enc);
                        } else if self.shift != 0 {
                            self.scratch.clear();
                            encode_deltas(
                                frame.iter().map(|&v| ranges::rotate(v, self.shift)),
                                &mut self.scratch,
                            );
                            append_lz4_column(&self.scratch, &mut self.enc);
                        } else {
                            self.scratch.clear();
                            encode_deltas(frame.iter().copied(), &mut self.scratch);
                            append_lz4_column(&self.scratch, &mut self.enc);
                        }
                        lens.push((self.enc.len() - from) as u32);
                    }
                } else {
                    encode_segmented(col, SEG_ROWS, &mut self.scratch, &mut self.enc, lens);
                }
            } else {
                self.enc = encode_column(col, &mut self.scratch);
            }
            self.data.write_all(&self.enc)?;
            *len = self.enc.len() as u32;
            self.pos += self.enc.len() as u64;
        }
        if let Some(seg) = self.seg.as_mut() {
            let mut entry = [0u8; SEG_ENTRY];
            for s in 0..n.div_ceil(SEG_ROWS) {
                for c in 0..4 {
                    entry[c * 8..c * 8 + 8]
                        .copy_from_slice(&self.buf[c][s * SEG_ROWS].to_le_bytes());
                    entry[32 + c * 4..36 + c * 4].copy_from_slice(&self.lens[c][s].to_le_bytes());
                }
                seg.write_all(&entry)?;
            }
        }
        for col in self.buf.iter_mut() {
            col.clear();
        }
        BlockMeta {
            first,
            last,
            offset,
            col_len,
            rows: n as u32,
            row_start: self.rows,
        }
        .write(&mut self.meta);
        self.rows += n as u64;
        Ok(())
    }

    /// End the current block here, however few rows it holds (a block of a partial
    /// compaction, see [`crate::store`]'s compaction).
    pub(crate) fn end_block(&mut self) -> Result<()> {
        self.flush_block()
    }

    /// Append block `b` of `src` as one block after the current one, which is ended
    /// first. Its keys must follow the keys pushed before. When `src` has this writer's
    /// layout, the block's bytes and directory entries are copied as they are. Otherwise
    /// (a format 2 block written into a segmented index, or a different segment size) the
    /// block is decoded and encoded again.
    pub(crate) fn push_block(&mut self, src: &PermIndex, b: usize) -> Result<()> {
        self.flush_block()?;
        let m = &src.blocks[b];
        debug_assert!(self.last.is_none_or(|l| l < m.first), "blocks out of order");
        let same = src.layer.is_none()
            && src.ranges.is_none()
            && self.shift == src.shift
            && self.seg.is_some()
            && src.segs.seg_rows == SEG_ROWS;
        if !same {
            let block = src.decode_block(b)?;
            for i in 0..block.len() {
                self.push(block.key(i))?;
            }
            return self.flush_block();
        }
        // An unchanged `flat` block has no range digest. Check every
        // frame with the same bounded scratch as a patched block.
        let bytes = src.raw_block(b)?;
        let data = src.mapping(b)?;
        for c in 0..4 {
            let mut covered = 0;
            for s in 0..src.segs.count(b) {
                let frame = src.bounded_frame(&data, b, c, s, || Ok(()))?;
                let (start, end) = src.segment_rows(b, s);
                self.buf[c].resize(end - start, 0);
                decode_frame_with_scratch(frame, &mut self.buf[c], &mut self.scratch)?;
                covered += frame.len();
            }
            self.buf[c].clear();
            if covered != m.col_len[c] as usize {
                return Err(Error::Corrupt("copied frames do not cover column".into()));
            }
        }
        debug_assert_eq!(
            bytes.len() as u64,
            m.col_len.iter().map(|&l| l as u64).sum::<u64>()
        );
        self.data.write_all(bytes)?;
        if let Some(seg) = self.seg.as_mut() {
            seg.write_all(src.segs.entries(b)?)?;
        }
        BlockMeta {
            offset: self.pos,
            row_start: self.rows,
            ..m.clone()
        }
        .write(&mut self.meta);
        self.pos += bytes.len() as u64;
        self.rows += m.rows as u64;
        self.last = Some(m.last);
        Ok(())
    }

    pub fn finish(self, dir: &Path, perm: Perm) -> Result<u64> {
        Ok(self.finish_with_digests(dir, perm)?.0)
    }

    pub(crate) fn finish_with_digests(
        mut self,
        dir: &Path,
        perm: Perm,
    ) -> Result<(u64, usize, PermDigests)> {
        self.flush_block()?;
        let patched = self.codec() == crate::format6::Codec::Bp01;
        self.data.flush()?;
        let (data_wb, dat_digest) = self.data.into_inner().map_err(|e| e.into_error())?.finish();
        data_wb.get_ref().sync_all()?;
        let mut seg_digest = None;
        if let Some(mut seg) = self.seg.take() {
            seg.flush()?;
            let (mut file, digest) = seg.into_inner().map_err(|e| e.into_error())?.finish();
            if patched {
                // Legacy `partitioned` readers require zero here and refuse the
                // range before any query or compaction can use its frames.
                use std::io::{Seek, SeekFrom};
                file.seek(SeekFrom::Start(12))?;
                file.write_all(&bp128::VERSION)?;
            } else {
                seg_digest = Some(digest);
            }
            file.sync_all()?;
        }
        let meta_digest = crate::format6::File::from_bytes(&self.meta);
        let mut m = File::create(dir.join(format!("{}.meta", perm.name())))?;
        m.write_all(&self.meta)?;
        m.sync_all()?;
        Ok((
            self.rows,
            self.meta.len() / META_BYTES,
            PermDigests {
                dat: dat_digest,
                meta: meta_digest,
                seg: seg_digest,
            },
        ))
    }
}

/// The segment directory of a segmented permutation (`<perm>.seg`, spec X07 §6.5).
pub(crate) struct Segments {
    // Only the parent directory projects keys. Children retain physical offsets.
    default_gspo: bool,
    children: Vec<(usize, Segments)>,
    map: Bytes,
    /// rows of a segment
    pub(crate) seg_rows: usize,
    /// the index of each block's first entry, and the total at the end
    start: Vec<usize>,
    /// a bit per block whose entries a reader has asked the kernel for, so that a warm
    /// pass makes no read hint for them again
    hinted: Box<[std::sync::atomic::AtomicU64]>,
    /// per block, the segments decoded one by one so far, up to the block's limit
    /// ([`Segments::dense_limit`]), after which readers decode the block whole
    sparse_reads: Box<[std::sync::atomic::AtomicU8]>,
}

impl Segments {
    fn empty() -> Self {
        Self {
            default_gspo: false,
            children: Vec::new(),
            map: Bytes::Vec(Vec::new()),
            seg_rows: SEG_ROWS,
            start: Vec::new(),
            hinted: Box::new([]),
            sparse_reads: Box::new([]),
        }
    }

    /// The test writer stores each column as one frame. Synthesize its
    /// directory from block metadata without accepting legacy stores.
    #[cfg(test)]
    fn whole_columns(blocks: &[BlockMeta]) -> Self {
        let mut entries = vec![0; SEG_HEADER];
        for block in blocks {
            for part in block.first {
                entries.extend_from_slice(&part.to_le_bytes());
            }
            for len in block.col_len {
                entries.extend_from_slice(&len.to_le_bytes());
            }
        }
        Self {
            default_gspo: false,
            children: Vec::new(),
            map: Bytes::Vec(entries),
            seg_rows: BLOCK_ROWS,
            start: (0..=blocks.len()).collect(),
            hinted: (0..blocks.len().div_ceil(64))
                .map(|_| Default::default())
                .collect(),
            sparse_reads: (0..blocks.len()).map(|_| Default::default()).collect(),
        }
    }

    fn open_with<C: crate::budgeted::BudgetControl>(
        path: &Path,
        perm: Perm,
        blocks: &[BlockMeta],
        control: &mut C,
        descriptor: Option<&crate::format6::File>,
    ) -> Result<Segments> {
        control.check(0)?;
        let bad = |m: String| Error::Corrupt(format!("{}.seg: {m}", perm.name()));
        let map = if let Some(file) = descriptor {
            crate::format6::mappings::acquire(path, file, false)?
        } else {
            Arc::new(map_random(&File::open(path)?)?)
        };
        let (seg_rows, _) =
            parse_segment_header(&map, descriptor.is_some()).map_err(|e| bad(e.to_string()))?;
        let count = blocks
            .len()
            .checked_add(1)
            .ok_or_else(|| control.exhausted())?;
        let mut start = Vec::new();
        control.reserve(&mut start, count)?;
        let mut n = 0usize;
        for m in blocks {
            control.check(0)?;
            start.push(n);
            n = n
                .checked_add((m.rows as usize).div_ceil(seg_rows))
                .ok_or_else(|| bad("segment count overflow".into()))?;
        }
        start.push(n);
        let expected = n
            .checked_mul(SEG_ENTRY)
            .and_then(|bytes| bytes.checked_add(SEG_HEADER))
            .ok_or_else(|| bad("segment layout overflow".into()))?;
        if map.len() != expected {
            return Err(bad(format!(
                "{} bytes, {} expected for {n} segments",
                map.len(),
                expected
            )));
        }
        // A directory of at most this size is asked for whole at open, as the block
        // records of `.meta` are read whole: on a cold server a reader would otherwise wait
        // for a page of it at its first lookup in each block. A larger one (above about
        // 700M quads) is asked for block by block by the readers that prefetch.
        const READ_AT_OPEN: usize = 16 << 20;
        if map.len() <= READ_AT_OPEN {
            will_need(IoFile::of_perm(perm), &map, 0, map.len());
        }
        // Range children only supply directory entries. The parent owns
        // the generation-wide density counters and skips directory hints.
        let local = if descriptor.is_some() {
            0
        } else {
            blocks.len()
        };
        let hinted = control.filled(local.div_ceil(64))?;
        let sparse_reads = control.filled(local)?;
        Ok(Segments {
            default_gspo: false,
            children: Vec::new(),
            map: Bytes::Map(map),
            seg_rows,
            hinted,
            sparse_reads,
            start,
        })
    }

    fn containing(&self, b: usize, key: &Key) -> usize {
        partition(self.count(b), |s| self.first_key(b, s) <= *key).saturating_sub(1)
    }

    /// Segments of block `b`.
    #[inline]
    pub(crate) fn count(&self, b: usize) -> usize {
        if !self.children.is_empty() {
            let (base, d) = self.child(b);
            return d.count(b - base);
        }
        self.start[b + 1] - self.start[b]
    }

    #[cfg(test)]
    pub(crate) fn start_len_and_capacity(&self) -> (usize, usize) {
        (self.start.len(), self.start.capacity())
    }

    /// The segments of block `b` that readers may decode one by one before they read it
    /// whole: a quarter of them. Past that, one read and decode of the block costs less
    /// than more reads of its segments, which on a cold file wait for a page each.
    #[inline]
    fn dense_limit(&self, b: usize) -> u8 {
        (self.count(b) / DENSE_SEGMENTS_DIV).max(1) as u8
    }

    /// Whether readers have decoded enough of block `b`'s segments one by one to read it
    /// whole from now on.
    #[inline]
    fn dense(&self, b: usize) -> bool {
        self.sparse_reads[b].load(std::sync::atomic::Ordering::Relaxed) >= self.dense_limit(b)
    }

    /// Count a segment of block `b` decoded on its own.
    fn note_sparse_read(&self, b: usize) {
        use std::sync::atomic::Ordering::Relaxed;
        let limit = self.dense_limit(b);
        let _ = self.sparse_reads[b].try_update(Relaxed, Relaxed, |n| (n < limit).then_some(n + 1));
    }

    /// Count a segment of block `b` that a prefetch decoded, short of the limit: the
    /// reader after the prefetch must still find the block sparse, or it would read whole
    /// columns and leave the warmed segments unused. Its own next decode reaches the limit.
    fn note_warm_read(&self, b: usize) {
        use std::sync::atomic::Ordering::Relaxed;
        let limit = self.dense_limit(b);
        let _ =
            self.sparse_reads[b].try_update(Relaxed, Relaxed, |n| (n + 1 < limit).then_some(n + 1));
    }

    /// Have readers read block `b` whole from now on.
    fn mark_dense(&self, b: usize) {
        self.sparse_reads[b].store(self.dense_limit(b), std::sync::atomic::Ordering::Relaxed);
    }

    fn child(&self, b: usize) -> &(usize, Self) {
        &self.children[self.children.partition_point(|(start, _)| *start <= b) - 1]
    }
    fn packed(&self, b: usize) -> bool {
        let local = if self.children.is_empty() {
            self
        } else {
            &self.child(b).1
        };
        local.map.as_slice().get(12..16) == Some(&bp128::VERSION[..])
    }

    fn check_codec(&self, b: usize, frame: &[u8]) -> Result<()> {
        check_frame_codec(self.packed(b), frame)
    }

    /// The directory entries of block `b`.
    pub(crate) fn entries(&self, b: usize) -> Result<&[u8]> {
        if !self.children.is_empty() {
            let (base, d) = self.child(b);
            return d.entries(b - base);
        }
        let from = SEG_HEADER + self.start[b] * SEG_ENTRY;
        let to = SEG_HEADER + self.start[b + 1] * SEG_ENTRY;
        self.map
            .as_slice()
            .get(from..to)
            .ok_or_else(|| Error::Corrupt("segment directory is short".into()))
    }

    #[inline]
    fn entry(&self, b: usize, s: usize) -> &[u8] {
        if !self.children.is_empty() {
            let (base, d) = self.child(b);
            return d.entry(b - base, s);
        }
        let at = SEG_HEADER + (self.start[b] + s) * SEG_ENTRY;
        &self.map.as_slice()[at..at + SEG_ENTRY]
    }

    /// The first key of segment `s` of block `b`.
    #[inline]
    pub(crate) fn first_key(&self, b: usize, s: usize) -> Key {
        let e = self.entry(b, s);
        let mut key: Key =
            std::array::from_fn(|c| u64::from_le_bytes(e[c * 8..c * 8 + 8].try_into().unwrap()));
        if self.default_gspo {
            key.rotate_right(1);
        }
        key
    }

    /// The frame length of segment `s` of block `b` in column `c`.
    #[inline]
    pub(crate) fn frame_len(&self, b: usize, s: usize, c: usize) -> usize {
        let e = self.entry(b, s);
        u32::from_le_bytes(e[32 + c * 4..36 + c * 4].try_into().unwrap()) as usize
    }

    /// The bytes of the file that hold block `b`'s entries: `(offset, length)`.
    fn span(&self, b: usize) -> (usize, usize) {
        let from = SEG_HEADER + self.start[b] * SEG_ENTRY;
        (from, self.count(b) * SEG_ENTRY)
    }
}

/// Frame lengths and column prefix sums always use physical file order.
#[derive(Clone, Copy)]
struct PhysicalColumn(usize);

/// Read side of one permutation.
#[derive(Clone)]
pub struct PermIndex {
    layer: Option<Arc<recipes::View>>,
    shift: u8,
    pub perm: Perm,
    data: Option<Arc<Mmap>>,
    pub blocks: Arc<Vec<BlockMeta>>,
    // Drop our block reference before the directory that owns its process charge.
    // Internal users retaining the blocks must clone the whole PermIndex.
    ranges: Option<Arc<ranges::Ranges>>,
    pub rows: u64,
    /// unique id of this permutation instance, used for cache keys
    pub uid: u64,
    /// Empty permutations have a directory with no entries.
    pub(crate) segs: Arc<Segments>,
    /// the graph of every row, when the generation holds one graph (see [`share_graph`])
    graph: Option<u64>,
}

/// Tell the permutations of a generation of `quads` quads, in the order of [`Perm::ALL`], the
/// graph that all their rows lie in. The block cache then fills their graph columns instead of
/// reading them, so a point lookup on a cold server waits for one frame less. A logical view
/// keeps reading its columns.
///
/// Opening a `flat` permutation does not verify its fences, so one damaged fence must not
/// decide this. `graphs`, the quads per graph of the generation's statistics, has to name one
/// graph that holds every quad, and the first and last keys of `gspo` have to agree with it.
/// A permutation with another number of rows keeps reading its column.
pub(crate) fn share_graph(perms: &mut [PermIndex], graphs: &[(u64, u64)], quads: u64) {
    let fences = |g: &PermIndex| Some((g.blocks.first()?.first[0], g.blocks.last()?.last[0]));
    let graph = match (graphs, perms.get(Perm::Gspo.index()).and_then(fences)) {
        (&[(g, n)], Some(ends)) if n == quads && ends == (g, g) => Some(g),
        _ => None,
    };
    for p in perms {
        p.graph = graph.filter(|_| p.layer.is_none() && p.rows == quads);
    }
}

impl PermIndex {
    pub(crate) fn validate_run_ids(
        &self,
        labels: &crate::vocab::VocabIds,
        virtual_gspo: bool,
        vocab: Option<&Arc<crate::vocab::Vocab>>,
        check: impl Fn() -> Result<()>,
    ) -> Result<()> {
        if let Some(v) = &self.layer {
            v.validate_ids(labels, virtual_gspo, vocab, check)?;
        }
        Ok(())
    }
    pub(crate) fn resident_bytes(&self) -> u64 {
        let s = &self.segs;
        if let Some(view) = &self.layer {
            // The retained recipe bound includes logical blocks and the
            // synthetic segment table. The counters are admitted separately.
            return view
                .resident_bytes()
                .saturating_add(s.hinted.len() as u64 * 8 + s.sparse_reads.len() as u64);
        }
        self.blocks.capacity() as u64 * std::mem::size_of::<BlockMeta>() as u64
            + self.ranges.as_ref().map_or(0, |r| r.metadata.bytes())
            + 128
            + s.start.capacity() as u64 * std::mem::size_of::<usize>() as u64
            + s.hinted.len() as u64 * 8
            + s.sparse_reads.len() as u64
            + std::mem::size_of::<Segments>() as u64
            + 64
    }
    pub fn empty(perm: Perm) -> PermIndex {
        PermIndex {
            layer: None,
            ranges: None,
            shift: 0,
            perm,
            data: None,
            blocks: Arc::new(Vec::new()),
            rows: 0,
            uid: next_uid(),
            segs: Arc::new(Segments::empty()),
            graph: None,
        }
    }

    /// Open the permutation in `dir`. Every index format this build reads is segmented,
    /// so the permutation needs its `.seg` file.
    pub fn open(dir: &Path, perm: Perm) -> Result<PermIndex> {
        if dir.join("meta.json").try_exists()? {
            let meta = crate::builder::read_index_meta(dir, None)?;
            let Some(d) = &meta.directory else {
                return Self::open_with(dir, perm, &mut crate::budgeted::Unlimited);
            };
            d.verify(dir, false, || Ok(()))?;
            let mut control = crate::budgeted::Unlimited;
            let index = Self::open_ranges(dir, perm, d, &mut control)?;
            if index.layer.is_some() {
                let vocab = crate::vocab::Vocab::open_partitioned(dir, d, &mut control)?.value;
                index.validate_run_ids(&vocab.ids(), meta.virtual_gspo(), None, || Ok(()))?;
            }
            return Ok(index);
        }
        Self::open_with(dir, perm, &mut crate::budgeted::Unlimited)
    }

    /// Open a permutation in the whole-column layout of the pre-release format 2, which
    /// the tests write as a reference decoder. No store opens one.
    #[cfg(test)]
    fn open_whole_columns(dir: &Path, perm: Perm) -> Result<PermIndex> {
        Self::open_directory(dir, perm, &mut crate::budgeted::Unlimited, |blocks, _| {
            Ok(Segments::whole_columns(blocks))
        })
    }

    pub(crate) fn open_with<C: crate::budgeted::BudgetControl>(
        dir: &Path,
        perm: Perm,
        control: &mut C,
    ) -> Result<PermIndex> {
        Self::open_directory(dir, perm, control, |blocks, control| {
            let path = dir.join(format!("{}.seg", perm.name()));
            if !path.exists() {
                return Err(Error::Corrupt(format!(
                    "{}.seg is missing from a segmented index",
                    perm.name()
                )));
            }
            Segments::open_with(&path, perm, blocks, control, None)
        })
    }

    fn open_directory<C: crate::budgeted::BudgetControl>(
        dir: &Path,
        perm: Perm,
        control: &mut C,
        directory: impl FnOnce(&[BlockMeta], &mut C) -> Result<Segments>,
    ) -> Result<PermIndex> {
        control.check(0)?;
        let path = dir.join(format!("{}.meta", perm.name()));
        let meta = control.read_file(&path)?;
        if meta.len() % META_BYTES != 0 {
            control.drop_vec(meta);
            return Err(Error::Corrupt(format!("{} metadata size", perm.name())));
        }
        let mut blocks = Vec::new();
        control.reserve(&mut blocks, meta.len() / META_BYTES)?;
        for record in meta.as_chunks::<META_BYTES>().0 {
            control.check(0)?;
            blocks.push(BlockMeta::read(record));
        }
        control.drop_vec(meta);
        let rows = blocks
            .last()
            .map(|block| block.row_start.checked_add(block.rows as u64))
            .unwrap_or(Some(0))
            .ok_or_else(|| Error::Corrupt("index row count overflow".into()))?;
        let f = File::open(dir.join(format!("{}.dat", perm.name())))?;
        let data = if f.metadata()?.len() > 0 {
            control.charge(64)?;
            Some(Arc::new(map_random(&f)?))
        } else {
            None
        };
        control.charge(std::mem::size_of::<Segments>() as u64 + 32)?;
        let segs = Arc::new(directory(&blocks, control)?);
        control.charge(64)?;
        Ok(PermIndex {
            layer: None,
            ranges: None,
            shift: 0,
            perm,
            data,
            blocks: Arc::new(blocks),
            rows,
            uid: next_uid(),
            segs,
            graph: None,
        })
    }

    pub fn disk_bytes(&self) -> u64 {
        if let Some(v) = &self.layer {
            return v.disk_bytes();
        }
        // The SPO index already accounts for these data, metadata and segment files.
        if self.segs.default_gspo {
            return 0;
        }
        self.range_bytes()
            + self.data.as_ref().map_or(0, |d| d.len() as u64)
            + (self.blocks.len() * META_BYTES) as u64
            + self.segs.map.as_slice().len() as u64
    }

    /// Every stored permutation is segmented. Only the whole-column test decoder differs.
    pub fn segmented(&self) -> bool {
        self.segs.seg_rows != BLOCK_ROWS
    }

    /// The rows `[from, to)` of block `b` that segment `s` holds.
    #[inline]
    pub fn segment_rows(&self, b: usize, s: usize) -> (usize, usize) {
        let n = self.segs.seg_rows;
        let rows = self.blocks[b].rows as usize;
        ((s * n).min(rows), ((s + 1) * n).min(rows))
    }

    /// The segments `[s0, s1)` of block `b` to decode one by one for the rows of the
    /// block with keys in `[lo, hi]`, or `None` when the reader decodes whole columns:
    /// the range covers the whole block, it spans more
    /// than a quarter of the block's segments, or the range is dense (spec X07 §6.5).
    /// An exact key can occur in only one segment, independent of prior range reads.
    pub fn segment_span(&self, b: usize, lo: &Key, hi: &Key) -> Option<(usize, usize)> {
        let d = &self.segs;
        let m = &self.blocks[b];
        if (m.first >= *lo && m.last <= *hi) || (lo != hi && d.dense(b)) {
            return None;
        }
        let n = d.count(b);
        // the last segment that starts at or before `lo` holds its first row, and the
        // segments that start after `hi` hold none of the range
        let s0 = partition(n, |s| d.first_key(b, s) <= *lo).saturating_sub(1);
        if lo == hi {
            return (n > 1).then_some((s0, s0 + 1));
        }
        let s1 = partition(n, |s| d.first_key(b, s) <= *hi).max(s0 + 1);
        (s1 - s0 <= (n / SPARSE_SEGMENTS_DIV).max(1) && s1 - s0 < n).then_some((s0, s1))
    }

    /// [`segment_span`](Self::segment_span), unless the cache holds block `b`'s columns
    /// whole. Ranges use the first column as a proxy. For exact keys this
    /// is a prefetch hint only. Readers must hold the columns before relying
    /// on a whole hit, since the cache can evict them between calls.
    pub fn read_span(
        &self,
        cache: &BlockCache,
        b: usize,
        lo: &Key,
        hi: &Key,
        mask: ColMask,
    ) -> Option<(usize, usize)> {
        let span = self.segment_span(b, lo, hi)?;
        let whole = if lo == hi {
            cache.has_cols(self, b, mask)
        } else {
            cache.holds_whole(self, b, mask)
        };
        (!whole).then_some(span)
    }

    /// Have readers of block `b` decode it whole from now on: a prefetch found that a
    /// request reads more than a quarter of its segments.
    pub(crate) fn mark_dense(&self, b: usize) {
        self.segs.mark_dense(b);
    }

    /// Whether readers read block `b` whole from now on.
    #[cfg(test)]
    pub(crate) fn is_dense(&self, b: usize) -> bool {
        self.segs.dense(b)
    }

    /// The segments of block `b` a request may read one by one before it reads the block
    /// whole (see [`mark_dense`](Self::mark_dense)).
    pub(crate) fn dense_limit(&self, b: usize) -> usize {
        self.segs.dense_limit(b) as usize
    }

    /// Whether segment `s` of block `b` is the block's last.
    #[inline]
    pub(crate) fn last_segment(&self, b: usize, s: usize) -> bool {
        s + 1 >= self.segs.count(b)
    }

    /// The number of segments of block `b`, or `None` if the block does not exist.
    pub fn segment_count(&self, b: usize) -> Option<usize> {
        (b < self.blocks.len()).then(|| self.segs.count(b))
    }

    /// The first key of segment `s` of block `b`.
    pub fn segment_first(&self, b: usize, s: usize) -> Key {
        self.segs.first_key(b, s)
    }

    #[cfg(all(test, unix))]
    pub(crate) fn directory_hinted(&self, b: usize) -> bool {
        self.segs.hinted[b / 64].load(std::sync::atomic::Ordering::Relaxed) & (1 << (b % 64)) != 0
    }

    /// Ask the kernel for block `b`'s directory entries, before a reader searches them,
    /// once per process: the entries are small and stay in the page cache.
    pub(crate) fn prefetch_directory(&self, b: usize) {
        use std::sync::atomic::Ordering::Relaxed;
        let d = &self.segs;
        if !d.children.is_empty() {
            return;
        }
        let bit = 1u64 << (b % 64);
        let word = &d.hinted[b / 64];
        if word.load(Relaxed) & bit == 0 && word.fetch_or(bit, Relaxed) & bit == 0 {
            let (off, len) = d.span(b);
            d.map.will_need(IoFile::of_perm(self.perm), off, off + len);
        }
    }

    #[inline]
    fn physical_column(&self, logical: usize) -> PhysicalColumn {
        PhysicalColumn(if self.segs.default_gspo {
            [3, 0, 1, 2][logical]
        } else {
            logical
        })
    }

    /// The bytes of column `c` of block `b`: `(offset, length)` in the data file.
    fn column_span(&self, b: usize, PhysicalColumn(c): PhysicalColumn) -> (usize, usize) {
        let m = &self.blocks[b];
        let off = m.offset as usize + m.col_len[..c].iter().map(|&l| l as usize).sum::<usize>();
        (off, m.col_len[c] as usize)
    }

    /// The bytes of the frames of segments `[s0, s1)` of block `b` in column `c`:
    /// `(offset, length)`, checked to lie inside the column.
    pub(crate) fn frames_span(
        &self,
        b: usize,
        c: usize,
        s0: usize,
        s1: usize,
    ) -> Result<(usize, usize)> {
        let d = &self.segs;
        let physical = self.physical_column(c);
        let (off, len) = self.column_span(b, physical);
        let PhysicalColumn(c) = physical;
        let before: usize = (0..s0).map(|s| d.frame_len(b, s, c)).sum();
        let span: usize = (s0..s1).map(|s| d.frame_len(b, s, c)).sum();
        if before + span > len {
            return Err(Error::Corrupt(format!(
                "{}.seg: block {b} column {c} frames end past the column",
                self.perm.name()
            )));
        }
        Ok((off + before, span))
    }

    /// Ask the kernel for the frames of segments `[s0, s1)` of block `b` in the columns of
    /// `mask`, unless the cache holds them. Returns whether it lacked one.
    pub(crate) fn prefetch_segments(
        &self,
        cache: &BlockCache,
        b: usize,
        (s0, s1): (usize, usize),
        mask: ColMask,
    ) -> bool {
        let mask = mask & ALL_COLS;
        let missing = (s0..s1).any(|s| !cache.has_segment(self, b, s, mask));
        if !missing || !io_hints() {
            return missing;
        }
        self.hint_segments(b, (s0, s1), mask);
        true
    }

    /// Whether the cache holds what a reader of the rows of block `b` in `[lo, hi]`
    /// decodes, the segments of [`segment_span`](Self::segment_span) or the whole columns
    /// in `mask`.
    pub(crate) fn range_cached(
        &self,
        cache: &BlockCache,
        b: usize,
        lo: &Key,
        hi: &Key,
        mask: ColMask,
    ) -> bool {
        match self.read_span(cache, b, lo, hi, mask) {
            Some((s0, s1)) => (s0..s1).all(|s| cache.has_segment(self, b, s, mask)),
            None => cache.has_cols(self, b, mask),
        }
    }

    /// [`prefetch`](Self::prefetch) of what a reader of the rows of block `b` in
    /// `[lo, hi]` decodes: the segments of [`segment_span`](Self::segment_span), or the
    /// whole columns in `mask`.
    pub(crate) fn prefetch_range(
        &self,
        cache: &BlockCache,
        b: usize,
        lo: &Key,
        hi: &Key,
        mask: ColMask,
    ) -> bool {
        match self.read_span(cache, b, lo, hi, mask) {
            Some(span) => self.prefetch_segments(cache, b, span, mask),
            None => self.prefetch(cache, b, mask),
        }
    }

    /// Ask the kernel for the frames of segments `[s0, s1)` of block `b` in the columns of
    /// `mask` that a reader takes from the file.
    pub(crate) fn hint_segments(&self, b: usize, (s0, s1): (usize, usize), mask: ColMask) {
        let mask = self.stored(b, mask);
        if mask == 0 || !io_hints() {
            return;
        }
        let Some(data) = self.hint_map(b) else {
            return;
        };
        for c in (0..4).filter(|c| mask & (1 << c) != 0) {
            if let Ok((off, len)) = self.frames_span(b, c, s0, s1) {
                will_need(IoFile::of_perm(self.perm), &data, off, len);
            }
        }
    }

    /// Ask the kernel for `len` bytes at `off` of the data file that holds block `b`.
    /// Returns whether it was asked.
    fn will_need(&self, b: usize, off: usize, len: usize) -> bool {
        self.hint_map(b)
            .is_some_and(|data| will_need(IoFile::of_perm(self.perm), &data, off, len))
    }

    /// Decode segment `s` of column `c` of block `b`, asking the kernel for its bytes
    /// first when `hint`.
    pub fn decode_segment(&self, b: usize, c: usize, s: usize, hint: bool) -> Result<Col> {
        if let Some(v) = &self.layer {
            return v.column(b, c, Some(s), hint);
        }
        let mapping;
        let data = if let Some(data) = &self.data {
            data
        } else {
            mapping = self.mapping(b)?;
            &mapping
        };
        let (off, len) = self.frames_span(b, c, s, s + 1)?;
        if hint {
            will_need(IoFile::of_perm(self.perm), data, off, len);
        }
        let bytes = data.get(off..off + len).ok_or_else(|| {
            Error::Corrupt(format!(
                "{}.dat: block {b} ends past the end of the file",
                self.perm.name()
            ))
        })?;
        let (r0, r1) = self.segment_rows(b, s);
        crate::ioacct::column_decoded(self.perm, r1 - r0, len);
        if crate::ioacct::profiling() {
            crate::ioacct::touch(IoFile::of_perm(self.perm), data.as_ptr(), off, len);
            let _wait = crate::ioacct::timer(crate::ioacct::Phase::IndexWait);
            crate::ioacct::fault_in(bytes);
        }
        let _decode = crate::ioacct::timer(crate::ioacct::Phase::IndexDecode);
        self.decode_segment_bytes(b, bytes, r1 - r0)
    }

    /// Positional builder reads and mapped segment reads share the codec
    /// check and the conversion from stored ranks to grid labels.
    pub(crate) fn decode_segment_bytes(&self, b: usize, bytes: &[u8], rows: usize) -> Result<Col> {
        self.segs.check_codec(b, bytes)?;
        self.restore_column(decode_column(bytes, rows)?)
    }

    fn restore_column(&self, mut col: Col) -> Result<Col> {
        if self.shift != 0 {
            ranges::restore(
                &mut Arc::get_mut(&mut col.0)
                    .expect("newly decoded column")
                    .values,
                self.shift,
            );
        }
        Ok(col)
    }

    /// The encoded bytes of block `b` (its four columns).
    pub(crate) fn raw_block(&self, b: usize) -> Result<&[u8]> {
        let m = &self.blocks[b];
        let len: usize = m.col_len.iter().map(|&l| l as usize).sum();
        self.data
            .as_ref()
            .and_then(|d| d.get(m.offset as usize..m.offset as usize + len))
            .ok_or_else(|| {
                Error::Corrupt(format!(
                    "{}.dat: block {b} ends past the end of the file",
                    self.perm.name()
                ))
            })
    }

    pub fn decode_block(&self, b: usize) -> Result<Block> {
        let m = &self.blocks[b];
        let mut cols: [Col; 4] = std::array::from_fn(|_| empty_col());
        for (c, col) in cols.iter_mut().enumerate() {
            *col = self.decode_col(b, c)?;
        }
        Ok(Block {
            cols,
            rows: m.rows as usize,
        })
    }

    /// Ask the kernel to start reading the columns in `mask` of block `b` (and those
    /// between them), unless the cache holds them decoded. A reader that knows the
    /// blocks it will visit asks for all of them first, so that a cold server reads them
    /// in parallel instead of one after another (see [`io_hints`]). Returns whether the
    /// cache lacked a column of `mask` in block `b`, whether or not hints are on, so that
    /// a caller can skip its other cold-path work for blocks that are warm.
    pub fn prefetch(&self, cache: &BlockCache, b: usize, mask: ColMask) -> bool {
        let mask = mask & ALL_COLS;
        if mask == 0 || cache.has_cols(self, b, mask) {
            return false;
        }
        if !io_hints() {
            return true;
        }
        if let Some((from, to)) = self.span(b, mask) {
            self.will_need(b, from, to - from);
        }
        true
    }

    /// The value of column `c` of block `b` when its first and last keys prove that every
    /// row holds the same one. Keys are sorted, so a column is constant when the two keys
    /// agree on it and on every column before it. Most blocks of `pso` and `pos` hold one
    /// predicate. Small blocks are left out, since their columns cost little.
    #[inline]
    fn constant(&self, b: usize, c: usize) -> Option<u64> {
        let m = self.blocks.get(b)?;
        (self.layer.is_none() && m.rows as usize >= CONSTANT_ROWS && m.first[..=c] == m.last[..=c])
            .then(|| m.first[c])
    }

    /// The columns of `mask` that a reader of block `b` takes from the file. The cache
    /// makes the others from the block's keys, see [`constant`](Self::constant).
    #[inline]
    fn varying(&self, b: usize, mask: ColMask) -> ColMask {
        (0..4)
            .filter(|&c| mask & (1 << c) != 0 && self.constant(b, c).is_none())
            .fold(0, |m, c| m | 1 << c)
    }

    #[cfg(test)]
    pub(crate) fn shared_graph(&self) -> Option<u64> {
        self.graph
    }

    /// The value of column `c` when it is the graph and the generation holds one graph.
    #[inline]
    fn only_graph(&self, c: usize) -> Option<u64> {
        self.graph.filter(|_| c == self.perm.col_of(G))
    }

    /// The columns of `mask` that a read of block `b` takes from the file: the
    /// [`varying`](Self::varying) ones except the graph of a generation that holds one.
    #[inline]
    fn stored(&self, b: usize, mask: ColMask) -> ColMask {
        let mask = self.varying(b, mask);
        match self.graph {
            Some(_) => mask & !(1 << self.perm.col_of(G)),
            None => mask,
        }
    }

    /// The bytes of the file that hold the columns in `mask` of block `b` (and the columns
    /// between them): `[from, to)`. Columns that hold one value are not read.
    fn span(&self, b: usize, mask: ColMask) -> Option<(usize, usize)> {
        let mask = self.stored(b, mask);
        let m = self.blocks.get(b)?;
        if mask == 0 {
            return None;
        }
        let mask = if self.segs.default_gspo {
            (mask >> 1) | ((mask & 1) << 3)
        } else {
            mask
        };
        let first = mask.trailing_zeros() as usize;
        let last = 7 - mask.leading_zeros() as usize;
        let at = |c: usize| {
            m.offset as usize + m.col_len[..c].iter().map(|&l| l as usize).sum::<usize>()
        };
        Some((at(first), at(last + 1)))
    }

    /// Decode one column of a block (columns are compressed separately).
    pub fn decode_col(&self, b: usize, c: usize) -> Result<Col> {
        self.decode_col_hinted(b, c, true)
    }

    /// [`decode_col`](Self::decode_col), asking the kernel for the column's bytes first
    /// only when `hint`: a pass that has read ahead (see [`ReadAhead`]) has asked already.
    pub fn decode_col_hinted(&self, b: usize, c: usize, hint: bool) -> Result<Col> {
        if let Some(v) = &self.layer {
            return v.column(b, c, None, hint);
        }
        let m = &self.blocks[b];
        let mapping;
        let data = if let Some(data) = &self.data {
            data
        } else {
            mapping = self.mapping(b)?;
            &mapping
        };
        let physical = self.physical_column(c);
        let (off, len) = self.column_span(b, physical);
        // this column and the block's later ones, which a scan usually decodes next: one
        // read on a cold file instead of a page fault per page
        if hint {
            will_need(
                IoFile::of_perm(self.perm),
                data,
                off,
                m.col_len[physical.0..]
                    .iter()
                    .map(|&l| l as usize)
                    .sum::<usize>(),
            );
        }
        let bytes = data.get(off..off + len).ok_or_else(|| {
            Error::Corrupt(format!(
                "{}.dat: block {b} ends past the end of the file",
                self.perm.name()
            ))
        })?;
        crate::ioacct::column_decoded(self.perm, m.rows as usize, bytes.len());
        if crate::ioacct::profiling() {
            crate::ioacct::touch(IoFile::of_perm(self.perm), data.as_ptr(), off, bytes.len());
            // the wait for the pages, apart from the decoding
            let _wait = crate::ioacct::timer(crate::ioacct::Phase::IndexWait);
            crate::ioacct::fault_in(bytes);
        }
        let _decode = crate::ioacct::timer(crate::ioacct::Phase::IndexDecode);
        #[cfg(test)]
        if !self.segmented() {
            return decode_column(bytes, m.rows as usize);
        }
        self.decode_block_column(b, c, bytes)
    }

    /// Both mapped queries and positional statistics reads must verify the
    /// segment codec and restore grid labels after decoding each frame.
    pub(crate) fn decode_block_column(&self, b: usize, c: usize, bytes: &[u8]) -> Result<Col> {
        self.decode_block_column_with(b, c, bytes, decode_frame_into)
    }

    fn decode_block_column_with(
        &self,
        b: usize,
        c: usize,
        bytes: &[u8],
        mut decode: impl FnMut(&[u8], &mut [u64]) -> Result<()>,
    ) -> Result<Col> {
        let m = &self.blocks[b];
        let d = &self.segs;
        let PhysicalColumn(c) = self.physical_column(c);
        // every frame into one buffer, as the block cache keeps it
        let rows = m.rows as usize;
        let mut col: Box<[u64]> = vec![0u64; rows].into_boxed_slice();
        let mut at = 0usize;
        for (s, out) in col.chunks_mut(d.seg_rows).enumerate() {
            let len = d.frame_len(b, s, c);
            let frame = bytes.get(at..at + len).ok_or_else(|| {
                Error::Corrupt(format!(
                    "{}.seg: block {b} column {c} frames end past the column",
                    self.perm.name()
                ))
            })?;
            d.check_codec(b, frame)?;
            decode(frame, out)?;
            ranges::restore(out, self.shift);
            at += len;
        }
        if at != bytes.len() {
            return Err(Error::Corrupt(format!(
                "{}.seg: block {b} column {c} frames cover {at} of {} bytes",
                self.perm.name(),
                bytes.len()
            )));
        }
        Ok(Col::new(col))
    }

    /// Block index range `[lo, hi)` that may contain keys with this prefix
    /// (QLever-style block skipping on in-RAM first/last keys).
    pub fn block_range(&self, prefix: &[u64]) -> (usize, usize) {
        self.key_block_range(&pad(prefix, 0), &pad(prefix, u64::MAX))
    }

    /// Block index range `[lo, hi)` that may contain keys in `[lo_key, hi_key]`.
    pub fn key_block_range(&self, lo_key: &Key, hi_key: &Key) -> (usize, usize) {
        let lo = self.blocks.partition_point(|b| b.last < *lo_key);
        let hi = self.blocks.partition_point(|b| b.first <= *hi_key);
        (lo, hi.max(lo))
    }
}

#[inline]
pub fn pad(prefix: &[u64], fill: u64) -> Key {
    let mut k = [fill; 4];
    k[..prefix.len()].copy_from_slice(prefix);
    k
}

pub(crate) fn next_uid() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static UID: AtomicU64 = AtomicU64::new(1);
    UID.fetch_add(1, Ordering::Relaxed)
}

/// Keep the full block ordinal independent of the segment number. The last
/// field packs the namespace above the column's low eight bits.
type ColumnKey = (u64, usize, u32, u32);
type ColumnCache = quick_cache::sync::Cache<ColumnKey, Col, BlockWeighter>;

/// Zero denotes the whole column. Individual segments are numbered from one.
const WHOLE: u32 = 0;

/// The segment field of a column that holds one value throughout. Its key is the value
/// and the number of rows in place of the index and the block, so that every block and
/// segment with that value and length shares one entry of a namespace.
const CONSTANT: u32 = u32::MAX;

/// The rows a block needs before its constant columns are shared.
const CONSTANT_ROWS: usize = BLOCK_ROWS / 2;

/// The decoded-column storage that stores can share. A server holds one for all its
/// datasets, and each store reads through its own [`BlockCache`] view of it.
pub struct SharedBlocks {
    pub(crate) retained: crate::store::caches::Retained,
    cache: Arc<ColumnCache>,
}

/// What one namespace holds in a shared cache.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NamespaceUsage {
    pub bytes: u64,
    pub entries: u64,
}

impl SharedBlocks {
    pub fn new(bytes: u64) -> SharedBlocks {
        SharedBlocks {
            retained: Default::default(),
            cache: Arc::new(new_column_cache(bytes)),
        }
    }

    /// The bytes the cache may hold.
    pub fn capacity(&self) -> u64 {
        self.cache.capacity()
    }

    /// The bytes it holds now, for all namespaces.
    pub fn bytes(&self) -> u64 {
        self.cache.weight()
    }

    pub fn entries(&self) -> usize {
        self.cache.len()
    }

    /// Bytes and entries by namespace, in one pass over the cache.
    pub fn usage(&self) -> std::collections::HashMap<u32, NamespaceUsage> {
        let mut out: std::collections::HashMap<u32, NamespaceUsage> = Default::default();
        for ((_, _, _, c), v) in self.cache.iter() {
            let u = out.entry(c >> 8).or_default();
            u.bytes += (v.len() * 8).max(1) as u64;
            u.entries += 1;
        }
        out
    }
}

/// The cache of decoded columns keeps quick_cache's default of four shards per CPU.
/// That is safe here, unlike in the result and SERVICE caches, because quick_cache halves
/// the shard count until each shard expects at least 32 items, and the expected items
/// are the budget over one column's bytes, or 64 for a small budget. A shard therefore
/// holds about 32 columns, or half the budget when the floor of 64 applies, so a column
/// of [`BLOCK_ROWS`] ids fits its shard in every budget of 1 MiB or more.
fn new_column_cache(bytes: u64) -> ColumnCache {
    quick_cache::sync::Cache::with_weighter(
        (bytes / (BLOCK_ROWS as u64 * 8)).max(64) as usize,
        bytes,
        BlockWeighter,
    )
}

/// A store's view of the cache of decoded block columns. Hits and misses are the view's
/// own. A view made by [`BlockCache::new`] owns its storage, and a view made by
/// [`BlockCache::attach`] shares it with the other views of a [`SharedBlocks`].
pub struct BlockCache {
    pub(crate) retained: crate::store::caches::Retained,
    cache: Arc<ColumnCache>,
    /// the namespace in the keys of the entries this view decodes
    ns: u32,
    /// the storage is shared with other views, so `bytes` and `entries` count the
    /// namespace's entries only
    shared: bool,
    hits: std::sync::atomic::AtomicU64,
    misses: std::sync::atomic::AtomicU64,
    /// decoded blocks are added (false: a read-through view, see [`BlockCache::read_through`])
    fill: bool,
    // A writer can hand this view to a worker on a shared Rayon pool.
    // Apply its tier policy at the leaf read, never across a Rayon join.
    pub(crate) local_only: bool,
    #[cfg(test)]
    decode_hook: Option<Arc<dyn Fn() + Send + Sync>>,
}

#[cfg(test)]
thread_local! {
    static DECODE_POOL_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    // Simulate eviction after span selection but before acquiring a whole column.
    static EVICT_ON_GET: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    /// [`BlockCache::has_cols`] calls on this thread
    static HAS_COLS_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The threads that decode blocks ahead of a reader (see [`BlockCache::warm`]). They are
/// not the global pool, so a parallel scan that uses it does not queue point lookups. The
/// pool starts at the first request that decodes ahead, not with a cache, so a process
/// that never does holds no threads. `None` when the threads could not be started, and the
/// caller then decodes on its own thread.
fn decode_pool() -> Option<&'static rayon::ThreadPool> {
    #[cfg(test)]
    DECODE_POOL_CALLS.with(|n| n.set(n.get() + 1));
    static POOL: std::sync::OnceLock<Option<rayon::ThreadPool>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let cpus = std::thread::available_parallelism().map_or(2, |n| n.get());
        rayon::ThreadPoolBuilder::new()
            .num_threads((cpus / 2).clamp(2, 8))
            .thread_name(|i| format!("sparkles-decode-{i}"))
            .start_handler(|_| crate::threads::started())
            .build()
            .ok()
    })
    .as_ref()
}

/// The smallest budget of one warm request in a cache of at least four times its size,
/// see [`warm_budget`].
const WARM_FLOOR: u64 = 64 << 20;

/// The most decoded bytes one prefetch request may add to a cache of `capacity` bytes: an
/// eighth of the cache, so that one request cannot push out what the other queries hold,
/// but at least [`WARM_FLOOR`] or a quarter of the cache, whichever is smaller. A request
/// over its budget warms nothing, so with an eighth alone the 256 MiB cache of the `small`
/// memory profile declined the parallel decode of a cold `star-lookup` at 10.5M triples,
/// which the 1 GiB default admits, and the query took 1.6 to 1.7 times as long (roadmap
/// item 97). Caches of 512 MiB and more keep the eighth.
fn warm_budget(capacity: u64) -> u64 {
    (capacity / 8).max(WARM_FLOOR.min(capacity / 4))
}

#[derive(Clone)]
struct BlockWeighter;
impl quick_cache::Weighter<ColumnKey, Col> for BlockWeighter {
    fn weight(&self, _k: &ColumnKey, v: &Col) -> u64 {
        (v.len() * 8).max(1) as u64
    }
}

fn empty_col() -> Col {
    static EMPTY: std::sync::OnceLock<Col> = std::sync::OnceLock::new();
    EMPTY.get_or_init(|| Col::from(Vec::new())).clone()
}

impl BlockCache {
    /// Charge a cache payload that a reader of this generation retains.
    /// Work-only and unpooled stores have no retained parent.
    #[doc(hidden)]
    pub fn reserve_retained(
        &self,
        bytes: u64,
    ) -> crate::Result<Option<sparkles_budget::MemoryLease>> {
        self.retained.reserve(bytes)
    }

    // Each cached column or segment needs its own lease, independent of
    // the request's temporary decode workspace.
    fn admit_wide(&self, col: &mut Col) -> bool {
        if !self.fill {
            return false;
        }
        let Ok(lease) = self.retained.reserve((col.len() as u64 * 8).max(1)) else {
            return false;
        };
        if let Some(lease) = lease {
            let Some(data) = Arc::get_mut(&mut col.0) else {
                return false;
            };
            data.lease = Some(lease);
        }
        true
    }

    fn keep(&self, key: ColumnKey, mut col: Col) -> Col {
        if self.admit_wide(&mut col) {
            self.cache.insert(key, col.clone());
        }
        col
    }

    /// The key of column `c` of block `b`, whole (`seg` [`WHOLE`]) or of segment
    /// `seg - 1`, or the shared key of a column with one value (see [`CONSTANT`]).
    #[inline]
    fn key(&self, idx: &PermIndex, b: usize, c: usize, seg: u32) -> ColumnKey {
        if let Some(value) = idx.constant(b, c) {
            let rows = if seg == WHOLE {
                idx.blocks[b].rows as usize
            } else {
                let (from, to) = idx.segment_rows(b, seg as usize - 1);
                to - from
            };
            return (value, rows, CONSTANT, self.ns << 8);
        }
        let (uid, b) = idx.identity(b);
        (uid, b, seg, self.ns << 8 | c as u32)
    }

    /// Make the column of `key`, a [`CONSTANT`] one the cache lacks, and keep it. This
    /// reads nothing from the index, but counts as a miss.
    fn make_constant(&self, key: ColumnKey) -> Col {
        debug_assert_eq!(key.2, CONSTANT);
        self.misses
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.keep(key, Col::from(vec![key.0; key.1]))
    }

    /// Whether the cache holds the first column of `mask` of block `b` whole, one lookup
    /// that tells a reader of a few rows to use the whole columns. A constant column says
    /// nothing about the block, so the first varying one stands for the mask.
    #[inline]
    pub(crate) fn holds_whole(&self, idx: &PermIndex, b: usize, mask: ColMask) -> bool {
        let mask = mask & ALL_COLS;
        let c = idx.varying(b, mask).trailing_zeros() as usize;
        if c >= 4 {
            return mask != 0;
        }
        self.cache.peek(&self.key(idx, b, c, WHOLE)).is_some()
    }

    /// Whether the columns in `mask` of segment `s` of block `b` are in the cache, as the
    /// segment or in the whole column, without counting a hit or miss. A constant column
    /// needs no read, so it counts as held.
    pub(crate) fn has_segment(&self, idx: &PermIndex, b: usize, s: usize, mask: ColMask) -> bool {
        let mask = idx.varying(b, mask);
        (0..4).all(|c| {
            mask & (1 << c) == 0
                || self
                    .cache
                    .peek(&self.key(idx, b, c, s as u32 + 1))
                    .is_some()
                || self.cache.peek(&self.key(idx, b, c, WHOLE)).is_some()
        })
    }

    /// Segment `s` of block `b` with the columns in `mask` (the others are empty), as a
    /// block of the segment's rows. A column the cache holds whole is cut from it, and a
    /// missing one is decoded from its frame alone. Either is kept as the segment.
    pub fn get_segment(
        &self,
        idx: &PermIndex,
        b: usize,
        s: usize,
        mask: ColMask,
        hint: bool,
    ) -> Result<Block> {
        self.segment_counted(idx, b, s, mask, hint, true)
    }

    /// Read the candidate segment of an exact key without advancing range density.
    /// A caller that memoizes segments can reuse the result for later keys.
    pub fn get_point_segment(&self, idx: &PermIndex, b: usize, s: usize) -> Result<Block> {
        self.segment_counted(idx, b, s, ALL_COLS, true, false)
    }

    /// [`get_segment`](Self::get_segment), counting a decode toward the block's limit of
    /// segments read one by one when `count` (a prefetch counts its segments itself).
    fn segment_counted(
        &self,
        idx: &PermIndex,
        b: usize,
        s: usize,
        mask: ColMask,
        hint: bool,
        count: bool,
    ) -> Result<Block> {
        let (r0, r1) = idx.segment_rows(b, s);
        let mut decoded = false;
        let mut hinted = !hint;
        let mut cols: [Col; 4] = std::array::from_fn(|_| empty_col());
        // hits are counted once per call, as in `get_cols_hinted`
        let mut hits = 0;
        for (c, col) in cols.iter_mut().enumerate() {
            if mask & (1 << c) == 0 {
                continue;
            }
            let key = self.key(idx, b, c, s as u32 + 1);
            if let Some(v) = self.cache.get(&key) {
                hits += 1;
                *col = v;
                continue;
            }
            if key.2 == CONSTANT {
                *col = self.make_constant(key);
                continue;
            }
            if let Some(whole) = self.cache.get(&self.key(idx, b, c, WHOLE)) {
                // cut once and kept, so that later requests find the segment
                hits += 1;
                let v = Col::from(whole[r0..r1].to_vec());
                *col = self.keep(key, v);
                continue;
            }
            self.misses
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            #[cfg(test)]
            if let Some(hook) = &self.decode_hook {
                hook();
            }
            let _local = self.local_only.then(crate::store::tier::LocalOnly::enter);
            if let Some(graph) = idx.only_graph(c) {
                *col = self.keep(key, Col::from(vec![graph; r1 - r0]));
                decoded = true;
                continue;
            }
            // the segment's frames lie apart, one per column: on a cold file, the first
            // missing one asks for it and the later columns' together, so their reads
            // overlap
            if !hinted {
                hinted = true;
                idx.hint_segments(b, (s, s + 1), mask & !((1 << c) - 1));
            }
            let v = match idx.decode_segment(b, c, s, false) {
                Ok(v) => v,
                Err(e) => {
                    self.count_hits(hits);
                    return Err(e);
                }
            };
            *col = self.keep(key, v);
            decoded = true;
        }
        self.count_hits(hits);
        if decoded && count {
            idx.segs.note_sparse_read(b);
        }
        Ok(Block {
            cols,
            rows: r1 - r0,
        })
    }

    #[inline]
    fn count_hits(&self, n: u64) {
        if n > 0 {
            self.hits.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// A cache of its own, of at most `bytes`.
    pub fn new(bytes: u64) -> BlockCache {
        BlockCache {
            retained: Default::default(),
            cache: Arc::new(new_column_cache(bytes)),
            ns: 0,
            shared: false,
            hits: Default::default(),
            misses: Default::default(),
            fill: true,
            local_only: false,
            #[cfg(test)]
            decode_hook: None,
        }
    }

    /// A view of `shared` whose entries belong to namespace `ns` (at most 2^24 - 1).
    pub fn attach(shared: &SharedBlocks, ns: u32) -> BlockCache {
        BlockCache {
            retained: shared.retained.clone(),
            cache: shared.cache.clone(),
            ns: ns & 0xff_ffff,
            shared: true,
            hits: Default::default(),
            misses: Default::default(),
            fill: true,
            local_only: false,
            #[cfg(test)]
            decode_hook: None,
        }
    }

    /// A view of the same cache that uses its blocks but never adds any: for one-off
    /// full scans (exports, backups) that would otherwise evict the blocks queries use.
    /// Its hit and miss counts are its own.
    pub fn read_through(&self) -> BlockCache {
        BlockCache {
            retained: self.retained.clone(),
            cache: self.cache.clone(),
            ns: self.ns,
            shared: self.shared,
            hits: Default::default(),
            misses: Default::default(),
            fill: false,
            local_only: self.local_only,
            #[cfg(test)]
            decode_hook: None,
        }
    }

    /// A block with all four columns.
    pub fn get(&self, idx: &PermIndex, b: usize) -> Result<Block> {
        self.get_cols(idx, b, ALL_COLS)
    }

    /// A block with the columns in `mask` (the others are empty).
    pub fn get_cols(&self, idx: &PermIndex, b: usize, mask: ColMask) -> Result<Block> {
        self.get_cols_hinted(idx, b, mask, true)
    }

    /// [`get_cols`](Self::get_cols) for a pass that has read the block ahead (`hint`
    /// false, see [`ReadAhead`]).
    pub fn get_cols_hinted(
        &self,
        idx: &PermIndex,
        b: usize,
        mask: ColMask,
        hint: bool,
    ) -> Result<Block> {
        let mut cols: [Col; 4] = std::array::from_fn(|_| empty_col());
        // hits are counted once per call: parallel readers of warm blocks contend on the
        // counter's cache line
        let mut hits = 0;
        for (c, col) in cols.iter_mut().enumerate() {
            if mask & (1 << c) == 0 {
                continue;
            }
            let key = self.key(idx, b, c, WHOLE);
            #[cfg(test)]
            self.evict_on_get(idx, b, c);
            *col = match self.cache.get(&key) {
                Some(v) => {
                    hits += 1;
                    v
                }
                None if key.2 == CONSTANT => self.make_constant(key),
                None => {
                    self.misses
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    #[cfg(test)]
                    if let Some(hook) = &self.decode_hook {
                        hook();
                    }
                    let _local = self.local_only.then(crate::store::tier::LocalOnly::enter);
                    let v = match idx.only_graph(c) {
                        Some(graph) => Ok(Col::from(vec![graph; idx.blocks[b].rows as usize])),
                        None => idx.decode_col_hinted(b, c, hint),
                    };
                    let v = match v {
                        Ok(v) => v,
                        Err(e) => {
                            self.count_hits(hits);
                            return Err(e);
                        }
                    };
                    self.keep(key, v)
                }
            };
        }
        self.count_hits(hits);
        Ok(Block {
            cols,
            rows: idx.blocks[b].rows as usize,
        })
    }

    /// A block with the columns in `mask` if the cache holds all of them decoded, counting
    /// a hit for each, and nothing otherwise (no miss, no hit, no decode). A pass uses it
    /// to skip its read-ahead bookkeeping for warm blocks. A constant column is made when
    /// absent, since it needs no read.
    pub fn get_cols_cached(&self, idx: &PermIndex, b: usize, mask: ColMask) -> Option<Block> {
        let mut cols: [Col; 4] = std::array::from_fn(|_| empty_col());
        let mut found = 0u64;
        let mut absent: [Option<ColumnKey>; 4] = [None; 4];
        for (c, col) in cols.iter_mut().enumerate() {
            if mask & (1 << c) == 0 {
                continue;
            }
            #[cfg(test)]
            self.evict_on_get(idx, b, c);
            let key = self.key(idx, b, c, WHOLE);
            match self.cache.get(&key) {
                Some(v) => {
                    *col = v;
                    found += 1;
                }
                None if key.2 == CONSTANT => absent[c] = Some(key),
                None => return None,
            }
        }
        // made only once the columns that need a read are known to be held
        for (col, key) in cols.iter_mut().zip(absent) {
            if let Some(key) = key {
                *col = self.make_constant(key);
            }
        }
        self.hits
            .fetch_add(found, std::sync::atomic::Ordering::Relaxed);
        Some(Block {
            cols,
            rows: idx.blocks[b].rows as usize,
        })
    }

    /// Decode the columns in `mask` of `blocks` that the cache lacks, in parallel on a pool
    /// of its own, and keep them. A scan or join that has asked the kernel for these
    /// blocks decodes them one by one otherwise, and on a lookup that touches dozens of
    /// blocks for a few rows each the decoding is most of the time. Only columns the reader
    /// decodes anyway are decoded. Does nothing for a read-through view, which keeps no
    /// blocks, for few columns, or when the distinct missing decoded bytes exceed cache
    /// capacity. Checks stop optional work cooperatively. Already-started decodes may finish.
    pub fn warm(
        &self,
        idx: &PermIndex,
        blocks: &[usize],
        mask: ColMask,
        check: &(dyn Fn() -> Result<()> + Sync),
    ) -> Result<()> {
        check()?;
        let mut work = self.warm_columns(idx);
        for &b in blocks {
            check()?;
            work.add(b, mask);
        }
        work.finish(check)
    }

    /// A bounded candidate set shared with join prefetch, so even enumeration stops
    /// retaining work once the distinct missing columns exceed the decoded byte budget.
    pub(crate) fn warm_columns<'a>(&'a self, idx: &'a PermIndex) -> WarmColumns<'a> {
        WarmColumns {
            cache: self,
            idx,
            work: Vec::new(),
            seen: Default::default(),
            bytes: 0,
            segments: 0,
            budget: warm_budget(self.cache.capacity()),
            eligible: self.fill,
        }
    }

    #[cfg(test)]
    fn evict_on_get(&self, idx: &PermIndex, b: usize, c: usize) {
        EVICT_ON_GET.with(|column| {
            if column.get() == Some(c) {
                column.set(None);
                self.evict_column(idx, b, c as u8);
            }
        });
    }

    #[cfg(test)]
    pub(crate) fn evict_column(&self, idx: &PermIndex, b: usize, c: u8) {
        let key = self.key(idx, b, c as usize, WHOLE);
        // the entry of a constant column belongs to other blocks too
        if key.2 != CONSTANT {
            assert!(self.cache.remove(&key).is_some());
        }
    }

    /// Whether the columns in `mask` of block `b` are decoded in the cache, without
    /// decoding them or counting a hit or miss. A constant column needs no read, so it
    /// counts as held.
    pub fn has_cols(&self, idx: &PermIndex, b: usize, mask: ColMask) -> bool {
        #[cfg(test)]
        HAS_COLS_CALLS.with(|n| n.set(n.get() + 1));
        let mask = idx.varying(b, mask);
        (0..4)
            .all(|c| mask & (1 << c) == 0 || self.cache.peek(&self.key(idx, b, c, WHOLE)).is_some())
    }

    /// The bytes this view's namespace holds. A cache of its own counts all its entries.
    pub fn bytes(&self) -> u64 {
        if !self.shared {
            return self.cache.weight();
        }
        self.usage().bytes
    }
    /// The entries this view's namespace holds.
    pub fn entries(&self) -> usize {
        if !self.shared {
            return self.cache.len();
        }
        self.usage().entries as usize
    }
    /// The bytes the underlying cache holds for all its views together, which unlike
    /// [`bytes`](Self::bytes) of a shared view costs no walk over the entries.
    pub(crate) fn total_bytes(&self) -> u64 {
        self.cache.weight()
    }
    /// The bytes the underlying cache may hold, shared with other views or not.
    pub fn capacity(&self) -> u64 {
        self.cache.capacity()
    }
    /// The namespace of this view's entries.
    pub fn namespace(&self) -> u32 {
        self.ns
    }

    /// The decoded parts of the blocks of `perms` that this view holds, for a prewarm
    /// list (spec X07 §7): per permutation, `(block, part, mask)` in block order, where
    /// part 0 stands for whole columns, part `s + 1` for segment `s`, and `mask` holds
    /// the columns the cache has of that part. Constant columns belong to no one block
    /// and need no read, so the list leaves them out.
    pub(crate) fn held_parts(&self, perms: &[&PermIndex]) -> Vec<Vec<(u32, u32, ColMask)>> {
        let mut held: Vec<std::collections::BTreeMap<(u32, u32), ColMask>> =
            vec![Default::default(); perms.len()];
        // The keys name a block of a partitioned index by its range and its ordinal there.
        let mut owners = rustc_hash::FxHashMap::default();
        for (i, p) in perms.iter().enumerate() {
            for (uid, start) in p.cache_uids() {
                owners.entry(uid).or_insert((i, start));
            }
        }
        for ((uid, b, part, c), _) in self.cache.iter() {
            if c >> 8 != self.ns || part == CONSTANT {
                continue;
            }
            if let Some(&(i, start)) = owners.get(&uid) {
                // Prewarm files use u32 block ordinals. Skip an unrepresentable
                // hint instead of wrapping it onto a different block.
                if let Ok(block) = u32::try_from(start + b) {
                    *held[i].entry((block, part)).or_default() |= 1 << (c & 3);
                }
            }
        }
        held.into_iter()
            .map(|m| m.into_iter().map(|((b, p), mask)| (b, p, mask)).collect())
            .collect()
    }

    /// Decode segment `s` of block `b` with the columns in `mask` into the cache for a
    /// prewarm, without counting it toward the block's limit of segments read one by one:
    /// a restored segment says nothing about how the next queries read the block.
    pub(crate) fn prewarm_segment(
        &self,
        idx: &PermIndex,
        b: usize,
        s: usize,
        mask: ColMask,
    ) -> Result<()> {
        self.segment_counted(idx, b, s, mask, true, false).map(drop)
    }
    fn usage(&self) -> NamespaceUsage {
        let mut u = NamespaceUsage::default();
        for ((_, _, _, c), v) in self.cache.iter() {
            if c >> 8 == self.ns {
                u.bytes += (v.len() * 8).max(1) as u64;
                u.entries += 1;
            }
        }
        u
    }
    pub fn hits(&self) -> u64 {
        self.hits.load(std::sync::atomic::Ordering::Relaxed)
    }
    pub fn misses(&self) -> u64 {
        self.misses.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Optional decoded columns for one permutation and one prefetch request. This is
/// an admission estimate, not a reservation against other cache users or eviction.
pub(crate) struct WarmColumns<'a> {
    cache: &'a BlockCache,
    idx: &'a PermIndex,
    /// (block, column, segment field of the key: [`WHOLE`] or the segment plus one)
    work: Vec<(usize, u8, u32)>,
    seen: rustc_hash::FxHashSet<(usize, u8, u32)>,
    bytes: u64,
    /// the segments among `work`
    segments: usize,
    /// the most decoded bytes one request may add, see [`warm_budget`]
    budget: u64,
    eligible: bool,
}

impl WarmColumns<'_> {
    pub(crate) fn add(&mut self, b: usize, mask: ColMask) {
        let mask = self.idx.varying(b, mask);
        for c in 0..4u8 {
            if mask & (1 << c) == 0
                || self
                    .cache
                    .cache
                    .peek(&self.cache.key(self.idx, b, c as usize, WHOLE))
                    .is_some()
            {
                continue;
            }
            self.push(b, c, WHOLE, self.idx.blocks[b].rows as u64);
        }
    }

    /// Add segments `[s0, s1)` of block `b` in the columns of `mask`, those the cache
    /// holds neither as segments nor whole.
    pub(crate) fn add_segments(&mut self, b: usize, (s0, s1): (usize, usize), mask: ColMask) {
        for s in s0..s1 {
            for c in 0..4u8 {
                if mask & (1 << c) == 0 || self.cache.has_segment(self.idx, b, s, 1 << c) {
                    continue;
                }
                let (r0, r1) = self.idx.segment_rows(b, s);
                self.push(b, c, s as u32 + 1, (r1 - r0) as u64);
            }
        }
    }

    fn push(&mut self, b: usize, c: u8, seg: u32, rows: u64) {
        if !self.eligible {
            return;
        }
        let key = (b, c, seg);
        if self.seen.contains(&key) {
            return;
        }
        // Match BlockWeighter exactly, including partial tails and empty columns.
        // Overflow declines the entire optional request before any decode occurs.
        let next = rows
            .checked_mul(8)
            .and_then(|weight| self.bytes.checked_add(weight.max(1)));
        let Some(bytes) = next.filter(|&n| n <= self.budget) else {
            self.eligible = false;
            self.work = Vec::new();
            self.seen = Default::default();
            self.bytes = 0;
            self.segments = 0;
            return;
        };
        self.bytes = bytes;
        self.segments += usize::from(seg != WHOLE);
        self.seen.insert(key);
        self.work.push(key);
    }

    pub(crate) fn finish(self, check: &(dyn Fn() -> Result<()> + Sync)) -> Result<()> {
        use rayon::prelude::*;
        check()?;
        // Below this the hand-off costs about what decoding saves: sixteen whole columns,
        // or 32 segments, which decode in a few microseconds each. Capacity admission
        // never warms a partial prefix of an oversized set.
        const MIN_COLUMNS: usize = 16;
        const MIN_SEGMENTS: usize = 32;
        let whole = self.work.len() - self.segments;
        if self.eligible && (whole >= MIN_COLUMNS || self.segments >= MIN_SEGMENTS) {
            let policy = crate::store::tier::Policy::capture();
            let decode = |&(b, c, seg): &(usize, u8, u32)| -> Result<()> {
                let _policy = policy.enter();
                check()?;
                // Only check errors propagate: an advisory decode error remains
                // for the consuming reader to encounter if it needs this column.
                let _ = if seg == WHOLE {
                    self.cache.get_cols_hinted(self.idx, b, 1 << c, false)
                } else {
                    self.cache
                        .segment_counted(self.idx, b, seg as usize - 1, 1 << c, false, false)
                };
                Ok(())
            };
            match decode_pool() {
                Some(pool) => crate::store::tier::LocalOnly::parallel(|| {
                    pool.install(|| self.work.par_iter().try_for_each(decode))
                })?,
                None => self.work.iter().try_for_each(decode)?,
            }
            // each segment decoded counts once toward its block's limit, whatever its
            // columns (the work lists a segment's columns one after another), but never
            // reaches it, so that the reader still uses the segments warmed here
            let mut last = None;
            for &(b, _, seg) in &self.work {
                if seg != WHOLE && last != Some((b, seg)) {
                    last = Some((b, seg));
                    self.idx.segs.note_warm_read(b);
                }
            }
        }
        // Cancellation during the final already-started decode must not be hidden.
        check()
    }
}

/// Work performed by [`PermIndex::count_between_prepared_with_work`] and
/// [`crate::store::Snapshot::count_prepared_with_work`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PreparedCountWork {
    /// Number of prepared count calls included in this total.
    pub count_calls: usize,
    /// Number of [`BlockMeta`] entries inspected after the binary search.
    pub metadata_reads: usize,
    /// Number of partial edge segments decoded.
    pub edge_decodes: usize,
}

impl PermIndex {
    #[cfg(test)]
    pub(crate) fn trace_hints(&self) -> HintTrace {
        self.trace_hints_in(0)
    }

    /// [`trace_hints`](Self::trace_hints) of the data file that holds block `b`.
    #[cfg(test)]
    pub(crate) fn trace_hints_in(&self, b: usize) -> HintTrace {
        let spans = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mapping = self.mapping(b).unwrap().as_ptr() as usize;
        let previous = HINT_TRACE.with(|trace| trace.replace(Some((mapping, spans.clone()))));
        HintTrace { spans, previous }
    }

    /// Acquire every whole column before discarding the segment choice. If
    /// even one column was evicted, only its candidate frame needs decoding.
    fn point_block(&self, cache: &BlockCache, b: usize, key: &Key) -> Result<Block> {
        if let Some(block) = cache.get_cols_cached(self, b, ALL_COLS) {
            return Ok(block);
        }
        if let Some((s, _)) = self.segment_span(b, key, key) {
            return cache.get_point_segment(self, b, s);
        }
        cache.get(self, b)
    }

    /// Exact number of base rows with the given key prefix.
    pub fn count(&self, cache: &BlockCache, prefix: &[u64]) -> Result<u64> {
        if prefix.is_empty() {
            return Ok(self.rows);
        }
        self.count_between(cache, &pad(prefix, 0), &pad(prefix, u64::MAX))
    }

    /// Exact number of base rows with keys in `[lo_key, hi_key]` (at most two decodes).
    pub fn count_between(&self, cache: &BlockCache, lo_key: &Key, hi_key: &Key) -> Result<u64> {
        let (lo, hi) = self.key_block_range(lo_key, hi_key);
        if lo >= hi {
            return Ok(0);
        }
        let (lo_key, hi_key) = (*lo_key, *hi_key);
        // the blocks at the two ends of the range are decoded one after the other below:
        // ask for both first, so that a cold server reads them together
        let bc = bound_cols(&lo_key, &hi_key);
        let partial = |e: usize| {
            let m = &self.blocks[e];
            !(m.first >= lo_key && m.last <= hi_key)
        };
        if lo_key == hi_key && hi == lo + 1 && partial(lo) {
            let block = self.point_block(cache, lo, &lo_key)?;
            let (start, end) = block.prefix_range(&lo_key);
            return Ok((end - start) as u64);
        }
        // each end block that bounds the range: a cached one is taken from the cache here,
        // once, and a cold one is asked for before either is decoded
        let ends = if hi - 1 == lo { 1 } else { 2 };
        let mut cached: [Option<Block>; 2] = [None, None];
        let spans = [lo, hi - 1].map(|e| self.read_span(cache, e, &lo_key, &hi_key, bc));
        for ((slot, e), span) in cached.iter_mut().zip([lo, hi - 1]).zip(spans).take(ends) {
            if partial(e) {
                if let Some(span) = span {
                    self.prefetch_segments(cache, e, span, bc);
                    continue;
                }
                *slot = cache.get_cols_cached(self, e, bc);
                if slot.is_none() {
                    self.prefetch(cache, e, bc);
                }
            }
        }
        let mut total = 0u64;
        // interior blocks fully contained in the range need no decoding
        let mut b = lo;
        while b < hi {
            let m = &self.blocks[b];
            if m.first >= lo_key && m.last <= hi_key {
                // run of fully covered blocks
                let mut e = b;
                while e + 1 < hi && {
                    let n = &self.blocks[e + 1];
                    n.first >= lo_key && n.last <= hi_key
                } {
                    e += 1;
                }
                total += self.blocks[e].row_start + self.blocks[e].rows as u64 - m.row_start;
                b = e + 1;
            } else if let Some(span) =
                if b == lo { spans[0] } else { spans[1] }.filter(|_| b == lo || b == hi - 1)
            {
                self.for_each_segment_rows(
                    cache,
                    b,
                    span,
                    &lo_key,
                    &hi_key,
                    bc,
                    &crate::budgeted::Unlimited,
                    |_, s, e| {
                        total += (e - s) as u64;
                        Ok(true)
                    },
                )?;
                b += 1;
            } else {
                let held = if b == lo {
                    cached[0].take()
                } else if b == hi - 1 {
                    cached[1].take()
                } else {
                    None
                };
                let blk = match held {
                    Some(blk) => blk,
                    None => cache.get_cols(self, b, bc)?,
                };
                let (s, e) = blk.key_range(&lo_key, &hi_key);
                total += (e - s) as u64;
                b += 1;
            }
        }
        Ok(total)
    }

    /// Estimated number of rows with a prefix, without decoding any block
    /// (midpoint between lower and upper bound, as QLever does).
    pub fn estimate(&self, prefix: &[u64]) -> u64 {
        if prefix.is_empty() {
            return self.rows;
        }
        self.estimate_between(&pad(prefix, 0), &pad(prefix, u64::MAX))
    }

    /// Estimated number of rows with keys in `[lo_key, hi_key]`, without decoding.
    pub fn estimate_between(&self, lo_key: &Key, hi_key: &Key) -> u64 {
        let (lo, hi) = self.key_block_range(lo_key, hi_key);
        if lo >= hi {
            return 0;
        }
        let upper: u64 = self.blocks[lo..hi].iter().map(|m| m.rows as u64).sum();
        let lower: u64 = self.blocks[lo..hi]
            .iter()
            .filter(|m| m.first >= *lo_key && m.last <= *hi_key)
            .map(|m| m.rows as u64)
            .sum();
        (lower + upper).div_ceil(2).max(1)
    }

    /// Visit every base row with the given prefix, block-slice at a time:
    /// `f(block, start_row, end_row)`.
    pub fn for_each_range(
        &self,
        cache: &BlockCache,
        prefix: &[u64],
        mut f: impl FnMut(&Block, usize, usize) -> Result<()>,
    ) -> Result<()> {
        self.for_each_range_until(cache, prefix, |b, s, e| f(b, s, e).map(|()| true))
    }

    /// Like [`for_each_range`](Self::for_each_range), but stops (without decoding further
    /// blocks) as soon as the callback returns `false`.
    pub fn for_each_range_until(
        &self,
        cache: &BlockCache,
        prefix: &[u64],
        f: impl FnMut(&Block, usize, usize) -> Result<bool>,
    ) -> Result<()> {
        self.for_each_key_range_until(cache, &pad(prefix, 0), &pad(prefix, u64::MAX), f)
    }

    /// Visit every base row whose key lies in `[lo_key, hi_key]`, block-slice at a time,
    /// until the callback returns `false`. Blocks outside the range are never decoded.
    pub fn for_each_key_range_until(
        &self,
        cache: &BlockCache,
        lo_key: &Key,
        hi_key: &Key,
        f: impl FnMut(&Block, usize, usize) -> Result<bool>,
    ) -> Result<()> {
        self.for_each_key_range_cols(cache, lo_key, hi_key, ALL_COLS, f)
    }

    /// [`for_each_key_range_until`](Self::for_each_key_range_until) decoding only the
    /// columns in `mask` (plus the leading columns needed to find a partial range).
    pub fn for_each_key_range_cols(
        &self,
        cache: &BlockCache,
        lo_key: &Key,
        hi_key: &Key,
        mask: ColMask,
        f: impl FnMut(&Block, usize, usize) -> Result<bool>,
    ) -> Result<()> {
        self.for_each_key_range_masked(cache, lo_key, hi_key, |_| mask, f)
    }

    /// [`for_each_key_range_cols`](Self::for_each_key_range_cols) with the columns to
    /// decode chosen per block (by its number).
    pub fn for_each_key_range_masked(
        &self,
        cache: &BlockCache,
        lo_key: &Key,
        hi_key: &Key,
        mask_of: impl Fn(usize) -> ColMask,
        f: impl FnMut(&Block, usize, usize) -> Result<bool>,
    ) -> Result<()> {
        self.for_each_key_range_masked_with(
            cache,
            lo_key,
            hi_key,
            mask_of,
            &crate::budgeted::Unlimited,
            f,
        )
    }

    pub(crate) fn for_each_key_range_masked_with<C: crate::budgeted::Control>(
        &self,
        cache: &BlockCache,
        lo_key: &Key,
        hi_key: &Key,
        mask_of: impl Fn(usize) -> ColMask,
        control: &C,
        mut f: impl FnMut(&Block, usize, usize) -> Result<bool>,
    ) -> Result<()> {
        let (lo, hi) = self.key_block_range(lo_key, hi_key);
        let bounds = bound_cols(lo_key, hi_key);
        let mut ahead = ReadAhead::default();
        let columns = |b: usize| {
            let m = &self.blocks[b];
            let mask = mask_of(b);
            if m.first >= *lo_key && m.last <= *hi_key {
                mask
            } else {
                mask | bounds
            }
        };
        for b in lo..hi {
            control.check(0)?;
            let m = &self.blocks[b];
            let mask = columns(b);
            let whole = m.first >= *lo_key && m.last <= *hi_key;
            if C::ACCOUNTS {
                // Use only nonblocking cache operations. Bound each decode before
                // allocation and keep the admitted block alive through the visitor.
                let (start, end) = self.bounded_parts(b, lo_key, hi_key);
                for part in start..end {
                    let block = self.read_part_with(cache, b, part, mask, control, 0)?;
                    let (s, e) = if whole {
                        (0, block.len())
                    } else {
                        block.key_range(lo_key, hi_key)
                    };
                    if s < e && !f(&block, s, e)? {
                        return Ok(());
                    }
                }
                continue;
            }
            let blk = if !whole && lo_key == hi_key {
                // Partial exact bounds require all four columns, regardless of projection.
                self.point_block(cache, b, lo_key)?
            } else if !whole && let Some(span) = self.read_span(cache, b, lo_key, hi_key, mask) {
                // a few rows of the block: the segments that can hold them, one by one
                if !self
                    .for_each_segment_rows(cache, b, span, lo_key, hi_key, mask, control, &mut f)?
                {
                    break;
                }
                continue;
            } else if let Some(blk) = cache.get_cols_cached(self, b, mask) {
                blk
            } else {
                let hint = ahead.before(self, cache, b, hi, &columns);
                cache.get_cols_hinted(self, b, mask, hint)?
            };
            control.check(0)?;
            let go_on = if whole {
                f(&blk, 0, blk.len())?
            } else {
                let (s, e) = blk.key_range(lo_key, hi_key);
                s >= e || f(&blk, s, e)?
            };
            if !go_on {
                break;
            }
        }
        Ok(())
    }

    /// Visit the rows with keys in `[lo_key, hi_key]` of segments `[s0, s1)` of block
    /// `b`, one segment at a time, decoding the columns in `mask` (which must include
    /// the bound columns of the range): `f(segment, start_row, end_row)` with rows of the
    /// segment, until it returns `false`. Returns whether it never did.
    #[allow(clippy::too_many_arguments)]
    fn for_each_segment_rows<C: crate::budgeted::Control>(
        &self,
        cache: &BlockCache,
        b: usize,
        (s0, s1): (usize, usize),
        lo_key: &Key,
        hi_key: &Key,
        mask: ColMask,
        control: &C,
        mut f: impl FnMut(&Block, usize, usize) -> Result<bool>,
    ) -> Result<bool> {
        for s in s0..s1 {
            control.check(0)?;
            // Repeated point misses after eviction say nothing about scan density.
            let blk = cache.segment_counted(self, b, s, mask, true, lo_key != hi_key)?;
            control.check(0)?;
            let (a, z) = blk.key_range(lo_key, hi_key);
            if a < z && !f(&blk, a, z)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Check the column and segment bounds before slicing a mapped frame.
    /// Prepared reads poll while skipping earlier frames in the column.
    fn bounded_frame<'a>(
        &self,
        data: &'a Mmap,
        b: usize,
        column: usize,
        segment: usize,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<&'a [u8]> {
        let metadata = &self.blocks[b];
        let PhysicalColumn(column) = self.physical_column(column);
        let base = usize::try_from(metadata.offset)
            .ok()
            .and_then(|base| {
                metadata.col_len[..column]
                    .iter()
                    .try_fold(base, |sum, len| sum.checked_add(*len as usize))
            })
            .ok_or_else(|| Error::Corrupt("column offset overflow".into()))?;
        let mut before = 0usize;
        for prior in 0..segment {
            check()?;
            before = before
                .checked_add(self.segs.frame_len(b, prior, column))
                .ok_or_else(|| Error::Corrupt("segment offset overflow".into()))?;
        }
        let len = self.segs.frame_len(b, segment, column);
        if before
            .checked_add(len)
            .is_none_or(|end| end > metadata.col_len[column] as usize)
        {
            return Err(Error::Corrupt("segment ends past its column".into()));
        }
        let offset = base
            .checked_add(before)
            .ok_or_else(|| Error::Corrupt("segment offset overflow".into()))?;
        let end = offset
            .checked_add(len)
            .ok_or_else(|| Error::Corrupt("segment length overflow".into()))?;
        let frame = data
            .get(offset..end)
            .ok_or_else(|| Error::Corrupt("segment ends past the index".into()))?;
        self.segs.check_codec(b, frame)?;
        Ok(frame)
    }

    /// Decode one admitted segment with only the columns in `mask` under
    /// `preparation`, keeping the workspace reservation alive across `each` and releasing
    /// the decoded block and decompression scratch before releasing the reservation.
    fn with_part_prepared<R, E: From<Error>>(
        &self,
        cache: &BlockCache,
        b: usize,
        segment: usize,
        mask: ColMask,
        preparation: &crate::access::Preparation,
        each: impl FnOnce(&Block) -> std::result::Result<R, E>,
    ) -> std::result::Result<R, E> {
        let (start, end) = self.segment_rows(b, segment);
        let rows = end - start;
        let col_count = (mask & ALL_COLS).count_ones() as u64;
        let workspace = (rows as u64)
            .saturating_mul(col_count.saturating_mul(8).saturating_add(20))
            .saturating_add(1024);
        // This reservation participates in the caller's single ledger. `_held` is declared
        // before `scratch` and `columns`/`block`, so reverse declaration order frees both
        // the decoded columns and the decompression buffer before releasing the reservation.
        let workspace = workspace
            + if self.layer.is_some() {
                (MAX_SEG_ROWS * 40) as u64
            } else {
                0
            };
        let _held = preparation.reserve(workspace)?;
        let limit = crate::history::ReadLimit {
            options: preparation,
            memory: Some(workspace),
            held: 0,
        };
        let mut scratch = Vec::new();
        let mut columns = std::array::from_fn(|_| empty_col());
        for (column, output) in columns.iter_mut().enumerate() {
            if mask & (1 << column) == 0 {
                continue;
            }
            preparation.check()?;
            let cache_key = cache.key(self, b, column, segment as u32 + 1);
            if let Ok(Some(cached)) = cache.cache.try_get(&cache_key) {
                cache.count_hits(1);
                *output = cached;
                continue;
            }
            if cache_key.2 == CONSTANT {
                *output = Col::from(vec![cache_key.0; rows]);
                if cache.admit_wide(output) {
                    let _ = cache.cache.try_insert(cache_key, output.clone());
                }
                continue;
            }
            if let Some(view) = &self.layer {
                let _local = cache.local_only.then(crate::store::tier::LocalOnly::enter);
                *output = view
                    .segment_with(b, column, segment, &mut scratch, &limit, workspace)
                    .map_err(|error| preparation.sanitize(error))?;
                continue;
            }
            let mapping = {
                let _local = cache.local_only.then(crate::store::tier::LocalOnly::enter);
                self.mapping(b)?
            };
            let frame = self.bounded_frame(&mapping, b, column, segment, || preparation.check())?;
            *output = decode_point_column_with(frame, rows, &mut scratch, &limit, workspace)
                .map_err(|error| preparation.sanitize(error))?;
            *output = self.restore_column(std::mem::replace(output, empty_col()))?;
            crate::ioacct::column_decoded(self.perm, rows, frame.len());
            preparation.check()?;
            if cache.admit_wide(output) {
                let _ = cache.cache.try_insert(cache_key, output.clone());
            }
        }
        let block = Block {
            cols: columns,
            rows,
        };
        each(&block)
    }

    /// Exact number of base rows with keys in `[lo_key, hi_key]`, summing fully covered
    /// interior blocks and segments in O(1) from their cumulative offsets and obeying
    /// `preparation` controls and memory reservations on any partial edge decode.
    pub(crate) fn count_between_prepared_with_work(
        &self,
        cache: &BlockCache,
        lo_key: &Key,
        hi_key: &Key,
        preparation: &crate::access::Preparation,
    ) -> Result<(u64, PreparedCountWork)> {
        preparation.check()?;
        let mut work = PreparedCountWork {
            count_calls: 1,
            ..PreparedCountWork::default()
        };
        if lo_key > hi_key {
            return Ok((0, work));
        }
        let (lo, hi) = self.key_block_range(lo_key, hi_key);
        if lo >= hi {
            return Ok((0, work));
        }
        let hi_last = hi - 1;
        work.metadata_reads += 1;
        let lo_meta = &self.blocks[lo];
        let lo_full = lo_meta.first >= *lo_key && lo_meta.last <= *hi_key;
        let hi_full = if hi_last == lo {
            lo_full
        } else {
            work.metadata_reads += 1;
            let hi_meta = &self.blocks[hi_last];
            hi_meta.first >= *lo_key && hi_meta.last <= *hi_key
        };
        let first_full = if lo_full { lo } else { lo + 1 };
        let last_full_excl = if hi_full { hi } else { hi_last };
        let mut total = if first_full < last_full_excl {
            work.metadata_reads += 2;
            let first = &self.blocks[first_full];
            let last = &self.blocks[last_full_excl - 1];
            last.row_start + last.rows as u64 - first.row_start
        } else {
            0
        };
        let mask = bound_cols(lo_key, hi_key);
        if !lo_full {
            total += self.count_edge_block_prepared(
                cache,
                lo,
                lo_key,
                hi_key,
                mask,
                preparation,
                &mut work,
            )?;
        }
        if hi_last > lo && !hi_full {
            total += self.count_edge_block_prepared(
                cache,
                hi_last,
                lo_key,
                hi_key,
                mask,
                preparation,
                &mut work,
            )?;
        }
        preparation.check()?;
        Ok((total, work))
    }

    #[allow(clippy::too_many_arguments)]
    fn count_edge_block_prepared(
        &self,
        cache: &BlockCache,
        b: usize,
        lo_key: &Key,
        hi_key: &Key,
        mask: ColMask,
        preparation: &crate::access::Preparation,
        work: &mut PreparedCountWork,
    ) -> Result<u64> {
        preparation.check()?;
        let directory = &self.segs;
        let n = directory.count(b);
        let s0 = partition(n, |s| directory.first_key(b, s) <= *lo_key).saturating_sub(1);
        let s1 = partition(n, |s| directory.first_key(b, s) <= *hi_key).max(1);
        let s_last = s1 - 1;
        let seg_full = |s: usize| {
            let first_ge = directory.first_key(b, s) >= *lo_key;
            let last_le = if s + 1 < n {
                directory.first_key(b, s + 1) <= *hi_key
            } else {
                self.blocks[b].last <= *hi_key
            };
            first_ge && last_le
        };
        let s0_full = seg_full(s0);
        let s_last_full = if s_last == s0 {
            s0_full
        } else {
            seg_full(s_last)
        };
        let first_full = if s0_full { s0 } else { s0 + 1 };
        let last_full_excl = if s_last_full { s1 } else { s_last };
        let mut total = if first_full < last_full_excl {
            let (start_row, _) = self.segment_rows(b, first_full);
            let (_, end_row) = self.segment_rows(b, last_full_excl - 1);
            (end_row - start_row) as u64
        } else {
            0
        };
        if !s0_full {
            work.edge_decodes += 1;
            let rows =
                self.with_part_prepared::<u64, Error>(cache, b, s0, mask, preparation, |block| {
                    let (s, e) = block.key_range(lo_key, hi_key);
                    Ok((e - s) as u64)
                })?;
            total += rows;
        }
        if s_last > s0 && !s_last_full {
            work.edge_decodes += 1;
            let rows = self.with_part_prepared::<u64, Error>(
                cache,
                b,
                s_last,
                mask,
                preparation,
                |block| {
                    let (s, e) = block.key_range(lo_key, hi_key);
                    Ok((e - s) as u64)
                },
            )?;
            total += rows;
        }
        Ok(total)
    }

    /// Point lookup of a full key under `preparation` controls and memory reservation.
    pub(crate) fn contains_prepared(
        &self,
        cache: &BlockCache,
        key: &Key,
        preparation: &crate::access::Preparation,
    ) -> Result<bool> {
        preparation.check()?;
        let b = self.blocks.partition_point(|m| m.last < *key);
        if b >= self.blocks.len() || self.blocks[b].first > *key {
            return Ok(false);
        }
        let segment = self.segs.containing(b, key);
        let found = self.with_part_prepared::<bool, Error>(
            cache,
            b,
            segment,
            ALL_COLS,
            preparation,
            |block| {
                let (start, end) = block.prefix_range(key);
                Ok(start < end)
            },
        )?;
        preparation.check()?;
        Ok(found)
    }

    /// A bounded scan visits independent frames, even for a dense block.
    fn bounded_parts(&self, b: usize, lo: &Key, hi: &Key) -> (usize, usize) {
        (self.segs.containing(b, lo), self.segs.containing(b, hi) + 1)
    }

    /// A permission preparation reads one admitted segment at a time. Cache access
    /// is nonblocking; contention causes a controlled local decode, never a wait
    /// inside the shared cache. Dense-reader hints do not enlarge the segment.
    pub(crate) fn for_each_prepared<E: From<Error>, const SKIP_FIRST: bool>(
        &self,
        cache: &BlockCache,
        lo: &Key,
        hi: &Key,
        preparation: &crate::access::Preparation,
        skip_through: impl Fn(u64) -> bool,
        mut each: impl FnMut(&Block, usize, usize) -> std::result::Result<bool, E>,
    ) -> std::result::Result<(), E> {
        preparation.check()?;
        let (b0, b1) = self.key_block_range(lo, hi);
        for b in b0..b1 {
            preparation.check()?;
            let block_last = self.blocks[b].last[0];
            if SKIP_FIRST && skip_through(block_last) {
                continue;
            }
            let (s0, s1) = self.bounded_parts(b, lo, hi);
            for part in s0..s1 {
                if SKIP_FIRST {
                    preparation.check()?;
                    // The next segment's first key also bounds this segment.
                    let through = if part + 1 < self.segs.count(b) {
                        self.segs.first_key(b, part + 1)[0]
                    } else {
                        block_last
                    };
                    if skip_through(through) {
                        continue;
                    }
                }

                let cont =
                    self.with_part_prepared(cache, b, part, ALL_COLS, preparation, |block| {
                        let (start, end) = block.key_range(lo, hi);
                        preparation.check()?;
                        if start < end {
                            each(block, start, end)
                        } else {
                            Ok(true)
                        }
                    })?;
                if !cont {
                    preparation.check()?;
                    return Ok(());
                }
            }
        }
        preparation.check().map_err(E::from)
    }

    /// Point lookup of a full key under `limit`. An accounting carrier uses fresh local
    /// scratch so the lookup stays inside its budget; any other carrier uses the fast
    /// shared-cache path with zero control overhead.
    pub(crate) fn contains_with<C: crate::budgeted::Control>(
        &self,
        cache: &BlockCache,
        key: &Key,
        limit: &C,
        held: u64,
    ) -> Result<bool> {
        limit.check(held)?;
        let b = self.blocks.partition_point(|block| block.last < *key);
        if b >= self.blocks.len() || self.blocks[b].first > *key {
            return Ok(false);
        }
        if !C::ACCOUNTS {
            let blk = self.point_block(cache, b, key)?;
            limit.check(0)?;
            let (s, e) = blk.prefix_range(key);
            return Ok(s < e);
        }
        // Budgeted probes admit only the segment that can contain the key.
        let segment = self.segs.containing(b, key);
        let block = self.read_part_with(cache, b, segment, ALL_COLS, limit, held)?;
        let (start, end) = block.prefix_range(key);
        Ok(start < end)
    }

    /// A bounded range scan and a bounded point probe share the same local
    /// decoder. The caller keeps this part's allowance separate from any
    /// nested work until the block drops.
    fn read_part_with<C: crate::budgeted::Control>(
        &self,
        cache: &BlockCache,
        b: usize,
        segment: usize,
        mask: ColMask,
        limit: &C,
        held: u64,
    ) -> Result<Block> {
        let (start, end) = self.segment_rows(b, segment);
        let rows = end - start;
        // Selected output columns, old+replacement varint scratch and reference-count
        // headers. This is admitted before touching any cache/decode allocation.
        let workspace = (rows as u64)
            .saturating_mul(u64::from((mask & ALL_COLS).count_ones()) * 8 + 2 * 10)
            .saturating_add(1024);
        let workspace = workspace
            + if self.layer.is_some() {
                (MAX_SEG_ROWS * 40) as u64
            } else {
                0
            };
        limit.check(held.saturating_add(workspace))?;
        let mut scratch = Vec::new();
        let mut columns = std::array::from_fn(|_| empty_col());
        for (column, output) in columns.iter_mut().enumerate() {
            if mask & (1 << column) == 0 {
                continue;
            }
            limit.check(held.saturating_add(workspace))?;
            let part = segment as u32 + 1;
            let cache_key = cache.key(self, b, column, part);
            if let Ok(Some(cached)) = cache.cache.try_get(&cache_key) {
                cache.count_hits(1);
                *output = cached;
                continue;
            }
            if cache_key.2 == CONSTANT {
                cache
                    .misses
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                *output = Col::from(vec![cache_key.0; rows]);
                if cache.admit_wide(output) {
                    let _ = cache.cache.try_insert(cache_key, output.clone());
                }
                continue;
            }
            if let Ok(Some(whole)) = cache.cache.try_get(&cache.key(self, b, column, WHOLE)) {
                *output = Col::from(whole[start..end].to_vec());
                cache.count_hits(1);
            } else {
                cache
                    .misses
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if let Some(view) = &self.layer {
                    let _local = cache.local_only.then(crate::store::tier::LocalOnly::enter);
                    *output = view.segment_with(
                        b,
                        column,
                        segment,
                        &mut scratch,
                        limit,
                        held.saturating_add(workspace),
                    )?;
                    continue;
                }
                let mapping = {
                    let _local = cache.local_only.then(crate::store::tier::LocalOnly::enter);
                    self.mapping(b)?
                };
                let frame = self.bounded_frame(&mapping, b, column, segment, || Ok(()))?;
                *output = decode_point_column_with(
                    frame,
                    rows,
                    &mut scratch,
                    limit,
                    held.saturating_add(workspace),
                )?;
                *output = self.restore_column(std::mem::replace(output, empty_col()))?;
                crate::ioacct::column_decoded(self.perm, rows, frame.len());
            }
            if cache.admit_wide(output) {
                let _ = cache.cache.try_insert(cache_key, output.clone());
            }
        }
        let block = Block {
            cols: columns,
            rows,
        };
        limit.check(held.saturating_add(workspace))?;
        Ok(block)
    }

    /// Probe a bounded WAL batch in index order. Keep the decoded segment
    /// until its last probe, then return answers in operation order.
    pub(crate) fn replay_membership(&self, cache: &BlockCache, keys: &[Key]) -> Result<[bool; 64]> {
        let mut answers = [false; 64];
        let mut order: [usize; 64] = std::array::from_fn(|i| i);
        let order = &mut order[..keys.len()];
        order.sort_unstable_by_key(|&i| keys[i]);
        let mut current = None;
        let mut block = None;
        for &i in order.iter() {
            let key = &keys[i];
            let b = self.blocks.partition_point(|m| m.last < *key);
            if b == self.blocks.len() || self.blocks[b].first > *key {
                continue;
            }
            let part = (b, self.segment_span(b, key, key));
            if current != Some(part) {
                block = Some(self.point_block(cache, b, key)?);
                current = Some(part);
            }
            let (start, end) = block.as_ref().unwrap().prefix_range(key);
            answers[i] = start < end;
        }
        Ok(answers)
    }

    /// Point lookups of full keys in ascending order. Sets `found` at the position each
    /// probe carries when the index has its key, and leaves the others as they are. The
    /// blocks are visited once, in order, and a decoded block or segment is held until
    /// its last probe, so the cache is asked for it once however many keys fall in it.
    ///
    /// `held` is what the caller holds. An accounting carrier admits one segment at a
    /// time beside it, and any other carrier reads through the shared cache.
    pub(crate) fn contains_sorted<C: crate::budgeted::Control>(
        &self,
        cache: &BlockCache,
        probes: &[KeyProbe],
        found: &mut [bool],
        limit: &C,
        held: u64,
    ) -> Result<()> {
        debug_assert!(probes.is_sorted_by_key(|(key, _)| *key));
        let mut rest = probes;
        let mut b = 0;
        while let Some((key, _)) = rest.first() {
            limit.check(held)?;
            b += self.blocks[b..].partition_point(|m| m.last < *key);
            let Some(meta) = self.blocks.get(b) else {
                break;
            };
            let (upto, after) = rest.split_at(rest.partition_point(|(k, _)| *k <= meta.last));
            // keys between the previous block and this one are in neither
            let inside = &upto[upto.partition_point(|(k, _)| *k < meta.first)..];
            if !inside.is_empty() {
                self.contains_in_block(cache, b, inside, found, limit, held)?;
            }
            rest = after;
        }
        Ok(())
    }

    /// The probes of [`contains_sorted`](Self::contains_sorted) that fall in block `b`.
    /// The block is read whole when the cache holds it whole or when the probes need more
    /// of its segments than a sparse range read decodes one by one.
    fn contains_in_block<C: crate::budgeted::Control>(
        &self,
        cache: &BlockCache,
        b: usize,
        probes: &[KeyProbe],
        found: &mut [bool],
        limit: &C,
        held: u64,
    ) -> Result<()> {
        let segments = self.segs.count(b);
        // the segment of the first probe, and how many probes fall in it
        let next = |probes: &[KeyProbe]| {
            let s = self.segs.containing(b, &probes[0].0);
            let n = if s + 1 < segments {
                let past = self.segs.first_key(b, s + 1);
                probes.partition_point(|(k, _)| *k < past)
            } else {
                probes.len()
            };
            (s, n)
        };
        if !C::ACCOUNTS {
            let whole = match cache.get_cols_cached(self, b, ALL_COLS) {
                Some(block) => Some(block),
                None => {
                    let sparse = (segments / SPARSE_SEGMENTS_DIV).max(1);
                    let mut rest = probes;
                    let mut needed = 0;
                    while !rest.is_empty() && needed <= sparse {
                        rest = &rest[next(rest).1..];
                        needed += 1;
                    }
                    if segments <= 1 || needed > sparse {
                        Some(cache.get(self, b)?)
                    } else {
                        None
                    }
                }
            };
            if let Some(block) = whole {
                return block.contains_sorted(probes, found, limit, held);
            }
        }
        let mut rest = probes;
        while !rest.is_empty() {
            limit.check(held)?;
            let (s, n) = next(rest);
            let (inside, after) = rest.split_at(n);
            let block = if C::ACCOUNTS {
                self.read_part_with(cache, b, s, ALL_COLS, limit, held)?
            } else {
                cache.get_point_segment(self, b, s)?
            };
            let rows = (block.len() * size_of::<Key>()) as u64;
            block.contains_sorted(inside, found, limit, held.saturating_add(rows))?;
            rest = after;
        }
        Ok(())
    }

    /// Point lookup of a full key.
    pub fn contains(&self, cache: &BlockCache, key: &Key) -> Result<bool> {
        self.contains_with(cache, key, &crate::budgeted::Unlimited, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_column_seeks_match_sorted_rows_with_masked_suffixes() {
        let max = u64::MAX;
        let pairs = [
            (0, 0),
            (1, 0),
            (1, 2),
            (1, 2),
            (1, 2),
            (1, max),
            (2, 0),
            (2, 0),
            (max, max),
        ];
        // Every slice is a potential block or segment, including a split run.
        for start in 0..=pairs.len() {
            for end in start..=pairs.len() {
                let rows = &pairs[start..end];
                let block = Block::from_cols(
                    [
                        rows.iter().map(|p| p.0).collect(),
                        rows.iter().map(|p| p.1).collect(),
                        Vec::new(),
                        Vec::new(),
                    ],
                    rows.len(),
                );
                for a in [0, 1, 2, 3, max] {
                    for b in [0, 1, 2, 3, max] {
                        let lo = [a, b, 0, 0];
                        let hi = [a, b, max, max];
                        let first = rows.iter().take_while(|&&p| p < (a, b)).count();
                        let past = rows.iter().take_while(|&&p| p <= (a, b)).count();
                        assert_eq!(block.key_range(&lo, &hi), (first, past));
                    }
                }
                // A two-column interval still needs distinct lower and upper bounds.
                let first = rows.iter().take_while(|&&p| p < (1, 2)).count();
                let past = rows.iter().take_while(|&&p| p <= (2, 0)).count();
                assert_eq!(
                    block.key_range(&[1, 2, 0, 0], &[2, 0, max, max]),
                    (first, past)
                );
            }
        }
    }

    /// A full column fits its shard of the column cache in budgets from 1 MiB to 4 GiB,
    /// whatever the host's CPU count.
    #[test]
    fn column_cache_keeps_a_full_column() {
        for mib in [1u64, 32, 256, 4096] {
            let c = new_column_cache(mib << 20);
            assert!(
                c.shard_capacity() * 97 / 100 >= BLOCK_ROWS as u64 * 8,
                "{mib} MiB: {} shards of {} bytes",
                c.num_shards(),
                c.shard_capacity()
            );
        }
    }

    #[test]
    fn write_read_scan() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = PermWriter::create(dir.path(), Perm::Spo).unwrap();
        let mut keys = Vec::new();
        for s in 0..300u64 {
            for p in 0..10u64 {
                for o in 0..40u64 {
                    keys.push([s, p, o * 3, 0]);
                }
            }
        }
        for k in &keys {
            w.push(*k).unwrap();
            w.push(*k).unwrap(); // duplicates dropped
        }
        assert_eq!(w.finish(dir.path(), Perm::Spo).unwrap(), keys.len() as u64);
        let idx = PermIndex::open(dir.path(), Perm::Spo).unwrap();
        let cache = BlockCache::new(1 << 24);
        assert!(idx.blocks.len() > 1);
        assert_eq!(idx.count(&cache, &[]).unwrap(), keys.len() as u64);
        assert_eq!(idx.count(&cache, &[7]).unwrap(), 400);
        assert_eq!(idx.count(&cache, &[7, 3]).unwrap(), 40);
        assert_eq!(idx.count(&cache, &[7, 3, 6]).unwrap(), 1);
        assert_eq!(idx.count(&cache, &[7, 3, 7]).unwrap(), 0);
        assert_eq!(idx.count(&cache, &[1000]).unwrap(), 0);
        let mut seen = 0;
        idx.for_each_range(&cache, &[299], |b, s, e| {
            for i in s..e {
                assert_eq!(b.cols[0][i], 299);
            }
            seen += e - s;
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, 400);
        assert!(idx.contains(&cache, &[5, 5, 9, 0]).unwrap());
        assert!(!idx.contains(&cache, &[5, 5, 10, 0]).unwrap());
        let est = idx.estimate(&[7]);
        assert!(est > 0);
    }

    /// A sorted batch answers each key as a point lookup does, and asks the cache for a
    /// block or a segment once however many of its keys are in the batch.
    #[test]
    fn a_sorted_batch_reads_each_block_once() {
        use crate::budgeted::Unlimited;
        let dir = tempfile::tempdir().unwrap();
        let mut w = PermWriter::create(dir.path(), Perm::Spo).unwrap();
        // even objects only, so that the odd ones miss between two rows
        let row = |i: usize| [1 + i as u64 / 500, 7, (i as u64 % 500) * 2, 0];
        let rows = 2 * BLOCK_ROWS + BLOCK_ROWS / 2;
        for i in 0..rows {
            w.push(row(i)).unwrap();
        }
        w.finish(dir.path(), Perm::Spo).unwrap();
        let idx = PermIndex::open(dir.path(), Perm::Spo).unwrap();
        let columns = 4 * idx.blocks.len() as u64;
        assert!(columns > 4);
        assert!(idx.segs.count(0) >= 8);
        let probes = |keys: &[Key]| -> Vec<KeyProbe> {
            let mut probes: Vec<_> = keys.iter().copied().zip(0..).collect();
            probes.sort_unstable();
            probes
        };
        let answer = |cache: &BlockCache, keys: &[Key]| {
            let mut found = vec![false; keys.len()];
            idx.contains_sorted(cache, &probes(keys), &mut found, &Unlimited, 0)
                .unwrap();
            found
        };

        // before the first row, past the last one, every row's neighbour, and repeats,
        // from the last key to the first
        let mut keys = vec![[0; 4], [u64::MAX; 4], [1, 7, 0, 1]];
        for i in (0..rows).step_by(37) {
            let hit = row(i);
            keys.extend([hit, [hit[0], 7, hit[2] + 1, 0], hit]);
        }
        for block in idx.blocks.iter() {
            keys.extend([block.first, block.last]);
        }
        keys.reverse();
        let cache = BlockCache::new(64 << 20);
        let one_by_one: Vec<bool> = keys
            .iter()
            .map(|k| idx.contains(&cache, k).unwrap())
            .collect();
        assert!(one_by_one.contains(&true) && one_by_one.contains(&false));

        // cold: the four columns of every block, whole
        let cache = BlockCache::new(64 << 20);
        assert_eq!(answer(&cache, &keys), one_by_one);
        assert_eq!((cache.hits(), cache.misses()), (0, columns));
        // warm: one hit for each of those columns
        assert_eq!(answer(&cache, &keys), one_by_one);
        assert_eq!((cache.hits(), cache.misses()), (columns, columns));

        // cold, with many keys in one segment: that segment alone
        let cache = BlockCache::new(64 << 20);
        let few: Vec<Key> = (0..100).map(row).collect();
        assert_eq!(answer(&cache, &few), [true; 100]);
        assert_eq!((cache.hits(), cache.misses()), (0, 4));
        // how many of the first block's columns the cache holds whole
        let whole = |cache: &BlockCache| {
            (0..4)
                .filter(|c| cache.holds_whole(&idx, 0, 1u8 << *c))
                .count()
        };
        assert_eq!(whole(&cache), 0);

        assert!(answer(&cache, &[]).is_empty());
        assert_eq!((cache.hits(), cache.misses()), (0, 4));

        // cold, with a key in a quarter of the block's segments: those segments alone
        let segments = idx.segs.count(0);
        assert_eq!(segments % SPARSE_SEGMENTS_DIV, 0);
        let quarter = segments / SPARSE_SEGMENTS_DIV;
        let firsts: Vec<Key> = (0..=quarter).map(|s| idx.segs.first_key(0, s)).collect();
        let cache = BlockCache::new(64 << 20);
        assert_eq!(answer(&cache, &firsts[..quarter]), vec![true; quarter]);
        assert_eq!((cache.hits(), cache.misses()), (0, 4 * quarter as u64));
        assert_eq!(whole(&cache), 0);
        for s in 0..segments {
            assert_eq!(cache.has_segment(&idx, 0, s, ALL_COLS), s < quarter, "{s}");
        }

        // cold, with a key in one segment more: the four columns whole
        let cache = BlockCache::new(64 << 20);
        assert_eq!(answer(&cache, &firsts), vec![true; quarter + 1]);
        assert_eq!((cache.hits(), cache.misses()), (0, 4));
        assert_eq!(whole(&cache), 4);
    }

    /// The same sorted keys written segmented, as every generation is, and in the
    /// whole-column layout of the pre-release format 2 as a reference decoder, in blocks
    /// of irregular lengths: two full blocks, then a block ended early at a row that is
    /// not a segment boundary, then a full one and a short tail.
    fn both_layouts(keys: &[Key]) -> (tempfile::TempDir, PermIndex, tempfile::TempDir, PermIndex) {
        let write = |segmented: bool| {
            let dir = tempfile::tempdir().unwrap();
            let mut w = PermWriter::create_format(dir.path(), Perm::Spo, segmented).unwrap();
            for (i, k) in keys.iter().enumerate() {
                w.push(*k).unwrap();
                if i + 1 == 2 * BLOCK_ROWS + 5_000 {
                    w.end_block().unwrap();
                }
            }
            w.finish(dir.path(), Perm::Spo).unwrap();
            let idx = if segmented {
                PermIndex::open(dir.path(), Perm::Spo).unwrap()
            } else {
                PermIndex::open_whole_columns(dir.path(), Perm::Spo).unwrap()
            };
            (dir, idx)
        };
        let (d3, i3) = write(true);
        let (d2, i2) = write(false);
        assert!(i3.segmented() && !i2.segmented());
        (d3, i3, d2, i2)
    }

    #[test]
    fn bounded_ranges_admit_each_frame_before_decoding() {
        let options = crate::history::HistoryOptions::default();
        let keys = run_keys();
        let (_d3, segmented, _d2, whole) = both_layouts(&keys);
        for (index, rows) in [(&segmented, SEG_ROWS), (&whole, BLOCK_ROWS)] {
            let cache = BlockCache::new(8 << 20);
            let workspace = rows as u64 * 52 + 1024;
            let read = |held| {
                let limit = crate::history::ReadLimit {
                    options: &options,
                    memory: Some(workspace + 42),
                    held,
                };
                let mut next = 33;
                let end = 3 * BLOCK_ROWS + 12;
                index.for_each_key_range_masked_with(
                    &cache,
                    &keys[next],
                    &keys[end],
                    |_| ALL_COLS,
                    &limit,
                    |block, a, b| {
                        for i in a..b {
                            assert_eq!(block.key(i), keys[next]);
                            next += 1;
                        }
                        Ok(true)
                    },
                )?;
                Ok::<_, Error>(next)
            };
            let refused = read(43);
            assert_eq!(cache.misses(), 0, "{refused:?}");
            assert!(matches!(refused, Err(Error::BudgetExceeded(_))));
            assert_eq!(read(42).unwrap(), 3 * BLOCK_ROWS + 13);
        }
    }

    #[test]
    fn cache_keys_preserve_high_block_bits() {
        let (_d3, idx, _d2, _) = both_layouts(&[[1, 2, 3, 4]]);
        let cache = BlockCache::new(1 << 20);
        let mut seen = std::collections::HashSet::new();
        let limit = u32::MAX as usize;
        let blocks = [0, 1 << 25, limit - 1, limit];
        #[cfg(target_pointer_width = "64")]
        let blocks = blocks
            .into_iter()
            .chain([limit + 1, usize::MAX - 1, usize::MAX]);
        for b in blocks {
            for part in [WHOLE, 1, (BLOCK_ROWS / SEG_ROWS) as u32] {
                for c in 0..4 {
                    assert!(seen.insert(cache.key(&idx, b, c, part)), "{b} {c} {part}");
                }
            }
        }
    }

    #[test]
    fn point_reads_stay_sparse_after_scan_and_repeated_eviction_in_one_cache() {
        let keys = run_keys();
        let (_d3, idx, _d2, _) = both_layouts(&keys);
        let cache = BlockCache::new(1 << 24);
        let b = 1;
        let first = b * BLOCK_ROWS;
        let key = keys[first + SEG_ROWS];
        let mut scanned = 0;
        idx.for_each_key_range_cols(
            &cache,
            &keys[first],
            &keys[first + BLOCK_ROWS - 1],
            ALL_COLS,
            |_, start, end| {
                scanned += end - start;
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(scanned, BLOCK_ROWS);
        for c in 0..4 {
            cache.evict_column(&idx, b, c);
        }
        for round in 0..=idx.dense_limit(b) {
            let misses = cache.misses();
            if round % 2 == 0 {
                assert!(idx.contains(&cache, &key).unwrap());
            } else {
                assert_eq!(idx.count(&cache, &key).unwrap(), 1);
            }
            assert_eq!(cache.misses(), misses + 4);
            assert_eq!(cache.bytes(), (4 * SEG_ROWS * 8) as u64);
            for c in 0..4 {
                let segment = cache.key(&idx, b, c, 2);
                assert!(cache.cache.remove(&segment).is_some());
            }
        }
        assert!(!idx.is_dense(b));
    }

    #[test]
    fn exact_reads_fall_back_to_one_segment_during_whole_column_eviction() {
        let keys = run_keys();
        let (_d3, idx, _d2, _) = both_layouts(&keys);
        let b = 1;
        let key = keys[BLOCK_ROWS + SEG_ROWS];
        idx.mark_dense(b);
        for path in ["contains", "count", "scan"] {
            let cache = BlockCache::new(1 << 24);
            cache.get(&idx, b).unwrap();
            let misses = cache.misses();
            EVICT_ON_GET.with(|column| column.set(Some(3)));
            match path {
                "contains" => assert!(idx.contains(&cache, &key).unwrap()),
                "count" => assert_eq!(idx.count_between(&cache, &key, &key).unwrap(), 1),
                _ => {
                    let mut found = Vec::new();
                    idx.for_each_key_range_cols(&cache, &key, &key, 1, |blk, s, e| {
                        found.extend((s..e).map(|i| blk.key(i)));
                        Ok(true)
                    })
                    .unwrap();
                    assert_eq!(found, [key]);
                }
            }
            assert_eq!(EVICT_ON_GET.with(|column| column.take()), None, "{path}");
            assert_eq!(cache.misses(), misses + 1, "{path}");
            assert!(!cache.has_cols(&idx, b, 1 << 3), "{path}");
            assert!(cache.has_segment(&idx, b, 1, ALL_COLS), "{path}");
        }
    }

    #[test]
    fn repeated_point_misses_stay_segmented_even_after_a_dense_scan() {
        let keys = run_keys();
        let (_d3, idx, _d2, _) = both_layouts(&keys);
        let b = 1;
        let k = keys[BLOCK_ROWS + SEG_ROWS];
        for _ in 0..=idx.dense_limit(b) {
            let cache = BlockCache::new(1 << 24);
            assert!(idx.contains(&cache, &k).unwrap());
            assert_eq!(cache.bytes(), (4 * SEG_ROWS * 8) as u64);
        }
        assert!(!idx.is_dense(b));
        idx.mark_dense(b);
        let cache = BlockCache::new(1 << 24);
        assert_eq!(idx.count(&cache, &k).unwrap(), 1);
        assert_eq!(cache.bytes(), (4 * SEG_ROWS * 8) as u64);
        let cache = BlockCache::new(1 << 24);
        cache.get_cols(&idx, b, 1).unwrap();
        let before = cache.bytes();
        assert!(idx.contains(&cache, &k).unwrap());
        assert!(cache.bytes() <= before + (4 * SEG_ROWS * 8) as u64);
        assert!(!cache.has_cols(&idx, b, ALL_COLS));
        cache.get(&idx, b).unwrap();
        let misses = cache.misses();
        assert!(
            idx.contains(&cache, &keys[BLOCK_ROWS + 3 * SEG_ROWS])
                .unwrap()
        );
        assert_eq!(cache.misses(), misses);
    }

    #[test]
    fn bounded_points_match_both_index_layouts_and_cached_columns() {
        let options = crate::history::HistoryOptions::default();
        let limit = crate::history::ReadLimit {
            options: &options,
            memory: Some(8 << 20),
            held: 0,
        };
        let keys = run_keys();
        let (_d3, segmented, _d2, whole) = both_layouts(&keys);
        for index in [&segmented, &whole] {
            let cache = BlockCache::new(32 << 20);
            for key in keys.iter().step_by(509) {
                assert!(index.contains_with(&cache, key, &limit, 0).unwrap());
                assert!(index.contains(&cache, key).unwrap());
                assert!(index.contains_with(&cache, key, &limit, 0).unwrap());
                let mut absent = *key;
                absent[3] ^= 1 << 50;
                assert_eq!(
                    index.contains_with(&cache, &absent, &limit, 0).unwrap(),
                    index.contains(&cache, &absent).unwrap()
                );
            }
            let tiny = crate::history::ReadLimit {
                memory: Some(16),
                ..limit
            };
            assert!(matches!(
                index.contains_with(&cache, &keys[0], &tiny, 0),
                Err(Error::BudgetExceeded(_))
            ));
        }
    }

    #[test]
    fn bounded_point_decoder_matches_all_varint_widths_and_refuses_damage() {
        let options = crate::history::HistoryOptions::default();
        let limit = crate::history::ReadLimit {
            options: &options,
            memory: Some(8 << 20),
            held: 0,
        };
        let values: Vec<u64> = (0..4096)
            .map(|n| (n as u64).wrapping_mul(0x9e3779b97f4a7c15))
            .collect();
        let mut encoding = Vec::new();
        let frame = encode_column(&values, &mut encoding);
        let mut scratch = Vec::new();
        let decoded =
            decode_point_column_with(&frame, values.len(), &mut scratch, &limit, 1 << 20).unwrap();
        assert_eq!(&*decoded, values.as_slice());
        assert_eq!(&*decoded, &*decode_column(&frame, values.len()).unwrap());
        for damaged in [
            &[][..],
            &[255, 255, 255, 255][..],
            &frame[..frame.len() / 2],
        ] {
            assert!(
                decode_point_column_with(damaged, values.len(), &mut scratch, &limit, 1 << 20)
                    .is_err()
            );
        }
    }

    fn ten_byte_delta_frame(terminal: u8) -> Vec<u8> {
        let mut raw = [0xff; 10];
        raw[9] = terminal;
        lz4_flex::compress_prepend_size(&raw)
    }

    #[test]
    fn index_column_rejects_overflowing_delta_varints() {
        let mut scratch = Vec::new();
        let encoded_max_delta = encode_column(&[1 << 63], &mut scratch);
        assert_eq!(encoded_max_delta, ten_byte_delta_frame(1));
        assert_eq!(&*decode_column(&encoded_max_delta, 1).unwrap(), &[1 << 63]);

        let round_trip = [0u64, 1 << 63, u64::MAX];
        let encoded_round_trip = encode_column(&round_trip, &mut scratch);
        assert_eq!(
            &*decode_column(&encoded_round_trip, round_trip.len()).unwrap(),
            &round_trip
        );

        let padded_zero_msb = decode_column(&ten_byte_delta_frame(0), 1).unwrap();
        assert_eq!(&*padded_zero_msb, &[3u64 << 62]);

        for byte in (2u8..=0x7f).chain([0x80, 0xff]) {
            let result = decode_column(&ten_byte_delta_frame(byte), 1);
            assert!(matches!(result, Err(Error::Corrupt(_))), "byte {byte:#x}");
        }

        let mut encoded_u64_max = Vec::new();
        write_varint(&mut encoded_u64_max, u64::MAX);
        assert_eq!(
            encoded_u64_max,
            [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01]
        );
        let mut pos = 0;
        assert_eq!(
            read_varint_checked(&encoded_u64_max, &mut pos),
            Some(u64::MAX)
        );
        assert_eq!(pos, 10);
        for byte in (2u8..=0x7f).chain([0x80, 0xff]) {
            let mut raw = [0xff; 10];
            raw[9] = byte;
            let mut pos = 0;
            assert_eq!(read_varint_checked(&raw, &mut pos), None, "byte {byte:#x}");
        }
    }

    #[test]
    fn bounded_index_column_rejects_overflowing_delta_varints() {
        let options = crate::history::HistoryOptions::default();
        let limit = crate::history::ReadLimit {
            options: &options,
            memory: Some(8 << 20),
            held: 0,
        };
        let mut scratch = Vec::new();
        let mut encode_scratch = Vec::new();
        let encoded_max_delta = encode_column(&[1 << 63], &mut encode_scratch);
        let maximum =
            decode_point_column_with(&encoded_max_delta, 1, &mut scratch, &limit, 0).unwrap();
        assert_eq!(&*maximum, &[1 << 63]);

        let round_trip = [0u64, 1 << 63, u64::MAX];
        let encoded_round_trip = encode_column(&round_trip, &mut encode_scratch);
        let decoded_round_trip = decode_point_column_with(
            &encoded_round_trip,
            round_trip.len(),
            &mut scratch,
            &limit,
            0,
        )
        .unwrap();
        assert_eq!(&*decoded_round_trip, &round_trip);

        for byte in (2u8..=0x7f).chain([0x80, 0xff]) {
            let result =
                decode_point_column_with(&ten_byte_delta_frame(byte), 1, &mut scratch, &limit, 0);
            assert!(matches!(result, Err(Error::Corrupt(_))), "byte {byte:#x}");
        }
    }

    #[test]
    fn empty_permutations_have_a_directory_and_still_require_the_file() {
        let dir = tempfile::tempdir().unwrap();
        PermWriter::create(dir.path(), Perm::Spo)
            .unwrap()
            .finish(dir.path(), Perm::Spo)
            .unwrap();
        let stored = PermIndex::open(dir.path(), Perm::Spo).unwrap();
        for index in [PermIndex::empty(Perm::Spo), stored] {
            assert!(index.segmented());
            assert_eq!(index.segment_count(0), None);
            assert_eq!(index.rows, 0);
            assert_eq!(index.segs.seg_rows, SEG_ROWS);
            assert_eq!(index.block_range(&[]), (0, 0));
        }
        std::fs::remove_file(dir.path().join(format!("{}.seg", Perm::Spo.name()))).unwrap();
        assert!(matches!(
            PermIndex::open(dir.path(), Perm::Spo),
            Err(Error::Corrupt(_))
        ));
    }

    #[test]
    fn controlled_index_open_matches_the_plain_open_and_retains_its_charge() {
        use crate::{
            history::{HistoryOptions, ReadLimit},
            store::cold::ColdBudget,
        };
        let options = HistoryOptions::default();
        let keys = run_keys();
        let (dir3, normal, _dir2, _normal2) = both_layouts(&keys);
        let directory = dir3.path();
        let limit = ReadLimit {
            options: &options,
            memory: Some(1 << 20),
            held: 0,
        };
        let mut budget = ColdBudget::new(limit).unwrap();
        let start = budget.used();
        let value = PermIndex::open_with(directory, Perm::Spo, &mut budget).unwrap();
        let charge = budget.used() - start;
        assert_eq!(value.rows, normal.rows);
        assert_eq!(value.blocks.len(), normal.blocks.len());
        assert_eq!(value.segmented(), normal.segmented());
        assert_eq!(budget.used(), charge);
        let cache = BlockCache::new(1 << 20);
        assert!(value.contains(&cache, &keys[12_345]).unwrap());
        drop(value);
        budget.release(charge);
        assert_eq!(budget.used(), 0);
        let mut low = ColdBudget::new(ReadLimit {
            memory: Some(16),
            ..limit
        })
        .unwrap();
        assert!(matches!(
            PermIndex::open_with(directory, Perm::Spo, &mut low),
            Err(Error::BudgetExceeded(_))
        ));
        // Uncapped ReadLimit still honours cancellation and deadline on contains_with
        // and open_with, and for_each_key_range_masked_with agrees between Unlimited and
        // FnControl while stopping cleanly on cancellation.
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let cancelled_opts = crate::history::HistoryOptions {
            cancel: Some(cancel),
            deadline: None,
        };
        let uncapped_cancelled = ReadLimit {
            options: &cancelled_opts,
            memory: None,
            held: 0,
        };
        assert!(matches!(
            normal.contains_with(&cache, &keys[0], &uncapped_cancelled, 0),
            Err(Error::Cancelled)
        ));
        let expired_opts = crate::history::HistoryOptions {
            cancel: None,
            deadline: Some(std::time::Instant::now() - std::time::Duration::from_secs(1)),
        };
        let uncapped_expired = ReadLimit {
            options: &expired_opts,
            memory: None,
            held: 0,
        };
        assert!(matches!(
            normal.contains_with(&cache, &keys[0], &uncapped_expired, 0),
            Err(Error::Timeout)
        ));
        let lo = keys[0];
        let hi = keys[100];
        let mut plain_rows = Vec::new();
        normal
            .for_each_key_range_masked(
                &cache,
                &lo,
                &hi,
                |_| ALL_COLS,
                |b, s, e| {
                    plain_rows.extend((s..e).map(|i| b.key(i)));
                    Ok(true)
                },
            )
            .unwrap();
        let mut controlled_rows = Vec::new();
        normal
            .for_each_key_range_masked_with(
                &cache,
                &lo,
                &hi,
                |_| ALL_COLS,
                &crate::budgeted::FnControl(|| Ok(())),
                |b, s, e| {
                    controlled_rows.extend((s..e).map(|i| b.key(i)));
                    Ok(true)
                },
            )
            .unwrap();
        assert_eq!(plain_rows, controlled_rows);
        assert!(matches!(
            normal.for_each_key_range_masked_with(
                &cache,
                &lo,
                &hi,
                |_| ALL_COLS,
                &crate::budgeted::FnControl(|| Err(Error::Cancelled)),
                |_, _, _| Ok(true),
            ),
            Err(Error::Cancelled)
        ));
    }

    /// Keys of runs of 1 to 40 rows per subject, with large id gaps, over five blocks.
    fn run_keys() -> Vec<Key> {
        let mut keys = Vec::new();
        let mut r = 0x9e3779b97f4a7c15u64;
        let mut s = 1u64;
        while keys.len() < 4 * BLOCK_ROWS + 7_000 {
            r ^= r << 13;
            r ^= r >> 7;
            r ^= r << 17;
            let n = 1 + r % 40;
            for o in 0..n {
                keys.push([s, 7 + o % 3, (r >> 20) + o * 1_000_003, (o % 2) * 5]);
            }
            s += 1 + (r >> 50);
        }
        keys.sort();
        keys.dedup();
        keys
    }

    #[test]
    fn segmented_columns_decode_whole_and_by_segment() {
        let keys = run_keys();
        let (_d3, i3, _d2, i2) = both_layouts(&keys);
        assert_eq!(i3.blocks.len(), i2.blocks.len());
        for b in 0..i3.blocks.len() {
            let n = i3.segs.count(b);
            assert_eq!(n, (i3.blocks[b].rows as usize).div_ceil(SEG_ROWS));
            for c in 0..4 {
                let whole = i3.decode_col(b, c).unwrap();
                assert_eq!(&*whole, &*i2.decode_col(b, c).unwrap());
                for s in 0..n {
                    let (r0, r1) = i3.segment_rows(b, s);
                    assert_eq!(&*i3.decode_segment(b, c, s, false).unwrap(), &whole[r0..r1]);
                    if c == 0 {
                        assert_eq!(i3.segment_first(b, s)[0], whole[r0]);
                    }
                }
            }
        }
        // the directory adds 48 bytes per segment
        let segs: usize = (0..i3.blocks.len()).map(|b| i3.segs.count(b)).sum();
        assert_eq!(i3.segs.map.as_slice().len(), SEG_HEADER + segs * SEG_ENTRY);
    }

    #[test]
    fn segmented_reads_answer_as_whole_block_reads() {
        let keys = run_keys();
        let (d3, _i3, _d2, i2) = both_layouts(&keys);
        let (c3, c2) = (BlockCache::new(1 << 26), BlockCache::new(1 << 26));
        let rows = |idx: &PermIndex, cache: &BlockCache, lo: &Key, hi: &Key| {
            let mut out = Vec::new();
            idx.for_each_key_range_cols(cache, lo, hi, ALL_COLS, |b, s, e| {
                out.extend((s..e).map(|i| b.key(i)));
                Ok(true)
            })
            .unwrap();
            out
        };
        let mut r = 12345u64;
        for t in 0..400 {
            // opened afresh, so that no block has turned to whole reads and every lookup
            // reads segments where it can
            let i3 = PermIndex::open(d3.path(), Perm::Spo).unwrap();
            r ^= r << 13;
            r ^= r >> 7;
            r ^= r << 17;
            let k = keys[(r % keys.len() as u64) as usize];
            // a subject, a subject and predicate, a full key, and a span of subjects
            let (lo, hi) = match t % 4 {
                0 => (pad(&k[..1], 0), pad(&k[..1], u64::MAX)),
                1 => (pad(&k[..2], 0), pad(&k[..2], u64::MAX)),
                2 => (k, k),
                _ => (pad(&k[..1], 0), pad(&[k[0] + (r >> 54)], u64::MAX)),
            };
            let want = rows(&i2, &c2, &lo, &hi);
            assert_eq!(rows(&i3, &c3, &lo, &hi), want, "{lo:?}..{hi:?}");
            assert_eq!(i3.count_between(&c3, &lo, &hi).unwrap(), want.len() as u64);
            assert_eq!(i2.count_between(&c2, &lo, &hi).unwrap(), want.len() as u64);
            assert!(i3.contains(&c3, &k).unwrap());
            let mut absent = k;
            absent[2] += 1;
            assert_eq!(
                i3.contains(&c3, &absent).unwrap(),
                i2.contains(&c2, &absent).unwrap()
            );
        }
        // a cache holding whole columns serves segment reads, and the reverse
        let i3 = PermIndex::open(d3.path(), Perm::Spo).unwrap();
        let (lo, hi) = (
            pad(&keys[40_000][..1], 0),
            pad(&keys[40_000][..1], u64::MAX),
        );
        let warm = BlockCache::new(1 << 26);
        for b in 0..i3.blocks.len() {
            warm.get(&i3, b).unwrap();
        }
        assert_eq!(rows(&i3, &warm, &lo, &hi), rows(&i2, &c2, &lo, &hi));
    }

    #[test]
    fn a_point_lookup_decodes_one_segment_per_column() {
        let keys = run_keys();
        let (_d3, i3, _d2, _i2) = both_layouts(&keys);
        let cache = BlockCache::new(1 << 26);
        let k = keys[3 * BLOCK_ROWS / 2];
        let (lo, hi) = (pad(&k[..2], 0), pad(&k[..2], u64::MAX));
        let mut n = 0;
        i3.for_each_key_range_cols(&cache, &lo, &hi, 1 << O, |_, s, e| {
            n += e - s;
            Ok(true)
        })
        .unwrap();
        assert!(n > 0);
        // the bound columns (subject and predicate) and the object, of one or two
        // segments: a small share of the block's decoded bytes
        assert!(cache.misses() <= 6, "{}", cache.misses());
        assert!(
            cache.bytes() <= 6 * SEG_ROWS as u64 * 8,
            "{}",
            cache.bytes()
        );
        // a range over most of a block reads it whole
        let b = 1;
        let m = &i3.blocks[b];
        let (lo, hi) = (
            [m.first[0] + 1, 0, 0, 0],
            [m.last[0] - 1, u64::MAX, u64::MAX, u64::MAX],
        );
        assert_eq!(i3.segment_span(b, &lo, &hi), None);
    }

    #[test]
    fn a_block_read_by_many_segments_is_read_whole_after_a_quarter_of_them() {
        let keys = run_keys();
        let (_d3, i3, _d2, _i2) = both_layouts(&keys);
        let cache = BlockCache::new(1 << 26);
        let b = 1;
        let n = i3.segs.count(b);
        let limit = i3.dense_limit(b);
        assert!(limit >= 1 && limit < n);
        // one lookup in each segment of the block, in order
        let mut sparse = 0;
        for s in 0..n {
            let (r0, _) = i3.segment_rows(b, s);
            let k = i3.decode_col(b, 0).unwrap()[r0 + 1];
            let (lo, hi) = (pad(&[k], 0), pad(&[k], u64::MAX));
            if i3.read_span(&cache, b, &lo, &hi, 1).is_some() {
                sparse += 1;
            }
            let mut rows = 0;
            i3.for_each_key_range_cols(&cache, &lo, &hi, 1 << O, |_, a, z| {
                rows += z - a;
                Ok(true)
            })
            .unwrap();
            assert!(rows > 0);
        }
        // the first `limit` lookups decoded their segments, and the rest the whole block
        assert_eq!(sparse, limit);
        assert!(cache.holds_whole(&i3, b, 1));
    }

    #[test]
    fn segments_warmed_up_to_the_dense_limit_are_still_read_as_segments() {
        let keys = run_keys();
        let (_d3, i3, _d2, _i2) = both_layouts(&keys);
        let cache = BlockCache::new(1 << 26);
        let blocks: Vec<usize> = (0..i3.blocks.len())
            .filter(|&b| i3.dense_limit(b) >= 2)
            .collect();
        assert!(blocks.len() >= 2);
        // warm exactly the limit of distinct segments of each block, in every column,
        // enough work items for the parallel decode to run
        let mut warm = cache.warm_columns(&i3);
        let mut wanted = Vec::new();
        for &b in &blocks {
            for s in 0..i3.dense_limit(b) {
                warm.add_segments(b, (2 * s, 2 * s + 1), ALL_COLS);
                wanted.push((b, 2 * s));
            }
        }
        assert!(wanted.len() * 4 >= 32);
        warm.finish(&|| Ok(())).unwrap();
        for &(b, s) in &wanted {
            assert!(cache.has_segment(&i3, b, s, ALL_COLS));
            let (r0, _) = i3.segment_rows(b, s);
            let k = i3.decode_col(b, 0).unwrap()[r0 + 1];
            let (lo, hi) = (pad(&[k], 0), pad(&[k], u64::MAX));
            let span = i3.read_span(&cache, b, &lo, &hi, ALL_COLS);
            assert!(
                span.is_some_and(|(s0, s1)| s0 <= s && s < s1),
                "block {b} segment {s}: {span:?}"
            );
        }
        for &b in &blocks {
            assert!(!cache.holds_whole(&i3, b, ALL_COLS));
        }
    }

    #[test]
    fn partial_compaction_refuses_corrupt_whole_format5_block() {
        let old = tempfile::tempdir().unwrap();
        let new = tempfile::tempdir().unwrap();
        let mut writer = PermWriter::create(old.path(), Perm::Spo).unwrap();
        writer.push([1, 2, 3, 4]).unwrap();
        writer.finish(old.path(), Perm::Spo).unwrap();
        let path = old.path().join("spo.dat");
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[..4].fill(255);
        std::fs::write(path, bytes).unwrap();
        let src = PermIndex::open(old.path(), Perm::Spo).unwrap();
        let mut writer = PermWriter::create(new.path(), Perm::Spo).unwrap();
        let error = writer.push_block(&src, 0).unwrap_err();
        assert!(error.to_string().contains("decompressed size"), "{error}");
    }

    #[test]
    fn partial_compaction_copies_or_re_encodes_blocks_by_layout() {
        let keys = run_keys();
        let (_d3, i3, _d2, i2) = both_layouts(&keys);
        for src in [&i3, &i2] {
            let dir = tempfile::tempdir().unwrap();
            let mut w = PermWriter::create(dir.path(), Perm::Spo).unwrap();
            for b in 0..src.blocks.len() {
                w.push_block(src, b).unwrap();
            }
            w.finish(dir.path(), Perm::Spo).unwrap();
            let out = PermIndex::open(dir.path(), Perm::Spo).unwrap();
            assert!(out.segmented());
            assert_eq!(out.blocks.len(), src.blocks.len());
            for b in 0..out.blocks.len() {
                assert_eq!(out.blocks[b].rows, src.blocks[b].rows);
                for c in 0..4 {
                    assert_eq!(
                        &*out.decode_col(b, c).unwrap(),
                        &*src.decode_col(b, c).unwrap()
                    );
                }
                for s in 0..out.segs.count(b) {
                    assert_eq!(out.segment_first(b, s), i3.segment_first(b, s));
                }
            }
        }
    }

    /// The segment size sweep of spec X07 §6.5: the size of every permutation of the
    /// generation in `SPARKLES_SEGMENT_SWEEP` (any format) encoded with no segments and
    /// with segments of 512 to 4,096 rows, directories included. Run with
    /// `cargo test --release -p sparkles-core --lib segment_size_sweep -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn segment_size_sweep() {
        let dir = std::path::PathBuf::from(std::env::var("SPARKLES_SEGMENT_SWEEP").unwrap());
        let sizes = [0usize, 512, 1024, 2048, 4096];
        let mut total = [0u64; 5];
        for &p in &Perm::ALL {
            let idx = PermIndex::open(&dir, p).unwrap();
            let mut bytes = [0u64; 5];
            let mut scratch = Vec::new();
            for b in 0..idx.blocks.len() {
                let rows = idx.blocks[b].rows as usize;
                for c in 0..4 {
                    let col = idx.decode_col(b, c).unwrap();
                    for (i, &n) in sizes.iter().enumerate() {
                        if n == 0 {
                            bytes[i] += encode_column(&col, &mut scratch).len() as u64;
                        } else {
                            let (mut out, mut lens) = (Vec::new(), Vec::new());
                            encode_segmented(&col, n, &mut scratch, &mut out, &mut lens);
                            bytes[i] += out.len() as u64;
                            if c == 0 {
                                bytes[i] += (rows.div_ceil(n) * SEG_ENTRY) as u64;
                            }
                        }
                    }
                }
            }
            println!("{} {bytes:?}", p.name());
            for i in 0..5 {
                total[i] += bytes[i];
            }
        }
        for (i, &n) in sizes.iter().enumerate() {
            println!(
                "segment rows {n}: {} bytes, {:.2}% of unsegmented",
                total[i],
                100.0 * total[i] as f64 / total[0] as f64
            );
        }
    }

    #[test]
    fn damaged_segment_directories_are_errors_not_panics() {
        let keys = run_keys();
        let (d3, _i3, _d2, _i2) = both_layouts(&keys);
        let seg = d3.path().join("spo.seg");
        let good = std::fs::read(&seg).unwrap();
        // truncated, a bad magic and an unsupported segment size refuse the open
        for bad in [
            good[..good.len() - 1].to_vec(),
            [b"SPKSEG09".as_slice(), &good[8..]].concat(),
            [&good[..12], b"BP99", &good[16..]].concat(),
            [&good[..8], &100u32.to_le_bytes()[..], &good[12..]].concat(),
        ] {
            std::fs::write(&seg, &bad).unwrap();
            assert!(PermIndex::open(d3.path(), Perm::Spo).is_err());
        }
        // a missing directory refuses the open
        std::fs::remove_file(&seg).unwrap();
        assert!(PermIndex::open(d3.path(), Perm::Spo).is_err());
        // a frame length that runs past its column is a decode error
        let mut bad = good.clone();
        bad[SEG_HEADER + 32..SEG_HEADER + 36].copy_from_slice(&u32::MAX.to_le_bytes());
        std::fs::write(&seg, &bad).unwrap();
        let idx = PermIndex::open(d3.path(), Perm::Spo).unwrap();
        assert!(idx.decode_segment(0, 0, 0, false).is_err());
        assert!(idx.decode_col(0, 0).is_err());
        // frames that do not cover their column are a decode error
        let mut bad = good.clone();
        let len = u32::from_le_bytes(bad[SEG_HEADER + 32..SEG_HEADER + 36].try_into().unwrap());
        bad[SEG_HEADER + 32..SEG_HEADER + 36].copy_from_slice(&(len - 1).to_le_bytes());
        std::fs::write(&seg, &bad).unwrap();
        let idx = PermIndex::open(d3.path(), Perm::Spo).unwrap();
        assert!(idx.decode_col(0, 0).is_err());
    }

    #[test]
    fn read_ahead_covers_a_short_range_in_one_request_and_a_long_one_in_windows() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = PermWriter::create(dir.path(), Perm::Spo).unwrap();
        for s in 0..(6 * BLOCK_ROWS as u64) {
            w.push([s, s % 7, s % 13, 0]).unwrap();
        }
        w.finish(dir.path(), Perm::Spo).unwrap();
        let idx = PermIndex::open(dir.path(), Perm::Spo).unwrap();
        let cache = BlockCache::new(1 << 26);
        assert_eq!(idx.blocks.len(), 6);
        let all = |_: usize| ALL_COLS;
        let enabled = io_hints();
        let trace = idx.trace_hints();
        // a short range: the first request covers every block
        let mut ra = ReadAhead::default();
        ra.before(&idx, &cache, 0, 6, &all);
        if enabled {
            let total = idx
                .blocks
                .iter()
                .map(|m| m.col_len.iter().map(|&n| n as usize).sum::<usize>())
                .sum::<usize>();
            assert!(ra.requested > 0 && ra.requested <= 6);
            if total <= ReadAhead::FIRST {
                assert_eq!(ra.requested, 6);
                assert_eq!(ra.refill_at, usize::MAX);
            }
        } else {
            assert_eq!((ra.requested, ra.refill_at, ra.window), (0, 0, 0));
            assert!(trace.spans().is_empty());
        }
        // The same position cannot add another refill or grow the target.
        let before = (ra.requested, ra.window, trace.spans().len());
        ra.before(&idx, &cache, 0, 6, &all);
        assert_eq!((ra.requested, ra.window, trace.spans().len()), before);
        // the blocks are 100s of KB each, so a request of the 1 MiB first window stops short
        // of the sixth block, and the next one starts where it ended
        let mut ra = ReadAhead::default();
        let end = idx.blocks.len();
        ra.window = 1; // the first window is the smallest allowed: one block per request
        ra.before(&idx, &cache, 0, end, &all);
        if enabled {
            assert!(ra.requested >= 1 && ra.requested <= end);
        } else {
            assert_eq!(ra.requested, 0);
            assert!(trace.spans().is_empty());
        }
        let first = ra.requested;
        if enabled && first < end {
            assert!(ra.refill_at > 0 && ra.refill_at < end);
            ra.before(&idx, &cache, ra.refill_at, end, &all);
            assert!(ra.requested > first);
        }
        // scanning with read-ahead gives the rows of a scan without it
        let mut n = 0u64;
        idx.for_each_key_range_cols(&cache, &[0; 4], &[u64::MAX; 4], ALL_COLS, |blk, s, e| {
            let first = n;
            n += (e - s) as u64;
            assert_eq!(blk.cols[0][s], blk.key(s)[0]);
            for row in s..e {
                let value = first + (row - s) as u64;
                assert_eq!(blk.key(row), [value, value % 7, value % 13, 0]);
            }
            Ok(true)
        })
        .unwrap();
        assert_eq!(n, 6 * BLOCK_ROWS as u64);
    }

    #[test]
    fn warm_decodes_the_columns_in_parallel_and_keeps_them() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = PermWriter::create(dir.path(), Perm::Spo).unwrap();
        for s in 0..(4 * BLOCK_ROWS as u64) {
            w.push([s, s % 7, s % 13, 0]).unwrap();
        }
        w.finish(dir.path(), Perm::Spo).unwrap();
        let idx = PermIndex::open(dir.path(), Perm::Spo).unwrap();
        let cache = BlockCache::new(1 << 26);
        let mask = ALL_COLS;
        let blocks: Vec<usize> = (0..idx.blocks.len()).collect();
        assert!(!cache.has_cols(&idx, 2, mask));
        // too few columns to be worth the hand-off: nothing is decoded
        cache.warm(&idx, &blocks[..2], mask, &|| Ok(())).unwrap();
        assert!(!cache.has_cols(&idx, 0, mask));
        cache.warm(&idx, &blocks, mask, &|| Ok(())).unwrap();
        for b in &blocks {
            assert!(cache.has_cols(&idx, *b, mask));
        }
        // the warmed columns equal a direct decode
        let blk = cache.get_cols(&idx, 3, mask).unwrap();
        for c in 0..4 {
            assert_eq!(&*blk.cols[c], &*idx.decode_col(3, c).unwrap());
        }
        // a read-through view keeps nothing
        let empty = BlockCache::new(1 << 26);
        empty
            .read_through()
            .warm(&idx, &blocks, mask, &|| Ok(()))
            .unwrap();
        assert!(!empty.has_cols(&idx, 0, mask));
    }

    fn warm_fixture(rows: usize) -> (tempfile::TempDir, PermIndex) {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = PermWriter::create(dir.path(), Perm::Spo).unwrap();
        for i in 0..rows as u64 {
            writer.push([i, i % 7, i % 13, 0]).unwrap();
        }
        writer.finish(dir.path(), Perm::Spo).unwrap();
        let idx = PermIndex::open(dir.path(), Perm::Spo).unwrap();
        (dir, idx)
    }

    #[test]
    fn controlled_segments_have_independent_retained_leases() {
        let (_dir, idx) = warm_fixture(BLOCK_ROWS);
        let segment_bytes = (SEG_ROWS * 8) as u64;
        for whole_cached in [true, false] {
            let pool =
                crate::sparql::pool::QueryPool::with_retained_capacity(1024, 1 << 20).unwrap();
            let cache = BlockCache::new(1 << 24);
            cache.retained.bind(&pool);
            let key = cache.key(&idx, 0, 0, 1);
            if whole_cached {
                drop(cache.keep(
                    cache.key(&idx, 0, 0, WHOLE),
                    Col::from((0..BLOCK_ROWS as u64).collect::<Vec<_>>()),
                ));
            }
            let baseline = if whole_cached {
                (BLOCK_ROWS * 8) as u64
            } else {
                0
            };
            assert_eq!(pool.domain_stats().retained_reserved, baseline);
            let read = || {
                idx.read_part_with(&cache, 0, 0, 1, &crate::budgeted::Unlimited, 0)
                    .unwrap()
            };
            let block = read();
            assert_eq!(block.cols[0][1], 1);
            assert_eq!(
                pool.domain_stats().retained_reserved,
                baseline + segment_bytes
            );
            assert!(cache.cache.remove(&key).is_some());
            assert_eq!(
                pool.domain_stats().retained_reserved,
                baseline + segment_bytes
            );
            drop(block);
            assert_eq!(pool.domain_stats().retained_reserved, baseline);
            let _full = cache.retained.reserve((1 << 20) - baseline).unwrap();
            assert_eq!(read().cols[0][1], 1);
            assert!(cache.cache.get(&key).is_none());
            assert_eq!(pool.domain_stats().retained_reserved, 1 << 20);
        }
    }

    #[test]
    fn cache_construction_does_not_start_the_decode_pool() {
        let before = DECODE_POOL_CALLS.with(|n| n.get());
        let shared = SharedBlocks::new(128 << 20);
        let view = BlockCache::attach(&shared, 7);
        let _through = view.read_through();
        let _private = BlockCache::new(16 << 20);
        assert_eq!(DECODE_POOL_CALLS.with(|n| n.get()), before);
        // the pool starts when a request decodes ahead
        let (_dir, idx) = warm_fixture(8 * BLOCK_ROWS);
        view.warm(&idx, &(0..8).collect::<Vec<_>>(), ALL_COLS, &|| Ok(()))
            .unwrap();
        assert_eq!(DECODE_POOL_CALLS.with(|n| n.get()), before + 1);
        let pool = decode_pool().expect("a decode pool");
        assert!(pool.current_num_threads() >= 2);
        pool.install(|| {
            assert!(
                std::thread::current()
                    .name()
                    .unwrap()
                    .starts_with("sparkles-decode-")
            );
        });
    }

    #[test]
    fn shared_warm_peek_and_eviction_keep_namespace_ownership() {
        let (_dir, idx) = warm_fixture(4 * BLOCK_ROWS);
        let shared = SharedBlocks::new(64 << 20);
        let a = BlockCache::attach(&shared, 17);
        let b = BlockCache::attach(&shared, 23);
        let a2 = BlockCache::attach(&shared, 17);
        let blocks: Vec<_> = (0..idx.blocks.len()).collect();
        a.warm(&idx, &blocks, ALL_COLS, &|| Ok(())).unwrap();
        let mut same = a2.warm_columns(&idx);
        let mut other = b.warm_columns(&idx);
        for &block in &blocks {
            same.add(block, ALL_COLS);
            other.add(block, ALL_COLS);
        }
        assert!(same.work.is_empty(), "same namespace reuses warmed columns");
        assert_eq!(
            other.work.len(),
            16,
            "other namespace must decode its own columns"
        );
        other.finish(&|| Ok(())).unwrap();
        let per_namespace = (4 * BLOCK_ROWS * 4 * 8) as u64;
        let usage = shared.usage();
        assert_eq!(usage[&17].bytes, per_namespace);
        assert_eq!(usage[&23].bytes, per_namespace);
        assert_eq!(shared.bytes(), 2 * per_namespace);
        let held = b.get_cols(&idx, 0, 1 << 1).unwrap();
        b.evict_column(&idx, 0, 1);
        assert!(!b.has_cols(&idx, 0, 1 << 1));
        assert!(a.has_cols(&idx, 0, ALL_COLS));
        assert!(a2.has_cols(&idx, 0, ALL_COLS));
        assert_eq!(
            &*held.cols[1],
            &*idx.decode_col(0, 1).unwrap(),
            "Arc survives eviction"
        );
        let before = shared.bytes();
        b.read_through()
            .warm(&idx, &blocks, ALL_COLS, &|| Ok(()))
            .unwrap();
        assert_eq!(shared.bytes(), before);
        assert!(!b.has_cols(&idx, 0, 1 << 1));
        assert!(shared.bytes() <= shared.capacity());
    }

    #[test]
    fn oversized_shared_warm_keeps_existing_namespace_entries() {
        let (_dir, idx) = warm_fixture(4 * BLOCK_ROWS);
        let shared = SharedBlocks::new(1 << 20);
        let a = BlockCache::attach(&shared, 1);
        let b = BlockCache::attach(&shared, 2);
        let held = a.get_cols(&idx, 0, 1).unwrap();
        let before = shared.bytes();
        b.warm(&idx, &[0, 1, 2, 3], ALL_COLS, &|| Ok(())).unwrap();
        assert_eq!(
            b.misses(),
            0,
            "oversized optional work does not decode a prefix"
        );
        assert_eq!(shared.bytes(), before);
        assert!(a.has_cols(&idx, 0, 1));
        assert!(!b.has_cols(&idx, 0, 1));
        assert_eq!(&*held.cols[0], &*idx.decode_col(0, 0).unwrap());
    }

    fn warm_checked(
        cache: &BlockCache,
        idx: &PermIndex,
        blocks: &[usize],
        mask: ColMask,
        check: &(dyn Fn() -> Result<()> + Sync),
    ) -> Result<()> {
        cache.warm(idx, blocks, mask, check)
    }

    #[test]
    fn warm_cancellation_stops_after_the_inflight_pool_wave() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::mpsc;
        use std::time::Duration;
        let (_dir, idx) = warm_fixture(8 * BLOCK_ROWS);
        let mut cache = BlockCache::new(64 << 20);
        let width = decode_pool().unwrap().current_num_threads();
        let entered = Arc::new(AtomicUsize::new(0));
        let cancelled = Arc::new(AtomicBool::new(false));
        let expired = Arc::new(AtomicBool::new(false));
        let release = Arc::new((parking_lot::Mutex::new(false), parking_lot::Condvar::new()));
        let (tx, rx) = mpsc::channel();
        cache.decode_hook = Some(Arc::new({
            let entered = entered.clone();
            let release = release.clone();
            let expired = expired.clone();
            move || {
                if entered.fetch_add(1, Ordering::SeqCst) < width {
                    let _ = tx.send(());
                    let mut go = release.0.lock();
                    while !*go {
                        if release
                            .1
                            .wait_for(&mut go, Duration::from_secs(5))
                            .timed_out()
                        {
                            expired.store(true, Ordering::SeqCst);
                            break;
                        }
                    }
                }
            }
        }));
        let cache = Arc::new(cache);
        let worker = std::thread::spawn({
            let cache = cache.clone();
            let cancelled = cancelled.clone();
            move || {
                warm_checked(&cache, &idx, &(0..8).collect::<Vec<_>>(), ALL_COLS, &|| {
                    if cancelled.load(Ordering::SeqCst) {
                        Err(Error::Cancelled)
                    } else {
                        Ok(())
                    }
                })
            }
        });
        let observed = (0..width).try_for_each(|_| rx.recv_timeout(Duration::from_secs(3)));
        cancelled.store(true, Ordering::SeqCst);
        *release.0.lock() = true;
        release.1.notify_all();
        let result = worker.join().unwrap();
        assert!(
            observed.is_ok(),
            "first pool wave did not enter: {observed:?}"
        );
        assert!(!expired.load(Ordering::SeqCst));
        eprintln!(
            "pool width={width}, decoded={}, result={result:?}",
            cache.misses()
        );
        assert!(
            cache.misses() <= width as u64,
            "optional decode continued after cancellation"
        );
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    }

    #[test]
    fn warm_expired_deadline_decodes_nothing() {
        let (_dir, idx) = warm_fixture(4 * BLOCK_ROWS);
        let cache = BlockCache::new(64 << 20);
        let deadline = std::time::Instant::now() - std::time::Duration::from_secs(1);
        let result = warm_checked(&cache, &idx, &[0, 1, 2, 3], ALL_COLS, &|| {
            if std::time::Instant::now() > deadline {
                Err(Error::Timeout)
            } else {
                Ok(())
            }
        });
        eprintln!("decoded={}, result={result:?}", cache.misses());
        assert_eq!(cache.misses(), 0);
        assert!(matches!(result, Err(Error::Timeout)), "{result:?}");
    }

    #[test]
    fn warm_oversized_request_skips_optional_decodes() {
        let (_dir, idx) = warm_fixture(32 * BLOCK_ROWS);
        let cache = BlockCache::new(8 << 20);
        warm_checked(
            &cache,
            &idx,
            &(0..32).collect::<Vec<_>>(),
            ALL_COLS,
            &|| Ok(()),
        )
        .unwrap();
        let warmed = cache.misses();
        for b in 0..32 {
            let block = cache.get(&idx, b).unwrap();
            for row in 0..BLOCK_ROWS {
                let i = (b * BLOCK_ROWS + row) as u64;
                assert_eq!(block.key(row), [i, i % 7, i % 13, 0]);
            }
        }
        eprintln!("optional={warmed}, total decoded={}", cache.misses());
        assert_eq!(warmed, 0, "oversized optional warmup must be skipped");
        assert_eq!(cache.misses(), 128);
    }

    #[test]
    fn warm_admits_at_most_an_eighth_of_the_cache_per_request() {
        let (_dir, idx) = warm_fixture(8 * BLOCK_ROWS);
        // 8 blocks of 4 columns fill the cache, which one request may not
        let cache = BlockCache::new(8 * 4 * BLOCK_ROWS as u64 * 8);
        cache
            .warm(&idx, &(0..8).collect::<Vec<_>>(), ALL_COLS, &|| Ok(()))
            .unwrap();
        assert_eq!(cache.misses(), 0);
        // while a request of 16 columns in a cache of 128 columns is admitted
        let cache = BlockCache::new(8 * 16 * BLOCK_ROWS as u64 * 8);
        cache
            .warm(&idx, &[0, 1, 2, 3], ALL_COLS, &|| Ok(()))
            .unwrap();
        assert_eq!(cache.misses(), 16);
    }

    #[test]
    fn warm_checks_after_the_final_decode_and_preserves_advisory_errors() {
        let (_dir, mut idx) = warm_fixture(4 * BLOCK_ROWS);
        let cache = BlockCache::new(64 << 20);
        let result = cache.warm(&idx, &[0, 1, 2, 3], ALL_COLS, &|| {
            if cache.misses() == 16 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        });
        assert_eq!(cache.misses(), 16);
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        // Missing mapped data takes the real decoder's Corrupt path. Optional warmup
        // still defers it to consumption rather than turning unused advice into failure.
        idx.data = None;
        let cache = BlockCache::new(64 << 20);
        cache
            .warm(&idx, &[0, 1, 2, 3], ALL_COLS, &|| Ok(()))
            .unwrap();
        assert_eq!(cache.misses(), 16);
        assert!(matches!(cache.get(&idx, 0), Err(Error::Corrupt(_))));
    }

    #[test]
    fn warm_budget_is_selective_and_deduplicates_missing_columns() {
        let (_dir, idx) = warm_fixture(8 * BLOCK_ROWS);
        let mask = (1 << 1) | (1 << 3);
        let cache = BlockCache::new(64 << 20);
        cache
            .warm(&idx, &(0..8).collect::<Vec<_>>(), mask, &|| Ok(()))
            .unwrap();
        assert_eq!(cache.misses(), 16);
        for b in 0..8 {
            assert!(cache.has_cols(&idx, b, mask));
            assert!(!cache.has_cols(&idx, b, 1));
            let got = cache.get_cols(&idx, b, mask).unwrap();
            for c in [1, 3] {
                assert_eq!(got.cols[c], idx.decode_col(b, c).unwrap());
            }
        }
        // a request may add an eighth of the cache
        let cache = BlockCache::new(4 * BLOCK_ROWS as u64 * 8 * 4 * 8);
        let duplicates = (0..4).cycle().take(64).collect::<Vec<_>>();
        cache.warm(&idx, &duplicates, ALL_COLS, &|| Ok(())).unwrap();
        assert_eq!(
            cache.misses(),
            16,
            "budget and work count distinct missing keys"
        );
    }

    #[test]
    fn warm_budget_is_an_eighth_with_a_floor_for_small_caches() {
        const MIB: u64 = 1 << 20;
        assert_eq!(warm_budget(1024 * MIB), 128 * MIB, "the default profile");
        assert_eq!(warm_budget(512 * MIB), 64 * MIB);
        assert_eq!(warm_budget(256 * MIB), 64 * MIB, "the small profile");
        assert_eq!(warm_budget(64 * MIB), 16 * MIB, "a quarter below the floor");
        assert_eq!(warm_budget(0), 0);
        // the floor admits a request that an eighth of a 256 MiB cache declines
        let (_dir, idx) = warm_fixture(48 * BLOCK_ROWS);
        let blocks = (0..48).collect::<Vec<_>>();
        // 48 blocks of 4 columns of 256 KiB: 48 MiB, over 32 and under 64
        let cache = BlockCache::new(256 * MIB);
        cache.warm(&idx, &blocks, ALL_COLS, &|| Ok(())).unwrap();
        assert_eq!(cache.misses(), 192);
        // and a quarter of a small cache still bounds it
        let cache = BlockCache::new(128 * MIB);
        cache.warm(&idx, &blocks, ALL_COLS, &|| Ok(())).unwrap();
        assert_eq!(cache.misses(), 0, "48 MiB is over a quarter of 128 MiB");
    }

    #[test]
    fn warm_budget_counts_partial_tails_and_only_missing_bytes() {
        let (_dir, idx) = warm_fixture(4 * BLOCK_ROWS + 17);
        let full = 4 * BLOCK_ROWS as u64 * 8 * 4;
        let cache = BlockCache::new((full + 17 * 8 * 4) * 8);
        cache
            .warm(&idx, &[0, 1, 2, 3, 4], ALL_COLS, &|| Ok(()))
            .unwrap();
        assert_eq!(
            cache.misses(),
            20,
            "partial tail fits the exact decoded byte budget"
        );
        let (_dir, idx) = warm_fixture(12 * BLOCK_ROWS);
        let mask = 3;
        let cache = BlockCache::new(16 * BLOCK_ROWS as u64 * 8 * 8);
        for b in 0..4 {
            cache.get_cols(&idx, b, mask).unwrap();
        }
        assert_eq!(cache.misses(), 8);
        cache
            .warm(&idx, &(0..12).collect::<Vec<_>>(), mask, &|| Ok(()))
            .unwrap();
        assert_eq!(
            cache.misses(),
            24,
            "cached columns consume no new warm budget"
        );
    }

    #[test]
    fn warm_tiny_read_through_and_disqualified_work_stay_bounded() {
        let (_dir, idx) = warm_fixture(4 * BLOCK_ROWS);
        for bytes in [0, 1, 64 << 10] {
            let cache = BlockCache::new(bytes);
            cache
                .warm(&idx, &[0, 1, 2, 3], ALL_COLS, &|| Ok(()))
                .unwrap();
            assert_eq!(cache.misses(), 0);
            let block = cache.get(&idx, 0).unwrap();
            assert_eq!(block.key(10), [10, 3, 10, 0]);
        }
        let cache = BlockCache::new(64 << 20).read_through();
        cache
            .warm(&idx, &[0, 1, 2, 3], ALL_COLS, &|| Ok(()))
            .unwrap();
        assert_eq!(cache.misses(), 0);
        assert_eq!(cache.get(&idx, 0).unwrap().key(10), [10, 3, 10, 0]);
        assert_eq!(cache.entries(), 0);
        let cache = BlockCache::new(1);
        let mut work = cache.warm_columns(&idx);
        for b in (0..4).cycle().take(1024) {
            work.add(b, ALL_COLS);
        }
        assert!(!work.eligible);
        assert!(work.work.is_empty() && work.seen.is_empty());
        assert_eq!(work.bytes, 0);
        assert_eq!(work.work.capacity(), 0);
        work.finish(&|| Ok(())).unwrap();
        assert_eq!(cache.misses(), 0);
    }

    #[test]
    fn advice_union_requires_complete_spans() {
        for (spans, expected) in [
            (vec![], false),
            (vec![(10, 10)], false),
            (vec![(10, 11)], false),
            (vec![(19, 20)], false),
            (vec![(0, 12), (13, 30)], false),
            (vec![(10, 20)], true),
            (vec![(0, 30)], true),
            (vec![(15, 20), (10, 15)], true),
            (vec![(16, 20), (10, 16), (10, 16), (12, 18)], true),
            (vec![(0, 5), (20, 30)], false),
        ] {
            assert_eq!(advice_covers_span(&spans, (10, 20)), expected, "{spans:?}");
        }
        assert!(advice_covers_span(&[], (10, 10)));
    }

    #[test]
    fn read_ahead_sorted_coverage_lookup_edges() {
        let mut ahead = ReadAhead::default();
        assert!(!ahead.covers(10, 20));
        ahead.covered.extend([(10, 20), (30, 40), (50, 60)]);
        for (from, to, expected) in [
            (0, 5, false),
            (20, 30, false),
            (25, 35, false),
            (10, 20, true),
            (12, 18, true),
            (30, 40, true),
            (12, 21, false),
            (30, 41, false),
            (55, 60, true),
            (60, 61, false),
            (65, 70, false),
        ] {
            assert_eq!(ahead.covers(from, to), expected, "[{from}, {to})");
        }
    }

    #[cfg(unix)]
    #[test]
    fn read_ahead_sorted_coverage_lookup_has_bounded_work() {
        let (_dir, idx) = read_ahead_fixture(128);
        let cache = BlockCache::new(64 << 20);
        for b in (0..idx.blocks.len()).step_by(2) {
            cache.get_cols(&idx, b, 1).unwrap();
        }
        for pair in idx.blocks.windows(2) {
            let gap = pair[1].offset - pair[0].offset - u64::from(pair[0].col_len[0]);
            assert!(gap > 64 << 10, "selective spans must remain separate");
        }
        let before = cache.misses();
        let trace = idx.trace_hints();
        let mut ahead = ReadAhead::default();
        let mut rows = 0;
        for b in 0..idx.blocks.len() {
            let hint = ahead.before(&idx, &cache, b, idx.blocks.len(), &|_| 1);
            if b == 0 && io_hints() {
                assert_eq!(ahead.requested, 128);
                assert_eq!(ahead.covered.len(), 64, "many actual future intervals");
                assert_eq!(trace.spans().len(), 64);
            }
            let block = cache.get_cols_hinted(&idx, b, 1, hint).unwrap();
            for &value in block.cols[0].iter() {
                assert_eq!(value, rows);
                rows += 1;
            }
        }
        assert_eq!(rows, 128 * BLOCK_ROWS as u64);
        assert_eq!(cache.misses() - before, 64);
        let inspections = ahead.lookup_inspections;
        eprintln!("128 real blocks, 64 cached skips, actual containment comparisons={inspections}");
        assert!(
            inspections <= 4 * idx.blocks.len(),
            "coverage lookup exceeds linear pass bound"
        );
        if !io_hints() {
            assert_eq!(inspections, 0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn read_ahead_evicted_skipped_column_gets_fallback_advice() {
        let (_dir, idx) = read_ahead_fixture(6);
        let cache = BlockCache::new(64 << 20);
        cache.get_cols(&idx, 1, 2).unwrap();
        let before = cache.misses();
        let trace = idx.trace_hints();
        let target_start = idx.blocks[1].offset as usize + idx.blocks[1].col_len[0] as usize;
        let target = (
            target_start,
            target_start + idx.blocks[1].col_len[1] as usize,
        );
        assert!(target.1 - target.0 > 128 << 10);
        assert!(target.1 - target.0 > advice_page_size());
        assert!(idx.blocks[0].col_len[2] > 64 << 10);
        assert!(idx.blocks[1].col_len[2] > 64 << 10);
        let expected = read_ahead_reference(6 * BLOCK_ROWS);
        let mut n = 0;
        let mut previously_hinted = false;
        idx.for_each_key_range_cols(&cache, &[0; 4], &[u64::MAX; 4], 2, |block, start, end| {
            if n == 0 {
                previously_hinted = trace
                    .spans()
                    .iter()
                    .any(|&(a, z)| a < target.1 && z > target.0);
                cache.evict_column(&idx, 1, 1);
            }
            for row in start..end {
                assert_eq!(block.cols[1][row], expected[n as usize]);
                n += 1;
            }
            Ok(true)
        })
        .unwrap();
        assert!(
            !previously_hinted,
            "fixture must not coalesce across the skipped block"
        );
        assert_eq!(n, 6 * BLOCK_ROWS as u64);
        assert_eq!(
            cache.misses() - before,
            6,
            "evicted column must miss during consumption"
        );
        let spans = trace.spans();
        eprintln!(
            "eager target={target:?}, page={}, misses={}, rows={n}, target advice={:?}",
            advice_page_size(),
            cache.misses() - before,
            spans
                .iter()
                .filter(|&&(a, z)| a < target.1 && z > target.0)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            spans.iter().any(|&(a, z)| a < target.1 && z > target.0),
            io_hints(),
            "an evicted column needs fallback advice when hints are enabled"
        );
        assert_eq!(
            advice_covers_span(&spans, target),
            io_hints(),
            "complete evicted column needs advice"
        );
        if !io_hints() {
            assert!(spans.is_empty());
        }
    }

    #[cfg(unix)]
    #[test]
    fn read_ahead_actual_outstanding_bytes_obey_the_window() {
        let (_dir, idx) = read_ahead_fixture(128);
        for mask in [2, 5] {
            let cache = BlockCache::new(1);
            let trace = idx.trace_hints();
            let mut ahead = ReadAhead::default();
            let mut max_outstanding = 0;
            let limit = read_window();
            let enabled = io_hints();
            let mut violations = Vec::new();
            for b in 0..idx.blocks.len() {
                ahead.before(&idx, &cache, b, idx.blocks.len(), &|_| mask);
                if enabled {
                    assert!(
                        ahead.requested > b,
                        "every positive window must progress even for an oversized block"
                    );
                } else {
                    assert_eq!((ahead.requested, ahead.window), (0, 0));
                    assert!(trace.spans().is_empty());
                }
                assert!(
                    ahead
                        .covered
                        .front()
                        .is_none_or(|&(a, _)| a >= idx.blocks[b].offset as usize)
                );
                let once = trace.spans().len();
                ahead.before(&idx, &cache, b, idx.blocks.len(), &|_| mask);
                assert_eq!(
                    trace.spans().len(),
                    once,
                    "same position must not refill twice"
                );
                // Independent oracle from actual advice and on-disk block metadata, not
                // ReadAhead's counters. Merge the requested byte union beyond this block.
                let at = idx.blocks[b].offset as usize
                    + idx.blocks[b]
                        .col_len
                        .iter()
                        .map(|&n| n as usize)
                        .sum::<usize>();
                let mut spans = trace
                    .spans()
                    .into_iter()
                    .filter_map(|(a, z)| (z > at).then_some((a.max(at), z)))
                    .collect::<Vec<_>>();
                spans.sort_unstable();
                let mut merged: Vec<(usize, usize)> = Vec::new();
                for (a, z) in spans {
                    if let Some(last) = merged.last_mut()
                        && a <= last.1
                    {
                        last.1 = last.1.max(z);
                    } else {
                        merged.push((a, z));
                    }
                }
                let total = merged.iter().map(|&(a, z)| z - a).sum::<usize>();
                max_outstanding = max_outstanding.max(total);
                // One next block's requested compressed column span and its possible
                // 64KiB gap is the extension. Do not allow unrelated columns to inflate
                // this oracle's allowance for a selective mask.
                let extension = idx
                    .blocks
                    .iter()
                    .map(|m| {
                        let first = mask.trailing_zeros() as usize;
                        let last = (u8::BITS - 1 - mask.leading_zeros()) as usize;
                        m.col_len[first..=last]
                            .iter()
                            .map(|&n| n as usize)
                            .sum::<usize>()
                    })
                    .max()
                    .unwrap()
                    + (64 << 10);
                if total > limit + extension {
                    violations.push((b, total, limit, extension));
                }
            }
            eprintln!(
                "limit={limit}, max actual outstanding={max_outstanding}, violations={violations:?}"
            );
            assert!(
                violations.is_empty(),
                "outstanding advice exceeds target plus one block extension"
            );
        }
    }

    #[test]
    fn a_warm_pass_does_no_read_ahead_bookkeeping() {
        let (_dir, idx) = read_ahead_fixture(8);
        let cache = BlockCache::new(64 << 20);
        let (lo, hi) = ([0; 4], [u64::MAX; 4]);
        let mut rows = 0;
        let pass = |rows: &mut usize| {
            idx.for_each_key_range_cols(&cache, &lo, &hi, 0b11, |b, s, e| {
                *rows += e - s;
                assert_eq!(b.cols[0].len(), b.len());
                Ok(true)
            })
            .unwrap();
        };
        pass(&mut rows);
        let calls = READ_AHEAD_CALLS.with(|n| n.get());
        assert!(
            calls >= 8,
            "the cold pass asks the read-ahead for each block"
        );
        let misses = cache.misses();
        pass(&mut rows);
        assert_eq!(rows, 2 * 8 * BLOCK_ROWS);
        assert_eq!(
            READ_AHEAD_CALLS.with(|n| n.get()),
            calls,
            "the warm pass consulted the read-ahead"
        );
        assert_eq!(cache.misses(), misses);
    }

    /// The cold end block of a count is asked for even when the other end is cached.
    #[test]
    fn count_between_hints_a_cold_end_when_the_other_is_warm() {
        if !io_hints() {
            return;
        }
        let (_dir, idx) = read_ahead_fixture(8);
        let cache = BlockCache::new(64 << 20);
        let (lo, hi) = (
            [BLOCK_ROWS as u64 / 2, 0, 0, 0],
            [6 * BLOCK_ROWS as u64 + 5, u64::MAX, u64::MAX, u64::MAX],
        );
        let bounds = bound_cols(&lo, &hi);
        cache.get_cols(&idx, 0, bounds).unwrap();
        assert!(!cache.has_cols(&idx, 6, bounds));
        let m = &idx.blocks[6];
        let end = m.offset as usize + m.col_len.iter().map(|&l| l as usize).sum::<usize>();
        let trace = idx.trace_hints();
        idx.count_between(&cache, &lo, &hi).unwrap();
        let inside = |s: &&(usize, usize)| s.0 >= m.offset as usize && s.1 <= end;
        let asked = trace.spans();
        let asked = asked.iter().filter(inside).count();
        // one request from the prefetch, one from the decode of the block
        assert!(asked >= 2, "{asked} requests for the cold end block");
    }

    /// A warm count takes each end block from the cache once, without asking the cache
    /// whether it holds the block first.
    #[test]
    fn count_between_looks_a_warm_end_block_up_once() {
        let (_dir, idx) = read_ahead_fixture(8);
        let cache = BlockCache::new(64 << 20);
        let (lo, hi) = (
            [BLOCK_ROWS as u64 / 2, 0, 0, 0],
            [6 * BLOCK_ROWS as u64 + 5, u64::MAX, u64::MAX, u64::MAX],
        );
        let cold = idx.count_between(&cache, &lo, &hi).unwrap();
        let (hits, misses) = (cache.hits(), cache.misses());
        let calls = HAS_COLS_CALLS.with(|n| n.get());
        assert_eq!(idx.count_between(&cache, &lo, &hi).unwrap(), cold);
        assert_eq!(HAS_COLS_CALLS.with(|n| n.get()), calls);
        assert_eq!(cache.misses(), misses);
        let cols = u64::from(bound_cols(&lo, &hi).count_ones());
        assert_eq!(cache.hits() - hits, 2 * cols);
    }

    #[test]
    fn prefetch_reports_whether_the_cache_lacks_a_column() {
        let (_dir, idx) = read_ahead_fixture(2);
        let cache = BlockCache::new(64 << 20);
        assert!(idx.prefetch(&cache, 0, ALL_COLS));
        cache.get_cols(&idx, 0, ALL_COLS).unwrap();
        assert!(!idx.prefetch(&cache, 0, ALL_COLS));
        assert!(idx.prefetch(&cache, 1, ALL_COLS));
        assert!(!idx.prefetch(&cache, 1, 0));
        // a partly cached block still lacks a column
        cache.get_cols(&idx, 1, 0b1).unwrap();
        assert!(!idx.prefetch(&cache, 1, 0b1));
        assert!(idx.prefetch(&cache, 1, 0b11));
    }

    /// Two and a half blocks of predicate 5 and then predicate 9: blocks 0 and 1 hold 5
    /// alone, block 2 holds both, block 3 holds 9 alone and block 4 is a short tail of 9.
    fn two_predicates() -> (tempfile::TempDir, PermIndex) {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = PermWriter::create(dir.path(), Perm::Pso).unwrap();
        for i in 0..4 * BLOCK_ROWS + 3000 {
            let p = if i < 2 * BLOCK_ROWS + BLOCK_ROWS / 2 {
                5
            } else {
                9
            };
            writer.push([p, i as u64, i as u64 % 13, 0]).unwrap();
        }
        writer.finish(dir.path(), Perm::Pso).unwrap();
        let idx = PermIndex::open(dir.path(), Perm::Pso).unwrap();
        assert_eq!(idx.blocks.len(), 5);
        (dir, idx)
    }

    #[test]
    fn blocks_of_one_predicate_share_its_column() {
        let (_dir, idx) = two_predicates();
        let cache = BlockCache::new(64 << 20);
        let blocks: Vec<Block> = (0..5)
            .map(|b| cache.get_cols(&idx, b, ALL_COLS).unwrap())
            .collect();
        for (b, block) in blocks.iter().enumerate() {
            for c in 0..4 {
                assert_eq!(&*block.cols[c], &*idx.decode_col(b, c).unwrap(), "{b} {c}");
            }
        }
        let same = |a: usize, b: usize| Arc::ptr_eq(&blocks[a].cols[0].0, &blocks[b].cols[0].0);
        assert!(same(0, 1));
        assert!(!same(0, 3) && !same(3, 4));
        // twenty columns, of which blocks 0 and 1 share one
        assert_eq!(cache.entries(), 19);
        let column = BLOCK_ROWS as u64 * 8;
        assert_eq!(cache.bytes(), idx.rows * 32 - column);

        // the segments of both blocks share one entry too
        let cache = BlockCache::new(64 << 20);
        for b in 0..2 {
            for s in 0..idx.segs.count(b) {
                let part = cache.get_segment(&idx, b, s, 0b11, true).unwrap();
                for c in 0..2 {
                    let want = idx.decode_segment(b, c, s, false).unwrap();
                    assert_eq!(&*part.cols[c], &*want, "{b} {s} {c}");
                }
            }
        }
        assert_eq!(cache.entries(), 1 + 2 * idx.segs.count(0));
    }

    #[test]
    fn a_constant_column_counts_as_held_and_belongs_to_no_block() {
        let (_dir, idx) = two_predicates();
        let shared = SharedBlocks::new(64 << 20);
        let (a, b) = (
            BlockCache::attach(&shared, 1),
            BlockCache::attach(&shared, 2),
        );
        assert!(a.has_cols(&idx, 0, 1) && a.has_segment(&idx, 0, 0, 1));
        assert!(!a.has_cols(&idx, 2, 1) && !a.has_segment(&idx, 2, 0, 1));
        // the small tail block keeps a column of its own
        assert!(!a.has_cols(&idx, 4, 1));
        // the predicate alone says nothing about the block
        a.get_cols(&idx, 0, 1).unwrap();
        assert!(!a.holds_whole(&idx, 1, 0b11));
        assert!(a.get_cols_cached(&idx, 1, 0b11).is_none());
        assert_eq!(a.held_parts(&[&idx]), [vec![]]);
        a.get_cols(&idx, 1, 0b10).unwrap();
        assert!(a.holds_whole(&idx, 1, 0b11));
        let block = a.get_cols_cached(&idx, 1, 0b11).unwrap();
        assert_eq!(&*block.cols[0], &*idx.decode_col(1, 0).unwrap());
        assert_eq!(a.held_parts(&[&idx]), [vec![(1, WHOLE, 0b10)]]);
        // another namespace pays for its own entry
        b.get_cols(&idx, 0, 1).unwrap();
        assert_eq!((a.entries(), b.entries()), (2, 1));
    }

    #[cfg(unix)]
    #[test]
    fn a_constant_column_is_never_asked_of_the_kernel() {
        let (_dir, idx) = two_predicates();
        let cache = BlockCache::new(64 << 20);
        let trace = idx.trace_hints();
        idx.prefetch(&cache, 0, 0b11);
        idx.prefetch_segments(&cache, 0, (0, 2), 0b11);
        cache.get_segment(&idx, 0, 3, 0b11, true).unwrap();
        cache.get_cols(&idx, 0, 0b11).unwrap();
        let (off, len) = idx.column_span(0, idx.physical_column(0));
        let spans = trace.spans();
        assert!(
            spans.iter().all(|&(a, z)| z <= off || a >= off + len),
            "{spans:?} reach into {off}+{len}"
        );
        assert_eq!(spans.is_empty(), !io_hints());
    }

    #[test]
    fn budgeted_probes_share_a_constant_column() {
        let (_dir, idx) = two_predicates();
        let cache = BlockCache::new(64 << 20);
        let options = crate::history::HistoryOptions::default();
        let limit = crate::history::ReadLimit {
            options: &options,
            memory: Some(1 << 20),
            held: 0,
        };
        for i in [7, BLOCK_ROWS as u64 + 7] {
            let key = [5, i, i % 13, 0];
            assert!(idx.contains_with(&cache, &key, &limit, 0).unwrap());
            assert!(
                !idx.contains_with(&cache, &[5, i, 99, 0], &limit, 0)
                    .unwrap()
            );
        }
        // one segment of each block, whose predicate is one entry
        assert_eq!(cache.entries(), 7);
    }

    /// A reading thread keeps one buffer of varints, no larger than the largest frame it
    /// has read, whatever the order of the frames.
    #[test]
    fn reader_scratch_grows_to_the_largest_frame_and_no_further() {
        let mut raw = Vec::new();
        let mut largest = 0;
        for rows in [SEG_ROWS, SEG_ROWS + 1, 100, BLOCK_ROWS / 2 + 1, BLOCK_ROWS] {
            let values: Vec<u64> = (0..rows as u64).map(|i| i.wrapping_mul(1 << 57)).collect();
            let mut varints = Vec::new();
            let frame = encode_column(&values, &mut varints);
            largest = largest.max(varints.len());
            let mut out = vec![0; rows];
            decode_frame_with_scratch(&frame, &mut out, &mut raw).unwrap();
            assert_eq!(out, values);
            assert_eq!(raw.capacity(), largest);
        }
        assert!(raw.capacity() <= BLOCK_ROWS * 10);
    }

    #[test]
    fn get_cols_cached_counts_hits_only_for_a_complete_block() {
        let (_dir, idx) = read_ahead_fixture(1);
        let cache = BlockCache::new(64 << 20);
        cache.get_cols(&idx, 0, 0b1).unwrap();
        let (hits, misses) = (cache.hits(), cache.misses());
        assert!(cache.get_cols_cached(&idx, 0, 0b11).is_none());
        assert_eq!((cache.hits(), cache.misses()), (hits, misses));
        let block = cache.get_cols_cached(&idx, 0, 0b1).unwrap();
        assert_eq!(block.cols[0].len(), block.len());
        assert_eq!((cache.hits(), cache.misses()), (hits + 1, misses));
    }

    #[test]
    fn read_ahead_cached_and_empty_masks_make_bounded_progress() {
        let (_dir, idx) = read_ahead_fixture(8);
        let enabled = io_hints();
        let cache = BlockCache::new(64 << 20);
        for b in 0..8 {
            cache.get_cols(&idx, b, 1).unwrap();
        }
        let trace = idx.trace_hints();
        let mut cached = ReadAhead {
            window: 1,
            ..Default::default()
        };
        for b in 0..8 {
            let hint = cached.before(&idx, &cache, b, 8, &|_| 1);
            assert!(hint, "cache presence is not hint coverage");
            assert!(if enabled {
                cached.requested > b
            } else {
                cached.requested == 0
            });
            assert!(cached.covered.is_empty());
            cache.get_cols_hinted(&idx, b, 1, hint).unwrap();
        }
        assert_eq!(cached.requested, if enabled { 8 } else { 0 });
        assert!(trace.spans().is_empty(), "cache hits need no fallback I/O");
        let mut empty = ReadAhead {
            window: 1,
            ..Default::default()
        };
        empty.before(&idx, &cache, 0, 8, &|_| 0);
        assert_eq!(
            empty.requested,
            if enabled { 2 } else { 0 },
            "zero spans must consume traversal budget"
        );
        let first = empty.requested;
        empty.before(&idx, &cache, 0, 8, &|_| 0);
        assert_eq!(empty.requested, first);
        for b in 1..8 {
            empty.before(&idx, &cache, b, 8, &|_| 0);
        }
        assert_eq!(empty.requested, if enabled { 8 } else { 0 });
        assert!(empty.covered.is_empty() && trace.spans().is_empty());
        let mut mixed = ReadAhead {
            window: 1,
            ..Default::default()
        };
        for b in 0..8 {
            mixed.before(&idx, &cache, b, 8, &|next| {
                if next % 3 == 0 { 0 } else { 1 }
            });
            assert!(if enabled {
                mixed.requested > b
            } else {
                mixed.requested == 0
            });
        }
        assert_eq!(
            mixed.requested,
            if enabled { 8 } else { 0 },
            "zero-mask gaps cannot stall a cached pass"
        );
        assert!(mixed.covered.is_empty() && trace.spans().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn read_ahead_charges_coalesced_gaps_and_prunes_consumed_coverage() {
        let (_dir, idx) = warm_fixture(64 * BLOCK_ROWS);
        let cache = BlockCache::new(1);
        let trace = idx.trace_hints();
        let mut ahead = ReadAhead::default();
        // Only the first column is needed. The actual advised range bridges all
        // small intervening columns and gaps, so selected-column lengths alone lie.
        ahead.before(&idx, &cache, 0, 64, &|_| 1);
        let spans = trace.spans();
        let selected = (0..ahead.requested)
            .map(|b| idx.blocks[b].col_len[0] as usize)
            .sum::<usize>();
        let actual = spans.iter().map(|&(a, z)| z - a).sum::<usize>();
        if io_hints() {
            assert!(actual > selected);
        } else {
            assert_eq!(actual, 0);
            assert_eq!(ahead.requested, 0);
        }
        assert_eq!(
            actual,
            ahead.covered.iter().map(|&(a, z)| z - a).sum::<usize>()
        );
        let once = spans.len();
        ahead.before(&idx, &cache, 0, 64, &|_| 1);
        assert_eq!(
            trace.spans().len(),
            once,
            "early stop requests nothing else"
        );
        for b in 1..64 {
            ahead.before(&idx, &cache, b, 64, &|_| if b % 3 == 0 { 0 } else { 1 });
            let at = idx.blocks[b].offset as usize;
            assert!(ahead.covered.front().is_none_or(|&(a, _)| a >= at));
        }
        assert!(
            ahead.covered.len() <= 1,
            "consumed history must not accumulate"
        );
    }

    #[test]
    fn columns_of_every_varint_width_round_trip() {
        // deltas of 1 to 10 varint bytes, in the fast part and in the last 10 bytes
        let mut col = Vec::new();
        let mut v = 0u64;
        for i in 0..2000u64 {
            v = v.wrapping_add(match i % 7 {
                0 => 1,
                1 => 300,
                2 => 1 << 20,
                3 => 1 << 40,
                4 => u64::MAX / 3,
                5 => 0,
                _ => (1 << 62) + i,
            });
            col.push(v);
        }
        col.extend([u64::MAX, 0, 1 << 63]);
        // runs of one-byte deltas, up and down, that the eight-at-a-time path reads
        for i in 0..1000u64 {
            v = v.wrapping_add((i * 37 % 63).wrapping_sub(31));
            col.push(v);
        }
        col.push(5);
        let mut scratch = Vec::new();
        for n in [0, 1, 2, 9, 10, 11, col.len()] {
            let enc = encode_column(&col[..n], &mut scratch);
            assert_eq!(&decode_column(&enc, n).unwrap()[..], &col[..n]);
            let tail = encode_column(&col[col.len() - n..], &mut scratch);
            assert_eq!(&decode_column(&tail, n).unwrap()[..], &col[col.len() - n..]);
        }
        // a varint that runs past 10 bytes is damage
        assert!(decode_varints_into(&[0xff; 11], &mut [0]).is_err());
        assert!(decode_varints_into(&[0xff; 20], &mut [0]).is_err());
    }

    #[test]
    fn strided_decode_matches_contiguous_decode() {
        // runs of one-byte deltas broken by multi-byte ones, so both paths and their
        // switches are taken
        let mut col = Vec::new();
        let mut v = 0u64;
        for i in 0..203u64 {
            v = v.wrapping_add(match i % 23 {
                0 => 1 << 40,
                5 => u64::MAX - 70,
                _ => i % 31,
            });
            col.push(v);
        }
        let mut raw = Vec::new();
        for n in [0, 1, 7, 8, 9, 15, 16, 17, 100, col.len()] {
            for vals in [&col[..n], &col[col.len() - n..]] {
                raw.clear();
                encode_deltas(vals.iter().copied(), &mut raw);
                let mut flat = vec![0u64; vals.len()];
                decode_varints_into(&raw, &mut flat).unwrap();
                assert_eq!(flat, vals);
                for c in 0..4 {
                    let mut keys = vec![[7u64; 4]; n];
                    let out = keys.as_flattened_mut().get_mut(c..).unwrap_or_default();
                    decode_varints_strided::<4>(&raw, out, n).unwrap();
                    for (k, &want) in keys.iter().zip(vals) {
                        for (j, &got) in k.iter().enumerate() {
                            assert_eq!(got, if j == c { want } else { 7 }, "n {n} c {c}");
                        }
                    }
                    // a value missing, a byte left over, a truncated last varint
                    let mut keys = vec![[0u64; 4]; n + 1];
                    let out = &mut keys.as_flattened_mut()[c..];
                    assert!(decode_varints_strided::<4>(&raw, out, n + 1).is_err());
                    if n > 0 {
                        let out = &mut keys.as_flattened_mut()[c..];
                        assert!(decode_varints_strided::<4>(&raw, out, n - 1).is_err());
                        let cut = &raw[..raw.len() - 1];
                        let out = &mut keys.as_flattened_mut()[c..];
                        assert!(decode_varints_strided::<4>(cut, out, n).is_err());
                    }
                }
            }
        }
        // no rows with bytes left, and an output too short for the rows
        assert!(decode_varints_strided::<4>(&[0], &mut [], 0).is_err());
        assert!(decode_varints_strided::<4>(&[], &mut [], 0).is_ok());
        assert!(decode_varints_strided::<4>(&[0, 0], &mut [0; 4], 2).is_err());
        assert!(decode_varints_strided::<4>(&[0, 0], &mut [0; 5], 2).is_ok());
        assert!(decode_varints_strided::<4>(&[0; 3], &mut [0; 9], usize::MAX).is_err());
        // eight one-byte values for seven rows, with room for an eighth: the byte left over
        // is damage and the slots past the seventh row stay as they were
        for s in [&[0u8; 8][..], &[2u8; 8][..]] {
            let mut out = [9u64; 40];
            assert!(decode_varints_strided::<4>(s, &mut out, 7).is_err());
            assert!(out[25..].iter().all(|&v| v == 9));
            assert!(out.iter().enumerate().all(|(i, &v)| i % 4 == 0 || v == 9));
            let mut out = [9u64; 9];
            assert!(decode_varints_strided::<1>(s, &mut out, 7).is_err());
            assert_eq!(out[7..], [9, 9]);
        }
    }

    #[test]
    fn column_frame_bytes_are_pinned() {
        // the column and its varints that the run blocks of the builder pin as well
        const PINNED: [u64; 6] = [5, 3, 3, 200, 0, u64::MAX];
        const PINNED_VARINTS: [u8; 8] = [0x0a, 0x03, 0x00, 0x8a, 0x03, 0x8f, 0x03, 0x01];
        let mut scratch = Vec::new();
        let frame = encode_column(&PINNED, &mut scratch);
        assert_eq!(&frame[..4], &(PINNED_VARINTS.len() as u32).to_le_bytes());
        let raw = lz4_flex::block::decompress(&frame[4..], PINNED_VARINTS.len()).unwrap();
        assert_eq!(raw, PINNED_VARINTS);
        assert_eq!(&decode_column(&frame, PINNED.len()).unwrap()[..], &PINNED);
    }

    #[test]
    fn damaged_blocks_are_errors_not_panics() {
        let col: Vec<u64> = (0..1000u64).map(|i| i * 7).collect();
        let mut scratch = Vec::new();
        let enc = encode_column(&col, &mut scratch);
        assert_eq!(&decode_column(&enc, 1000).unwrap()[..], &col[..]);
        // fewer values than rows, values left over, a size prefix that is too large
        assert!(decode_column(&enc, 1001).is_err());
        assert!(decode_column(&enc, 999).is_err());
        let mut big = enc.clone();
        big[3] = 0x7f;
        assert!(decode_column(&big, 1000).is_err());
        assert!(decode_column(&enc[..2], 1000).is_err());
        // a truncated data file
        let dir = tempfile::tempdir().unwrap();
        let mut w = PermWriter::create(dir.path(), Perm::Spo).unwrap();
        for i in 0..100u64 {
            w.push([i, 0, 0, 0]).unwrap();
        }
        w.finish(dir.path(), Perm::Spo).unwrap();
        let dat = dir.path().join("spo.dat");
        let len = std::fs::metadata(&dat).unwrap().len();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&dat)
            .unwrap()
            .set_len(len - 3)
            .unwrap();
        let idx = PermIndex::open(dir.path(), Perm::Spo).unwrap();
        assert!(idx.decode_block(0).is_err());
    }

    #[test]
    fn count_between_prepared_bounds_metadata_and_obeys_preparation() {
        use crate::access::Preparation;
        use crate::error::BudgetKind;
        use crate::task::Control;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        // 180,000 keys across 6 blocks (BLOCK_ROWS = 32,768), with a single prefix p=2
        // spanning 5+ blocks so interior block metadata would grow linearly if walked.
        for segmented in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let mut w = PermWriter::create_format(dir.path(), Perm::Pos, segmented).unwrap();
            // 10,000 rows for (1, 10)
            for s in 0..10_000u64 {
                w.push([1, 10, s, 0]).unwrap();
            }
            // 160,000 rows for (2, 20) — spans 5+ blocks, starting and ending mid-block
            for s in 0..160_000u64 {
                w.push([2, 20, s, 0]).unwrap();
            }
            // 10,000 rows for (3, 30)
            for s in 0..10_000u64 {
                w.push([3, 30, s, 0]).unwrap();
            }
            w.finish(dir.path(), Perm::Pos).unwrap();

            let idx = if segmented {
                PermIndex::open(dir.path(), Perm::Pos).unwrap()
            } else {
                PermIndex::open_whole_columns(dir.path(), Perm::Pos).unwrap()
            };
            assert_eq!(idx.segmented(), segmented);
            let (b0, b1) = idx.block_range(&[2, 20]);
            assert!(
                b1 - b0 >= 5,
                "expected multi-block prefix range, got {} blocks",
                b1 - b0
            );

            let cache = BlockCache::new(1 << 24);
            let prep = Preparation::new(Control::none(), 16 << 20).unwrap();

            // Multi-block prefix count matches exact count_between with O(1) metadata reads
            // and at most 2 edge decodes.
            let lo = pad(&[2, 20], 0);
            let hi = pad(&[2, 20], u64::MAX);
            let (got, work) = idx
                .count_between_prepared_with_work(&cache, &lo, &hi, &prep)
                .unwrap();
            assert_eq!(got, 160_000);
            assert_eq!(got, idx.count_between(&cache, &lo, &hi).unwrap());
            assert_eq!(work.count_calls, 1);
            assert!(
                work.metadata_reads <= 4,
                "expected O(1) metadata reads across {} blocks, got {}",
                b1 - b0,
                work.metadata_reads
            );
            assert!(
                work.edge_decodes <= 2,
                "expected at most 2 edge decodes, got {}",
                work.edge_decodes
            );

            // Sub-ranges inside one block (single-segment, cross-segment) and empty range.
            for (rlo, rhi, expected) in [
                ([2, 20, 500, 0], [2, 20, 510, 0], 11u64),
                ([2, 20, 1_000, 0], [2, 20, 9_500, 0], 8_501u64),
                ([2, 21, 0, 0], [2, 21, u64::MAX, u64::MAX], 0u64),
                ([3, 30, 0, 0], [3, 30, u64::MAX, u64::MAX], 10_000u64),
            ] {
                let (n, w_sub) = idx
                    .count_between_prepared_with_work(&cache, &rlo, &rhi, &prep)
                    .unwrap();
                assert_eq!(n, expected);
                assert_eq!(n, idx.count_between(&cache, &rlo, &rhi).unwrap());
                assert!(w_sub.metadata_reads <= 4);
                assert!(w_sub.edge_decodes <= 2);
            }

            // contains_prepared agrees with contains.
            assert!(
                idx.contains_prepared(&cache, &[2, 20, 42_000, 0], &prep)
                    .unwrap()
            );
            assert!(
                !idx.contains_prepared(&cache, &[2, 20, 200_000, 0], &prep)
                    .unwrap()
            );

            // Cancelled preparation is rejected.
            let flag = Arc::new(AtomicBool::new(false));
            let cancelled = Preparation::new(Control::with_cancel(flag.clone()), 16 << 20).unwrap();
            flag.store(true, Ordering::Relaxed);
            assert!(matches!(
                idx.count_between_prepared_with_work(&cache, &lo, &hi, &cancelled),
                Err(Error::Cancelled)
            ));
            assert!(matches!(
                idx.contains_prepared(&cache, &[2, 20, 42_000, 0], &cancelled),
                Err(Error::Cancelled)
            ));

            // Tight memory budget is enforced on partial edge decode (cold cache).
            let cold = BlockCache::new(1 << 24);
            let tiny = Preparation::new(Control::none(), 4096).unwrap();
            assert!(matches!(
                idx.count_between_prepared_with_work(&cold, &lo, &hi, &tiny),
                Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
            ));
            assert!(matches!(
                idx.contains_prepared(&cold, &[2, 20, 42_000, 0], &tiny),
                Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
            ));
        }
    }

    #[test]
    fn count_between_prepared_keeps_reservation_until_scratch_drops() {
        use crate::access::Preparation;
        use crate::task::Control;

        // Initialize the shared static empty column before entering the allocation stage.
        let _ = empty_col();

        for segmented in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let mut w = PermWriter::create_format(dir.path(), Perm::Pos, segmented).unwrap();
            for s in 0..4_000u64 {
                w.push([1, 10, s, 0]).unwrap();
            }
            w.finish(dir.path(), Perm::Pos).unwrap();

            let idx = if segmented {
                PermIndex::open(dir.path(), Perm::Pos).unwrap()
            } else {
                PermIndex::open_whole_columns(dir.path(), Perm::Pos).unwrap()
            };
            assert_eq!(idx.segmented(), segmented);

            let cold = BlockCache::new(1 << 24).read_through();
            let prep = Preparation::new(Control::none(), 16 << 20).unwrap();
            let rlo = [1, 10, 500, 0];
            let rhi = [1, 10, 2_500, 0];
            let expected = 2_001u64;

            let (max, _) = crate::test_alloc::record_unadmitted_events(&prep, || {
                let _stage = crate::test_alloc::Stage::enter(0);
                let (n, work) = idx
                    .count_between_prepared_with_work(&cold, &rlo, &rhi, &prep)
                    .unwrap();
                assert_eq!(n, expected);
                assert!(work.edge_decodes >= 1);
            });
            assert_eq!(
                max[0].excess, 0,
                "count_between_prepared (segmented={segmented}) released reservation with live scratch: {:?}",
                max[0]
            );

            let (max, _) = crate::test_alloc::record_unadmitted_events(&prep, || {
                let _stage = crate::test_alloc::Stage::enter(0);
                assert!(
                    idx.contains_prepared(&cold, &[1, 10, 1_500, 0], &prep)
                        .unwrap()
                );
            });
            assert_eq!(
                max[0].excess, 0,
                "contains_prepared (segmented={segmented}) released reservation with live scratch: {:?}",
                max[0]
            );

            let mut seen = 0usize;
            let (max, _) = crate::test_alloc::record_unadmitted_events(&prep, || {
                let _stage = crate::test_alloc::Stage::enter(0);
                idx.for_each_prepared::<Error, false>(
                    &cold,
                    &rlo,
                    &rhi,
                    &prep,
                    |_| false,
                    |_block, start, end| {
                        seen += end - start;
                        Ok(true)
                    },
                )
                .unwrap();
            });
            assert_eq!(seen, expected as usize);
            assert_eq!(
                max[0].excess, 0,
                "for_each_prepared (segmented={segmented}) released reservation with live scratch: {:?}",
                max[0]
            );
        }
    }
}

/// A measurement for spec X11 Phase 3, not a check: the bytes each permutation of the
/// store in `SPARKLES_CODEC_PROBE` would take under other column encodings. Run with
/// `cargo test --release -p sparkles-core --lib codec_probe -- --ignored --nocapture`.
#[cfg(test)]
mod codec_probe {
    use super::*;

    fn varint_len(v: u64) -> usize {
        (64 - v.max(1).leading_zeros() as usize).div_ceil(7)
    }
    fn zz(d: i64) -> u64 {
        ((d << 1) ^ (d >> 63)) as u64
    }
    /// zig-zag delta varints of `vals` (deltas restart where `restart[i]`), LZ4'd
    fn lz4_size(vals: &[u64], restart: &[bool]) -> usize {
        let mut s = Vec::new();
        let mut prev = 0u64;
        for (i, &v) in vals.iter().enumerate() {
            let p = if restart[i] { 0 } else { prev };
            write_varint(&mut s, zz(v.wrapping_sub(p) as i64));
            prev = v;
        }
        lz4_flex::compress_prepend_size(&s).len()
    }
    #[cfg(feature = "zstd")]
    fn zstd_size(vals: &[u64], level: i32) -> usize {
        let mut s = Vec::new();
        let mut prev = 0u64;
        for &v in vals {
            write_varint(&mut s, zz(v.wrapping_sub(prev) as i64));
            prev = v;
        }
        zstd::bulk::compress(&s, level).unwrap().len() + 4
    }
    #[cfg(not(feature = "zstd"))]
    fn zstd_size(_: &[u64], _: i32) -> usize {
        0
    }
    /// patched frame of reference over frames of 128 of the deltas: each frame a
    /// varint minimum, a width byte, the packed values at the width that covers 90% of
    /// them, and per exception a position byte and a varint
    fn pfor_size(vals: &[u64], restart: &[bool]) -> usize {
        let mut d = Vec::with_capacity(vals.len());
        let mut prev = 0u64;
        for (i, &v) in vals.iter().enumerate() {
            let p = if restart[i] { 0 } else { prev };
            d.push(zz(v.wrapping_sub(p) as i64));
            prev = v;
        }
        if d.iter().all(|&x| x == d[0]) {
            return 1 + varint_len(d[0]);
        }
        let mut total = 0;
        for f in d.chunks(128) {
            let min = *f.iter().min().unwrap();
            let mut w: Vec<u32> = f.iter().map(|&x| 64 - (x - min).leading_zeros()).collect();
            w.sort_unstable();
            let b = w[(w.len() * 9 / 10).min(w.len() - 1)] as usize;
            let ex: usize = f
                .iter()
                .filter(|&&x| (64 - (x - min).leading_zeros()) as usize > b)
                .map(|&x| 1 + varint_len(x - min))
                .sum();
            total += varint_len(min) + 1 + (f.len() * b).div_ceil(8) + ex;
        }
        total
    }

    #[test]
    #[ignore]
    fn codec_probe() {
        let Ok(dir) = std::env::var("SPARKLES_CODEC_PROBE") else {
            return;
        };
        let dir = std::path::Path::new(&dir);
        let mut grand = [0usize; 5];
        for &p in Perm::ALL.iter() {
            let pi = PermIndex::open(dir, p).unwrap();
            let on_disk = std::fs::metadata(dir.join(format!("{}.dat", p.name())))
                .unwrap()
                .len() as usize;
            // current (delta across the column), lz4 with run restarts, pfor with
            // run restarts, per column
            let mut cur = [0usize; 4];
            let mut run = [0usize; 4];
            let mut pf = [0usize; 4];
            let mut z3 = [0usize; 4];
            let mut z9 = [0usize; 4];
            for b in 0..pi.blocks.len() {
                let blk = pi.decode_block(b).unwrap();
                let n = blk.len();
                for s in (0..n).step_by(SEG_ROWS) {
                    let e = (s + SEG_ROWS).min(n);
                    let keys: Vec<Key> = (s..e).map(|i| blk.key(i)).collect();
                    for c in 0..4 {
                        let vals: Vec<u64> = keys.iter().map(|k| k[c]).collect();
                        let mut first = vec![false; vals.len()];
                        first[0] = true;
                        // a column restarts where any column before it changes
                        let restart: Vec<bool> = (0..vals.len())
                            .map(|i| i == 0 || (c > 0 && keys[i][..c] != keys[i - 1][..c]))
                            .collect();
                        cur[c] += lz4_size(&vals, &first) + 4;
                        run[c] += lz4_size(&vals, &restart) + 4;
                        pf[c] += pfor_size(&vals, &restart);
                        z3[c] += zstd_size(&vals, 3);
                        z9[c] += zstd_size(&vals, 9);
                    }
                }
            }
            let sum = |a: &[usize; 4]| a.iter().sum::<usize>();
            println!(
                "{}: on disk {on_disk}; current {} {cur:?}; lz4 restarts {} {run:?}; pfor {} {pf:?}; zstd3 {}; zstd9 {}",
                p.name(),
                sum(&cur),
                sum(&run),
                sum(&pf),
                sum(&z3),
                sum(&z9)
            );
            grand[4] += sum(&z3);
            grand[0] += on_disk;
            grand[1] += sum(&cur);
            grand[2] += sum(&run);
            grand[3] += sum(&pf);
        }
        println!(
            "all: on disk {}, current {}, lz4 restarts {}, pfor {}, zstd3 {}",
            grand[0], grand[1], grand[2], grand[3], grand[4]
        );
    }
}

#[cfg(test)]
mod retained_tests {
    use super::*;

    #[test]
    fn warm_hits_reuse_the_column_after_the_last_reader_drops() {
        let cache = BlockCache::new(8 << 20);
        let key = (1, 2, WHOLE, 0);
        let first = cache.keep(key, Col::from(vec![42; BLOCK_ROWS]));
        let original = Arc::downgrade(&first.0);
        drop(first);
        let hit = cache.cache.get(&key).unwrap();
        assert!(Arc::ptr_eq(&original.upgrade().unwrap(), &hit.0));
    }

    #[test]
    fn retained_column_survives_eviction_until_its_last_reader_drops() {
        let pool = crate::sparql::pool::QueryPool::with_retained_capacity(1024, 16).unwrap();
        let cache = BlockCache::new(1024);
        cache.retained.bind(&pool);
        let key = (1, 2, 3, 4);
        let pinned = cache.keep(key, Col::from(vec![1, 2]));
        assert_eq!(pool.domain_stats().retained_reserved, 16);
        cache.cache.remove(&key);
        let uncached = cache.keep(key, Col::from(vec![3]));
        assert_eq!(uncached[0], 3);
        assert!(cache.cache.get(&key).is_none());
        drop(pinned);
        assert_eq!(pool.domain_stats().retained_reserved, 0);
        drop(cache.keep(key, Col::from(vec![4])));
        assert_eq!(pool.domain_stats().retained_reserved, 8);
        drop(cache);
        assert_eq!(pool.domain_stats().retained_reserved, 0);
    }

    #[test]
    fn append_lz4_column_matches_compress_prepend_size() {
        let mut raw = Vec::new();
        let mut out = Vec::new();
        for values in [
            vec![],
            vec![42u64],
            vec![7u64; 512],
            (0..4096u64).collect::<Vec<_>>(),
            (0..32_768u64)
                .map(|i| i.wrapping_mul(0x9e37_79b9) & 0xFFFF_FFFF)
                .collect::<Vec<_>>(),
        ] {
            raw.clear();
            encode_deltas(values.iter().copied(), &mut raw);
            let expected = lz4_flex::compress_prepend_size(&raw);

            out.clear();
            out.extend_from_slice(b"hdr");
            append_lz4_column(&raw, &mut out);
            assert_eq!(&out[3..], expected.as_slice());
        }
    }
}
