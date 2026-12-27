//! Direct-from-Format-6 streaming and parallel snapshot exporters.
//!
//! Serializes a [`Snapshot`] directly from its columnar `GSPO` index blocks (`Block::cols`),
//! base vocabulary (`Vocab`), and delta vocabulary (`DeltaVocab`) without constructing
//! per-quad owned `oxrdf::Quad` / `Term` / `String` values.
//!
//! Architecture:
//! - **Zero-alloc direct formatting:** Vocabulary keys (`<iri`, `"lex\xFF...`, `(...)`
//!   RDF 1.2 triple terms, `_<u64be>`) and inline [`Id`]s (`Bool`, `Int`, `Double`,
//!   `Decimal`, `DateTime`, `Date`, `BNode`) format directly into reusable byte buffers.
//! - **SWAR literal escaping:** Scans 8 bytes per iteration for control characters,
//!   quotes, backslashes, `DEL`, and `U+FFFE`/`U+FFFF`, copying clean spans via
//!   `extend_from_slice` with byte-for-byte parity against `oxrdf::literal::print_quoted_str`.
//! - **Two-tier caching + batch-sorted vocab decoding:** Each worker keeps a direct-mapped
//!   formatted-term cache (`HotTermCache`, ~1.25 MiB) for hot predicates/classes/objects,
//!   a `(g, s, p)` run-length prefix cache exploiting `GSPO` sort locality, and batches
//!   uncached `Tag::Vocab` misses per 4,096-row slice into one `Vocab::get_sorted_in` pass
//!   (coalescing sequential front-coded/FSST subject blocks and enabling cold read-ahead).
//! - **Bounded-memory deterministic parallel pipeline:** Formats `GSPO` blocks in parallel
//!   across worker threads using recycled output buffers, overlapping formatting with
//!   sequential writing/compression in exact deterministic `GSPO` block order.

use crate::error::Result;
use crate::id::{self, Id, KEY_SEP, PAYLOAD_MASK, Tag, TextKey};
use crate::index::{ALL_COLS, Block, Key, Perm};
use crate::store::{Chunk, MAX_PAR_DELTA_KEYS, Snapshot, tier};
use crate::task::Control;
use crate::vocab::Vocab;
use rustc_hash::FxHashMap;
use std::fmt::Write as _;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

/// Rows processed per chunk inside a block (coalesces vocab lookups while staying L2-hot).
const CHUNK_ROWS: usize = 4096;

/// Direct-mapped hot-term cache slots per worker (power of 2: 16,384 × 16 B = 256 KiB).
const HOT_SLOTS: usize = 1 << 14;
const HOT_MASK: usize = HOT_SLOTS - 1;
/// Arena cap per worker hot-term cache (1 MiB; resets cleanly when full).
const HOT_ARENA_CAP: usize = 1 << 20;
/// Maximum formatted byte length of a single cached term (longer literals stay chunk-local).
const HOT_MAX_ENTRY_BYTES: usize = 512;

/// Quads between progress reports in the single-threaded fallback path.
const PROGRESS_STRIDE: u64 = 65_536;

/// Maximum worker threads used by the parallel block formatter.
const MAX_WORKERS: usize = 16;

/// Output syntax supported by the fast snapshot exporter.
#[derive(Clone, Copy, Debug)]
pub enum DumpFormat<'a> {
    /// W3C N-Quads (all graphs; default graph omits the 4th column).
    NQuads,
    /// W3C N-Triples (3 terms per statement; ignores the graph column).
    NTriples,
    /// W3C Turtle (prefix shortening, `a`, numeric/boolean shorthands, `;`/`,` grouping).
    Turtle { prefixes: &'a [(String, String)] },
    /// W3C TriG (prefix shortening, `a`, numeric/boolean shorthands, `g { ... }` + `;`/`,`).
    TriG { prefixes: &'a [(String, String)] },
    /// Apache Jena RDF-Thrift (`application/rdf+thrift`, compact binary protocol).
    Thrift { quads: bool },
    /// Apache Jena RDF-Protobuf (`application/rdf+protobuf`, length-delimited binary).
    Protobuf { quads: bool },
}

/// Options controlling [`dump_snapshot_format`].
#[derive(Clone, Copy, Debug)]
pub struct DumpOptions<'a> {
    pub format: DumpFormat<'a>,
    /// Export only this graph (`Some(Id::DEFAULT_GRAPH)` for default graph), or `None` for all.
    pub graph: Option<Id>,
    /// Allow bounded-memory parallel block formatting across cores.
    pub parallel: bool,
}

impl<'a> DumpOptions<'a> {
    pub fn new(format: DumpFormat<'a>) -> Self {
        Self {
            format,
            graph: None,
            parallel: true,
        }
    }
}

/// Term kind packed into the upper 2 bits of a cached slice's `len_kind` field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum TermKindBits {
    Iri = 0,
    BNode = 1,
    Literal = 2,
    Triple = 3,
}

impl TermKindBits {
    #[inline]
    fn from_u8(v: u8) -> Self {
        match v & 3 {
            0 => Self::Iri,
            1 => Self::BNode,
            2 => Self::Literal,
            _ => Self::Triple,
        }
    }

    #[inline]
    fn is_subject_or_graph(self) -> bool {
        matches!(self, Self::Iri | Self::BNode)
    }
}

#[derive(Clone, Copy)]
struct SliceRef {
    off: u32,
    len_kind: u32,
}

impl SliceRef {
    const LEN_MASK: u32 = (1 << 30) - 1;

    #[inline]
    fn pack(off: usize, len: usize, kind: TermKindBits) -> Option<Self> {
        let off = u32::try_from(off).ok()?;
        let len = u32::try_from(len).ok().filter(|&l| l <= Self::LEN_MASK)?;
        Some(Self {
            off,
            len_kind: ((kind as u32) << 30) | len,
        })
    }

    #[inline]
    fn range(self) -> std::ops::Range<usize> {
        let s = self.off as usize;
        s..s + (self.len_kind & Self::LEN_MASK) as usize
    }

    #[inline]
    fn kind(self) -> TermKindBits {
        TermKindBits::from_u8((self.len_kind >> 30) as u8)
    }
}

#[derive(Clone, Copy)]
struct HotSlot {
    id: Id,
    entry: SliceRef,
}

impl Default for HotSlot {
    fn default() -> Self {
        Self {
            id: Id::UNDEF,
            entry: SliceRef {
                off: 0,
                len_kind: 0,
            },
        }
    }
}

/// Direct-mapped per-worker formatted-term cache.
struct HotTermCache {
    slots: Box<[HotSlot]>,
    arena: Vec<u8>,
}

impl HotTermCache {
    fn new() -> Self {
        Self {
            slots: vec![HotSlot::default(); HOT_SLOTS].into_boxed_slice(),
            arena: Vec::with_capacity(64 << 10),
        }
    }

    #[inline]
    fn slot_index(id: Id) -> usize {
        // Fibonacci / splitmix multiplicative mix for dense Vocab IDs & sparse Delta IDs.
        ((id.0.wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> (64 - 14)) as usize & HOT_MASK
    }

    #[inline]
    fn contains(&self, id: Id) -> bool {
        self.slots[Self::slot_index(id)].id == id
    }

    #[inline]
    fn get(&self, id: Id) -> Option<(&[u8], TermKindBits)> {
        let slot = self.slots[Self::slot_index(id)];
        if slot.id == id {
            Some((&self.arena[slot.entry.range()], slot.entry.kind()))
        } else {
            None
        }
    }

    #[inline]
    fn insert(&mut self, id: Id, bytes: &[u8], kind: TermKindBits) {
        if bytes.len() > HOT_MAX_ENTRY_BYTES {
            return;
        }
        if self.arena.len() + bytes.len() > HOT_ARENA_CAP {
            self.arena.clear();
            self.slots.fill(HotSlot::default());
        }
        let off = self.arena.len();
        self.arena.extend_from_slice(bytes);
        if let Some(entry) = SliceRef::pack(off, bytes.len(), kind) {
            self.slots[Self::slot_index(id)] = HotSlot { id, entry };
        }
    }
}

// ===========================================================================
// Low-level fast formatters & SWAR literal escaping
// ===========================================================================

const DIGIT_PAIRS: &[u8; 200] = b"\
0001020304050607080910111213141516171819\
2021222324252627282930313233343536373839\
4041424344454647484950515253545556575859\
6061626364656667686970717273747576777879\
8081828384858687888990919293949596979899";

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";
const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

const XSD_PREFIX: &str = "http://www.w3.org/2001/XMLSchema#";
const RDF_TYPE_IRI: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";

/// Format an `i64` into `out` with a 2-digit lookup table and zero allocations.
#[inline]
fn write_i64_fast(v: i64, out: &mut Vec<u8>) {
    let mut buf = [0u8; 24];
    let mut pos = buf.len();
    let neg = v < 0;
    let mut n = v.unsigned_abs();
    while n >= 100 {
        let d = ((n % 100) as usize) * 2;
        n /= 100;
        pos -= 2;
        buf[pos] = DIGIT_PAIRS[d];
        buf[pos + 1] = DIGIT_PAIRS[d + 1];
    }
    if n >= 10 {
        let d = (n as usize) * 2;
        pos -= 2;
        buf[pos] = DIGIT_PAIRS[d];
        buf[pos + 1] = DIGIT_PAIRS[d + 1];
    } else {
        pos -= 1;
        buf[pos] = b'0' + (n as u8);
    }
    if neg {
        pos -= 1;
        buf[pos] = b'-';
    }
    out.extend_from_slice(&buf[pos..]);
}

/// Format a blank-node label (`b<hex>` or `q<hex>`) into `out` without allocating.
#[inline]
fn write_bnode_label_fast(payload: u64, out: &mut Vec<u8>) {
    let (prefix, mut n) = if payload & Id::LOCAL_BNODE_BIT != 0 {
        (b'q', payload & !Id::LOCAL_BNODE_BIT)
    } else {
        (b'b', payload)
    };
    let mut buf = [0u8; 17];
    let mut pos = buf.len();
    if n == 0 {
        pos -= 1;
        buf[pos] = b'0';
    } else {
        while n != 0 {
            pos -= 1;
            buf[pos] = HEX_LOWER[(n & 0xF) as usize];
            n >>= 4;
        }
    }
    pos -= 1;
    buf[pos] = prefix;
    out.extend_from_slice(&buf[pos..]);
}

/// Format a packed `xsd:date` or `xsd:dateTime` payload directly into `out`,
/// matching [`id::unpack_date_time`] byte-for-byte.
#[inline]
fn write_packed_date_time_fast(p: u64, date_only: bool, out: &mut Vec<u8>) {
    let year = ((p >> 43) & 0x3FFF) as i64 - 8192;
    let month = ((p >> 39) & 0xF) as usize;
    let day = ((p >> 34) & 0x1F) as usize;
    let hour = ((p >> 29) & 0x1F) as usize;
    let minute = ((p >> 23) & 0x3F) as usize;
    let ms = ((p >> 7) & 0xFFFF) as usize;
    let tz = (p & 0x7F) as i64;

    let mut buf = [0u8; 40];
    let mut pos = 0usize;
    if year < 0 {
        buf[pos] = b'-';
        pos += 1;
    }
    let y = year.unsigned_abs() as usize;
    if y < 10_000 {
        let hi = (y / 100) * 2;
        let lo = (y % 100) * 2;
        buf[pos] = DIGIT_PAIRS[hi];
        buf[pos + 1] = DIGIT_PAIRS[hi + 1];
        buf[pos + 2] = DIGIT_PAIRS[lo];
        buf[pos + 3] = DIGIT_PAIRS[lo + 1];
        pos += 4;
    } else {
        out.extend_from_slice(&buf[..pos]);
        write_i64_fast(y as i64, out);
        pos = 0;
    }
    buf[pos] = b'-';
    buf[pos + 1] = DIGIT_PAIRS[month * 2];
    buf[pos + 2] = DIGIT_PAIRS[month * 2 + 1];
    buf[pos + 3] = b'-';
    buf[pos + 4] = DIGIT_PAIRS[day * 2];
    buf[pos + 5] = DIGIT_PAIRS[day * 2 + 1];
    pos += 6;

    if !date_only {
        let sec = ms / 1000;
        buf[pos] = b'T';
        buf[pos + 1] = DIGIT_PAIRS[hour * 2];
        buf[pos + 2] = DIGIT_PAIRS[hour * 2 + 1];
        buf[pos + 3] = b':';
        buf[pos + 4] = DIGIT_PAIRS[minute * 2];
        buf[pos + 5] = DIGIT_PAIRS[minute * 2 + 1];
        buf[pos + 6] = b':';
        buf[pos + 7] = DIGIT_PAIRS[sec * 2];
        buf[pos + 8] = DIGIT_PAIRS[sec * 2 + 1];
        pos += 9;

        let frac = ms % 1000;
        if frac != 0 {
            buf[pos] = b'.';
            pos += 1;
            let d0 = b'0' + (frac / 100) as u8;
            let d1 = b'0' + ((frac / 10) % 10) as u8;
            let d2 = b'0' + (frac % 10) as u8;
            buf[pos] = d0;
            pos += 1;
            if d2 != b'0' {
                buf[pos] = d1;
                buf[pos + 1] = d2;
                pos += 2;
            } else if d1 != b'0' {
                buf[pos] = d1;
                pos += 1;
            }
        }
    }

    if tz != 0 {
        let off = (tz - 64) * 15;
        if off == 0 {
            buf[pos] = b'Z';
            pos += 1;
        } else {
            let a = off.unsigned_abs() as usize;
            let h = a / 60;
            let m = a % 60;
            buf[pos] = if off < 0 { b'-' } else { b'+' };
            buf[pos + 1] = DIGIT_PAIRS[h * 2];
            buf[pos + 2] = DIGIT_PAIRS[h * 2 + 1];
            buf[pos + 3] = b':';
            buf[pos + 4] = DIGIT_PAIRS[m * 2];
            buf[pos + 5] = DIGIT_PAIRS[m * 2 + 1];
            pos += 6;
        }
    }

    out.extend_from_slice(&buf[..pos]);
}

/// Stack buffer implementing `std::fmt::Write` for inline `Decimal` and `Double`.
struct StackStr<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackStr<N> {
    #[inline]
    fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
        }
    }
    #[inline]
    fn as_str(&self) -> &str {
        // SAFETY: only `&str` bytes are written via `std::fmt::Write`.
        std::str::from_utf8(&self.buf[..self.len]).expect("valid UTF-8")
    }
}

