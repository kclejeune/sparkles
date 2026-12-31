//! The numeric column of a base vocabulary (`vocab.num`).
//!
//! Numeric literals whose lexical form is not canonical (`"48.85"^^xsd:float`,
//! `"0042"^^xsd:integer`, any `xsd:int` or `xsd:nonNegativeInteger`) cannot be inlined
//! into their id without changing the term, so they live in the vocabulary. A filter or
//! a sort on their value would decode the key of every one of them. This file holds the
//! value of each such literal, so that a comparison reads 8 bytes instead.
//!
//! Literal keys sort before every other key, so the literals are the ids
//! `0..covered`. The vocabulary sorts them by lexical form, which interleaves numbers
//! with strings, dates and language-tagged text. Numbers still gather where lexical
//! forms start with a digit, a sign or a point, and long runs of literals hold none
//! (labels, abstracts). The column keeps a list of segments, ranges of ids that hold
//! every number and no run of more than [`GAP`] literals without one. An id outside
//! every segment is not a number, which costs no read. Each id inside a segment has a
//! 4-bit kind, and the numbers have their values:
//!
//! * [`NOT_NUMERIC`]: the literal's value is not a number (a string, a date, an
//!   ill-typed numeric literal…). Comparing it with a number is a type error.
//! * [`UNKNOWN`]: a number the column does not hold, such as an integer outside `i64`, a
//!   decimal outside `oxsdatatypes::Decimal`, or a decimal with more significant digits
//!   than fit into 59 bits. Its key is decoded as before.
//! * [`INTEGER`], [`DECIMAL`], [`FLOAT`], [`DOUBLE`] (bit 3 set): the value is the next
//!   entry of the value array, in id order. An integer is its `i64`, a float the bits of
//!   its `f32`, a double the bits of its `f64` and a decimal its exact value as a
//!   5-bit scale and a 59-bit mantissa.
//!
//! Each value is the one [`Value::from_typed`] parses from the key, so a value read
//! from the column equals the value decoded from the key, with its type, and every
//! comparison, promotion and arithmetic on it gives the same result.
//!
//! The file is derived data, written next to the vocabulary when it is built. A
//! generation without one (built by an older version) decodes its numbers from the
//! vocabulary, as before.
//!
//! The kinds and the rank are read into memory at open when they take at most
//! [`RESIDENT`] bytes (4.3 MB for DBpedia), so a lookup reads only the page of its value.
//! The values stay memory-mapped.
//!
//! Layout, little-endian:
//!
//! ```text
//! magic "SPKVNUM4" | vocabulary length u64 | covered u64 | values u64
//!   | positions u64 | segments u64
//! kinds: ceil(positions / 16) u64 words, position p in bits 4·(p % 16) of word p / 16
//! rank: ceil(positions / 128) u32, the values before each group of 128 positions,
//!   padded to 8 bytes
//! values: one u64 per position of a valued kind, in id order
//! segments: per segment its first id, its end and its first position, u64 each
//! ```
//!
//! The ids of the segments, in order, are the positions `0..positions`.

use super::Bytes;
use crate::error::Result;
use crate::id::KEY_SEP;
use crate::sparql::value::Value;
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// The column's file name in a generation directory.
pub const FILE: &str = "vocab.num";
const MAGIC: &[u8; 8] = b"SPKVNUM4";
const HEADER: usize = 48;
/// The kinds and the rank are kept in memory up to this size. DBpedia's take 4.3 MB.
const RESIDENT: usize = 64 << 20;
/// (first id, end, first position) of a segment
type Segment = (u64, u64, u64);
/// A run of more literals than this without a number ends a segment. It is the ids of
/// one 4 KiB page of kinds.
pub const GAP: u64 = 8192;
/// Positions per rank entry: eight words of kinds, one cache line.
const RANK_IDS: u64 = 128;
const VALUED_BITS: u64 = 0x8888_8888_8888_8888;
/// Read-ahead hints are tracked once per 4 KiB chunk.
const HINT_CHUNK: usize = 4 << 10;
/// Pages this close are asked for in one request.
const HINT_GAP: usize = 1;
/// Pages touching at least one in this many pages of their span are asked for as the
/// whole span. Sparser pages are asked for one by one, so that a sort of a few hundred
/// numbers reads a few hundred pages and not the whole value array.
const DENSE: usize = 2;

pub const NOT_NUMERIC: u8 = 0;
pub const UNKNOWN: u8 = 1;
pub const INTEGER: u8 = 8;
pub const DECIMAL: u8 = 9;
pub const FLOAT: u8 = 10;
pub const DOUBLE: u8 = 11;

const DEC_SCALE_BITS: u32 = 5;
const DEC_MANTISSA_BITS: u32 = 64 - DEC_SCALE_BITS;

/// What the column says about one id of the vocabulary.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Numeric {
    /// a literal whose value is not a number, or a term that is no literal
    NotNumeric,
    /// a number that is not in the column: decode its key
    Unknown,
    Integer(i64),
    Decimal(oxsdatatypes::Decimal),
    Float(f32),
    Double(f64),
}

impl Numeric {
    /// The value decoding the key gives, for a number held by the column.
    #[inline]
    pub fn value(self) -> Option<Value> {
        Some(match self {
            Numeric::Integer(i) => Value::Integer(i.into()),
            Numeric::Decimal(d) => Value::Decimal(d),
            Numeric::Float(f) => Value::Float(f.into()),
            Numeric::Double(d) => Value::Double(d.into()),
            Numeric::NotNumeric | Numeric::Unknown => return None,
        })
    }

    fn of(kind: u8, bits: u64) -> Numeric {
        match kind {
            INTEGER => Numeric::Integer(bits as i64),
            DECIMAL => Numeric::Decimal(unpack_decimal(bits)),
            FLOAT => Numeric::Float(f32::from_bits(bits as u32)),
            DOUBLE => Numeric::Double(f64::from_bits(bits)),
            _ => Numeric::Unknown,
        }
    }
}

/// A decimal as a 5-bit scale and a 59-bit two's complement mantissa, value =
/// mantissa / 10^scale, when it fits. `oxsdatatypes` holds a decimal as an `i128` of
/// 18 fractional digits, so every scale from 0 to 18 is exact.
pub fn pack_decimal(d: oxsdatatypes::Decimal) -> Option<u64> {
    let v = i128::from_be_bytes(d.to_be_bytes());
    let lim = 1i128 << (DEC_MANTISSA_BITS - 1);
    for scale in 0..=18u32 {
        let div = 10i128.pow(18 - scale);
        if v % div == 0 {
            let m = v / div;
            if m < -lim || m >= lim {
                return None;
            }
            return Some(
                ((scale as u64) << DEC_MANTISSA_BITS)
                    | (m as u64 & ((1u64 << DEC_MANTISSA_BITS) - 1)),
            );
        }
    }
    None
}

pub fn unpack_decimal(p: u64) -> oxsdatatypes::Decimal {
    let scale = (p >> DEC_MANTISSA_BITS) as u32;
    let m = (((p << DEC_SCALE_BITS) as i64) >> DEC_SCALE_BITS) as i128;
    let v = m * 10i128.pow(18 - scale.min(18));
    oxsdatatypes::Decimal::from_be_bytes(v.to_be_bytes())
}

/// The kind and value bits of a literal key (`"lexical 0xFF suffix`). The value is the
/// one [`Value::from_key`] decodes.
pub fn classify(key: &[u8]) -> (u8, u64) {
    let Some(sep) = memchr::memrchr(KEY_SEP, key) else {
        return (NOT_NUMERIC, 0);
    };
    let suffix = &key[sep + 1..];
    let Some((b'^', dt)) = suffix.split_first() else {
        // a plain string or a language-tagged string
        return (NOT_NUMERIC, 0);
    };
    let (Ok(lex), Ok(dt)) = (std::str::from_utf8(&key[1..sep]), std::str::from_utf8(dt)) else {
        // `from_key` reads invalid UTF-8 lossily, and no number has U+FFFD in it
        return (NOT_NUMERIC, 0);
    };
    if !crate::sparql::value::numeric_datatype(dt) {
        return (NOT_NUMERIC, 0);
    }
    match Value::from_typed(lex, dt) {
        Value::Integer(i) => (INTEGER, i64::from(i) as u64),
        Value::Decimal(d) => match pack_decimal(d) {
            Some(p) => (DECIMAL, p),
            None => (UNKNOWN, 0),
        },
        Value::BigInteger(_) | Value::BigDecimal(_) => (UNKNOWN, 0),
        Value::Float(f) => (FLOAT, f32::from(f).to_bits() as u64),
        Value::Double(d) => (DOUBLE, f64::from(d).to_bits()),
        _ => (NOT_NUMERIC, 0),
    }
}

/// A memory-mapped `vocab.num`.
pub struct NumColumn {
    parts: Vec<(u64, Option<NumColumn>)>,
    bytes: Bytes,
    /// the header, the kinds and the rank, read into memory when they are at most
    /// [`RESIDENT`] bytes: a lookup then reads only its value
    head: Option<Box<[u8]>>,
    /// one bit per [`HINT_CHUNK`]: read ahead was asked for
    hinted: Box<[AtomicU64]>,
    covered: u64,
    count: u64,
    rank: usize,
    values: usize,
    /// (first id, end, first position) of each segment
    segments: Box<[Segment]>,
}