impl<const N: usize> std::fmt::Write for StackStr<N> {
    #[inline]
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let b = s.as_bytes();
        if self.len + b.len() > N {
            return Err(std::fmt::Error);
        }
        self.buf[self.len..self.len + b.len()].copy_from_slice(b);
        self.len += b.len();
        Ok(())
    }
}

#[inline]
fn has_zero_byte(v: u64) -> bool {
    (v.wrapping_sub(0x0101_0101_0101_0101) & !v & 0x8080_8080_8080_8080) != 0
}

#[inline]
fn word_needs_escape(w: u64) -> bool {
    // True iff any lane is < 0x20, == '"', == '\\', == 0x7F, or == 0xEF (lead of U+FFFE/U+FFFF).
    let has_ctrl = (w.wrapping_sub(0x2020_2020_2020_2020) & !w & 0x8080_8080_8080_8080) != 0;
    has_ctrl
        || has_zero_byte(w ^ 0x2222_2222_2222_2222)
        || has_zero_byte(w ^ 0x5C5C_5C5C_5C5C_5C5C)
        || has_zero_byte(w ^ 0x7F7F_7F7F_7F7F_7F7F)
        || has_zero_byte(w ^ 0xEFEF_EFEF_EFEF_EFEF)
}

#[inline]
fn byte_needs_escape(b: u8) -> bool {
    b < 0x20 || b == b'"' || b == b'\\' || b == 0x7F || b == 0xEF
}

/// Write a double-quoted N-Triples / N-Quads / Turtle / TriG string literal into `out`
/// using 8-byte SWAR scanning. Output is byte-for-byte identical to
/// `oxrdf::literal::print_quoted_str`.
#[inline]
pub(crate) fn write_quoted_str_swar(s: &str, out: &mut Vec<u8>) {
    let bytes = s.as_bytes();
    out.reserve(bytes.len() + 2);
    out.push(b'"');
    let len = bytes.len();
    let mut i = 0usize;
    let mut start = 0usize;

    while i < len {
        // Fast SWAR skip 8 bytes at a time while no escapable byte is present.
        while i + 8 <= len {
            let word = u64::from_ne_bytes(bytes[i..i + 8].try_into().unwrap());
            if word_needs_escape(word) {
                break;
            }
            i += 8;
        }
        // Advance to the exact triggering byte (or end).
        while i < len && !byte_needs_escape(bytes[i]) {
            i += 1;
        }
        if i >= len {
            break;
        }
        let b = bytes[i];
        if b == 0xEF {
            // Only U+FFFE (EF BF BE) and U+FFFF (EF BF BF) are escaped by oxrdf.
            if i + 2 < len && bytes[i + 1] == 0xBF && (bytes[i + 2] == 0xBE || bytes[i + 2] == 0xBF)
            {
                if start < i {
                    out.extend_from_slice(&bytes[start..i]);
                }
                if bytes[i + 2] == 0xBE {
                    out.extend_from_slice(b"\\uFFFE");
                } else {
                    out.extend_from_slice(b"\\uFFFF");
                }
                i += 3;
                start = i;
            } else {
                // Other 3-byte UTF-8 sequence starting with 0xEF: keep verbatim.
                i += 1;
            }
            continue;
        }
        if start < i {
            out.extend_from_slice(&bytes[start..i]);
        }
        match b {
            0x08 => out.extend_from_slice(b"\\b"),
            b'\t' => out.extend_from_slice(b"\\t"),
            b'\n' => out.extend_from_slice(b"\\n"),
            0x0C => out.extend_from_slice(b"\\f"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            _ => {
                // 0x00..=0x1F (remaining controls) or 0x7F -> \u00XX
                out.extend_from_slice(&[
                    b'\\',
                    b'u',
                    b'0',
                    b'0',
                    HEX_UPPER[(b >> 4) as usize],
                    HEX_UPPER[(b & 0xF) as usize],
                ]);
            }
        }
        i += 1;
        start = i;
    }

    if start < len {
        out.extend_from_slice(&bytes[start..len]);
    }
    out.push(b'"');
}

// ===========================================================================
// Turtle / TriG prefix shortening & shorthand rules (matching oxttl)
// ===========================================================================

struct PrefixTable {
    /// Sorted by descending namespace length, then ascending prefix name.
    entries: Vec<(String, String)>,
    /// Pre-formatted `xsd:` datatype suffixes for inline Date/DateTime/Decimal/Double.
    xsd_decimal: Vec<u8>,
    xsd_double: Vec<u8>,
    xsd_date_time: Vec<u8>,
    xsd_date: Vec<u8>,
}

impl PrefixTable {
    fn new(raw: &[(String, String)]) -> Self {
        let mut by_name: std::collections::BTreeMap<&str, &str> = std::collections::BTreeMap::new();
        for (name, ns) in raw {
            if oxiri::Iri::parse(ns.as_str()).is_ok() {
                by_name.insert(name.as_str(), ns.as_str());
            }
        }
        let mut entries: Vec<(String, String)> = by_name
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        entries.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));

        let mut table = Self {
            entries,
            xsd_decimal: Vec::new(),
            xsd_double: Vec::new(),
            xsd_date_time: Vec::new(),
            xsd_date: Vec::new(),
        };
        table.xsd_decimal = table.format_iri_owned("http://www.w3.org/2001/XMLSchema#decimal");
        table.xsd_double = table.format_iri_owned("http://www.w3.org/2001/XMLSchema#double");
        table.xsd_date_time = table.format_iri_owned("http://www.w3.org/2001/XMLSchema#dateTime");
        table.xsd_date = table.format_iri_owned("http://www.w3.org/2001/XMLSchema#date");
        table
    }

    fn format_iri_owned(&self, iri: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(iri.len() + 2);
        self.write_iri(iri, &mut out);
        out
    }

    fn write_prelude(&self, out: &mut Vec<u8>) {
        for (name, ns) in &self.entries {
            out.extend_from_slice(b"@prefix ");
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(b": <");
            out.extend_from_slice(ns.as_bytes());
            out.extend_from_slice(b"> .\n");
        }
    }

    #[inline]
    fn write_iri(&self, iri: &str, out: &mut Vec<u8>) {
        for (name, ns) in &self.entries {
            if let Some(local) = iri.strip_prefix(ns.as_str()) {
                if local.is_empty() {
                    out.extend_from_slice(name.as_bytes());
                    out.push(b':');
                    return;
                }
                let mark = out.len();
                out.extend_from_slice(name.as_bytes());
                out.push(b':');
                if write_escaped_pn_local(local, out) {
                    return;
                }
                out.truncate(mark);
            }
        }
        out.push(b'<');
        out.extend_from_slice(iri.as_bytes());
        out.push(b'>');
    }
}

#[inline]
fn is_pn_chars_base(c: char) -> bool {
    c.is_ascii_alphabetic()
        || matches!(
            c,
            '\u{00C0}'..='\u{00D6}'
                | '\u{00D8}'..='\u{00F6}'
                | '\u{00F8}'..='\u{02FF}'
                | '\u{0370}'..='\u{037D}'
                | '\u{037F}'..='\u{1FFF}'
                | '\u{200C}'..='\u{200D}'
                | '\u{2070}'..='\u{218F}'
                | '\u{2C00}'..='\u{2FEF}'
                | '\u{3001}'..='\u{D7FF}'
                | '\u{F900}'..='\u{FDCF}'
                | '\u{FDF0}'..='\u{FFFD}'
                | '\u{10000}'..='\u{EFFFF}'
        )
}

#[inline]
fn is_pn_chars_u(c: char) -> bool {
    c == '_' || is_pn_chars_base(c)
}

#[inline]
fn is_pn_chars(c: char) -> bool {
    is_pn_chars_u(c)
        || c.is_ascii_digit()
        || matches!(c, '-' | '\u{00B7}' | '\u{0300}'..='\u{036F}' | '\u{203F}'..='\u{2040}')
}

#[inline]
fn is_pn_local_esc(c: char) -> bool {
    matches!(
        c,
        '_' | '~'
            | '.'
            | '-'
            | '!'
            | '$'
            | '&'
            | '\''
            | '('
            | ')'
            | '*'
            | '+'
            | ','
            | ';'
            | '='
            | '/'
            | '?'
            | '#'
            | '@'
            | '%'
    )
}

/// Append a Turtle `PN_LOCAL` escaped local name to `out`. Returns `false` if `local`
/// contains characters that cannot be represented in a prefixed name.
#[inline]
fn write_escaped_pn_local(local: &str, out: &mut Vec<u8>) -> bool {
    let bytes = local.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    // Fast ASCII path: most DBpedia/RDF local names are pure `[A-Za-z0-9_:-]+`.
    if bytes
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b':' || b == b'-')
        && bytes[0] != b'-'
    {
        out.extend_from_slice(bytes);
        return true;
    }
    let mut chars = local.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if is_pn_chars_u(first) || first == ':' || first.is_ascii_digit() {
        let mut tmp = [0u8; 4];
        out.extend_from_slice(first.encode_utf8(&mut tmp).as_bytes());
    } else if is_pn_local_esc(first) {
        out.push(b'\\');
        out.push(first as u8);
    } else {
        return false;
    }
    while let Some(c) = chars.next() {
        if is_pn_chars(c) || c == ':' || (c == '.' && !chars.as_str().is_empty()) {
            let mut tmp = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut tmp).as_bytes());
        } else if is_pn_local_esc(c) {
            out.push(b'\\');
            out.push(c as u8);
        } else {
            return false;
        }
    }
    true
}

#[inline]
fn is_turtle_boolean(value: &str) -> bool {
    matches!(value, "true" | "false")
}

#[inline]
fn is_turtle_integer(value: &str) -> bool {
    let mut b = value.as_bytes();
    if let Some(rest) = b.strip_prefix(b"+").or_else(|| b.strip_prefix(b"-")) {
        b = rest;
    }
    !b.is_empty() && b.iter().all(u8::is_ascii_digit)
}

#[inline]
fn is_turtle_decimal(value: &str) -> bool {
    let mut b = value.as_bytes();
    if let Some(rest) = b.strip_prefix(b"+").or_else(|| b.strip_prefix(b"-")) {
        b = rest;
    }
    while b.first().is_some_and(u8::is_ascii_digit) {
        b = &b[1..];
    }
    let Some(rest) = b.strip_prefix(b".") else {
        return false;
    };
    !rest.is_empty() && rest.iter().all(u8::is_ascii_digit)
}

#[inline]
fn is_turtle_double(value: &str) -> bool {
    let mut b = value.as_bytes();
    if let Some(rest) = b.strip_prefix(b"+").or_else(|| b.strip_prefix(b"-")) {
        b = rest;
    }
    let mut before = false;
    while b.first().is_some_and(u8::is_ascii_digit) {
        b = &b[1..];
        before = true;
    }
    let mut after = false;
    if let Some(rest) = b.strip_prefix(b".") {
        b = rest;
        while b.first().is_some_and(u8::is_ascii_digit) {
            b = &b[1..];
            after = true;
        }
    }
    let Some(mut rest) = b.strip_prefix(b"e").or_else(|| b.strip_prefix(b"E")) else {
        return false;
    };
    if let Some(r) = rest.strip_prefix(b"+").or_else(|| rest.strip_prefix(b"-")) {
        rest = r;
    }
    (before || after) && !rest.is_empty() && rest.iter().all(u8::is_ascii_digit)
}

// ===========================================================================
// Thrift & Protobuf direct term wire encoders
// ===========================================================================

#[inline]
fn write_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

#[inline]
fn varint_len(v: u64) -> usize {
    (((64 - v.leading_zeros()).max(1) + 6) / 7) as usize
}

/// Encode a Thrift compact-protocol `RDF_Term` struct (including its trailing `0x00`).
#[inline]
fn thrift_write_iri(iri: &[u8], out: &mut Vec<u8>) {
    // field(1, STRUCT)=0x1C, field(1, BINARY)=0x18, varint(len), bytes, end, end
    out.extend_from_slice(&[0x1C, 0x18]);
    write_varint(out, iri.len() as u64);
    out.extend_from_slice(iri);
    out.extend_from_slice(&[0x00, 0x00]);
}