fn word(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

/// The offsets of the rank, the values, the segments and the end of the file.
fn layout(positions: u64, count: u64, segments: u64) -> Option<(usize, usize, usize, usize)> {
    let words = usize::try_from(positions.div_ceil(16)).ok()?;
    let rank = HEADER.checked_add(words.checked_mul(8)?)?;
    let ranks = usize::try_from(positions.div_ceil(RANK_IDS)).ok()?;
    let values = rank.checked_add(ranks.checked_mul(4)?.next_multiple_of(8))?;
    let segs = values.checked_add(usize::try_from(count).ok()?.checked_mul(8)?)?;
    let end = segs.checked_add(usize::try_from(segments).ok()?.checked_mul(24)?)?;
    Some((rank, values, segs, end))
}

impl NumColumn {
    /// Preserve local literal ordinals. A partition with no usable column
    /// needs lexical fallback even when another partition has one.
    pub(super) fn combine(parts: Vec<(u64, Option<Self>)>, covered: u64) -> Option<Self> {
        if !parts.iter().any(|(_, v)| v.is_some()) {
            return None;
        }
        let count = parts
            .iter()
            .filter_map(|(_, v)| v.as_ref())
            .map(Self::count)
            .sum();
        Some(Self {
            bytes: Bytes::Vec(Vec::new()),
            head: None,
            hinted: Box::new([]),
            covered,
            count,
            rank: 0,
            values: 0,
            segments: Box::new([]),
            parts,
        })
    }
    fn local(&self, id: u64) -> (u64, Option<&Self>) {
        let i = self.parts.partition_point(|(start, _)| *start <= id);
        let (start, col) = &self.parts[i - 1];
        (id - start, col.as_ref())
    }

    /// An IRI tail changes only the vocabulary length in this column.
    /// Always create a new file, as older generations may share the source.
    pub(super) fn extend_iris(
        &self,
        dir: &Path,
        len: u64,
        interrupt: &crate::builder::InterruptFn,
    ) -> Result<()> {
        let bytes = self.bytes.as_slice();
        let mut file = File::create(dir.join(FILE))?;
        file.write_all(&bytes[..8])?;
        file.write_all(&len.to_le_bytes())?;
        for part in bytes[16..].chunks(1 << 20) {
            interrupt()?;
            file.write_all(part)?;
        }
        file.sync_all()?;
        Ok(())
    }

    pub(super) fn resident_bytes(&self) -> u64 {
        self.parts
            .iter()
            .map(|(_, v)| {
                size_of::<(u64, Option<Self>)>() as u64 + v.as_ref().map_or(0, Self::resident_bytes)
            })
            .sum::<u64>()
            + self.head.as_ref().map_or(0, |b| b.len() as u64)
            + self.hinted.len() as u64 * 8
            + self.segments.len() as u64 * std::mem::size_of::<Segment>() as u64
    }
    /// Open the column of a vocabulary of `len` ids whose literals are the ids
    /// `0..literals`. `None` when the file is missing, or does not describe this
    /// vocabulary (then numbers are decoded from their keys).
    pub(super) fn open(dir: &Path, len: u64, literals: u64) -> Option<NumColumn> {
        Self::open_with(dir, len, literals, &mut crate::budgeted::Unlimited)
            .ok()
            .flatten()
            .map(|loaded| loaded.value)
    }

    /// Whether `dir/vocab.num` already holds a valid current-format numeric column for
    /// a vocabulary of `len` ids whose literals are `0..literals`.
    pub(crate) fn is_current(dir: &Path, len: u64, literals: u64) -> bool {
        let path = dir.join(FILE);
        let Ok(mut f) = File::open(&path) else {
            return false;
        };
        let Ok(meta) = f.metadata() else {
            return false;
        };
        let Ok(file_len) = usize::try_from(meta.len()) else {
            return false;
        };
        if file_len < HEADER {
            return false;
        }
        let mut hdr = [0u8; HEADER];
        if f.read_exact(&mut hdr).is_err() {
            return false;
        }
        let (covered, count, positions, nsegs) = (
            word(&hdr, 16),
            word(&hdr, 24),
            word(&hdr, 32),
            word(&hdr, 40),
        );
        if hdr[..8] != *MAGIC
            || word(&hdr, 8) != len
            || covered != literals
            || count > positions
            || positions > covered
        {
            return false;
        }
        let Some((_, _, segs, end)) = layout(positions, count, nsegs) else {
            return false;
        };
        if end != file_len {
            return false;
        }
        if f.seek(SeekFrom::Start(segs as u64)).is_err() {
            return false;
        }
        let mut next = (0u64, 0u64);
        let mut seg_buf = [0u8; 24];
        for _ in 0..nsegs {
            if f.read_exact(&mut seg_buf).is_err() {
                return false;
            }
            let (lo, hi, base) = (word(&seg_buf, 0), word(&seg_buf, 8), word(&seg_buf, 16));
            if lo < next.0 || hi <= lo || hi > covered || base != next.1 {
                return false;
            }
            next = (hi, base + (hi - lo));
        }
        next.1 == positions
    }

    pub(super) fn open_with<C: crate::budgeted::BudgetControl>(
        dir: &Path,
        len: u64,
        literals: u64,
        control: &mut C,
    ) -> Result<Option<crate::store::cold::Loaded<NumColumn>>> {
        control.check(0)?;
        let start = control.used();
        Self::open_path(&dir.join(FILE), len, literals, control, start, None)
    }

    pub(super) fn open_path<C: crate::budgeted::BudgetControl>(
        path: &Path,
        len: u64,
        literals: u64,
        control: &mut C,
        start: u64,
        descriptor: Option<&crate::format6::File>,
    ) -> Result<Option<crate::store::cold::Loaded<NumColumn>>> {
        let mut failure = None;
        macro_rules! admit {
            ($expression:expr) => {
                match $expression {
                    Ok(value) => value,
                    Err(error) => {
                        failure = Some(error);
                        return None;
                    }
                }
            };
        }
        let value = (|| {
            let mut f = File::open(path).ok()?;
            let bytes = match f.metadata() {
                Ok(m) if m.len() >= HEADER as u64 => Bytes::open(path, true, descriptor).ok()?,
                _ => return None,
            };
            let b = bytes.as_slice();
            let (covered, count, positions, nsegs) =
                (word(b, 16), word(b, 24), word(b, 32), word(b, 40));
            let mut segments = || -> Option<(usize, usize, Box<[Segment]>)> {
                if b[..8] != *MAGIC
                    || word(b, 8) != len
                    || covered != literals
                    || count > positions
                    || positions > covered
                {
                    return None;
                }
                let (rank, values, segs, end) = layout(positions, count, nsegs)?;
                if end != b.len() {
                    return None;
                }
                let list: Box<[Segment]> = if C::ACCOUNTS {
                    let mut list = Vec::new();
                    admit!(control.reserve(&mut list, nsegs as usize));
                    for index in 0..nsegs as usize {
                        admit!(control.check(0));
                        let at = segs + index * 24;
                        list.push((word(b, at), word(b, at + 8), word(b, at + 16)));
                    }
                    list.into_boxed_slice()
                } else {
                    (0..nsegs as usize)
                        .map(|index| {
                            let at = segs + index * 24;
                            (word(b, at), word(b, at + 8), word(b, at + 16))
                        })
                        .collect()
                };
                // ascending, apart, inside the literals, and their ids are the positions
                let mut next = (0, 0);
                for &(lo, hi, base) in &list {
                    if C::ACCOUNTS {
                        admit!(control.check(0));
                    }
                    if lo < next.0 || hi <= lo || hi > covered || base != next.1 {
                        return None;
                    }
                    next = (hi, base + (hi - lo));
                }
                (next.1 == positions).then_some((rank, values, list))
            };
            let Some((rank, values, segments)) = segments() else {
                if failure.is_some() {
                    return None;
                }
                tracing::warn!(
                    target: "sparkles::vocab",
                    "{} does not match its vocabulary; numbers are decoded from their keys",
                    path.display()
                );
                return None;
            };
            let head = if values <= RESIDENT {
                if C::ACCOUNTS {
                    Some(admit!(control.read_from(&mut f, values as u64)).into_boxed_slice())
                } else {
                    let mut head = vec![0u8; values];
                    (&f).read_exact(&mut head)
                        .ok()
                        .map(|()| head.into_boxed_slice())
                }
            } else {
                None
            };
            let chunks = b.len().div_ceil(HINT_CHUNK);
            let hinted = admit!(control.filled(chunks.div_ceil(64)));
            Some(NumColumn {
                parts: Vec::new(),
                head,
                hinted,
                bytes,
                covered,
                count,
                rank,
                values,
                segments,
            })
        })();
        match failure {
            Some(error) => {
                control.release(control.used() - start);
                Err(error)
            }
            None => match value {
                Some(value) => Ok(Some(crate::store::cold::Loaded {
                    value,
                    charge: control.used() - start,
                })),
                None => {
                    control.release(control.used() - start);
                    Ok(None)
                }
            },
        }
    }

    /// Ranges of ids that hold every number.
    pub fn segments(&self) -> usize {
        self.segments.len()
            + self
                .parts
                .iter()
                .filter_map(|(_, v)| v.as_ref())
                .map(Self::segments)
                .sum::<usize>()
    }

    /// Whether this numeric column is backed by a memory-mapped file.
    #[inline]
    pub(crate) fn is_mapped(&self) -> bool {
        matches!(self.bytes, Bytes::Map(_))
    }

    /// Whether base id `id` may be a number. The answer costs no read: an id outside
    /// every segment is not one.
    #[inline]
    pub fn may_hold(&self, id: u64) -> bool {
        if !self.parts.is_empty() {
            let (r, col) = self.local(id);
            return id < self.covered && col.is_none_or(|v| v.may_hold(r));
        }
        self.position(id).is_some()
    }

    /// The position of base id `id` in the kinds, if it is inside a segment.
    #[inline]
    fn position(&self, id: u64) -> Option<u64> {
        let s = &self.segments;
        let i = s.partition_point(|&(_, hi, _)| hi <= id);
        let &(lo, _, base) = s.get(i)?;
        (lo <= id).then(|| base + (id - lo))
    }

    /// Ids covered: the literals of the vocabulary.
    pub fn covered(&self) -> u64 {
        self.covered
    }

    /// Numbers held.
    pub fn count(&self) -> u64 {
        self.count
    }

    pub fn disk_bytes(&self) -> u64 {
        self.bytes.as_slice().len() as u64
            + self
                .parts
                .iter()
                .filter_map(|(_, v)| v.as_ref())
                .map(Self::disk_bytes)
                .sum::<u64>()
    }

    #[inline]
    fn head(&self) -> &[u8] {
        self.head.as_deref().unwrap_or(self.bytes.as_slice())
    }

    #[inline]
    fn touch_mapped(&self, at: usize, len: usize) {
        if crate::ioacct::profiling()
            && let Bytes::Map(map) = &self.bytes
        {
            crate::ioacct::touch(crate::ioacct::IoFile::VocabNum, map.as_ptr(), at, len);
        }
    }

    #[inline]
    fn kind_word(&self, w: usize) -> u64 {
        let at = HEADER + w * 8;
        if self.head.is_none() {
            self.touch_mapped(at, 8);
        }
        word(self.head(), at)
    }

    #[inline]
    fn rank_at(&self, g: usize) -> u64 {
        let at = self.rank + g * 4;
        if self.head.is_none() {
            self.touch_mapped(at, 4);
        }
        let b = self.head();
        u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as u64
    }

    #[inline]
    fn value_word(&self, b: &[u8], r: u64) -> u64 {
        let at = self.values + r as usize * 8;
        self.touch_mapped(at, 8);
        word(b, at)
    }

    /// The kind of base id `id` and, for a valued kind, the index of its value.
    #[inline]
    fn locate(&self, id: u64) -> (u8, u64) {
        self.locate_cached(id, &mut None)
    }

    /// Reuse the last valued word and its starting rank for nearby lookups.
    /// Positions are local to a column and need not arrive in order.
    #[inline]
    fn locate_cached(&self, id: u64, cached: &mut Option<(usize, u64, u64)>) -> (u8, u64) {
        let Some(id) = self.position(id) else {
            return (NOT_NUMERIC, 0);
        };
        let w = (id / 16) as usize;
        let shift = (id % 16) * 4;
        let (kw, before) = match *cached {
            Some((word, kw, rank)) if word == w => (kw, rank),
            _ => {
                let kw = self.kind_word(w);
                let kind = ((kw >> shift) & 0xF) as u8;
                if kind & 8 == 0 {
                    return (kind, 0);
                }
                let before = self.word_rank(w);
                *cached = Some((w, kw, before));
                (kw, before)
            }
        };
        let kind = ((kw >> shift) & 0xF) as u8;
        let rank = before + (kw & VALUED_BITS & ((1u64 << shift) - 1)).count_ones() as u64;
        (kind, rank)
    }

    /// Number of stored values before the first id in kind word `w`.
    #[inline]
    fn word_rank(&self, w: usize) -> u64 {
        let g = w as u64 * 16 / RANK_IDS;
        let mut r = self.rank_at(g as usize);
        for x in (g * RANK_IDS / 16) as usize..w {
            r += (self.kind_word(x) & VALUED_BITS).count_ones() as u64;
        }
        r
    }

    /// What the column says about base id `id`.
    #[inline]
    pub fn get(&self, id: u64) -> Numeric {
        if !self.parts.is_empty() {
            if id >= self.covered {
                return Numeric::NotNumeric;
            }
            let (r, col) = self.local(id);
            return col.map_or(Numeric::Unknown, |v| v.get(r));
        }
        match self.locate(id) {
            (NOT_NUMERIC, _) => Numeric::NotNumeric,
            (k, r) if k & 8 != 0 && r < self.count => {
                Numeric::of(k, self.value_word(self.bytes.as_slice(), r))
            }
            _ => Numeric::Unknown,
        }
    }

    /// Give a cold numeric scan a head start while the store replays its WAL.
    /// Count page-cache pressure once across all partitions. Small files and
    /// machines with little or unknown headroom keep demand-driven hints.
    #[cfg(unix)]
    pub(crate) fn prefetch_open(&self, cache_bytes: u64) {
        if self.disk_bytes() < 1 << 20 || cache_bytes == 0 {
            return;
        }
        let Some(memory) = crate::builder::memory_headroom() else {
            return;
        };
        if memory >= 1 << 30 {
            let budget = (memory / 128).min(cache_bytes / 8).min(16 << 20);
            self.prefetch_prefix(budget as usize, rustix::param::page_size());
        }
    }

    #[cfg(unix)]
    fn prefetch_prefix(&self, budget: usize, page_size: usize) -> usize {
        // The kernel rounds advice out to whole native pages. Keep the
        // bounds aligned to the hint bitmap too, even on smaller pages.
        let unit = page_size.max(HINT_CHUNK);
        let mut left = budget;
        for (_, part) in &self.parts {
            if left < unit {
                break;
            }
            if let Some(col) = part {
                left -= col.prefetch_prefix(left, page_size);
            }
        }
        if self.is_mapped() && self.count != 0 && left >= unit {
            // Skip the kinds and rank if the opener already read them.
            let start = if self.head.is_some() {
                self.values / unit * unit
            } else {
                0
            };
            let end = (self.values + self.count as usize * 8)
                .min(start.saturating_add(left / unit * unit));
            self.advise(std::iter::once((start, end)));
            left -= (end - start).next_multiple_of(unit);
        }
        budget - left
    }

    /// Ask once, in the life of the mapping, for each [`HINT_CHUNK`] of the file that
    /// `ranges` (byte ranges in ascending order) touch to be read ahead (see
    /// [`crate::index::io_hints`]). Nearby chunks are asked for in one request. A warm
    /// pass makes no system call, and a cold one finds its pages read by a few large
    /// requests rather than one fault per page.
    fn advise(&self, ranges: impl Iterator<Item = (usize, usize)>) {
        let len = self.bytes.as_slice().len();
        // Keep hint scratch independent of both the request and the number of
        // partitions. Split at a backwards step for unsorted bulk lookups.
        let mut fresh = [0usize; 128];
        let mut n = 0;
        for (s, e) in ranges {
            let (c0, c1) = (s / HINT_CHUNK, e.min(len).div_ceil(HINT_CHUNK));
            for c in c0..c1 {
                let (word, bit) = (&self.hinted[c / 64], 1u64 << (c % 64));
                if word.load(Relaxed) & bit != 0 || word.fetch_or(bit, Relaxed) & bit != 0 {
                    continue;
                }
                if n == fresh.len() || (n > 0 && c < fresh[n - 1]) {
                    self.advise_chunks(&fresh[..n]);
                    n = 0;
                }
                fresh[n] = c;
                n += 1;
            }
        }
        if n > 0 {
            self.advise_chunks(&fresh[..n]);
        }
    }

    fn advise_chunks(&self, fresh: &[usize]) {
        let len = self.bytes.as_slice().len();
        let (first, last) = (fresh[0], fresh[fresh.len() - 1]);
        crate::ioacct::numeric_pages(fresh.len() as u64);
        // When the chunks cover a good part of their span, one request for the whole
        // span reads faster than many small ones, at the cost of the gaps between them.
        let gap = if fresh.len() * DENSE >= last + 1 - first {
            usize::MAX
        } else {
            HINT_GAP
        };
        let mut cur = (first, first + 1);
        for &c in &fresh[1..] {
            if c >= cur.0 && c <= cur.1.saturating_add(gap) {
                cur.1 = cur.1.max(c + 1);
            } else {
                self.bytes.will_need(
                    crate::ioacct::IoFile::VocabNum,
                    cur.0 * HINT_CHUNK,
                    (cur.1 * HINT_CHUNK).min(len),
                );
                cur = (c, c + 1);
            }
        }
        self.bytes.will_need(
            crate::ioacct::IoFile::VocabNum,
            cur.0 * HINT_CHUNK,
            (cur.1 * HINT_CHUNK).min(len),
        );
    }

    /// The runs of `ids` that one column answers, in the order of `ids`. Sorted ids make
    /// one run per partition. The runs only read the ids, so they cost no allocation.
    fn runs<'a>(&'a self, ids: &'a [u64]) -> impl Iterator<Item = Run<'a>> + 'a {
        let mut at = 0;
        std::iter::from_fn(move || {
            let &id = ids.get(at)?;
            let from = at;
            let (col, base, last) = if self.parts.is_empty() {
                (Some(self), 0, u64::MAX)
            } else if id >= self.covered {
                (None, self.covered, u64::MAX)
            } else {
                let i = self.parts.partition_point(|(start, _)| *start <= id);
                let (start, col) = &self.parts[i - 1];
                let next = self.parts.get(i).map_or(self.covered, |p| p.0);
                (col.as_ref(), *start, next.min(self.covered) - 1)
            };
            if self.parts.is_empty() {
                at = ids.len();
            } else {
                at += ids[from..]
                    .iter()
                    .take_while(|&&id| base <= id && id <= last)
                    .count();
            }
            Some(Run {
                col,
                base,
                at: from..at,
            })
        })
    }

    /// The bytes of the kinds and of the rank entry that locating `position` reads.
    #[inline]
    fn head_ranges(&self, position: u64) -> [(usize, usize); 2] {
        let group = position / RANK_IDS;
        let rank = self.rank + group as usize * 4;
        [
            (
                HEADER + (group * RANK_IDS / 16) as usize * 8,
                HEADER + (position / 16 + 1) as usize * 8,
            ),
            (rank, rank + 4),
        ]
    }

    /// The bytes of the value that a located id points to, if it has one.
    #[inline]
    fn value_range(&self, (kind, r): (u8, u64)) -> Option<(usize, usize)> {
        (kind & 8 != 0 && r < self.count).then(|| {
            let at = self.values + r as usize * 8;
            (at, at + 8)
        })
    }

    /// Start all mapped head reads before locating the first value.
    fn advise_heads(&self, ids: &[u64]) {
        for Run { col, base, at } in self.runs(ids) {
            let Some(col) = col.filter(|c| c.head.is_none()) else {
                continue;
            };
            let ids = &ids[at];
            for part in 0..2 {
                col.advise(
                    ids.iter()
                        .filter_map(|&id| col.position(id - base))
                        .map(|p| col.head_ranges(p)[part]),
                );
            }
        }
    }

    /// Whether reading base id `id` needs a mapped page that nothing has asked for. A warm
    /// caller checks this first and then skips collecting and sorting its ids.
    pub(crate) fn unhinted(&self, id: u64) -> bool {
        if !self.parts.is_empty() {
            return id < self.covered && {
                let (r, col) = self.local(id);
                col.is_some_and(|v| v.unhinted(r))
            };
        }
        let Some(position) = self.position(id).filter(|_| self.is_mapped()) else {
            return false;
        };
        let fresh = |(s, e): (usize, usize)| {
            (s / HINT_CHUNK..e.div_ceil(HINT_CHUNK))
                .any(|c| self.hinted[c / 64].load(Relaxed) & (1 << (c % 64)) == 0)
        };
        // the head is read below only once its pages were asked for
        (self.head.is_none() && self.head_ranges(position).into_iter().any(fresh))
            || self.value_range(self.locate(id)).is_some_and(fresh)
    }

    /// Ask for the pages that [`NumColumn::get_many`] would read for `ids` (best sorted
    /// ascending), without reading the values or building a result. A column whose head is
    /// mapped gets the pages of the kinds and the rank first, and every column gets the
    /// pages of the values. Each page is asked for once in the life of the mapping, so a
    /// warm request makes no system call. It locates each id, which costs a memory read
    /// when the head is resident.
    pub fn advise_ids(&self, ids: &[u64]) {
        if !crate::index::io_hints() || ids.len() < 2 {
            return;
        }
        self.advise_heads(ids);
        for Run { col, base, at } in self.runs(ids) {
            if let Some(col) = col {
                col.advise(
                    ids[at]
                        .iter()
                        .filter_map(|&id| col.value_range(col.locate(id - base))),
                );
            }
        }
    }

    /// What the column says about each of `ids` (best sorted ascending), reading a cold
    /// column in large requests: first the kinds and rank entries of the ids, unless
    /// they are in memory, then the values they point to. Every partition is asked for
    /// its pages before the first one is read, so that their reads overlap.
    pub fn get_many(&self, ids: &[u64]) -> Vec<Numeric> {
        #[cfg(test)]
        GET_MANY_CALLS.with(|n| n.set(n.get() + 1));
        let hints = crate::index::io_hints() && ids.len() > 1;
        if hints {
            self.advise_heads(ids);
        } else if !self.parts.is_empty() {
            return ids.iter().map(|&id| self.get(id)).collect();
        }
        // Use the same admitted (kind, rank) scratch as a flat column. Ranks
        // and the last kind word are local to one mapping.
        let mut located = Vec::with_capacity(ids.len());
        for Run { col, base, at } in self.runs(ids) {
            if let Some(col) = col {
                let mut cached = None;
                located.extend(
                    ids[at.clone()]
                        .iter()
                        .map(|&id| col.locate_cached(id - base, &mut cached)),
                );
                if hints {
                    col.advise(located[at].iter().filter_map(|&l| col.value_range(l)));
                }
            } else {
                // The output pass handles missing columns and the nonliteral tail.
                located.resize(at.end, (UNKNOWN, 0));
            }
        }
        let mut out = Vec::with_capacity(ids.len());
        for Run { col, base, at } in self.runs(ids) {
            if let Some(col) = col {
                let b = col.bytes.as_slice();
                out.extend(located[at].iter().map(|&(k, r)| match k {
                    NOT_NUMERIC => Numeric::NotNumeric,
                    k if k & 8 != 0 && r < col.count => Numeric::of(k, col.value_word(b, r)),
                    _ => Numeric::Unknown,
                }));
            } else {
                let fallback = if base >= self.covered {
                    Numeric::NotNumeric
                } else {
                    Numeric::Unknown
                };
                out.resize(at.end, fallback);
            }
        }
        out
    }
}

/// Consecutive ids of a request that one column answers.
struct Run<'a> {
    /// None for a missing column or the nonliteral tail
    col: Option<&'a NumColumn>,
    /// the first id of the column's partition
    base: u64,
    /// where the run lies in the request
    at: std::ops::Range<usize>,
}

#[cfg(test)]
thread_local! {
    /// [`NumColumn::get_many`] calls on this thread (for tests of what a query reads)
    pub(crate) static GET_MANY_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Builds `vocab.num` while a vocabulary is written, one key at a time in id order.
pub(super) struct NumWriter {
    kinds: BufWriter<crate::disk::WritebackFile>,
    values: BufWriter<File>,
    word: u64,
    /// literal ids pushed
    covered: u64,
    /// kinds written
    pos: u64,
    count: u64,
    rank: Vec<u32>,
    /// segments closed, and the open one's first id and position
    segments: Vec<(u64, u64, u64)>,
    open: Option<(u64, u64)>,
    /// the last id of a number
    last: u64,
    /// a non-literal key was pushed: every later key is one too
    done: bool,
    /// too many numbers for the rank's `u32`: no column is written
    rank_overflow: bool,
}

impl NumWriter {
    pub(super) fn create(dir: &Path) -> Result<NumWriter> {
        let mut kinds = BufWriter::with_capacity(
            1 << 20,
            crate::disk::WritebackFile::output(dir, File::create(dir.join(format!("{FILE}.tmp")))?),
        );
        kinds.write_all(&[0; HEADER])?;
        let values = BufWriter::with_capacity(
            1 << 20,
            File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(dir.join(format!("{FILE}.values.tmp")))?,
        );
        Ok(NumWriter {
            kinds,
            values,
            word: 0,
            covered: 0,
            pos: 0,
            count: 0,
            rank: Vec::new(),
            segments: Vec::new(),
            open: None,
            last: 0,
            done: false,
            rank_overflow: false,
        })
    }

    /// The next key of the vocabulary.
    #[inline]
    pub(super) fn push(&mut self, key: &[u8]) -> Result<()> {
        if self.done || self.rank_overflow {
            return Ok(());
        }
        if key.first() != Some(&b'"') {
            self.done = true;
            return Ok(());
        }
        let (kind, bits) = classify(key);
        self.push_kind(kind, bits)
    }

    fn push_kind(&mut self, kind: u8, bits: u64) -> Result<()> {
        let id = self.covered;
        self.covered += 1;
        if kind == NOT_NUMERIC {
            return Ok(());
        }
        match self.open {
            Some(_) if id - self.last - 1 <= GAP => {
                for _ in self.last + 1..id {
                    self.put(NOT_NUMERIC, 0)?;
                    if self.rank_overflow {
                        return Ok(());
                    }
                }
            }
            open => {
                if let Some((lo, base)) = open {
                    self.segments.push((lo, self.last + 1, base));
                }
                self.open = Some((id, self.pos));
            }
        }
        self.last = id;
        self.put(kind, bits)
    }

    /// The kind at the next position.
    fn put(&mut self, kind: u8, bits: u64) -> Result<()> {
        if self.pos.is_multiple_of(RANK_IDS) {
            let Ok(rank) = u32::try_from(self.count) else {
                // This optional column cannot represent the next rank. Stop
                // writing both streams and keep the original lexical keys.
                self.rank_overflow = true;
                tracing::warn!(
                    target: "sparkles::vocab::numeric",
                    "numeric rank exceeds u32, falling back to vocabulary keys"
                );
                return Ok(());
            };
            self.rank.push(rank);
        }
        self.word |= (kind as u64) << ((self.pos % 16) * 4);
        if kind & 8 != 0 {
            self.values.write_all(&bits.to_le_bytes())?;
            self.count += 1;
        }
        self.pos += 1;
        if self.pos.is_multiple_of(16) {
            self.kinds.write_all(&self.word.to_le_bytes())?;
            self.word = 0;
        }
        Ok(())
    }

    /// Write the file for a vocabulary of `len` keys, and return the numbers in it.
    /// Without a single number, no file is written.
    pub(super) fn finish(mut self, dir: &Path, len: u64) -> Result<u64> {
        let tmp = dir.join(format!("{FILE}.tmp"));
        let values_tmp = dir.join(format!("{FILE}.values.tmp"));
        let result = (|| -> Result<bool> {
            if self.rank_overflow || self.count == 0 {
                return Ok(false);
            }
            if let Some((lo, base)) = self.open {
                self.segments.push((lo, self.last + 1, base));
            }
            if !self.pos.is_multiple_of(16) {
                self.kinds.write_all(&self.word.to_le_bytes())?;
            }
            let mut rank = Vec::with_capacity((self.rank.len() * 4).next_multiple_of(8));
            for r in &self.rank {
                rank.extend_from_slice(&r.to_le_bytes());
            }
            rank.resize(rank.len().next_multiple_of(8), 0);
            self.kinds.write_all(&rank)?;
            let mut values = self.values.into_inner().map_err(|e| e.into_error())?;
            values.seek(SeekFrom::Start(0))?;
            let mut buf = vec![0u8; 1 << 20];
            loop {
                let n = values.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                self.kinds.write_all(&buf[..n])?;
            }
            for &(lo, hi, base) in &self.segments {
                for x in [lo, hi, base] {
                    self.kinds.write_all(&x.to_le_bytes())?;
                }
            }
            let mut header = [0u8; HEADER];
            header[..8].copy_from_slice(MAGIC);
            header[8..16].copy_from_slice(&len.to_le_bytes());
            header[16..24].copy_from_slice(&self.covered.to_le_bytes());
            header[24..32].copy_from_slice(&self.count.to_le_bytes());
            header[32..40].copy_from_slice(&self.pos.to_le_bytes());
            header[40..48].copy_from_slice(&(self.segments.len() as u64).to_le_bytes());
            self.kinds.flush()?;
            let w = self.kinds.into_inner().map_err(|e| e.into_error())?;
            let mut f = w.get_ref();
            f.seek(SeekFrom::Start(0))?;
            f.write_all(&header)?;
            f.sync_all()?;
            Ok(true)
        })();
        let _ = std::fs::remove_file(&values_tmp);
        match result {
            Ok(true) => {
                std::fs::rename(&tmp, dir.join(FILE))?;
                Ok(self.count)
            }
            Ok(false) => {
                let _ = std::fs::remove_file(&tmp);
                // A rebuilt vocabulary can have the same size as a stale column.
                match std::fs::remove_file(dir.join(FILE)) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
                Ok(0)
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                Err(e)
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::id::{inline_id, term_key};
    use crate::vocab::{Vocab, VocabWriter};
    use oxrdf::{Literal, NamedNode, Term};

    #[test]
    fn overflowing_rank_discards_the_column_and_preserves_exact_lexical_keys() {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = VocabWriter::create(dir.path()).unwrap();
        let keys = ["01.00", "1.0", "123456789012345678901234567890.123456789"].map(|lexical| {
            term_key(&Literal::new_typed_literal(lexical, oxrdf::vocab::xsd::DECIMAL).into())
        });
        writer.num.count = u64::from(u32::MAX);
        writer.push(&keys[0]).unwrap();
        assert_eq!(writer.num.rank, [u32::MAX]);
        writer.num.pos = RANK_IDS;
        writer.push(&keys[1]).unwrap();
        assert!(writer.num.rank_overflow);
        let count = writer.num.count;
        writer.push(&keys[2]).unwrap();
        assert_eq!(writer.num.count, count);
        std::fs::write(dir.path().join(FILE), b"stale").unwrap();
        writer.finish().unwrap();
        for name in [
            FILE.to_owned(),
            format!("{FILE}.tmp"),
            format!("{FILE}.values.tmp"),
        ] {
            assert!(!dir.path().join(name).exists());
        }
        let vocab = Vocab::open(dir.path()).unwrap();
        assert!(vocab.numeric().is_none());
        for (id, key) in keys.iter().enumerate() {
            assert_eq!(vocab.find(key), Ok(id as u64));
            let stored = vocab.get(crate::vocab::VocabRank(id as u64)).unwrap();
            assert_eq!(&stored, key);
            assert!(same(&Value::from_key(&stored), &Value::from_key(key)));
        }
    }

    #[test]
    fn overflowing_rank_during_gap_fill_stops_before_the_next_value() {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = NumWriter::create(dir.path()).unwrap();
        writer.count = u64::from(u32::MAX);
        writer.pos = RANK_IDS - 1;
        writer.push_kind(INTEGER, 1).unwrap();
        writer.push_kind(NOT_NUMERIC, 0).unwrap();
        // The intervening literal gets a position only when the next
        // number extends the segment across it.
        assert!(!writer.rank_overflow);
        writer.push_kind(INTEGER, 2).unwrap();
        assert!(writer.rank_overflow);
        assert_eq!(writer.pos, RANK_IDS);
        assert_eq!(writer.count, u64::from(u32::MAX) + 1);
        assert_eq!(writer.values.buffer().len(), 8);
        assert!(writer.rank.is_empty());
        assert_eq!(writer.finish(dir.path(), 3).unwrap(), 0);
        assert!(!dir.path().join(FILE).exists());
    }

    #[cfg(unix)]
    const PROFILE_NUMBERS: u64 = 32781;

    #[cfg(unix)]
    fn numeric_profile_child(name: &str) -> bool {
        if std::env::var_os("SPARKLES_NUMERIC_PROFILE_CHILD").is_some() {
            return false;
        }
        let modes: &[&str] = if matches!(
            name,
            "profile_observes_single_numeric_reads" | "profile_observes_bulk_numeric_reads"
        ) {
            &["off", "on", "pre-hint"]
        } else if name == "partitioned_reads_ask_for_the_pages_of_their_ids" {
            &["off", "on"]
        } else {
            &["off"]
        };
        for &mode in modes {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    &format!("vocab::numeric::tests::{name}"),
                    "--nocapture",
                ])
                .env("SPARKLES_NUMERIC_PROFILE_CHILD", "1")
                .env("SPARKLES_NUMERIC_PROFILE_MODE", mode)
                .env(
                    "SPARKLES_IO_HINTS",
                    if mode == "off" { "off" } else { "on" },
                )
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{mode}: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        true
    }

    #[cfg(unix)]
    fn numeric_profile_fixture() -> (tempfile::TempDir, NumColumn) {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = NumWriter::create(dir.path()).unwrap();
        for i in 0..PROFILE_NUMBERS {
            writer
                .push(&term_key(
                    &Literal::new_typed_literal(format!("{i:08}"), oxrdf::vocab::xsd::INT).into(),
                ))
                .unwrap();
        }
        assert_eq!(
            writer.finish(dir.path(), PROFILE_NUMBERS).unwrap(),
            PROFILE_NUMBERS
        );
        let num = NumColumn::open(dir.path(), PROFILE_NUMBERS, PROFILE_NUMBERS).unwrap();
        assert!(matches!(num.bytes, Bytes::Map(_)));
        assert!(num.head.is_some());
        (dir, num)
    }

    #[cfg(unix)]
    fn numeric_expected_page(at: usize, len: usize) -> std::collections::BTreeSet<usize> {
        // Independent SPKVNUM4 byte layout and system page size, not locate().
        let ps = rustix::param::page_size();
        (at / ps..(at + len).div_ceil(ps)).collect()
    }

    #[cfg(unix)]
    fn numeric_value_offset(id: u64) -> usize {
        let kinds = PROFILE_NUMBERS.div_ceil(16) as usize * 8;
        let ranks = (PROFILE_NUMBERS.div_ceil(128) as usize * 4).next_multiple_of(8);
        48 + kinds + ranks + id as usize * 8
    }

    #[cfg(unix)]
    fn assert_numeric_pages(
        num: &NumColumn,
        report: &crate::ioacct::IoReport,
        expected: &std::collections::BTreeSet<usize>,
    ) {
        let touched = report
            .pages
            .as_ref()
            .and_then(|p| p.get("vocab.num"))
            .map_or(0, |p| p.touched);
        let Bytes::Map(map) = &num.bytes else {
            panic!("owned mapped fixture")
        };
        let actual: std::collections::BTreeSet<_> =
            crate::ioacct::sampled_page_indices(crate::ioacct::IoFile::VocabNum, map.as_ptr())
                .into_iter()
                .collect();
        eprintln!("actual numeric page indices={actual:?}, expected={expected:?}; {report:?}");
        assert_eq!(
            touched,
            expected.len() as u64,
            "actual mapped numeric reads must be observed"
        );
        assert_eq!(&actual, expected, "independent full page-set oracle");
    }

    #[cfg(unix)]
    #[test]
    fn upfront_numeric_hints_share_one_bounded_window() {
        if !crate::index::io_hints() {
            return;
        }
        let (_dir, num) = numeric_profile_fixture();
        let pages = |col: &NumColumn| {
            col.hinted
                .iter()
                .map(|w| w.load(Relaxed).count_ones() as usize)
                .sum::<usize>()
        };
        assert_eq!(num.prefetch_prefix(HINT_CHUNK - 1, HINT_CHUNK), 0);
        assert_eq!(pages(&num), 0);
        assert_eq!(
            num.prefetch_prefix(3 * HINT_CHUNK + 1, HINT_CHUNK),
            3 * HINT_CHUNK
        );
        assert_eq!(pages(&num), 3);
        let first = num.values / HINT_CHUNK;
        assert_ne!(
            num.hinted[first / 64].load(Relaxed) & (1 << (first % 64)),
            0
        );
        let total = num.prefetch_prefix(usize::MAX, HINT_CHUNK);
        assert_eq!(total, pages(&num) * HINT_CHUNK);
        assert!(total <= (num.disk_bytes() as usize).next_multiple_of(HINT_CHUNK));
        let (_other, mut second) = numeric_profile_fixture();
        second.head = None;
        let combined = NumColumn::combine(
            vec![(0, Some(num)), (PROFILE_NUMBERS, Some(second))],
            2 * PROFILE_NUMBERS,
        )
        .unwrap();
        let budget = total + HINT_CHUNK;
        assert_eq!(combined.prefetch_prefix(budget, HINT_CHUNK), budget);
        let second = combined.parts[1].1.as_ref().unwrap();
        assert_eq!(pages(second), 1);
        assert_eq!(second.hinted[0].load(Relaxed), 1);
    }

    #[cfg(unix)]
    #[test]
    fn upfront_numeric_hints_charge_native_pages_per_partition() {
        if !crate::index::io_hints() {
            return;
        }
        for page in [16 << 10, 64 << 10] {
            let (_dir, first) = numeric_profile_fixture();
            let (_other, mut second) = numeric_profile_fixture();
            second.head = None;
            let start = numeric_value_offset(0) / page * page;
            let end = numeric_value_offset(PROFILE_NUMBERS).next_multiple_of(page);
            let first_cost = end - start;
            let combined = NumColumn::combine(
                vec![(0, Some(first)), (PROFILE_NUMBERS, Some(second))],
                2 * PROFILE_NUMBERS,
            )
            .unwrap();
            // The first mapping ends on a partial page. Its unused tail
            // cannot be spent a second time in the next mapping.
            let budget = first_cost + 2 * page - 1;
            assert_eq!(combined.prefetch_prefix(budget, page), first_cost + page);
            let first = combined.parts[0].1.as_ref().unwrap();
            let second = combined.parts[1].1.as_ref().unwrap();
            assert_eq!(
                first.hinted[0].load(Relaxed).trailing_zeros() as usize * HINT_CHUNK,
                start
            );
            assert_eq!(
                second.hinted[0].load(Relaxed),
                (1 << (page / HINT_CHUNK)) - 1
            );
            assert_eq!(combined.prefetch_prefix(page - 1, page), 0);
        }
    }

    /// A request for the pages of some values marks their chunks once, with the column's
    /// head in memory as well as mapped, and a repeat asks for nothing (review N1).
    #[cfg(unix)]
    #[test]
    fn advise_ids_hints_value_pages_once() {
        if !crate::index::io_hints() {
            return;
        }
        let bits =
            |n: &NumColumn| -> Vec<u64> { n.hinted.iter().map(|b| b.load(Relaxed)).collect() };
        for resident in [true, false] {
            let (_dir, mut num) = numeric_profile_fixture();
            if !resident {
                num.head = None;
            }
            let ids = [100, 9_000, 16_001, 30_000];
            let before = bits(&num);
            num.advise_ids(&ids);
            let first = bits(&num);
            assert_ne!(first, before, "resident head: {resident}");
            // the value of the last id lies in a chunk that no other read marks
            let at = num.values + num.locate(30_000).1 as usize * 8;
            let chunk = at / HINT_CHUNK;
            assert!(first[chunk / 64] & (1 << (chunk % 64)) != 0, "value chunk");
            num.advise_ids(&ids);
            assert_eq!(bits(&num), first, "a repeat marks nothing");
        }
    }

    /// Four partitions of [`PROFILE_NUMBERS`] numbers, the second without a column and the
    /// last with its head mapped.
    #[cfg(unix)]
    fn numeric_partitions() -> (Vec<tempfile::TempDir>, NumColumn) {
        let (mut dirs, mut parts) = (Vec::new(), Vec::new());
        for i in 0..4 {
            let (dir, mut num) = numeric_profile_fixture();
            if i == 3 {
                num.head = None;
            }
            dirs.push(dir);
            parts.push((i * PROFILE_NUMBERS, (i != 1).then_some(num)));
        }
        (
            dirs,
            NumColumn::combine(parts, 4 * PROFILE_NUMBERS).unwrap(),
        )
    }

    #[cfg(unix)]
    fn hinted_chunks(num: &NumColumn) -> Vec<std::collections::BTreeSet<usize>> {
        let chunks = |v: &NumColumn| {
            (0..v.hinted.len() * 64)
                .filter(|c| v.hinted[c / 64].load(Relaxed) & (1 << (c % 64)) != 0)
                .collect()
        };
        num.parts
            .iter()
            .map(|(_, v)| v.as_ref().map_or_else(Default::default, chunks))
            .collect()
    }

    /// A read of many ids, and a request for their pages, ask each partition for the pages
    /// of its own ids and for no others, once.
    #[cfg(unix)]
    #[test]
    fn partitioned_reads_ask_for_the_pages_of_their_ids() {
        use crate::ioacct::{IoFile, IoSnapshot};
        if numeric_profile_child("partitioned_reads_ask_for_the_pages_of_their_ids") {
            return;
        }
        let n = PROFILE_NUMBERS;
        // two ids close together, one far away, one in each other partition, one past the end
        let ids = [
            100,
            101,
            30_000,
            n + 5,
            2 * n + 9_000,
            3 * n + 16_001,
            4 * n,
        ];
        let chunk = |id: u64| numeric_value_offset(id) / HINT_CHUNK;
        for read in [true, false] {
            let (_dirs, num) = numeric_partitions();
            let mut vocab = crate::vocab::Vocab::empty();
            vocab.len = num.covered();
            vocab.num = Some(num);
            let num = vocab.numeric().unwrap();
            assert!(vocab.has_unhinted_value_pages(ids.into_iter()));
            let ask = || {
                if read {
                    num.get_many(&ids);
                } else {
                    vocab.prefetch_value_pages(&ids);
                }
            };
            let budget = if read {
                ids.len() * (size_of::<(u8, u64)>() + size_of::<Numeric>())
            } else {
                0
            };
            let before = IoSnapshot::now();
            let (_, heap) = crate::test_alloc::record_alloc_stats(ask);
            assert!(heap.total_alloc <= budget, "{heap:?}");
            let cold = IoSnapshot::now().since(&before);
            let first = hinted_chunks(num);
            if !crate::index::io_hints() {
                assert_eq!(cold.readahead_bytes(), 0);
                assert!(first.iter().all(|chunks| chunks.is_empty()));
                continue;
            }
            assert_eq!(
                cold.willneed_bytes[IoFile::VocabNum as usize],
                6 * HINT_CHUNK as u64
            );
            assert_eq!(first[0], [chunk(100), chunk(30_000)].into());
            assert!(first[1].is_empty());
            assert_eq!(first[2], [chunk(9_000)].into());
            // the mapped head: the kinds, the rank and the value
            let head = [
                HEADER + 16_001 / 16 * 8,
                HEADER + PROFILE_NUMBERS.div_ceil(16) as usize * 8 + 16_001 / 128 * 4,
            ];
            assert_eq!(
                first[3],
                [head[0] / HINT_CHUNK, head[1] / HINT_CHUNK, chunk(16_001)].into()
            );
            // a warm request asks for nothing, and the callers can tell beforehand
            assert!(!vocab.has_unhinted_value_pages(ids.into_iter()));
            assert!(num.unhinted(16_000), "a page that nothing asked for");
            let before = IoSnapshot::now();
            ask();
            assert_eq!(IoSnapshot::now().since(&before).readahead_bytes(), 0);
            assert_eq!(hinted_chunks(num), first);
        }
    }

    /// Sampling has no memory reservation for numeric lookup scratch.
    #[cfg(unix)]
    #[test]
    fn sample_prefetch_hints_partitioned_numbers_without_heap_scratch() {
        let (_dirs, num) = numeric_partitions();
        let mut vocab = crate::vocab::Vocab::empty();
        vocab.len = num.covered();
        vocab.num = Some(num);
        let ids: Vec<_> = (0..vocab.len()).step_by(37).collect();
        let hints = crate::index::io_hints();
        assert!(vocab.has_unhinted_value_pages(ids.iter().copied()));
        for _ in 0..2 {
            let (_, heap) = crate::test_alloc::record_alloc_stats(|| vocab.prefetch_values(&ids));
            assert_eq!(heap.total_alloc, 0, "{heap:?}");
            assert_eq!(vocab.has_unhinted_value_pages(ids.iter().copied()), !hints);
        }
    }

    /// Whatever the order of the ids and the partitions they fall in, a read of many gives
    /// what single reads give.
    #[cfg(unix)]
    #[test]
    fn partitioned_bulk_reads_match_single_reads() {
        let (_dirs, num) = numeric_partitions();
        let n = PROFILE_NUMBERS;
        let sorted: Vec<u64> = (0..4 * n + 50).step_by(37).collect();
        let mut mixed: Vec<u64> = sorted.iter().map(|id| id * 7919 % (4 * n + 50)).collect();
        mixed.extend([u64::MAX, 0, u64::MAX, u64::MAX - 1, n - 1, n, n]);
        for ids in [&sorted[..], &mixed, &[2 * n], &[4 * n], &[]] {
            let want: Vec<_> = ids.iter().map(|&id| num.get(id)).collect();
            assert_eq!(num.get_many(ids), want);
        }
        assert_eq!(
            num.get_many(&[0, n, 2 * n + 7, 3 * n + 8, 4 * n]),
            [
                Numeric::Integer(0),
                Numeric::Unknown,
                Numeric::Integer(7),
                Numeric::Integer(8),
                Numeric::NotNumeric,
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn profile_observes_single_numeric_reads() {
        if numeric_profile_child("profile_observes_single_numeric_reads") {
            return;
        }
        let (_dir, num) = numeric_profile_fixture();
        let id = 16001;
        let mode = std::env::var("SPARKLES_NUMERIC_PROFILE_MODE").unwrap_or_else(|_| "off".into());
        if mode == "pre-hint" {
            assert_eq!(
                num.get_many(&[id, id + 1]),
                [Numeric::Integer(id as i64), Numeric::Integer(id as i64 + 1)]
            );
        }
        let bits: Vec<_> = num.hinted.iter().map(|n| n.load(Relaxed)).collect();
        let profile = crate::ioacct::Profile::start();
        assert_eq!(num.get(id), Numeric::Integer(id as i64));
        let report = profile.report();
        assert_eq!(report.numeric_pages_requested, 0, "touching is not advice");
        assert_eq!(
            num.hinted
                .iter()
                .map(|n| n.load(Relaxed))
                .collect::<Vec<_>>(),
            bits
        );
        assert_numeric_pages(
            &num,
            &report,
            &numeric_expected_page(numeric_value_offset(id), 8),
        );
    }

    #[cfg(unix)]
    #[test]
    fn profile_observes_bulk_numeric_reads() {
        if numeric_profile_child("profile_observes_bulk_numeric_reads") {
            return;
        }
        let (_dir, num) = numeric_profile_fixture();
        let ids = [16001, 16002, 16001];
        let expected = [
            Numeric::Integer(16001),
            Numeric::Integer(16002),
            Numeric::Integer(16001),
        ];
        let mode = std::env::var("SPARKLES_NUMERIC_PROFILE_MODE").unwrap_or_else(|_| "off".into());
        if mode == "pre-hint" {
            assert_eq!(num.get_many(&ids), expected);
        }
        let bits: Vec<_> = num.hinted.iter().map(|n| n.load(Relaxed)).collect();
        let profile = crate::ioacct::Profile::start();
        assert_eq!(num.get_many(&ids), expected);
        let report = profile.report();
        if mode != "on" {
            assert_eq!(report.numeric_pages_requested, 0);
            assert_eq!(
                num.hinted
                    .iter()
                    .map(|n| n.load(Relaxed))
                    .collect::<Vec<_>>(),
                bits
            );
        } else {
            assert_eq!(report.numeric_pages_requested, 1);
        }
        let pages: std::collections::BTreeSet<_> = ids
            .iter()
            .flat_map(|&id| numeric_expected_page(numeric_value_offset(id), 8))
            .collect();
        assert_numeric_pages(&num, &report, &pages);
    }

    #[cfg(unix)]
    #[test]
    fn profile_observes_mapped_kind_words() {
        if numeric_profile_child("profile_observes_mapped_kind_words") {
            return;
        }
        let (_dir, mut num) = numeric_profile_fixture();
        num.head = None;
        let profile = crate::ioacct::Profile::start();
        assert_eq!(num.kind_word(1000), 0x8888_8888_8888_8888);
        assert_numeric_pages(
            &num,
            &profile.report(),
            &numeric_expected_page(48 + 1000 * 8, 8),
        );
    }

    #[cfg(unix)]
    #[test]
    fn profile_observes_mapped_rank_words() {
        if numeric_profile_child("profile_observes_mapped_rank_words") {
            return;
        }
        let (_dir, mut num) = numeric_profile_fixture();
        num.head = None;
        let profile = crate::ioacct::Profile::start();
        assert_eq!(num.rank_at(125), 16000);
        assert_numeric_pages(
            &num,
            &profile.report(),
            &numeric_expected_page(48 + PROFILE_NUMBERS.div_ceil(16) as usize * 8 + 125 * 4, 4),
        );
    }

    #[cfg(unix)]
    #[test]
    fn profile_numeric_boundaries_cover_resident_and_mapped_heads() {
        if numeric_profile_child("profile_numeric_boundaries_cover_resident_and_mapped_heads") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut writer = NumWriter::create(dir.path()).unwrap();
        for i in 0..PROFILE_NUMBERS {
            writer
                .push_kind(
                    match i {
                        16001 => UNKNOWN,
                        16002 => NOT_NUMERIC,
                        _ => INTEGER,
                    },
                    i,
                )
                .unwrap();
        }
        for _ in 0..GAP + 1 {
            writer.push_kind(NOT_NUMERIC, 0).unwrap();
        }
        let tail = PROFILE_NUMBERS + GAP + 1;
        writer.push_kind(INTEGER, 777).unwrap();
        assert_eq!(
            writer.finish(dir.path(), tail + 1).unwrap(),
            PROFILE_NUMBERS - 1
        );
        let expected_value = |id| match id {
            16001 => Numeric::Unknown,
            16002 => Numeric::NotNumeric,
            i if i < PROFILE_NUMBERS => Numeric::Integer(i as i64),
            i if i == tail => Numeric::Integer(777),
            _ => Numeric::NotNumeric,
        };
        // Derive load ranges from the fixture's documented two segments and SPKVNUM4
        // layout, without calling locate(), kind_word(), rank_at() or layout().
        let expected_pages = |ids: &[u64], mapped: bool| {
            let positions = PROFILE_NUMBERS + 1;
            let rank = 48 + positions.div_ceil(16) as usize * 8;
            let values = rank + (positions.div_ceil(128) as usize * 4).next_multiple_of(8);
            let mut pages = std::collections::BTreeSet::new();
            for &id in ids {
                let pos = if id < PROFILE_NUMBERS {
                    id
                } else if id == tail {
                    PROFILE_NUMBERS
                } else {
                    continue;
                };
                if mapped {
                    pages.extend(numeric_expected_page(48 + (pos / 16) as usize * 8, 8));
                }
                if matches!(id, 16001 | 16002) {
                    continue;
                }
                if mapped {
                    pages.extend(numeric_expected_page(rank + (pos / 128) as usize * 4, 4));
                    let first_word = (pos / 128) * 8;
                    for word in first_word..pos / 16 {
                        pages.extend(numeric_expected_page(48 + word as usize * 8, 8));
                    }
                }
                let value = pos - u64::from(pos > 16001) - u64::from(pos > 16002);
                pages.extend(numeric_expected_page(values + value as usize * 8, 8));
            }
            pages
        };
        let cases: &[&[u64]] = &[
            &[],
            &[43],
            &[43, 43],
            &[PROFILE_NUMBERS - 1],
            &[tail],
            &[16001],
            &[16002],
            &[PROFILE_NUMBERS + 7],
            &[u64::MAX],
            &[16001, 16002, PROFILE_NUMBERS + 7, u64::MAX],
            &[43, PROFILE_NUMBERS - 1, tail, 43],
        ];
        for mapped in [false, true] {
            for &ids in cases {
                for bulk in [false, true] {
                    let mut num = NumColumn::open(dir.path(), tail + 1, tail + 1).unwrap();
                    assert_eq!(num.segments(), 2);
                    if mapped {
                        num.head = None;
                    }
                    let profile = crate::ioacct::Profile::start();
                    let actual = if bulk {
                        num.get_many(ids)
                    } else {
                        ids.iter().map(|&id| num.get(id)).collect()
                    };
                    assert_eq!(
                        actual,
                        ids.iter().map(|&id| expected_value(id)).collect::<Vec<_>>()
                    );
                    let report = profile.report();
                    assert_eq!(report.numeric_pages_requested, 0);
                    assert_eq!(report.pages_truncated, Some(false));
                    assert_numeric_pages(&num, &report, &expected_pages(ids, mapped));
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cold_numeric_value_is_observed_before_load() {
        if numeric_profile_child("cold_numeric_value_is_observed_before_load") {
            return;
        }
        let (dir, num) = numeric_profile_fixture();
        let Bytes::Map(map) = &num.bytes else {
            panic!("owned mapped fixture")
        };
        let ps = rustix::param::page_size();
        let id = 16001;
        let at = numeric_value_offset(id) / ps * ps;
        assert!(at >= ps && at + ps < map.len());
        let file = File::open(dir.path().join(FILE)).unwrap();
        file.sync_all().unwrap();
        map.advise(memmap2::Advice::Random).unwrap();
        // SAFETY: the read-only mapping shares its pages with the page cache, and the file
        // is never written again, so a dropped page reads back with the same bytes.
        unsafe { map.unchecked_advise(memmap2::UncheckedAdvice::DontNeed) }.unwrap();
        rustix::fs::fadvise(&file, 0, None, rustix::fs::Advice::DontNeed).unwrap();
        let resident = || {
            let mut state = 0u8;
            let page = map[at..].as_ptr().cast_mut().cast();
            // SAFETY: page is a page-aligned address in this live owned mapping, with a
            // whole page after it. state supplies the one output byte for that page.
            let rc = unsafe { libc::mincore(page, ps, &mut state) };
            assert_eq!(rc, 0);
            state & 1
        };
        let before = resident();
        eprintln!("independent numeric value page={at}, resident before={before}");
        if before != 0 {
            // some file systems keep the page after fadvise: the case proves nothing
            eprintln!("skipped: the owned numeric page was not evicted");
            return;
        }
        let profile = crate::ioacct::Profile::start();
        assert_eq!(num.get(id), Numeric::Integer(id as i64));
        let after = resident();
        let report = profile.report();
        eprintln!("independent numeric resident after={after}; {report:?}");
        assert_eq!(after, 1);
        assert_numeric_pages(
            &num,
            &report,
            &numeric_expected_page(numeric_value_offset(id), 8),
        );
        let page = &report.pages.as_ref().unwrap()["vocab.num"];
        assert_eq!(
            (page.resident_before, page.resident_after, page.brought_in),
            (0, 1, 1)
        );
    }

    #[cfg(unix)]
    #[test]
    fn numeric_filter_bind_profiles_reads_and_preserves_literal_identity() {
        if numeric_profile_child(
            "numeric_filter_bind_profiles_reads_and_preserves_literal_identity",
        ) {
            return;
        }
        use crate::sparql::{Optimizations, QueryOptions, query};
        let store = crate::store::Store::in_memory(Default::default());
        store.load_base(&[crate::io::Source::from_bytes(
            b"<urn:a> <urn:p> \"0042\"^^<http://www.w3.org/2001/XMLSchema#int> .\n<urn:b> <urn:p> \"0007\"^^<http://www.w3.org/2001/XMLSchema#int> .\n".to_vec(), oxrdfio::RdfFormat::NTriples, None)]).unwrap();
        let options = QueryOptions {
            no_cache: true,
            optimizations: Some(Optimizations::NONE),
            ..Default::default()
        };
        let profile = crate::ioacct::Profile::start();
        let result = query(
            store.snapshot(),
            "SELECT ?n ?twice WHERE { ?s <urn:p> ?n FILTER(?n > 40) BIND(?n + ?n AS ?twice) }",
            &options,
        )
        .unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(
            result.test_application_rows()[0][0],
            Some(Literal::new_typed_literal("0042", oxrdf::vocab::xsd::INT).into())
        );
        assert!(
            matches!(result.test_context().value(result.test_table().cols[1][0]), Some(Value::Integer(n)) if i64::from(n) == 84)
        );
        let id = result.test_table().cols[0][0];
        assert_eq!(id.tag(), crate::id::Tag::Vocab);
        // A base numeric id takes the actual Ctx::column_value fast path, not key fallback.
        assert!(
            matches!(result.test_context().value(id), Some(Value::Integer(n)) if i64::from(n) == 42)
        );
        let report = profile.report();
        assert!(report.pages.as_ref().unwrap()["vocab.num"].touched > 0);
        assert_eq!(report.numeric_pages_requested, 0);
        assert_eq!(report.pages_truncated, Some(false));
    }

    /// Equal values of equal types, NaN and the sign of zero included.
    fn same(a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Integer(x), Value::Integer(y)) => x == y,
            (Value::BigInteger(x), Value::BigInteger(y)) => x == y,
            (Value::Decimal(x), Value::Decimal(y)) => x == y,
            (Value::BigDecimal(x), Value::BigDecimal(y)) => x == y,
            (Value::Float(x), Value::Float(y)) => {
                f32::from(*x).to_bits() == f32::from(*y).to_bits()
            }
            (Value::Double(x), Value::Double(y)) => {
                f64::from(*x).to_bits() == f64::from(*y).to_bits()
            }
            _ => false,
        }
    }

    const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

    /// Literals at the edges: special floats, signed zeros, huge decimals, integers
    /// past 2^53 and past i64, ill-typed numbers, strings that look like numbers, and
    /// other datatypes.
    pub(crate) fn edge_literals() -> Vec<Term> {
        let typed = |lex: &str, dt: &str| -> Term {
            Literal::new_typed_literal(lex, NamedNode::new_unchecked(format!("{XSD}{dt}"))).into()
        };
        let mut v = Vec::new();
        for dt in ["float", "double"] {
            for lex in [
                "NaN",
                "nan",
                "INF",
                "-INF",
                "+INF",
                "inf",
                "infinity",
                "-0",
                "-0.0",
                "0",
                "+0",
                "1e400",
                "-1e400",
                "1e-400",
                "3.4028235e38",
                "3.5e38",
                "1.17549435e-38",
                "48.8566",
                "48.85660",
                "2.3522",
                "0048.8566",
                "4.88566E1",
                ".5",
                "5.",
                "1e",
                "",
                " 48",
                "48 ",
                "abc",
                "0x10",
                "1_000",
            ] {
                v.push(typed(lex, dt));
            }
        }
        for lex in [
            "0",
            "-0",
            "+0",
            "007",
            "9007199254740993",
            "+9007199254740993",
            "-9007199254740993",
            "9223372036854775807",
            "-9223372036854775808",
            "9223372036854775808",
            "99999999999999999999",
            "1.0",
            "1e3",
            "abc",
            "",
            " 1",
        ] {
            for dt in [
                "integer",
                "int",
                "long",
                "short",
                "byte",
                "nonNegativeInteger",
                "positiveInteger",
                "negativeInteger",
                "nonPositiveInteger",
                "unsignedLong",
                "unsignedInt",
                "unsignedShort",
                "unsignedByte",
            ] {
                v.push(typed(lex, dt));
            }
        }
        for lex in [
            "0.0",
            "-0.0",
            "1.50",
            "+1.5",
            "-.5",
            "5.",
            "48.856600",
            "0.000000000000000001",
            "0.0000000000000000001",
            "123456789012345678.5",
            "288230376151711743",
            "288230376151711744",
            "-288230376151711744",
            "-288230376151711745",
            "28823037615171174.3",
            "79228162514264337593543950335",
            "1e3",
            "abc",
            "NaN",
            "INF",
        ] {
            v.push(typed(lex, "decimal"));
        }
        for (lex, dt) in [
            ("1", "boolean"),
            ("true", "boolean"),
            ("2024-01-01", "date"),
            ("2024-01-01T00:00:00Z", "dateTime"),
            ("12", "string"),
            ("PT1H", "duration"),
            ("12", "gYear"),
        ] {
            v.push(typed(lex, dt));
        }
        v.push(Literal::new_simple_literal("48.5").into());
        v.push(Literal::new_language_tagged_literal_unchecked("48.5", "en").into());
        v.push(
            Literal::new_typed_literal("48.5", NamedNode::new_unchecked("http://ex.org/dt")).into(),
        );
        v.push(NamedNode::new_unchecked("http://ex.org/48").into());
        v
    }

    #[test]
    fn decimals_pack_exactly() {
        for lex in [
            "0",
            "-0.5",
            "48.8566",
            "0.000000000000000001",
            "-0.000000000000000001",
            "288230376151711743",
            "-288230376151711744",
            "2882303761.51711743",
        ] {
            let d: oxsdatatypes::Decimal = lex.parse().unwrap();
            assert_eq!(unpack_decimal(pack_decimal(d).unwrap()), d, "{lex}");
        }
        for lex in ["288230376151711744", "-288230376151711745"] {
            let d: oxsdatatypes::Decimal = lex.parse().unwrap();
            assert!(pack_decimal(d).is_none(), "{lex}");
        }
    }

    /// The column gives the value of every literal that decoding its key gives, and
    /// says "not a number" exactly when decoding gives no number.
    #[test]
    fn the_column_matches_decoding() {
        let mut keys: Vec<Vec<u8>> = edge_literals()
            .iter()
            .filter(|t| inline_id(t).is_none())
            .map(term_key)
            .collect();
        // enough keys for several rank groups and a partial last word
        for i in 0..1000 {
            keys.push(term_key(
                &Literal::new_typed_literal(format!("{i}.50"), oxrdf::vocab::xsd::FLOAT).into(),
            ));
            keys.push(term_key(
                &Literal::new_simple_literal(format!("{i}")).into(),
            ));
        }
        // strings between the digits and "INF": two segments
        for i in 0..GAP + 100 {
            keys.push(term_key(
                &Literal::new_simple_literal(format!("A{i:06}")).into(),
            ));
        }
        keys.sort();
        keys.dedup();
        let dir = tempfile::tempdir().unwrap();
        let mut w = VocabWriter::create(dir.path()).unwrap();
        for k in &keys {
            w.push(k).unwrap();
        }
        w.finish().unwrap();
        assert!(dir.path().join(FILE).exists());
        let v = Vocab::open(dir.path()).unwrap();
        let num = v.numeric().expect("numeric column");
        assert_eq!(num.covered(), v.first_triple);
        assert!(num.segments() >= 2, "{}", num.segments());
        let (mut numbers, mut unknown) = (0, 0);
        for (id, k) in keys.iter().enumerate() {
            let decoded = Value::from_key(k);
            let shown = String::from_utf8_lossy(k);
            match num.get(id as u64) {
                Numeric::NotNumeric => assert!(!decoded.is_numeric(), "{shown}: {decoded:?}"),
                Numeric::Unknown => {
                    assert!(decoded.is_numeric(), "{shown}");
                    unknown += 1;
                }
                n => {
                    let value = n.value().unwrap();
                    assert!(same(&value, &decoded), "{shown}: {value:?} vs {decoded:?}");
                    numbers += 1;
                }
            }
        }
        assert_eq!(num.count(), numbers);
        assert!(unknown > 0, "a decimal too long for the column");
        assert!(numbers > 1000);
        // an IRI, and ids past the end
        assert_eq!(num.get(v.len() - 1), Numeric::NotNumeric);
        assert_eq!(num.get(v.len() + 5), Numeric::NotNumeric);
        let all: Vec<u64> = (0..v.len() + 3).collect();
        // compared as text: NaN is not equal to itself
        let show = |n: &[Numeric]| format!("{n:?}");
        assert_eq!(
            show(&num.get_many(&all)),
            show(&all.iter().map(|&i| num.get(i)).collect::<Vec<_>>())
        );
        // the kinds and the rank read through the mapping, as in a column too large to
        // keep them in memory
        let mut mapped = NumColumn::open(dir.path(), v.len(), v.first_triple).unwrap();
        assert!(mapped.head.is_some());
        mapped.head = None;
        assert_eq!(show(&mapped.get_many(&all)), show(&num.get_many(&all)));
        let mixed = [128, 127, 130, 130, u64::MAX, 131, 16, 15, 14, 0, 1];
        assert_eq!(
            show(&mapped.get_many(&mixed)),
            show(&mixed.map(|i| num.get(i)))
        );
    }

    #[test]
    fn a_column_of_another_vocabulary_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = VocabWriter::create(dir.path()).unwrap();
        for i in 0..40 {
            w.push(&term_key(
                &Literal::new_typed_literal(format!("{i:03}"), oxrdf::vocab::xsd::INTEGER).into(),
            ))
            .unwrap();
        }
        w.finish().unwrap();
        let col = std::fs::read(dir.path().join(FILE)).unwrap();
        assert!(Vocab::open(dir.path()).unwrap().numeric().is_some());
        // a vocabulary without numbers writes no column
        let other = tempfile::tempdir().unwrap();
        let mut w = VocabWriter::create(other.path()).unwrap();
        w.push(b"\"abc\xff").unwrap();
        w.push(b"<http://ex.org/a").unwrap();
        w.finish().unwrap();
        assert!(!other.path().join(FILE).exists());
        assert!(!other.path().join(format!("{FILE}.tmp")).exists());
        assert!(!other.path().join(format!("{FILE}.values.tmp")).exists());
        // the first vocabulary's column next to the second one
        std::fs::write(other.path().join(FILE), &col).unwrap();
        assert!(Vocab::open(other.path()).unwrap().numeric().is_none());
        // a truncated column
        std::fs::write(dir.path().join(FILE), &col[..col.len() - 8]).unwrap();
        assert!(Vocab::open(dir.path()).unwrap().numeric().is_none());
        // added to a vocabulary built without it
        std::fs::remove_file(dir.path().join(FILE)).unwrap();
        assert!(Vocab::open(dir.path()).unwrap().numeric().is_none());
        assert_eq!(crate::vocab::add_numeric_column(dir.path()).unwrap(), 40);
        assert_eq!(std::fs::read(dir.path().join(FILE)).unwrap(), col);
        let v = Vocab::open(dir.path()).unwrap();
        assert_eq!(v.numeric().unwrap().get(7), Numeric::Integer(7));
    }

    #[test]
    fn legacy_spkvnum2_column_is_ignored_warned_and_upgradable() {
        let dir = tempfile::tempdir().unwrap();
        let mut keys = vec![
            term_key(&Literal::new_typed_literal("1.5", oxrdf::vocab::xsd::DOUBLE).into()),
            term_key(&Literal::new_typed_literal("inf", oxrdf::vocab::xsd::DOUBLE).into()),
            term_key(&Literal::new_typed_literal("INF", oxrdf::vocab::xsd::DOUBLE).into()),
            term_key(&NamedNode::new_unchecked("http://ex.org/a").into()),
        ];
        keys.sort();
        let mut w = VocabWriter::create(dir.path()).unwrap();
        for k in &keys {
            w.push(k).unwrap();
        }
        w.finish().unwrap();
        let current = std::fs::read(dir.path().join(FILE)).unwrap();
        assert_eq!(&current[..8], b"SPKVNUM4");

        // Downgrade the magic to legacy SPKVNUM2 (as written before item 1077).
        let mut legacy = current.clone();
        legacy[..8].copy_from_slice(b"SPKVNUM2");
        std::fs::write(dir.path().join(FILE), &legacy).unwrap();

        // Opening ignores legacy SPKVNUM2 cleanly so queries decode from keys.
        assert!(Vocab::open(dir.path()).unwrap().numeric().is_none());
        // `sparkles check --full` reports a warning (error = false), not a hard error.
        let check =
            crate::vocab::verify_numeric_column(&dir.path().join("vocab"), false, true).unwrap();
        assert!(
            matches!(check, Err((false, _))),
            "expected warning for legacy SPKVNUM2, got {check:?}"
        );
        // Rebuilding upgrades vocab.num back to SPKVNUM4.
        assert!(crate::vocab::add_numeric_column(dir.path()).unwrap() > 0);
        assert_eq!(std::fs::read(dir.path().join(FILE)).unwrap(), current);
        assert!(Vocab::open(dir.path()).unwrap().numeric().is_some());
        assert!(matches!(
            crate::vocab::verify_numeric_column(&dir.path().join("vocab"), false, true),
            Some(Ok(_))
        ));
    }
}