#[inline]
fn thrift_write_bnode_bytes(label: &[u8], out: &mut Vec<u8>) {
    // field(2, STRUCT)=0x2C, field(1, BINARY)=0x18, varint(len), bytes, end, end
    out.extend_from_slice(&[0x2C, 0x18]);
    write_varint(out, label.len() as u64);
    out.extend_from_slice(label);
    out.extend_from_slice(&[0x00, 0x00]);
}

#[inline]
fn thrift_write_simple_lit(lex: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(&[0x3C, 0x18]);
    write_varint(out, lex.len() as u64);
    out.extend_from_slice(lex);
    out.extend_from_slice(&[0x00, 0x00]);
}

#[inline]
fn thrift_write_lang_lit(lex: &[u8], tag: &str, out: &mut Vec<u8>) {
    out.extend_from_slice(&[0x3C, 0x18]);
    write_varint(out, lex.len() as u64);
    out.extend_from_slice(lex);
    match tag.rsplit_once("--") {
        Some((lang, dir @ ("ltr" | "rtl"))) => {
            // field 2 (delta 1): BINARY = 0x18
            out.push(0x18);
            write_varint(out, lang.len() as u64);
            out.extend_from_slice(lang.as_bytes());
            // field 5 (delta 3): BINARY = 0x38
            out.push(0x38);
            write_varint(out, dir.len() as u64);
            out.extend_from_slice(dir.as_bytes());
        }
        _ => {
            out.push(0x18);
            write_varint(out, tag.len() as u64);
            out.extend_from_slice(tag.as_bytes());
        }
    }
    out.extend_from_slice(&[0x00, 0x00]);
}

#[inline]
fn thrift_write_typed_lit(lex: &[u8], dt: &[u8], out: &mut Vec<u8>) {
    if dt == b"http://www.w3.org/2001/XMLSchema#string" {
        return thrift_write_simple_lit(lex, out);
    }
    out.extend_from_slice(&[0x3C, 0x18]);
    write_varint(out, lex.len() as u64);
    out.extend_from_slice(lex);
    // field 3 (delta 2 from field 1): BINARY = 0x28
    out.push(0x28);
    write_varint(out, dt.len() as u64);
    out.extend_from_slice(dt);
    out.extend_from_slice(&[0x00, 0x00]);
}

/// Encode Protobuf `RDF_Term` inner bytes (without outer field tag/length).
#[inline]
fn pb_bytes_len(field: u64, len: usize) -> usize {
    varint_len((field << 3) | 2) + varint_len(len as u64) + len
}

#[inline]
fn pb_msg_len(field: u64, inner: usize) -> usize {
    varint_len((field << 3) | 2) + varint_len(inner as u64) + inner
}

#[inline]
fn pb_write_bytes(out: &mut Vec<u8>, field: u64, data: &[u8]) {
    write_varint(out, (field << 3) | 2);
    write_varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

#[inline]
fn pb_write_msg_header(out: &mut Vec<u8>, field: u64, inner_len: usize) {
    write_varint(out, (field << 3) | 2);
    write_varint(out, inner_len as u64);
}

#[inline]
fn pb_write_iri_inner(iri: &[u8], out: &mut Vec<u8>) {
    pb_write_msg_header(out, 1, pb_bytes_len(1, iri.len()));
    pb_write_bytes(out, 1, iri);
}

#[inline]
fn pb_write_bnode_inner(label: &[u8], out: &mut Vec<u8>) {
    pb_write_msg_header(out, 2, pb_bytes_len(1, label.len()));
    pb_write_bytes(out, 1, label);
}

#[inline]
fn pb_write_simple_lit_inner(lex: &[u8], out: &mut Vec<u8>) {
    let inner = pb_bytes_len(1, lex.len()) + 2;
    pb_write_msg_header(out, 3, inner);
    pb_write_bytes(out, 1, lex);
    out.extend_from_slice(&[9 << 3, 1]);
}

#[inline]
fn pb_write_lang_lit_inner(lex: &[u8], tag: &str, out: &mut Vec<u8>) {
    match tag.rsplit_once("--") {
        Some((_, "ltr" | "rtl")) => {
            let inner = pb_bytes_len(1, lex.len()) + pb_bytes_len(5, tag.len());
            pb_write_msg_header(out, 3, inner);
            pb_write_bytes(out, 1, lex);
            pb_write_bytes(out, 5, tag.as_bytes());
        }
        _ => {
            let inner = pb_bytes_len(1, lex.len()) + pb_bytes_len(2, tag.len());
            pb_write_msg_header(out, 3, inner);
            pb_write_bytes(out, 1, lex);
            pb_write_bytes(out, 2, tag.as_bytes());
        }
    }
}

#[inline]
fn pb_write_typed_lit_inner(lex: &[u8], dt: &[u8], out: &mut Vec<u8>) {
    if dt == b"http://www.w3.org/2001/XMLSchema#string" {
        return pb_write_simple_lit_inner(lex, out);
    }
    let inner = pb_bytes_len(1, lex.len()) + pb_bytes_len(3, dt.len());
    pb_write_msg_header(out, 3, inner);
    pb_write_bytes(out, 1, lex);
    pb_write_bytes(out, 3, dt);
}

// ===========================================================================
// Format-dispatched term encoding (raw vocab key & inline Id -> wire bytes)
// ===========================================================================

enum FormatMode {
    NQuads,
    NTriples,
    Turtle(PrefixTable),
    TriG(PrefixTable),
    Thrift { quads: bool },
    Protobuf { quads: bool },
}

impl FormatMode {
    fn from_format(fmt: DumpFormat<'_>) -> Self {
        match fmt {
            DumpFormat::NQuads => Self::NQuads,
            DumpFormat::NTriples => Self::NTriples,
            DumpFormat::Turtle { prefixes } => Self::Turtle(PrefixTable::new(prefixes)),
            DumpFormat::TriG { prefixes } => Self::TriG(PrefixTable::new(prefixes)),
            DumpFormat::Thrift { quads } => Self::Thrift { quads },
            DumpFormat::Protobuf { quads } => Self::Protobuf { quads },
        }
    }

    #[inline]
    fn uses_graph(&self) -> bool {
        matches!(
            self,
            Self::NQuads
                | Self::TriG(_)
                | Self::Thrift { quads: true }
                | Self::Protobuf { quads: true }
        )
    }

    #[inline]
    fn is_terse(&self) -> bool {
        matches!(self, Self::Turtle(_) | Self::TriG(_))
    }

    #[inline]
    fn prefixes(&self) -> Option<&PrefixTable> {
        match self {
            Self::Turtle(p) | Self::TriG(p) => Some(p),
            _ => None,
        }
    }

    fn write_prelude(&self, out: &mut Vec<u8>) {
        if let Some(p) = self.prefixes() {
            p.write_prelude(out);
        }
    }

    /// Format a vocabulary key (`Vocab` or `DeltaVocab`) directly into `out`, returning
    /// its [`TermKindBits`].
    #[inline]
    fn format_key(&self, key: &[u8], out: &mut Vec<u8>) -> TermKindBits {
        match TextKey::parse(key) {
            Some(TextKey::Iri(iri)) => {
                match self {
                    Self::NQuads | Self::NTriples => {
                        out.push(b'<');
                        out.extend_from_slice(iri.as_bytes());
                        out.push(b'>');
                    }
                    Self::Turtle(p) | Self::TriG(p) => p.write_iri(iri, out),
                    Self::Thrift { .. } => thrift_write_iri(iri.as_bytes(), out),
                    Self::Protobuf { .. } => pb_write_iri_inner(iri.as_bytes(), out),
                }
                TermKindBits::Iri
            }
            Some(TextKey::Simple(lex)) => {
                match self {
                    Self::NQuads | Self::NTriples | Self::Turtle(_) | Self::TriG(_) => {
                        write_quoted_str_swar(lex, out);
                    }
                    Self::Thrift { .. } => thrift_write_simple_lit(lex.as_bytes(), out),
                    Self::Protobuf { .. } => pb_write_simple_lit_inner(lex.as_bytes(), out),
                }
                TermKindBits::Literal
            }
            Some(TextKey::Lang(lex, tag)) => {
                match self {
                    Self::NQuads | Self::NTriples | Self::Turtle(_) | Self::TriG(_) => {
                        write_quoted_str_swar(lex, out);
                        out.push(b'@');
                        out.extend_from_slice(tag.as_bytes());
                    }
                    Self::Thrift { .. } => thrift_write_lang_lit(lex.as_bytes(), tag, out),
                    Self::Protobuf { .. } => pb_write_lang_lit_inner(lex.as_bytes(), tag, out),
                }
                TermKindBits::Literal
            }
            Some(TextKey::Typed(lex, dt)) => {
                match self {
                    Self::NQuads | Self::NTriples => {
                        write_quoted_str_swar(lex, out);
                        if dt != "http://www.w3.org/2001/XMLSchema#string" {
                            out.extend_from_slice(b"^^<");
                            out.extend_from_slice(dt.as_bytes());
                            out.push(b'>');
                        }
                    }
                    Self::Turtle(p) | Self::TriG(p) => {
                        if dt == "http://www.w3.org/2001/XMLSchema#string" {
                            write_quoted_str_swar(lex, out);
                        } else if let Some(suffix) = dt.strip_prefix(XSD_PREFIX) {
                            let bare = match suffix {
                                "boolean" => is_turtle_boolean(lex),
                                "integer" => is_turtle_integer(lex),
                                "decimal" => is_turtle_decimal(lex),
                                "double" => is_turtle_double(lex),
                                _ => false,
                            };
                            if bare {
                                out.extend_from_slice(lex.as_bytes());
                            } else {
                                write_quoted_str_swar(lex, out);
                                out.extend_from_slice(b"^^");
                                p.write_iri(dt, out);
                            }
                        } else {
                            write_quoted_str_swar(lex, out);
                            out.extend_from_slice(b"^^");
                            p.write_iri(dt, out);
                        }
                    }
                    Self::Thrift { .. } => {
                        thrift_write_typed_lit(lex.as_bytes(), dt.as_bytes(), out);
                    }
                    Self::Protobuf { .. } => {
                        pb_write_typed_lit_inner(lex.as_bytes(), dt.as_bytes(), out);
                    }
                }
                TermKindBits::Literal
            }
            None => self.format_special_key(key, out),
        }
    }

    /// Cold path for blank-node keys, RDF 1.2 triple-term keys, or lossy UTF-8 keys.
    #[cold]
    fn format_special_key(&self, key: &[u8], out: &mut Vec<u8>) -> TermKindBits {
        match key.first() {
            Some(b'_') if key.len() == 9 => {
                let raw = u64::from_be_bytes(key[1..9].try_into().unwrap()) & PAYLOAD_MASK;
                self.format_bnode_payload(raw, out);
                TermKindBits::BNode
            }
            Some(b'(') => {
                // Parse the 3 varint-length-prefixed components matching `id::key_to_term`.
                let mut pos = 1;
                let mut parts: [&[u8]; 3] = [&[], &[], &[]];
                for part in &mut parts {
                    let len = crate::vocab::read_varint(key, &mut pos) as usize;
                    *part = &key[pos..pos + len];
                    pos += len;
                }
                match self {
                    Self::NQuads | Self::NTriples | Self::Turtle(_) | Self::TriG(_) => {
                        out.extend_from_slice(b"<<( ");
                        let smark = out.len();
                        let sk = self.format_key(parts[0], out);
                        if !sk.is_subject_or_graph() {
                            out.truncate(smark);
                            out.extend_from_slice(b"_:invalid");
                        }
                        out.push(b' ');
                        self.format_key(parts[1], out);
                        out.push(b' ');
                        self.format_key(parts[2], out);
                        out.extend_from_slice(b" )>>");
                    }
                    Self::Thrift { .. } => {
                        // field(9, STRUCT)=0x9C, field(1,S)=0x1C, s, field(2,S)=0x1C, p, field(3,S)=0x1C, o, end, end
                        out.extend_from_slice(&[0x9C, 0x1C]);
                        self.format_key(parts[0], out);
                        out.push(0x1C);
                        self.format_key(parts[1], out);
                        out.push(0x1C);
                        self.format_key(parts[2], out);
                        out.extend_from_slice(&[0x00, 0x00]);
                    }
                    Self::Protobuf { .. } => {
                        let mut s_buf = Vec::new();
                        let mut p_buf = Vec::new();
                        let mut o_buf = Vec::new();
                        self.format_key(parts[0], &mut s_buf);
                        self.format_key(parts[1], &mut p_buf);
                        self.format_key(parts[2], &mut o_buf);
                        let tr_len = pb_msg_len(1, s_buf.len())
                            + pb_msg_len(2, p_buf.len())
                            + pb_msg_len(3, o_buf.len());
                        pb_write_msg_header(out, 6, tr_len);
                        pb_write_bytes(out, 1, &s_buf);
                        pb_write_bytes(out, 2, &p_buf);
                        pb_write_bytes(out, 3, &o_buf);
                    }
                }
                TermKindBits::Triple
            }
            _ => {
                // Lossy UTF-8 fallback matching `id::key_to_term`.
                let term = id::key_to_term(key);
                self.format_owned_term(&term, out)
            }
        }
    }

    #[cold]
    fn format_owned_term(&self, term: &oxrdf::Term, out: &mut Vec<u8>) -> TermKindBits {
        match term {
            oxrdf::Term::NamedNode(n) => {
                match self {
                    Self::NQuads | Self::NTriples => {
                        out.push(b'<');
                        out.extend_from_slice(n.as_str().as_bytes());
                        out.push(b'>');
                    }
                    Self::Turtle(p) | Self::TriG(p) => p.write_iri(n.as_str(), out),
                    Self::Thrift { .. } => thrift_write_iri(n.as_str().as_bytes(), out),
                    Self::Protobuf { .. } => pb_write_iri_inner(n.as_str().as_bytes(), out),
                }
                TermKindBits::Iri
            }
            oxrdf::Term::BlankNode(b) => {
                match self {
                    Self::NQuads | Self::NTriples | Self::Turtle(_) | Self::TriG(_) => {
                        out.extend_from_slice(b"_:");
                        out.extend_from_slice(b.as_str().as_bytes());
                    }
                    Self::Thrift { .. } => thrift_write_bnode_bytes(b.as_str().as_bytes(), out),
                    Self::Protobuf { .. } => pb_write_bnode_inner(b.as_str().as_bytes(), out),
                }
                TermKindBits::BNode
            }
            oxrdf::Term::Literal(l) => {
                let lex = l.value();
                if let Some(lang) = l.language() {
                    let mut tag = String::from(lang);
                    if let Some(d) = l.direction() {
                        tag.push_str(match d {
                            oxrdf::BaseDirection::Ltr => "--ltr",
                            oxrdf::BaseDirection::Rtl => "--rtl",
                        });
                    }
                    match self {
                        Self::NQuads | Self::NTriples | Self::Turtle(_) | Self::TriG(_) => {
                            write_quoted_str_swar(lex, out);
                            out.push(b'@');
                            out.extend_from_slice(tag.as_bytes());
                        }
                        Self::Thrift { .. } => thrift_write_lang_lit(lex.as_bytes(), &tag, out),
                        Self::Protobuf { .. } => pb_write_lang_lit_inner(lex.as_bytes(), &tag, out),
                    }
                } else {
                    let dt = l.datatype().as_str();
                    let mut tmp = Vec::with_capacity(lex.len() + dt.len() + 3);
                    tmp.push(b'"');
                    tmp.extend_from_slice(lex.as_bytes());
                    tmp.push(KEY_SEP);
                    if dt != "http://www.w3.org/2001/XMLSchema#string" {
                        tmp.push(b'^');
                        tmp.extend_from_slice(dt.as_bytes());
                    }
                    self.format_key(&tmp, out);
                }
                TermKindBits::Literal
            }
            oxrdf::Term::Triple(t) => {
                let mut key = Vec::new();
                id::write_term_ref_key(oxrdf::TermRef::Triple(t), &mut key);
                self.format_special_key(&key, out)
            }
        }
    }

    #[inline]
    fn format_bnode_payload(&self, payload: u64, out: &mut Vec<u8>) {
        match self {
            Self::NQuads | Self::NTriples | Self::Turtle(_) | Self::TriG(_) => {
                out.extend_from_slice(b"_:");
                write_bnode_label_fast(payload, out);
            }
            Self::Thrift { .. } => {
                let mut label = Vec::with_capacity(17);
                write_bnode_label_fast(payload, &mut label);
                thrift_write_bnode_bytes(&label, out);
            }
            Self::Protobuf { .. } => {
                let mut label = Vec::with_capacity(17);
                write_bnode_label_fast(payload, &mut label);
                pb_write_bnode_inner(&label, out);
            }
        }
    }

    /// Format an inline literal or blank-node [`Id`] directly into `out`.
    /// Returns `Some(kind)` if `id` is inline or `BNode`, `None` otherwise.
    #[inline]
    fn format_inline(&self, id: Id, out: &mut Vec<u8>) -> Option<TermKindBits> {
        match id.tag() {
            Tag::BNode => {
                self.format_bnode_payload(id.payload(), out);
                Some(TermKindBits::BNode)
            }
            Tag::Bool => {
                let b = id.as_bool();
                match self {
                    Self::NQuads | Self::NTriples => {
                        out.extend_from_slice(if b {
                            b"\"true\"^^<http://www.w3.org/2001/XMLSchema#boolean>"
                        } else {
                            b"\"false\"^^<http://www.w3.org/2001/XMLSchema#boolean>"
                        });
                    }
                    Self::Turtle(_) | Self::TriG(_) => {
                        out.extend_from_slice(if b { b"true" } else { b"false" });
                    }
                    Self::Thrift { .. } => {
                        thrift_write_typed_lit(
                            if b { b"true" } else { b"false" },
                            b"http://www.w3.org/2001/XMLSchema#boolean",
                            out,
                        );
                    }
                    Self::Protobuf { .. } => {
                        pb_write_typed_lit_inner(
                            if b { b"true" } else { b"false" },
                            b"http://www.w3.org/2001/XMLSchema#boolean",
                            out,
                        );
                    }
                }
                Some(TermKindBits::Literal)
            }
            Tag::Int => {
                let v = id.as_i64();
                match self {
                    Self::NQuads | Self::NTriples => {
                        out.push(b'"');
                        write_i64_fast(v, out);
                        out.extend_from_slice(b"\"^^<http://www.w3.org/2001/XMLSchema#integer>");
                    }
                    Self::Turtle(_) | Self::TriG(_) => {
                        write_i64_fast(v, out);
                    }
                    Self::Thrift { .. } => {
                        let mut lex = Vec::with_capacity(24);
                        write_i64_fast(v, &mut lex);
                        thrift_write_typed_lit(
                            &lex,
                            b"http://www.w3.org/2001/XMLSchema#integer",
                            out,
                        );
                    }
                    Self::Protobuf { .. } => {
                        let mut lex = Vec::with_capacity(24);
                        write_i64_fast(v, &mut lex);
                        pb_write_typed_lit_inner(
                            &lex,
                            b"http://www.w3.org/2001/XMLSchema#integer",
                            out,
                        );
                    }
                }
                Some(TermKindBits::Literal)
            }
            Tag::Date => {
                let p = id.payload();
                match self {
                    Self::NQuads | Self::NTriples => {
                        out.push(b'"');
                        write_packed_date_time_fast(p, true, out);
                        out.extend_from_slice(b"\"^^<http://www.w3.org/2001/XMLSchema#date>");
                    }
                    Self::Turtle(pt) | Self::TriG(pt) => {
                        out.push(b'"');
                        write_packed_date_time_fast(p, true, out);
                        out.extend_from_slice(b"\"^^");
                        out.extend_from_slice(&pt.xsd_date);
                    }
                    Self::Thrift { .. } => {
                        let mut lex = Vec::with_capacity(24);
                        write_packed_date_time_fast(p, true, &mut lex);
                        thrift_write_typed_lit(&lex, b"http://www.w3.org/2001/XMLSchema#date", out);
                    }
                    Self::Protobuf { .. } => {
                        let mut lex = Vec::with_capacity(24);
                        write_packed_date_time_fast(p, true, &mut lex);
                        pb_write_typed_lit_inner(
                            &lex,
                            b"http://www.w3.org/2001/XMLSchema#date",
                            out,
                        );
                    }
                }
                Some(TermKindBits::Literal)
            }
            Tag::DateTime => {
                let p = id.payload();
                match self {
                    Self::NQuads | Self::NTriples => {
                        out.push(b'"');
                        write_packed_date_time_fast(p, false, out);
                        out.extend_from_slice(b"\"^^<http://www.w3.org/2001/XMLSchema#dateTime>");
                    }
                    Self::Turtle(pt) | Self::TriG(pt) => {
                        out.push(b'"');
                        write_packed_date_time_fast(p, false, out);
                        out.extend_from_slice(b"\"^^");
                        out.extend_from_slice(&pt.xsd_date_time);
                    }
                    Self::Thrift { .. } => {
                        let mut lex = Vec::with_capacity(40);
                        write_packed_date_time_fast(p, false, &mut lex);
                        thrift_write_typed_lit(
                            &lex,
                            b"http://www.w3.org/2001/XMLSchema#dateTime",
                            out,
                        );
                    }
                    Self::Protobuf { .. } => {
                        let mut lex = Vec::with_capacity(40);
                        write_packed_date_time_fast(p, false, &mut lex);
                        pb_write_typed_lit_inner(
                            &lex,
                            b"http://www.w3.org/2001/XMLSchema#dateTime",
                            out,
                        );
                    }
                }
                Some(TermKindBits::Literal)
            }
            Tag::Decimal => {
                let d = id::unpack_decimal(id.payload());
                let mut sb = StackStr::<64>::new();
                let owned: String;
                let lex = if write!(sb, "{d}").is_ok() {
                    sb.as_str()
                } else {
                    owned = d.to_string();
                    owned.as_str()
                };
                match self {
                    Self::NQuads | Self::NTriples => {
                        out.push(b'"');
                        out.extend_from_slice(lex.as_bytes());
                        out.extend_from_slice(b"\"^^<http://www.w3.org/2001/XMLSchema#decimal>");
                    }
                    Self::Turtle(pt) | Self::TriG(pt) => {
                        if is_turtle_decimal(lex) {
                            out.extend_from_slice(lex.as_bytes());
                        } else {
                            out.push(b'"');
                            out.extend_from_slice(lex.as_bytes());
                            out.extend_from_slice(b"\"^^");
                            out.extend_from_slice(&pt.xsd_decimal);
                        }
                    }
                    Self::Thrift { .. } => {
                        thrift_write_typed_lit(
                            lex.as_bytes(),
                            b"http://www.w3.org/2001/XMLSchema#decimal",
                            out,
                        );
                    }
                    Self::Protobuf { .. } => {
                        pb_write_typed_lit_inner(
                            lex.as_bytes(),
                            b"http://www.w3.org/2001/XMLSchema#decimal",
                            out,
                        );
                    }
                }
                Some(TermKindBits::Literal)
            }
            Tag::Double => {
                let d = oxsdatatypes::Double::from(id.as_f64());
                let mut sb = StackStr::<384>::new();
                let owned: String;
                let lex = if write!(sb, "{d}").is_ok() {
                    sb.as_str()
                } else {
                    owned = d.to_string();
                    owned.as_str()
                };
                match self {
                    Self::NQuads | Self::NTriples => {
                        out.push(b'"');
                        out.extend_from_slice(lex.as_bytes());
                        out.extend_from_slice(b"\"^^<http://www.w3.org/2001/XMLSchema#double>");
                    }
                    Self::Turtle(pt) | Self::TriG(pt) => {
                        if is_turtle_double(lex) {
                            out.extend_from_slice(lex.as_bytes());
                        } else {
                            out.push(b'"');
                            out.extend_from_slice(lex.as_bytes());
                            out.extend_from_slice(b"\"^^");
                            out.extend_from_slice(&pt.xsd_double);
                        }
                    }
                    Self::Thrift { .. } => {
                        thrift_write_typed_lit(
                            lex.as_bytes(),
                            b"http://www.w3.org/2001/XMLSchema#double",
                            out,
                        );
                    }
                    Self::Protobuf { .. } => {
                        pb_write_typed_lit_inner(
                            lex.as_bytes(),
                            b"http://www.w3.org/2001/XMLSchema#double",
                            out,
                        );
                    }
                }
                Some(TermKindBits::Literal)
            }
            _ => None,
        }
    }
}

// ===========================================================================
// Per-worker chunk & block formatter
// ===========================================================================

struct WorkerState {
    hot: HotTermCache,
    vocab_scratch: Vec<u8>,
    /// Uncached `(rank, id)` collected in Pass 1 for the current 4,096-row slice.
    misses: Vec<(u64, Id)>,
    ranks: Vec<u64>,
    /// Formatted bytes for Pass 2 misses of the current slice.
    chunk_arena: Vec<u8>,
    chunk_map: FxHashMap<Id, SliceRef>,
    /// Reusable scratch for formatting one term in Pass 2 / inline / Delta.
    tmp_term: Vec<u8>,
    /// Reusable `(g, s, p)` run-length buffers.
    last_g_bytes: Vec<u8>,
    last_s_bytes: Vec<u8>,
    last_sp_bytes: Vec<u8>,
    /// Reusable object scratch for Protobuf length calculation.
    pb_obj_buf: Vec<u8>,
}

impl WorkerState {
    fn new() -> Self {
        Self {
            hot: HotTermCache::new(),
            vocab_scratch: Vec::with_capacity(4096),
            misses: Vec::with_capacity(CHUNK_ROWS),
            ranks: Vec::with_capacity(CHUNK_ROWS),
            chunk_arena: Vec::with_capacity(128 << 10),
            chunk_map: FxHashMap::with_capacity_and_hasher(CHUNK_ROWS, Default::default()),
            tmp_term: Vec::with_capacity(512),
            last_g_bytes: Vec::with_capacity(128),
            last_s_bytes: Vec::with_capacity(128),
            last_sp_bytes: Vec::with_capacity(256),
            pb_obj_buf: Vec::with_capacity(256),
        }
    }

    /// Resolve a `Vocab` or `Delta` ID whose `Vocab` entries were prefetched into
    /// `hot` or `chunk_map` by Pass 2. Returns `(bytes, kind)` copied into `dst`.
    #[inline]
    fn resolve_into(
        &mut self,
        snap: &Snapshot,
        mode: &FormatMode,
        id: Id,
        dst: &mut Vec<u8>,
    ) -> Option<TermKindBits> {
        dst.clear();
        if let Some(kind) = mode.format_inline(id, dst) {
            return Some(kind);
        }
        if let Some((bytes, kind)) = self.hot.get(id) {
            dst.extend_from_slice(bytes);
            return Some(kind);
        }
        if let Some(&sref) = self.chunk_map.get(&id) {
            dst.extend_from_slice(&self.chunk_arena[sref.range()]);
            return Some(sref.kind());
        }
        match id.tag() {
            Tag::Delta if id.payload() < snap.dvocab_len => {
                let kind = snap
                    .generation
                    .dvocab
                    .with(|v| v.get(id.payload()).map(|k| mode.format_key(k, dst)))?;
                self.hot.insert(id, dst, kind);
                Some(kind)
            }
            Tag::Vocab => {
                // Defensive fallback if an ID was not gathered in Pass 1 (e.g. single-row path).
                let rank = snap.generation.vocab.rank(id)?;
                let mut kind = None;
                snap.generation.vocab.get_with_shared_prefix_in(
                    rank.0,
                    &mut self.vocab_scratch,
                    |_, k| {
                        kind = Some(mode.format_key(k, dst));
                    },
                );
                let kind = kind?;
                self.hot.insert(id, dst, kind);
                Some(kind)
            }
            _ => None,
        }
    }

    /// Emit an object `Id` straight into `out` (zero intermediate copy on hot/chunk/inline hit).
    #[inline]
    fn emit_object(
        &mut self,
        snap: &Snapshot,
        mode: &FormatMode,
        id: Id,
        out: &mut Vec<u8>,
    ) -> bool {
        if mode.format_inline(id, out).is_some() {
            return true;
        }
        if let Some((bytes, _)) = self.hot.get(id) {
            out.extend_from_slice(bytes);
            return true;
        }
        if let Some(&sref) = self.chunk_map.get(&id) {
            out.extend_from_slice(&self.chunk_arena[sref.range()]);
            return true;
        }
        match id.tag() {
            Tag::Delta if id.payload() < snap.dvocab_len => {
                self.tmp_term.clear();
                let Some(kind) = snap.generation.dvocab.with(|v| {
                    v.get(id.payload())
                        .map(|k| mode.format_key(k, &mut self.tmp_term))
                }) else {
                    return false;
                };
                self.hot.insert(id, &self.tmp_term, kind);
                out.extend_from_slice(&self.tmp_term);
                true
            }
            Tag::Vocab => {
                let Some(rank) = snap.generation.vocab.rank(id) else {
                    return false;
                };
                self.tmp_term.clear();
                let mut kind = None;
                snap.generation.vocab.get_with_shared_prefix_in(
                    rank.0,
                    &mut self.vocab_scratch,
                    |_, k| {
                        kind = Some(mode.format_key(k, &mut self.tmp_term));
                    },
                );
                let Some(kind) = kind else {
                    return false;
                };
                self.hot.insert(id, &self.tmp_term, kind);
                out.extend_from_slice(&self.tmp_term);
                true
            }
            _ => false,
        }
    }

    /// Pass 1 + Pass 2: gather all uncached `Tag::Vocab` IDs in a slice of rows and decode
    /// them in a single sorted `Vocab::get_sorted_in` pass into `chunk_arena` + `hot`.
    fn prefetch_slice(
        &mut self,
        vocab: &Vocab,
        mode: &FormatMode,
        rdf_type_id: Option<Id>,
        g_col: &[u64],
        s_col: &[u64],
        p_col: &[u64],
        o_col: &[u64],
        start: usize,
        end: usize,
    ) {
        self.misses.clear();
        self.chunk_arena.clear();
        self.chunk_map.clear();

        let uses_graph = mode.uses_graph();
        let is_terse = mode.is_terse();
        let mut prev_g = u64::MAX;
        let mut prev_s = u64::MAX;
        let mut prev_p = u64::MAX;

        // Pass 1: collect uncached Vocab IDs (skipping repeated g/s/p and inline terms).
        for i in start..end {
            if uses_graph {
                let g = g_col[i];
                if g != prev_g {
                    prev_g = g;
                    let gid = Id(g);
                    if gid != Id::DEFAULT_GRAPH
                        && gid.tag() == Tag::Vocab
                        && !self.hot.contains(gid)
                        && let Some(r) = vocab.rank(gid)
                    {
                        self.misses.push((r.0, gid));
                    }
                }
            }
            let s = s_col[i];
            if s != prev_s {
                prev_s = s;
                prev_p = u64::MAX;
                let sid = Id(s);
                if sid.tag() == Tag::Vocab
                    && !self.hot.contains(sid)
                    && let Some(r) = vocab.rank(sid)
                {
                    self.misses.push((r.0, sid));
                }
            }
            let p = p_col[i];
            if p != prev_p {
                prev_p = p;
                let pid = Id(p);
                if !(is_terse && rdf_type_id == Some(pid))
                    && pid.tag() == Tag::Vocab
                    && !self.hot.contains(pid)
                    && let Some(r) = vocab.rank(pid)
                {
                    self.misses.push((r.0, pid));
                }
            }
            let oid = Id(o_col[i]);
            if oid.tag() == Tag::Vocab
                && !self.hot.contains(oid)
                && let Some(r) = vocab.rank(oid)
            {
                self.misses.push((r.0, oid));
            }
        }

        if self.misses.is_empty() {
            return;
        }

        // Pass 2: sort & dedup ranks, decode in one front-coded/FSST batch pass.
        self.misses.sort_unstable_by_key(|&(r, _)| r);
        self.misses.dedup_by_key(|m| m.0);
        self.ranks.clear();
        self.ranks.extend(self.misses.iter().map(|&(r, _)| r));

        let misses = &self.misses;
        let ranks = &self.ranks;
        let hot = &mut self.hot;
        let chunk_arena = &mut self.chunk_arena;
        let chunk_map = &mut self.chunk_map;
        let tmp_term = &mut self.tmp_term;
        let vocab_scratch = &mut self.vocab_scratch;

        let mut cursor = 0usize;
        vocab.get_sorted_in(ranks, vocab_scratch, |rank, key| {
            while cursor < misses.len() && misses[cursor].0 < rank {
                cursor += 1;
            }
            if cursor >= misses.len() || misses[cursor].0 != rank {
                return;
            }
            let id = misses[cursor].1;
            cursor += 1;

            tmp_term.clear();
            let kind = mode.format_key(key, tmp_term);
            let off = chunk_arena.len();
            chunk_arena.extend_from_slice(tmp_term);
            if let Some(sref) = SliceRef::pack(off, tmp_term.len(), kind) {
                chunk_map.insert(id, sref);
            }
            hot.insert(id, tmp_term, kind);
        });
    }

    /// Format rows `[start, end)` of `blk` (in `Perm::Gspo` column order) into `out`.
    /// Returns the number of valid quads emitted.
    fn format_block_range(
        &mut self,
        snap: &Snapshot,
        mode: &FormatMode,
        rdf_type_id: Option<Id>,
        blk: &Block,
        start: usize,
        end: usize,
        out: &mut Vec<u8>,
    ) -> u64 {
        if start >= end {
            return 0;
        }
        let g_col = &blk.cols[0][..];
        let s_col = &blk.cols[1][..];
        let p_col = &blk.cols[2][..];
        let o_col = &blk.cols[3][..];

        match mode {
            FormatMode::NQuads | FormatMode::NTriples => {
                self.format_line_block(snap, mode, g_col, s_col, p_col, o_col, start, end, out)
            }
            FormatMode::Turtle(_) | FormatMode::TriG(_) => self.format_terse_block(
                snap,
                mode,
                rdf_type_id,
                g_col,
                s_col,
                p_col,
                o_col,
                start,
                end,
                out,
            ),
            FormatMode::Thrift { quads } => self.format_thrift_block(
                snap, mode, *quads, g_col, s_col, p_col, o_col, start, end, out,
            ),
            FormatMode::Protobuf { quads } => self.format_protobuf_block(
                snap, mode, *quads, g_col, s_col, p_col, o_col, start, end, out,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn format_line_block(
        &mut self,
        snap: &Snapshot,
        mode: &FormatMode,
        g_col: &[u64],
        s_col: &[u64],
        p_col: &[u64],
        o_col: &[u64],
        start: usize,
        end: usize,
        out: &mut Vec<u8>,
    ) -> u64 {
        let uses_graph = mode.uses_graph();
        let vocab = &snap.generation.vocab;
        let mut emitted = 0u64;

        let mut last_g = Id::MAX;
        let mut last_g_valid = false;
        let mut last_s = Id::MAX;
        let mut last_s_valid = false;
        let mut last_p = Id::MAX;
        let mut last_p_valid = false;

        if !uses_graph {
            self.last_g_bytes.clear();
            self.last_g_bytes.extend_from_slice(b" .\n");
            last_g_valid = true;
        }

        let mut c_start = start;
        while c_start < end {
            let c_end = (c_start + CHUNK_ROWS).min(end);
            self.prefetch_slice(
                vocab, mode, None, g_col, s_col, p_col, o_col, c_start, c_end,
            );

            for i in c_start..c_end {
                if uses_graph {
                    let g = Id(g_col[i]);
                    if g != last_g {
                        last_g = g;
                        self.last_g_bytes.clear();
                        if g == Id::DEFAULT_GRAPH {
                            self.last_g_bytes.extend_from_slice(b" .\n");
                            last_g_valid = true;
                        } else {
                            let mut tmp = std::mem::take(&mut self.tmp_term);
                            let ok = self
                                .resolve_into(snap, mode, g, &mut tmp)
                                .is_some_and(TermKindBits::is_subject_or_graph);
                            if ok {
                                self.last_g_bytes.push(b' ');
                                self.last_g_bytes.extend_from_slice(&tmp);
                                self.last_g_bytes.extend_from_slice(b" .\n");
                            }
                            self.tmp_term = tmp;
                            last_g_valid = ok;
                        }
                    }
                    if !last_g_valid {
                        continue;
                    }
                }

                let s = Id(s_col[i]);
                if s != last_s {
                    last_s = s;
                    last_p = Id::MAX;
                    last_p_valid = false;
                    let mut s_buf = std::mem::take(&mut self.last_s_bytes);
                    last_s_valid = self
                        .resolve_into(snap, mode, s, &mut s_buf)
                        .is_some_and(TermKindBits::is_subject_or_graph);
                    self.last_s_bytes = s_buf;
                }
                if !last_s_valid {
                    continue;
                }

                let p = Id(p_col[i]);
                if p != last_p {
                    last_p = p;
                    let mut tmp = std::mem::take(&mut self.tmp_term);
                    last_p_valid = self
                        .resolve_into(snap, mode, p, &mut tmp)
                        .is_some_and(|k| k == TermKindBits::Iri);
                    if last_p_valid {
                        self.last_sp_bytes.clear();
                        self.last_sp_bytes.extend_from_slice(&self.last_s_bytes);
                        self.last_sp_bytes.push(b' ');
                        self.last_sp_bytes.extend_from_slice(&tmp);
                        self.last_sp_bytes.push(b' ');
                    }
                    self.tmp_term = tmp;
                }
                if !last_p_valid {
                    continue;
                }

                let mark = out.len();
                out.extend_from_slice(&self.last_sp_bytes);
                if self.emit_object(snap, mode, Id(o_col[i]), out) {
                    out.extend_from_slice(&self.last_g_bytes);
                    emitted += 1;
                } else {
                    out.truncate(mark);
                }
            }
            c_start = c_end;
        }
        emitted
    }

    #[allow(clippy::too_many_arguments)]
    fn format_terse_block(
        &mut self,
        snap: &Snapshot,
        mode: &FormatMode,
        rdf_type_id: Option<Id>,
        g_col: &[u64],
        s_col: &[u64],
        p_col: &[u64],
        o_col: &[u64],
        start: usize,
        end: usize,
        out: &mut Vec<u8>,
    ) -> u64 {
        let uses_graph = mode.uses_graph();
        let vocab = &snap.generation.vocab;
        let mut emitted = 0u64;

        let mut open_g: Option<Id> = None;
        let mut in_named_graph = false;
        let mut open_s: Option<Id> = None;
        let mut open_p: Option<Id> = None;

        let mut last_g = Id::MAX;
        let mut last_g_valid = !uses_graph;
        let mut last_s = Id::MAX;
        let mut last_s_valid = false;
        let mut last_p = Id::MAX;
        let mut last_p_valid = false;
        let mut last_p_bytes = Vec::with_capacity(64);

        let mut c_start = start;
        while c_start < end {
            let c_end = (c_start + CHUNK_ROWS).min(end);
            self.prefetch_slice(
                vocab,
                mode,
                rdf_type_id,
                g_col,
                s_col,
                p_col,
                o_col,
                c_start,
                c_end,
            );

            for i in c_start..c_end {
                let g = if uses_graph {
                    Id(g_col[i])
                } else {
                    Id::DEFAULT_GRAPH
                };
                if uses_graph && g != last_g {
                    last_g = g;
                    self.last_g_bytes.clear();
                    if g == Id::DEFAULT_GRAPH {
                        last_g_valid = true;
                    } else {
                        let mut tmp = std::mem::take(&mut self.last_g_bytes);
                        last_g_valid = self
                            .resolve_into(snap, mode, g, &mut tmp)
                            .is_some_and(TermKindBits::is_subject_or_graph);
                        self.last_g_bytes = tmp;
                    }
                }
                if !last_g_valid {
                    continue;
                }

                let s = Id(s_col[i]);
                if s != last_s {
                    last_s = s;
                    last_p = Id::MAX;
                    last_p_valid = false;
                    let mut s_buf = std::mem::take(&mut self.last_s_bytes);
                    last_s_valid = self
                        .resolve_into(snap, mode, s, &mut s_buf)
                        .is_some_and(TermKindBits::is_subject_or_graph);
                    self.last_s_bytes = s_buf;
                }
                if !last_s_valid {
                    continue;
                }

                let p = Id(p_col[i]);
                if p != last_p {
                    last_p = p;
                    if rdf_type_id == Some(p) {
                        last_p_bytes.clear();
                        last_p_bytes.push(b'a');
                        last_p_valid = true;
                    } else {
                        last_p_valid = self
                            .resolve_into(snap, mode, p, &mut last_p_bytes)
                            .is_some_and(|k| k == TermKindBits::Iri);
                    }
                }
                if !last_p_valid {
                    continue;
                }

                let mark = out.len();
                let prev_open_g = open_g;
                let prev_in_named = in_named_graph;
                let prev_open_s = open_s;
                let prev_open_p = open_p;

                if uses_graph && open_g != Some(g) {
                    if open_s.is_some() {
                        out.extend_from_slice(b" .\n");
                        open_s = None;
                        open_p = None;
                    }
                    if in_named_graph {
                        out.extend_from_slice(b"}\n");
                    }
                    open_g = Some(g);
                    in_named_graph = g != Id::DEFAULT_GRAPH;
                    if in_named_graph {
                        out.extend_from_slice(&self.last_g_bytes);
                        out.extend_from_slice(b" {\n");
                    }
                }

                if open_s == Some(s) {
                    if open_p == Some(p) {
                        out.extend_from_slice(b" , ");
                    } else {
                        out.extend_from_slice(if in_named_graph {
                            b" ;\n\t\t"
                        } else {
                            b" ;\n\t"
                        });
                        out.extend_from_slice(&last_p_bytes);
                        out.push(b' ');
                        open_p = Some(p);
                    }
                } else {
                    if open_s.is_some() {
                        out.extend_from_slice(b" .\n");
                    }
                    if in_named_graph {
                        out.push(b'\t');
                    }
                    out.extend_from_slice(&self.last_s_bytes);
                    out.push(b' ');
                    out.extend_from_slice(&last_p_bytes);
                    out.push(b' ');
                    open_s = Some(s);
                    open_p = Some(p);
                }

                if self.emit_object(snap, mode, Id(o_col[i]), out) {
                    emitted += 1;
                } else {
                    out.truncate(mark);
                    open_g = prev_open_g;
                    in_named_graph = prev_in_named;
                    open_s = prev_open_s;
                    open_p = prev_open_p;
                }
            }
            c_start = c_end;
        }

        if open_s.is_some() {
            out.extend_from_slice(b" .\n");
        }
        if in_named_graph {
            out.extend_from_slice(b"}\n");
        }
        emitted
    }

    #[allow(clippy::too_many_arguments)]
    fn format_thrift_block(
        &mut self,
        snap: &Snapshot,
        mode: &FormatMode,
        quads: bool,
        g_col: &[u64],
        s_col: &[u64],
        p_col: &[u64],
        o_col: &[u64],
        start: usize,
        end: usize,
        out: &mut Vec<u8>,
    ) -> u64 {
        let vocab = &snap.generation.vocab;
        let row_tag: u8 = if quads { 0x3C } else { 0x2C };
        let mut emitted = 0u64;

        let mut last_g = Id::MAX;
        let mut last_g_valid = !quads;
        let mut last_s = Id::MAX;
        let mut last_s_valid = false;
        let mut last_p = Id::MAX;
        let mut last_p_valid = false;

        if !quads {
            self.last_g_bytes.clear();
            self.last_g_bytes.extend_from_slice(&[0x00, 0x00]);
        }

        let mut c_start = start;
        while c_start < end {
            let c_end = (c_start + CHUNK_ROWS).min(end);
            self.prefetch_slice(
                vocab, mode, None, g_col, s_col, p_col, o_col, c_start, c_end,
            );

            for i in c_start..c_end {
                if quads {
                    let g = Id(g_col[i]);
                    if g != last_g {
                        last_g = g;
                        self.last_g_bytes.clear();
                        if g == Id::DEFAULT_GRAPH {
                            self.last_g_bytes.extend_from_slice(&[0x00, 0x00]);
                            last_g_valid = true;
                        } else {
                            let mut tmp = std::mem::take(&mut self.tmp_term);
                            let ok = self
                                .resolve_into(snap, mode, g, &mut tmp)
                                .is_some_and(TermKindBits::is_subject_or_graph);
                            if ok {
                                self.last_g_bytes.push(0x1C);
                                self.last_g_bytes.extend_from_slice(&tmp);
                                self.last_g_bytes.extend_from_slice(&[0x00, 0x00]);
                            }
                            self.tmp_term = tmp;
                            last_g_valid = ok;
                        }
                    }
                    if !last_g_valid {
                        continue;
                    }
                }

                let s = Id(s_col[i]);
                if s != last_s {
                    last_s = s;
                    last_p = Id::MAX;
                    last_p_valid = false;
                    let mut s_buf = std::mem::take(&mut self.last_s_bytes);
                    last_s_valid = self
                        .resolve_into(snap, mode, s, &mut s_buf)
                        .is_some_and(TermKindBits::is_subject_or_graph);
                    self.last_s_bytes = s_buf;
                }
                if !last_s_valid {
                    continue;
                }

                let p = Id(p_col[i]);
                if p != last_p {
                    last_p = p;
                    let mut tmp = std::mem::take(&mut self.tmp_term);
                    last_p_valid = self
                        .resolve_into(snap, mode, p, &mut tmp)
                        .is_some_and(|k| k == TermKindBits::Iri);
                    if last_p_valid {
                        self.last_sp_bytes.clear();
                        self.last_sp_bytes.extend_from_slice(&[row_tag, 0x1C]);
                        self.last_sp_bytes.extend_from_slice(&self.last_s_bytes);
                        self.last_sp_bytes.push(0x1C);
                        self.last_sp_bytes.extend_from_slice(&tmp);
                        self.last_sp_bytes.push(0x1C);
                    }
                    self.tmp_term = tmp;
                }
                if !last_p_valid {
                    continue;
                }

                let mark = out.len();
                out.extend_from_slice(&self.last_sp_bytes);
                if self.emit_object(snap, mode, Id(o_col[i]), out) {
                    out.extend_from_slice(&self.last_g_bytes);
                    emitted += 1;
                } else {
                    out.truncate(mark);
                }
            }
            c_start = c_end;
        }
        emitted
    }

    #[allow(clippy::too_many_arguments)]
    fn format_protobuf_block(
        &mut self,
        snap: &Snapshot,
        mode: &FormatMode,
        quads: bool,
        g_col: &[u64],
        s_col: &[u64],
        p_col: &[u64],
        o_col: &[u64],
        start: usize,
        end: usize,
        out: &mut Vec<u8>,
    ) -> u64 {
        let vocab = &snap.generation.vocab;
        let row_field: u64 = if quads { 3 } else { 2 };
        let mut emitted = 0u64;

        let mut last_g = Id::MAX;
        let mut last_g_valid = !quads;
        let mut last_s = Id::MAX;
        let mut last_s_valid = false;
        let mut last_p = Id::MAX;
        let mut last_p_valid = false;

        if !quads {
            self.last_g_bytes.clear();
        }

        let mut c_start = start;
        while c_start < end {
            let c_end = (c_start + CHUNK_ROWS).min(end);
            self.prefetch_slice(
                vocab, mode, None, g_col, s_col, p_col, o_col, c_start, c_end,
            );

            for i in c_start..c_end {
                if quads {
                    let g = Id(g_col[i]);
                    if g != last_g {
                        last_g = g;
                        self.last_g_bytes.clear();
                        if g == Id::DEFAULT_GRAPH {
                            last_g_valid = true;
                        } else {
                            let mut tmp = std::mem::take(&mut self.tmp_term);
                            let ok = self
                                .resolve_into(snap, mode, g, &mut tmp)
                                .is_some_and(TermKindBits::is_subject_or_graph);
                            if ok {
                                pb_write_bytes(&mut self.last_g_bytes, 4, &tmp);
                            }
                            self.tmp_term = tmp;
                            last_g_valid = ok;
                        }
                    }
                    if !last_g_valid {
                        continue;
                    }
                }

                let s = Id(s_col[i]);
                if s != last_s {
                    last_s = s;
                    last_p = Id::MAX;
                    last_p_valid = false;
                    let mut s_buf = std::mem::take(&mut self.last_s_bytes);
                    last_s_valid = self
                        .resolve_into(snap, mode, s, &mut s_buf)
                        .is_some_and(TermKindBits::is_subject_or_graph);
                    self.last_s_bytes = s_buf;
                }
                if !last_s_valid {
                    continue;
                }

                let p = Id(p_col[i]);
                if p != last_p {
                    last_p = p;
                    let mut tmp = std::mem::take(&mut self.tmp_term);
                    last_p_valid = self
                        .resolve_into(snap, mode, p, &mut tmp)
                        .is_some_and(|k| k == TermKindBits::Iri);
                    if last_p_valid {
                        self.last_sp_bytes.clear();
                        pb_write_bytes(&mut self.last_sp_bytes, 1, &self.last_s_bytes);
                        pb_write_bytes(&mut self.last_sp_bytes, 2, &tmp);
                    }
                    self.tmp_term = tmp;
                }
                if !last_p_valid {
                    continue;
                }

                let mut o_buf = std::mem::take(&mut self.pb_obj_buf);
                o_buf.clear();
                let ok = self.emit_object(snap, mode, Id(o_col[i]), &mut o_buf);
                if ok {
                    let body_len = self.last_sp_bytes.len()
                        + pb_msg_len(3, o_buf.len())
                        + self.last_g_bytes.len();
                    let row_len = pb_msg_len(row_field, body_len);
                    write_varint(out, row_len as u64);
                    pb_write_msg_header(out, row_field, body_len);
                    out.extend_from_slice(&self.last_sp_bytes);
                    pb_write_bytes(out, 3, &o_buf);
                    out.extend_from_slice(&self.last_g_bytes);
                    emitted += 1;
                }
                self.pb_obj_buf = o_buf;
            }
            c_start = c_end;
        }
        emitted
    }
}

// ===========================================================================
// Block-level planning, delta merge, and bounded-memory parallel execution
// ===========================================================================

struct BlockVisit {
    b: usize,
    base: bool,
    ins: Vec<Key>,
    del: Vec<Key>,
}

fn first_row_from(b: &Block, s: usize, e: usize, k: &Key) -> usize {
    let (mut lo, mut hi) = (s, e);
    while lo < hi {
        let m = lo + (hi - lo) / 2;
        if b.key(m) < *k {
            lo = m + 1;
        } else {
            hi = m;
        }
    }
    lo
}

fn load_merged_block(
    snap: &Snapshot,
    visit: &BlockVisit,
    lo: &Key,
    hi: &Key,
) -> Result<(Block, usize, usize)> {
    let base = snap.perm(Perm::Gspo);
    if visit.ins.is_empty() && visit.del.is_empty() {
        let m = &base.blocks[visit.b];
        let whole = m.first >= *lo && m.last <= *hi;
        let blk = snap.cache.get_cols(base, visit.b, ALL_COLS)?;
        let (s, e) = if whole {
            (0, blk.len())
        } else {
            blk.key_range(lo, hi)
        };
        return Ok((blk, s, e));
    }
    let blk = if visit.base {
        Some(snap.cache.get_cols(base, visit.b, ALL_COLS)?)
    } else {
        None
    };
    let (s, e) = blk.as_ref().map_or((0, 0), |b| b.key_range(lo, hi));
    let cap = (e - s) + visit.ins.len();
    let mut cols: [Vec<u64>; 4] = std::array::from_fn(|_| Vec::with_capacity(cap));
    let mut rows = 0usize;
    let copy = |cols: &mut [Vec<u64>; 4], rows: &mut usize, i: usize, j: usize| {
        if let Some(b) = &blk {
            for (to, from) in cols.iter_mut().zip(&b.cols) {
                to.extend_from_slice(&from[i..j]);
            }
            *rows += j - i;
        }
    };
    let (mut ins, mut del) = (visit.ins.iter().peekable(), visit.del.iter().peekable());
    let mut i = s;
    loop {
        let (k, is_ins) = match (ins.peek(), del.peek()) {
            (None, None) => break,
            (Some(a), Some(d)) if d < a => (**d, false),
            (Some(a), _) => (**a, true),
            (None, Some(d)) => (**d, false),
        };
        let j = blk.as_ref().map_or(i, |b| first_row_from(b, i, e, &k));
        copy(&mut cols, &mut rows, i, j);
        i = j;
        if is_ins {
            for (to, x) in cols.iter_mut().zip(k) {
                to.push(x);
            }
            rows += 1;
            ins.next();
        } else {
            if blk.as_ref().is_some_and(|b| i < e && b.key(i) == k) {
                i += 1;
            }
            del.next();
        }
    }
    copy(&mut cols, &mut rows, i, e);
    let merged = Block::from_cols(cols, rows);
    let len = merged.len();
    Ok((merged, 0, len))
}

fn plan_visits(snap: &Snapshot, lo: &Key, hi: &Key) -> Option<Vec<BlockVisit>> {
    if snap.derived.is_some() {
        return None;
    }
    let pi = Perm::Gspo.index();
    let (ins_set, del_set) = (&snap.delta.ins[pi], &snap.delta.del[pi]);
    let changes = ins_set.count_between(lo, hi) + del_set.count_between(lo, hi);
    if changes > MAX_PAR_DELTA_KEYS {
        return None;
    }
    let base = snap.perm(Perm::Gspo);
    let (b0, b1) = base.key_block_range(lo, hi);
    let mut visits: Vec<BlockVisit> = (b0..b1)
        .map(|b| BlockVisit {
            b,
            base: true,
            ins: Vec::new(),
            del: Vec::new(),
        })
        .collect();
    if changes > 0 {
        let slot = |k: &Key| base.blocks.partition_point(|m| m.last < *k).clamp(b0, b1);
        for k in ins_set.values(*lo, *hi) {
            let b = slot(&k);
            if b == b1 && visits.len() == b1 - b0 {
                visits.push(BlockVisit {
                    b: b1,
                    base: false,
                    ins: Vec::new(),
                    del: Vec::new(),
                });
            }
            visits[b - b0].ins.push(k);
        }
        for k in del_set.values(*lo, *hi) {
            let b = slot(&k);
            if b < b1 {
                visits[b - b0].del.push(k);
            }
        }
    }
    Some(visits)
}

fn range_bounds(graph: Option<Id>) -> (Key, Key) {
    match graph {
        None => ([0, 0, 0, 0], [u64::MAX, u64::MAX, u64::MAX, u64::MAX]),
        Some(g) => ([g.0, 0, 0, 0], [g.0, u64::MAX, u64::MAX, u64::MAX]),
    }
}

/// Export `snap` to `w` in the syntax and scope described by `opts`, reporting progress
/// and checking cancellation through `ctl`. Returns the number of statements written.
pub fn dump_snapshot_format(
    snap: &Snapshot,
    mut w: impl Write,
    opts: DumpOptions<'_>,
    ctl: &Control,
) -> Result<u64> {
    let total = match opts.graph {
        None => snap.len(),
        Some(g) => snap.count(Perm::Gspo, &[g.0])?,
    };
    let report = |seen: u64| {
        if ctl.progress.is_some() {
            ctl.progress.report(
                seen as f32 / total.max(1) as f32,
                &crate::task::counted("writing quads", seen, total, "quads"),
            );
        }
    };
    ctl.check()?;
    report(0);

    let mode = FormatMode::from_format(opts.format);
    let rdf_type_id = mode
        .is_terse()
        .then(|| snap.lookup_iri(RDF_TYPE_IRI))
        .flatten();

    // Emit Turtle/TriG `@prefix` prelude before any statements.
    let mut prelude = Vec::new();
    mode.write_prelude(&mut prelude);
    if !prelude.is_empty() {
        w.write_all(&prelude)?;
    }

    let (lo, hi) = range_bounds(opts.graph);
    if opts.parallel
        && let Some(visits) = plan_visits(snap, &lo, &hi)
        && visits.len() >= 2
    {
        let n = dump_parallel(
            snap,
            &mode,
            rdf_type_id,
            &visits,
            &lo,
            &hi,
            &mut w,
            ctl,
            &report,
        )?;
        w.flush()?;
        return Ok(n);
    }

    let n = dump_sequential(snap, &mode, rdf_type_id, opts.graph, &mut w, ctl, &report)?;
    w.flush()?;
    Ok(n)
}

/// Export the union of `graphs` (in the order listed) from `snap` to `w`.
/// Used by `sparkles dump --graph g1 --graph g2`.
pub fn dump_snapshot_graphs(
    snap: &Snapshot,
    graphs: &[Id],
    mut w: impl Write,
    format: DumpFormat<'_>,
    parallel: bool,
    ctl: &Control,
) -> Result<u64> {
    let mut total = 0u64;
    if ctl.progress.is_some() {
        for &g in graphs {
            total += snap.count(Perm::Gspo, &[g.0])?;
        }
    }
    let report = |seen: u64| {
        if ctl.progress.is_some() {
            ctl.progress.report(
                seen as f32 / total.max(1) as f32,
                &crate::task::counted("writing quads", seen, total, "quads"),
            );
        }
    };
    ctl.check()?;
    report(0);

    let mode = FormatMode::from_format(format);
    let rdf_type_id = mode
        .is_terse()
        .then(|| snap.lookup_iri(RDF_TYPE_IRI))
        .flatten();

    let mut prelude = Vec::new();
    mode.write_prelude(&mut prelude);
    if !prelude.is_empty() {
        w.write_all(&prelude)?;
    }

    let mut total_written = 0u64;
    for &g in graphs {
        let base_written = total_written;
        let sub_report = |seen: u64| report(base_written + seen);
        let (lo, hi) = range_bounds(Some(g));
        let wrote = if parallel
            && let Some(visits) = plan_visits(snap, &lo, &hi)
            && visits.len() >= 2
        {
            dump_parallel(
                snap,
                &mode,
                rdf_type_id,
                &visits,
                &lo,
                &hi,
                &mut w,
                ctl,
                &sub_report,
            )?
        } else {
            dump_sequential(snap, &mode, rdf_type_id, Some(g), &mut w, ctl, &sub_report)?
        };
        total_written += wrote;
    }
    w.flush()?;
    Ok(total_written)
}

/// Bounded-memory, deadlock-free parallel block formatter overlapped with sequential writing.
///
/// Each worker thread retains its own warm [`WorkerState`] (`HotTermCache` + scratch)
/// across all blocks it formats. Output buffers are strictly bounded (`workers + 4`) and
/// recycled back from the writer thread, eliminating 4 MiB page-fault churn while
/// guaranteeing deterministic `GSPO` block order.
#[allow(clippy::too_many_arguments)]
fn dump_parallel(
    snap: &Snapshot,
    mode: &FormatMode,
    rdf_type_id: Option<Id>,
    visits: &[BlockVisit],
    lo: &Key,
    hi: &Key,
    w: &mut impl Write,
    ctl: &Control,
    report: &impl Fn(u64),
) -> Result<u64> {
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .clamp(1, MAX_WORKERS)
        .min(visits.len());
    if workers <= 1 {
        let mut state = WorkerState::new();
        let mut buf = Vec::with_capacity(2 << 20);
        let mut total_emitted = 0u64;
        for visit in visits {
            ctl.check()?;
            let (blk, s, e) = load_merged_block(snap, visit, lo, hi)?;
            buf.clear();
            let emitted = state.format_block_range(snap, mode, rdf_type_id, &blk, s, e, &mut buf);
            if !buf.is_empty() {
                w.write_all(&buf)?;
            }
            total_emitted += emitted;
            report(total_emitted);
        }
        return Ok(total_emitted);
    }

    let policy = tier::Policy::capture();
    let total_visits = visits.len();
    let max_inflight = workers + 4;

    struct SharedQueue {
        ready: std::collections::BTreeMap<usize, Result<(Vec<u8>, u64)>>,
        free_bufs: Vec<Vec<u8>>,
        closed: bool,
    }

    let mut initial_bufs = Vec::with_capacity(max_inflight);
    for _ in 0..max_inflight {
        initial_bufs.push(Vec::with_capacity(1 << 20));
    }

    let next_visit = AtomicUsize::new(0);
    let abort = AtomicBool::new(false);
    let queue = (
        Mutex::new(SharedQueue {
            ready: std::collections::BTreeMap::new(),
            free_bufs: initial_bufs,
            closed: false,
        }),
        Condvar::new(),
    );

    let mut write_result: Result<u64> = Ok(0);

    std::thread::scope(|scope| {
        for _ in 0..workers {
            let policy = &policy;
            let next_visit = &next_visit;
            let abort = &abort;
            let queue = &queue;
            scope.spawn(move || {
                let _policy = policy.enter();
                let mut state = WorkerState::new();
                loop {
                    if abort.load(Ordering::Relaxed) {
                        return;
                    }
                    // Acquire a recycled output buffer BEFORE claiming a visit index.
                    // Because `max_inflight > workers`, the worker that claims
                    // `next_to_write` always already holds its buffer -> deadlock-free.
                    let mut buf = {
                        let (lock, cv) = queue;
                        let mut q = lock.lock().unwrap();
                        loop {
                            if q.closed || abort.load(Ordering::Relaxed) {
                                return;
                            }
                            if let Some(b) = q.free_bufs.pop() {
                                break b;
                            }
                            q = cv.wait(q).unwrap();
                        }
                    };

                    let idx = next_visit.fetch_add(1, Ordering::Relaxed);
                    if idx >= total_visits {
                        let (lock, cv) = queue;
                        let mut q = lock.lock().unwrap();
                        q.free_bufs.push(buf);
                        cv.notify_all();
                        return;
                    }

                    buf.clear();
                    let res = load_merged_block(snap, &visits[idx], lo, hi).map(|(blk, s, e)| {
                        let emitted =
                            state.format_block_range(snap, mode, rdf_type_id, &blk, s, e, &mut buf);
                        (buf, emitted)
                    });

                    let (lock, cv) = queue;
                    let mut q = lock.lock().unwrap();
                    q.ready.insert(idx, res);
                    cv.notify_all();
                }
            });
        }

        // Main thread: write formatted blocks in strict ascending visit order and recycle buffers.
        let mut total_emitted = 0u64;
        for expect in 0..total_visits {
            if let Err(e) = ctl.check() {
                abort.store(true, Ordering::Relaxed);
                let (lock, cv) = &queue;
                let mut q = lock.lock().unwrap();
                q.closed = true;
                cv.notify_all();
                write_result = Err(e);
                return;
            }
            let item = {
                let (lock, cv) = &queue;
                let mut q = lock.lock().unwrap();
                loop {
                    if let Some(res) = q.ready.remove(&expect) {
                        break res;
                    }
                    q = cv.wait(q).unwrap();
                }
            };
            match item {
                Ok((mut buf, emitted)) => {
                    if !buf.is_empty()
                        && let Err(e) = w.write_all(&buf)
                    {
                        abort.store(true, Ordering::Relaxed);
                        let (lock, cv) = &queue;
                        let mut q = lock.lock().unwrap();
                        q.closed = true;
                        cv.notify_all();
                        write_result = Err(e.into());
                        return;
                    }
                    total_emitted += emitted;
                    report(total_emitted);

                    // Cap recycled buffer capacity to avoid pinning an outlier huge block.
                    if buf.capacity() > (16 << 20) {
                        buf = Vec::with_capacity(1 << 20);
                    } else {
                        buf.clear();
                    }
                    let (lock, cv) = &queue;
                    let mut q = lock.lock().unwrap();
                    q.free_bufs.push(buf);
                    cv.notify_all();
                }
                Err(e) => {
                    abort.store(true, Ordering::Relaxed);
                    let (lock, cv) = &queue;
                    let mut q = lock.lock().unwrap();
                    q.closed = true;
                    cv.notify_all();
                    write_result = Err(e);
                    return;
                }
            }
        }
        write_result = Ok(total_emitted);
    });

    write_result
}

/// Fast single-threaded streaming path (used for small datasets, derived layers, or
/// huge uncommitted deltas). Still uses zero-alloc formatting, SWAR escaping, `HotTermCache`,
/// and batch-sorted `Vocab::get_sorted_in`.
#[allow(clippy::too_many_arguments)]
fn dump_sequential(
    snap: &Snapshot,
    mode: &FormatMode,
    rdf_type_id: Option<Id>,
    graph: Option<Id>,
    w: &mut impl Write,
    ctl: &Control,
    report: &impl Fn(u64),
) -> Result<u64> {
    let mut state = WorkerState::new();
    let mut out = Vec::with_capacity(256 << 10);
    let mut total_emitted = 0u64;
    let mut seen = 0u64;
    let mut next_report = PROGRESS_STRIDE;

    // Buffer standalone `Chunk::Row` items from delta/derived merges into small columnar batches
    // so they share the exact same block formatter.
    let mut row_cols: [Vec<u64>; 4] = std::array::from_fn(|_| Vec::new());

    let flush_rows = |state: &mut WorkerState,
                      row_cols: &mut [Vec<u64>; 4],
                      out: &mut Vec<u8>,
                      w: &mut dyn Write,
                      total_emitted: &mut u64|
     -> Result<()> {
        if row_cols[0].is_empty() {
            return Ok(());
        }
        let rows = row_cols[0].len();
        let taken: [Vec<u64>; 4] = std::array::from_fn(|c| std::mem::take(&mut row_cols[c]));
        let blk = Block::from_cols(taken, rows);
        out.clear();
        *total_emitted += state.format_block_range(snap, mode, rdf_type_id, &blk, 0, rows, out);
        if !out.is_empty() {
            w.write_all(out)?;
        }
        Ok(())
    };

    let prefix_buf: [u64; 1];
    let prefix: &[u64] = match graph {
        Some(g) => {
            prefix_buf = [g.0];
            &prefix_buf
        }
        None => &[],
    };

    snap.scan(Perm::Gspo, prefix, |chunk| {
        match chunk {
            Chunk::Block(blk, s, e) => {
                flush_rows(&mut state, &mut row_cols, &mut out, w, &mut total_emitted)?;
                let mut pos = s;
                while pos < e {
                    ctl.check()?;
                    let chunk_end = (pos + CHUNK_ROWS).min(e);
                    out.clear();
                    total_emitted += state.format_block_range(
                        snap,
                        mode,
                        rdf_type_id,
                        blk,
                        pos,
                        chunk_end,
                        &mut out,
                    );
                    if !out.is_empty() {
                        w.write_all(&out)?;
                    }
                    seen += (chunk_end - pos) as u64;
                    if seen >= next_report {
                        report(seen);
                        next_report = seen + PROGRESS_STRIDE;
                    }
                    pos = chunk_end;
                }
            }
            Chunk::Row(k) => {
                for c in 0..4 {
                    row_cols[c].push(k[c]);
                }
                seen += 1;
                if row_cols[0].len() >= CHUNK_ROWS {
                    ctl.check()?;
                    flush_rows(&mut state, &mut row_cols, &mut out, w, &mut total_emitted)?;
                    if seen >= next_report {
                        report(seen);
                        next_report = seen + PROGRESS_STRIDE;
                    }
                }
            }
        }
        Ok(true)
    })?;

    ctl.check()?;
    flush_rows(&mut state, &mut row_cols, &mut out, w, &mut total_emitted)?;
    Ok(total_emitted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::Source;
    use crate::jena_formats::{JenaFormat, RdfWriter};
    use crate::store::{Store, StoreOptions};
    use oxrdf::Literal;
    use oxrdfio::RdfFormat;
    use std::collections::BTreeSet;

    /// Reference single-quad N-Quads serialization via `oxttl`.
    fn reference_nquads(snap: &Snapshot) -> Vec<u8> {
        let mut ser = oxttl::NQuadsSerializer::new().for_writer(Vec::new());
        snap.for_each_quad(|q| {
            if let Some(quad) = snap.quad_to_terms(q) {
                ser.serialize_quad(&quad)?;
            }
            Ok(())
        })
        .unwrap();
        ser.finish()
    }

    fn reference_ntriples(snap: &Snapshot, graph: Option<Id>) -> Vec<u8> {
        let mut ser = oxttl::NTriplesSerializer::new().for_writer(Vec::new());
        let mut each = |q: &[Id; 4]| -> Result<()> {
            if let Some(quad) = snap.quad_to_terms(q) {
                ser.serialize_triple(oxrdf::TripleRef::new(
                    &quad.subject,
                    &quad.predicate,
                    &quad.object,
                ))?;
            }
            Ok(())
        };
        match graph {
            None => snap.for_each_quad(&mut each).unwrap(),
            Some(g) => snap.for_each_quad_in(&[g.0], &mut each).unwrap(),
        }
        ser.finish()
    }

    fn reference_jena(snap: &Snapshot, fmt: JenaFormat, quads: bool) -> Vec<u8> {
        let mut w = RdfWriter::new(fmt, Vec::new());
        snap.for_each_quad(|q| {
            if let Some(quad) = snap.quad_to_terms(q) {
                if quads {
                    w.quad(&quad)?;
                } else {
                    w.triple(&oxrdf::Triple::new(
                        quad.subject,
                        quad.predicate,
                        quad.object,
                    ))?;
                }
            }
            Ok(())
        })
        .unwrap();
        w.finish().unwrap()
    }

    #[test]
    fn swar_escaping_matches_oxrdf_for_all_bmp_and_astral_codepoints() {
        let mut buf = Vec::new();
        // Every single BMP code point (0x0000..=0xFFFF) + astral samples
        let points = (0u32..=0xFFFF)
            .chain([0x10000, 0x1F600, 0x1FFFE, 0x1FFFF, 0x10FFFF])
            .filter_map(char::from_u32);
        for c in points {
            let s = format!("prefix01234567{c}mid{c}suffix89");
            buf.clear();
            write_quoted_str_swar(&s, &mut buf);
            let expected = Literal::new_simple_literal(&s).to_string();
            assert_eq!(
                std::str::from_utf8(&buf).unwrap(),
                expected,
                "mismatch for U+{:04X}",
                c as u32
            );
        }
        // Lengths 0..=32 with escapes at every byte offset (tests SWAR alignment boundaries)
        for len in 0..=32 {
            for pos in 0..len {
                for ch in [
                    '"', '\\', '\n', '\r', '\t', '\u{0}', '\u{8}', '\u{c}', '\u{7f}', '\u{fffe}',
                    '\u{ffff}',
                ] {
                    let mut s = "a".repeat(pos);
                    s.push(ch);
                    while s.chars().count() < len {
                        s.push('b');
                    }
                    buf.clear();
                    write_quoted_str_swar(&s, &mut buf);
                    let expected = Literal::new_simple_literal(&s).to_string();
                    assert_eq!(std::str::from_utf8(&buf).unwrap(), expected);
                }
            }
        }
    }

    #[test]
    fn fast_dump_matches_reference_across_all_term_kinds_and_deltas() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            StoreOptions {
                bulk_threshold: 0,
                ..Default::default()
            },
        )
        .unwrap();
        store.set_prefix("ex", "http://example.org/").unwrap();
        store
            .set_prefix("xsd", "http://www.w3.org/2001/XMLSchema#")
            .unwrap();

        // Rich dataset covering inline types, FSST strings, long literals, escapes,
        // directional language tags, blank nodes, named graphs, and RDF 1.2 triple terms.
        let long_lit = "abcdefgh\"\\\n\t\r\u{0001}\u{007f}é😀".repeat(600);
        let mut trig = format!(
            r#"
            @prefix ex: <http://example.org/> .
            @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
            ex:s1 a ex:Person ;
                ex:plain "hello world" ;
                ex:esc "quote\" back\\ nl\n tab\t cr\r bs\b ff\f ctl\u0000\u001f\u007f nonchar\uFFFE\uFFFF" ;
                ex:lang "bonjour"@fr ;
                ex:dir "مرحبا"@ar--rtl ;
                ex:dir2 "hello"@en--ltr ;
                ex:int 42, -999999999999, 0 ;
                ex:noncanon "+42"^^xsd:integer, "01"^^xsd:integer ;
                ex:bool true, false ;
                ex:dec 1.5, -0.005, "42"^^xsd:decimal ;
                ex:dbl 2.5E0, "NaN"^^xsd:double, "INF"^^xsd:double, "-INF"^^xsd:double ;
                ex:date "2024-02-29"^^xsd:date, "2024-02-29Z"^^xsd:date ;
                ex:dt "2024-02-29T13:45:01.5+02:00"^^xsd:dateTime, "-0044-03-15T12:00:00Z"^^xsd:dateTime ;
                ex:custom "val"^^ex:MyType ;
                ex:bnode _:b1 ;
                ex:triple <<( ex:a ex:b "nested \"quoted\""@en )>> ;
                ex:deep <<( _:b1 ex:p <<( ex:x ex:y 7 )>> )>> .
            _:b1 ex:name "blank" .
            ex:g1 {{
                ex:s1 ex:inGraph "g1" .
                ex:s2 a ex:Place ; ex:score 10 .
            }}
            _:gb {{
                ex:s3 ex:inBlankGraph "yes" .
            }}
            "#
        );
        // Add a long literal (> HOT_MAX_ENTRY_BYTES) and enough quads to span multiple blocks
        // (BLOCK_ROWS = 32,768 -> 70,000 quads spans 3 blocks, exercising parallel workers!).
        trig.push_str(&format!(
            "ex:s1 ex:long \"{}\" .\n",
            long_lit
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\n")
                .replace('\r', "\\r")
                .replace('\t', "\\t")
                .replace('\u{0001}', "\\u0001")
                .replace('\u{007f}', "\\u007F")
        ));
        for i in 0..70_000u32 {
            trig.push_str(&format!("ex:e{i:06} ex:p {i} , \"v{i}\" .\n"));
        }
        store
            .load(&[Source::from_bytes(trig.into_bytes(), RdfFormat::TriG, None)])
            .unwrap();

        // Also apply a transactional delta (inserts + deletes + delta vocab) on top of the
        // Format 6 base blocks to verify merged parallel & sequential paths!
        crate::sparql::update::update(
            &store,
            "DELETE DATA { <http://example.org/e000010> <http://example.org/p> 10 } ; \
             INSERT DATA { \
               <http://example.org/delta_s> <http://example.org/delta_p> \"delta_val\"@en . \
               GRAPH <http://example.org/g1> { <http://example.org/delta_s> <http://example.org/p> 999 } \
             }",
            &Default::default(),
        )
        .unwrap();

        let snap = store.snapshot();
        let ctl = Control::none();
        let prefixes: Vec<(String, String)> = store.prefixes().into_iter().collect();

        // 1. N-Quads: byte-for-byte identical to oxttl (both parallel and sequential)
        let expected_nq = reference_nquads(&snap);
        for parallel in [false, true] {
            let mut got = Vec::new();
            let count = dump_snapshot_format(
                &snap,
                &mut got,
                DumpOptions {
                    format: DumpFormat::NQuads,
                    graph: None,
                    parallel,
                },
                &ctl,
            )
            .unwrap();
            assert_eq!(count, snap.len());
            assert_eq!(got, expected_nq, "N-Quads mismatch (parallel={parallel})");
        }

        // 2. N-Triples (merged + single-graph): byte-for-byte identical to oxttl
        let expected_nt = reference_ntriples(&snap, None);
        for parallel in [false, true] {
            let mut got = Vec::new();
            let count = dump_snapshot_format(
                &snap,
                &mut got,
                DumpOptions {
                    format: DumpFormat::NTriples,
                    graph: None,
                    parallel,
                },
                &ctl,
            )
            .unwrap();
            assert_eq!(count, snap.len());
            assert_eq!(got, expected_nt, "N-Triples mismatch (parallel={parallel})");
        }

        let expected_nt_def = reference_ntriples(&snap, Some(Id::DEFAULT_GRAPH));
        let mut got_def = Vec::new();
        dump_snapshot_format(
            &snap,
            &mut got_def,
            DumpOptions {
                format: DumpFormat::NTriples,
                graph: Some(Id::DEFAULT_GRAPH),
                parallel: true,
            },
            &ctl,
        )
        .unwrap();
        assert_eq!(got_def, expected_nt_def, "Default-graph N-Triples mismatch");

        // 3. RDF-Thrift & RDF-Protobuf: byte-for-byte identical to RdfWriter
        for (fmt, jena) in [
            (DumpFormat::Thrift { quads: true }, JenaFormat::Thrift),
            (DumpFormat::Thrift { quads: false }, JenaFormat::Thrift),
            (DumpFormat::Protobuf { quads: true }, JenaFormat::Protobuf),
            (DumpFormat::Protobuf { quads: false }, JenaFormat::Protobuf),
        ] {
            let quads = matches!(
                fmt,
                DumpFormat::Thrift { quads: true } | DumpFormat::Protobuf { quads: true }
            );
            let expected = reference_jena(&snap, jena, quads);
            for parallel in [false, true] {
                let mut got = Vec::new();
                let count = dump_snapshot_format(
                    &snap,
                    &mut got,
                    DumpOptions {
                        format: fmt,
                        graph: None,
                        parallel,
                    },
                    &ctl,
                )
                .unwrap();
                assert_eq!(count, snap.len());
                assert_eq!(got, expected, "{fmt:?} mismatch (parallel={parallel})");
            }
        }

        // 4. TriG & Turtle: parse back with oxttl and verify exact quad/triple set parity!
        let expected_quads: BTreeSet<String> = oxttl::NQuadsParser::new()
            .for_slice(&expected_nq)
            .map(|r| r.unwrap().to_string())
            .collect();
        for parallel in [false, true] {
            let mut trig_out = Vec::new();
            let count = dump_snapshot_format(
                &snap,
                &mut trig_out,
                DumpOptions {
                    format: DumpFormat::TriG {
                        prefixes: &prefixes,
                    },
                    graph: None,
                    parallel,
                },
                &ctl,
            )
            .unwrap();
            assert_eq!(count, snap.len());
            let parsed: BTreeSet<String> = oxttl::TriGParser::new()
                .for_slice(&trig_out)
                .map(|r| r.unwrap().to_string())
                .collect();
            assert_eq!(
                parsed, expected_quads,
                "TriG roundtrip mismatch (parallel={parallel})"
            );
        }

        let expected_def_triples: BTreeSet<String> = oxttl::NTriplesParser::new()
            .for_slice(&expected_nt_def)
            .map(|r| r.unwrap().to_string())
            .collect();
        for parallel in [false, true] {
            let mut ttl_out = Vec::new();
            dump_snapshot_format(
                &snap,
                &mut ttl_out,
                DumpOptions {
                    format: DumpFormat::Turtle {
                        prefixes: &prefixes,
                    },
                    graph: Some(Id::DEFAULT_GRAPH),
                    parallel,
                },
                &ctl,
            )
            .unwrap();
            let parsed: BTreeSet<String> = oxttl::TurtleParser::new()
                .for_slice(&ttl_out)
                .map(|r| r.unwrap().to_string())
                .collect();
            assert_eq!(
                parsed, expected_def_triples,
                "Turtle roundtrip mismatch (parallel={parallel})"
            );
            // Verify prefixes and shorthand syntax are actually emitted
            let text = std::str::from_utf8(&ttl_out).unwrap();
            assert!(text.contains("@prefix ex: <http://example.org/> ."));
            assert!(text.contains("ex:s1 "));
            assert!(text.contains("a ex:Person"));
        }
    }
}
