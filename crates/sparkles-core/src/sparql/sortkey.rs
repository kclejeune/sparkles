//! ORDER BY sort keys and the bounded top-k heap.
//!
//! A [`SortKey`] is one ORDER BY key of one row, classified once so that comparing two
//! keys is cheap. It reproduces [`order_cmp`] for every pair of values, not just on
//! average: two keys of different classes compare by class, which is the order that
//! `order_cmp` gives values of different kinds and literal families, and two keys of the
//! same class compare by a precomputed primitive (an exact decimal, a double, a string or
//! a boolean) whenever that primitive alone decides the result. Every other pair is
//! handed to `order_cmp` on the original values. That covers equal numbers of different
//! types, NaN and signed zeros, dates, times and durations (whose order is partial),
//! composite literals, triple terms and other literals. A sort that uses these keys
//! therefore makes the same decisions as one that uses `order_cmp`, and it produces the
//! same output with the same algorithm, whether or not the values are totally ordered.
//!
//! [`TopK`] keeps the best `k` entries of a sequence under the composite order of several
//! keys, ties broken by arrival. Eager and cursor execution feed it the same rows in the
//! same order and therefore end in the same state. When the values are totally ordered
//! that state is the first `k` rows of the full sort. When they are not, for example with
//! dates with and without a timezone close to each other, no sort is defined by the data,
//! and the heap still gives every execution mode and batch size the same answer.

use super::ctx::Ctx;
use super::exprcache::Column;
use super::value::{Value, order_cmp};
use crate::error::Result;
use crate::id::{Id, Tag, unpack_decimal};
use rayon::slice::ParallelSliceMut;
use std::cmp::Ordering;

/// Minimum row count for which the full `ORDER BY` radix fast path is attempted.
pub const RADIX_THRESHOLD: usize = 4_096;

/// Cancellation polling stride (in rows or sift steps) across key extraction, histogram,
/// scatter, run-scan, and tie-break passes.
const RADIX_CHECK_INTERVAL: usize = 4_096;

const NULL: u8 = 0;
const BNODE: u8 = 1;
const IRI: u8 = 2;
/// Literals take the classes `LITERAL + rank`, in the order of `order_cmp`'s fallback.
const LITERAL: u8 = 3;
const TRIPLE: u8 = 14;

/// What decides the order of two keys of the same class without the values.
#[derive(Clone, Copy, Debug)]
enum Prim {
    /// Only `order_cmp` decides (and nothing to decide for the unbound class).
    Plain,
    /// The string of an IRI, a blank node or an `xsd:string` decides completely.
    Text,
    /// The ordinal of an IRI in the heap's base vocabulary. The decoded value
    /// still decides comparisons with IRIs from other vocabularies.
    BaseIri(u64),
    /// A language-tagged string orders by its lexical form, then by its tag as written.
    Lang,
    /// An `xsd:integer` or `xsd:decimal` in units of 10⁻¹⁸ (exact), and whether it is a
    /// decimal. Different values decide; equal values of one type are the same value.
    Exact(i128, bool),
    /// An `xsd:double` or `xsd:float` widened to `f64`, and whether it is a float.
    /// Different values decide. Equal nonzero values of one type are the same value.
    Approx(f64, bool),
    Bool(bool),
}

/// One ORDER BY key of one row (see the module documentation).
#[derive(Clone, Debug)]
pub struct SortKey {
    class: u8,
    prim: Prim,
    value: Option<Value>,
}

impl SortKey {
    /// The key of an unbound variable or an expression error.
    pub const NULL: SortKey = SortKey {
        class: NULL,
        prim: Prim::Plain,
        value: None,
    };

    pub fn new(value: Option<Value>) -> SortKey {
        let Some(v) = value else {
            return SortKey::NULL;
        };
        let (class, prim) = classify(&v);
        SortKey {
            class,
            prim,
            value: Some(v),
        }
    }

    pub(super) fn with_base_iri(mut self, id: u64) -> Self {
        if self.class == IRI {
            self.prim = Prim::BaseIri(id);
        }
        self
    }

    /// Whether the key's value is of a kind on which the order is total (see
    /// [`totally_ordered`]).
    pub fn totally_ordered(&self) -> bool {
        totally_ordered(self.value.as_ref())
    }

    /// Bytes this key keeps beyond its own size, for memory accounting.
    pub fn payload_bytes(&self) -> u64 {
        match &self.value {
            Some(Value::Iri(s) | Value::BNode(s) | Value::Str(s)) => s.len() as u64 + 64,
            Some(Value::Lang(s, lang) | Value::LangDir(s, lang, _)) => {
                (s.len() + lang.len()) as u64 + 128
            }
            Some(Value::Other { lex, dt }) => (lex.len() + dt.len()) as u64 + 128,
            Some(Value::BigInteger(i)) => i.heap_bytes() + 32,
            Some(Value::BigDecimal(d)) => d.heap_bytes() + 32,
            Some(Value::Triple(triple)) => super::graph_triple_bytes(triple),
            _ => 0,
        }
    }

    /// The order of [`order_cmp`] on the two values (ascending).
    #[inline]
    #[allow(clippy::should_implement_trait)]
    pub fn cmp(&self, other: &SortKey) -> Ordering {
        if self.class != other.class {
            return self.class.cmp(&other.class);
        }
        decide(self.class, self.prim, other.prim, &self.value, &other.value)
            .unwrap_or_else(|| order_cmp(self.value.as_ref(), other.value.as_ref()))
    }
}

/// The class and primitive of a value (see [`SortKey`]).
fn classify(v: &Value) -> (u8, Prim) {
    match v {
        Value::BNode(_) => (BNODE, Prim::Text),
        Value::Iri(_) => (IRI, Prim::Text),
        Value::Triple(_) => (TRIPLE, Prim::Plain),
        Value::Str(_) => (LITERAL, Prim::Text),
        Value::Lang(..) => (LITERAL + 1, Prim::Lang),
        Value::Integer(i) => (
            LITERAL + 2,
            Prim::Exact(i128::from(i64::from(*i)) * 1_000_000_000_000_000_000, false),
        ),
        Value::Decimal(d) => (
            LITERAL + 2,
            Prim::Exact(i128::from_be_bytes(d.to_be_bytes()), true),
        ),
        Value::BigInteger(_) | Value::BigDecimal(_) => (LITERAL + 2, Prim::Plain),
        Value::Float(f) => (LITERAL + 2, Prim::Approx(f64::from(f32::from(*f)), true)),
        Value::Double(d) => (LITERAL + 2, Prim::Approx(f64::from(*d), false)),
        Value::Bool(b) => (LITERAL + 3, Prim::Bool(*b)),
        Value::DateTime(_) => (LITERAL + 4, Prim::Plain),
        Value::Date(_) => (LITERAL + 5, Prim::Plain),
        Value::Time(_) => (LITERAL + 6, Prim::Plain),
        Value::Duration(_) | Value::YearMonth(_) | Value::DayTime(_) => (LITERAL + 7, Prim::Plain),
        Value::Other { dt, .. } if &**dt == super::cdt::LIST => (LITERAL + 8, Prim::Plain),
        Value::Other { dt, .. } if &**dt == super::cdt::MAP => (LITERAL + 9, Prim::Plain),
        Value::LangDir(..) | Value::Other { .. } => (LITERAL + 10, Prim::Plain),
    }
}

/// The order of two values of one class when their primitives decide it.
#[inline]
fn decide(class: u8, a: Prim, b: Prim, va: &Option<Value>, vb: &Option<Value>) -> Option<Ordering> {
    match (a, b) {
        _ if class == NULL => Some(Ordering::Equal),
        (Prim::Text, Prim::Text) => Some(text(va).cmp(text(vb))),
        (Prim::BaseIri(x), Prim::BaseIri(y)) => Some(x.cmp(&y)),
        (Prim::Lang, Prim::Lang) => match (va, vb) {
            (Some(Value::Lang(x, lx)), Some(Value::Lang(y, ly))) => Some(
                x.cmp(y)
                    .then_with(|| super::value::cmp_ascii_ci(lx, ly))
                    .then_with(|| lx.cmp(ly)),
            ),
            _ => None,
        },
        (Prim::Exact(x, dx), Prim::Exact(y, dy)) => (x != y || dx == dy).then(|| x.cmp(&y)),
        (Prim::Approx(x, fx), Prim::Approx(y, fy)) => {
            if x < y {
                Some(Ordering::Less)
            } else if x > y {
                Some(Ordering::Greater)
            } else {
                (x == y && x != 0.0 && fx == fy).then_some(Ordering::Equal)
            }
        }
        (Prim::Bool(x), Prim::Bool(y)) => Some(x.cmp(&y)),
        _ => None,
    }
}

fn text(v: &Option<Value>) -> &str {
    match v {
        Some(Value::Iri(s) | Value::BNode(s) | Value::Str(s)) => s,
        _ => "",
    }
}

/// The composite order of several keys, each ascending or descending.
#[inline]
/// Whether a value belongs to the kinds on which [`order_cmp`] is a total order: unbound,
/// blank nodes, IRIs, strings, language-tagged strings, integers, decimals, booleans and
/// floats and doubles other than NaN. Dates, times and durations are only partially
/// ordered, and the remaining kinds are left out to be safe. A sort or selection that
/// needs a total order checks its values with this first.
pub fn totally_ordered(v: Option<&Value>) -> bool {
    match v {
        None => true,
        Some(
            Value::BNode(_)
            | Value::Iri(_)
            | Value::Str(_)
            | Value::Lang(..)
            | Value::Integer(_)
            | Value::BigInteger(_)
            | Value::Decimal(_)
            | Value::BigDecimal(_)
            | Value::Bool(_),
        ) => true,
        Some(Value::Float(f)) => !f32::from(*f).is_nan(),
        Some(Value::Double(d)) => !f64::from(*d).is_nan(),
        Some(_) => false,
    }
}

pub fn cmp_keys(a: &[SortKey], b: &[SortKey], asc: &[bool]) -> Ordering {
    for ((x, y), up) in a.iter().zip(b).zip(asc) {
        let o = x.cmp(y);
        if o != Ordering::Equal {
            return if *up { o } else { o.reverse() };
        }
    }
    Ordering::Equal
}

/// The order of the first key alone, ascending or descending.
#[inline]
fn cmp_first(a: &SortKey, b: &SortKey, asc: bool) -> Ordering {
    let o = a.cmp(b);
    if asc { o } else { o.reverse() }
}

/// The positions `0..n` sorted by `cmp`, ties by position, with the parallel merge sort
/// that the full ORDER BY uses. Eager and cursor execution both sort through here, so
/// they make the same comparisons in the same order.
pub fn sort_positions(n: usize, cmp: impl Fn(usize, usize) -> Ordering + Sync) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..n).collect();
    idx.par_sort_by(|&a, &b| cmp(a, b).then(a.cmp(&b)));
    idx
}

#[derive(Clone, Copy)]
struct RadixEntry {
    key: u64,
    pos: u32,
}

/// Strictly order-preserving `i64 -> u64` key reserving `0` for `UNDEF`.
///
/// `i64::MIN` maps to `1`, and `i64::MAX - 1` / `i64::MAX` both saturate to `u64::MAX`
/// (which preserves weak monotonicity and is resolved by the tie-break pass whenever
/// `i64::MAX` is present).
#[inline]
fn i64_to_order_key(v: i64) -> u64 {
    ((v as u64) ^ (1u64 << 63)).saturating_add(1)
}

/// Strictly order-preserving `f64 -> u64` key matching SPARQL `order_cmp` for
/// homogeneous `xsd:double` / `xsd:float` columns, with `0` reserved for `UNDEF`.
///
/// Ordering: `UNDEF (0) < -INF (0x000f_ffff_ffff_ffff) < negative < -0.0
/// (0x7fff_ffff_ffff_ffff) < +0.0 (0x8000_0000_0000_0000) < positive < +INF
/// (0xfff0_0000_0000_0000) < NaN (u64::MAX)`.
///
/// `-0.0` precedes `+0.0` because `order_cmp` breaks numeric ties by canonical lexical
/// form (`"-0"` < `"0"`).
#[inline]
fn f64_to_order_key(f: f64) -> u64 {
    if f.is_nan() {
        u64::MAX
    } else {
        let bits = f.to_bits();
        if (bits >> 63) != 0 {
            !bits
        } else {
            bits | (1u64 << 63)
        }
    }
}

/// Weakly monotonic `i128 -> u64` key with `0` strictly reserved for `UNDEF`.
///
/// Because IEEE-754 round-to-nearest-even is monotonic (`a < b => (a as f64) <= (b as f64)`),
/// `key(a) < key(b)` strictly implies `a < b`. Any values that round to the same `f64`
/// fall into the same bucket and are ordered by the exact tie-break pass.
#[inline]
fn i128_to_coarse_order_key(v: i128) -> u64 {
    f64_to_order_key(v as f64)
}

#[inline]
fn bool_to_order_key(b: bool) -> u64 {
    1 + u64::from(b)
}

/// Weakly monotonic 8-byte big-endian UTF-8 prefix key.
#[inline]
fn str_prefix_order_key(s: &str) -> u64 {
    let bytes = s.as_bytes();
    let mut buf = [0u8; 8];
    let len = bytes.len().min(8);
    buf[..len].copy_from_slice(&bytes[..len]);
    u64::from_be_bytes(buf)
}

#[inline]
fn temporal_instant(be: [u8; 18]) -> i128 {
    let mut raw = [0u8; 16];
    raw.copy_from_slice(&be[..16]);
    i128::from_be_bytes(raw)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ValueDomain {
    UndefOnly,
    Int,
    Double,
    Float,
    Decimal,
    Bool,
    DateTime,
    Date,
    Time,
    Str,
    Iri,
    BNode,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKeyDomain {
    UndefOnly,
    Int,
    Double,
    Float,
    Decimal,
    Bool,
    DateTime,
    Date,
    Time,
    BaseIri,
    Str,
    Iri,
    BNode,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IdDomain {
    UndefOnly,
    Int,
    Double,
    Bool,
    Decimal,
    DateTime { tz: u64 },
    Date { tz: u64 },
}

/// Extract order-preserving `u64` keys for one `Column<Option<Value>>` into `entries`.
///
/// Returns `Ok(Some(strict))` if the column is homogeneous (plus optional `UNDEF`) and
/// mapped cleanly, where `strict` indicates whether equal `u64` keys guarantee primary-key
/// equality under `order_cmp`. Returns `Ok(None)` when the column is heterogeneous or
/// contains values that require the general comparator.
fn extract_value_keys(
    ctx: &Ctx,
    col: &Column<Option<Value>>,
    asc: bool,
    entries: &mut [RadixEntry],
) -> Result<Option<bool>> {
    let flip = if asc { 0u64 } else { u64::MAX };
    let mut domain = ValueDomain::UndefOnly;
    let mut saw_i64_max = false;

    for chunk in entries.chunks_mut(RADIX_CHECK_INTERVAL) {
        ctx.check()?;
        for entry in chunk {
            let raw_key = match col.get(entry.pos as usize) {
                None => 0u64,
                Some(Value::Integer(i)) => {
                    if domain == ValueDomain::UndefOnly {
                        domain = ValueDomain::Int;
                    } else if domain != ValueDomain::Int {
                        return Ok(None);
                    }
                    let v = i64::from(*i);
                    if v == i64::MAX {
                        saw_i64_max = true;
                    }
                    i64_to_order_key(v)
                }
                Some(Value::Double(d)) => {
                    if domain == ValueDomain::UndefOnly {
                        domain = ValueDomain::Double;
                    } else if domain != ValueDomain::Double {
                        return Ok(None);
                    }
                    f64_to_order_key(f64::from(*d))
                }
                Some(Value::Float(f)) => {
                    if domain == ValueDomain::UndefOnly {
                        domain = ValueDomain::Float;
                    } else if domain != ValueDomain::Float {
                        return Ok(None);
                    }
                    f64_to_order_key(f64::from(f32::from(*f)))
                }
                Some(Value::Decimal(d)) => {
                    if domain == ValueDomain::UndefOnly {
                        domain = ValueDomain::Decimal;
                    } else if domain != ValueDomain::Decimal {
                        return Ok(None);
                    }
                    i128_to_coarse_order_key(i128::from_be_bytes(d.to_be_bytes()))
                }
                Some(Value::Bool(b)) => {
                    if domain == ValueDomain::UndefOnly {
                        domain = ValueDomain::Bool;
                    } else if domain != ValueDomain::Bool {
                        return Ok(None);
                    }
                    bool_to_order_key(*b)
                }
                Some(Value::DateTime(dt)) => {
                    if domain == ValueDomain::UndefOnly {
                        domain = ValueDomain::DateTime;
                    } else if domain != ValueDomain::DateTime {
                        return Ok(None);
                    }
                    i128_to_coarse_order_key(temporal_instant(dt.to_be_bytes()))
                }
                Some(Value::Date(d)) => {
                    if domain == ValueDomain::UndefOnly {
                        domain = ValueDomain::Date;
                    } else if domain != ValueDomain::Date {
                        return Ok(None);
                    }
                    i128_to_coarse_order_key(temporal_instant(d.to_be_bytes()))
                }
                Some(Value::Time(t)) => {
                    if domain == ValueDomain::UndefOnly {
                        domain = ValueDomain::Time;
                    } else if domain != ValueDomain::Time {
                        return Ok(None);
                    }
                    i128_to_coarse_order_key(temporal_instant(t.to_be_bytes()))
                }
                Some(Value::Str(s)) => {
                    if domain == ValueDomain::UndefOnly {
                        domain = ValueDomain::Str;
                    } else if domain != ValueDomain::Str {
                        return Ok(None);
                    }
                    str_prefix_order_key(s)
                }
                Some(Value::Iri(s)) => {
                    if domain == ValueDomain::UndefOnly {
                        domain = ValueDomain::Iri;
                    } else if domain != ValueDomain::Iri {
                        return Ok(None);
                    }
                    str_prefix_order_key(s)
                }
                Some(Value::BNode(s)) => {
                    if domain == ValueDomain::UndefOnly {
                        domain = ValueDomain::BNode;
                    } else if domain != ValueDomain::BNode {
                        return Ok(None);
                    }
                    str_prefix_order_key(s)
                }
                Some(_) => return Ok(None),
            };
            entry.key = raw_key ^ flip;
        }
    }

    let strict = match domain {
        ValueDomain::UndefOnly | ValueDomain::Double | ValueDomain::Float | ValueDomain::Bool => {
            true
        }
        ValueDomain::Int => !saw_i64_max,
        ValueDomain::Decimal
        | ValueDomain::DateTime
        | ValueDomain::Date
        | ValueDomain::Time
        | ValueDomain::Str
        | ValueDomain::Iri
        | ValueDomain::BNode => false,
    };
    Ok(Some(strict))
}

/// Extract order-preserving `u64` keys for key column `key_idx` of `keys: &[&[SortKey]]`.
fn extract_sortkey_keys(
    ctx: &Ctx,
    keys: &[&[SortKey]],
    key_idx: usize,
    asc: bool,
    entries: &mut [RadixEntry],
) -> Result<Option<bool>> {
    let flip = if asc { 0u64 } else { u64::MAX };
    let mut domain = SortKeyDomain::UndefOnly;
    let mut saw_saturated = false;

    for chunk in entries.chunks_mut(RADIX_CHECK_INTERVAL) {
        ctx.check()?;
        for entry in chunk {
            let sk = &keys[entry.pos as usize][key_idx];
            let raw_key = if sk.class == NULL {
                0u64
            } else {
                match (sk.prim, &sk.value) {
                    (Prim::BaseIri(id), _) => {
                        if domain == SortKeyDomain::UndefOnly {
                            domain = SortKeyDomain::BaseIri;
                        } else if domain != SortKeyDomain::BaseIri {
                            return Ok(None);
                        }
                        if id == u64::MAX {
                            saw_saturated = true;
                        }
                        id.saturating_add(1)
                    }
                    (_, Some(Value::Integer(i))) => {
                        if domain == SortKeyDomain::UndefOnly {
                            domain = SortKeyDomain::Int;
                        } else if domain != SortKeyDomain::Int {
                            return Ok(None);
                        }
                        let v = i64::from(*i);
                        if v == i64::MAX {
                            saw_saturated = true;
                        }
                        i64_to_order_key(v)
                    }
                    (_, Some(Value::Double(d))) => {
                        if domain == SortKeyDomain::UndefOnly {
                            domain = SortKeyDomain::Double;
                        } else if domain != SortKeyDomain::Double {
                            return Ok(None);
                        }
                        f64_to_order_key(f64::from(*d))
                    }
                    (_, Some(Value::Float(f))) => {
                        if domain == SortKeyDomain::UndefOnly {
                            domain = SortKeyDomain::Float;
                        } else if domain != SortKeyDomain::Float {
                            return Ok(None);
                        }
                        f64_to_order_key(f64::from(f32::from(*f)))
                    }
                    (_, Some(Value::Decimal(d))) => {
                        if domain == SortKeyDomain::UndefOnly {
                            domain = SortKeyDomain::Decimal;
                        } else if domain != SortKeyDomain::Decimal {
                            return Ok(None);
                        }
                        i128_to_coarse_order_key(i128::from_be_bytes(d.to_be_bytes()))
                    }
                    (_, Some(Value::Bool(b))) => {
                        if domain == SortKeyDomain::UndefOnly {
                            domain = SortKeyDomain::Bool;
                        } else if domain != SortKeyDomain::Bool {
                            return Ok(None);
                        }
                        bool_to_order_key(*b)
                    }
                    (_, Some(Value::DateTime(dt))) => {
                        if domain == SortKeyDomain::UndefOnly {
                            domain = SortKeyDomain::DateTime;
                        } else if domain != SortKeyDomain::DateTime {
                            return Ok(None);
                        }
                        i128_to_coarse_order_key(temporal_instant(dt.to_be_bytes()))
                    }
                    (_, Some(Value::Date(d))) => {
                        if domain == SortKeyDomain::UndefOnly {
                            domain = SortKeyDomain::Date;
                        } else if domain != SortKeyDomain::Date {
                            return Ok(None);
                        }
                        i128_to_coarse_order_key(temporal_instant(d.to_be_bytes()))
                    }
                    (_, Some(Value::Time(t))) => {
                        if domain == SortKeyDomain::UndefOnly {
                            domain = SortKeyDomain::Time;
                        } else if domain != SortKeyDomain::Time {
                            return Ok(None);
                        }
                        i128_to_coarse_order_key(temporal_instant(t.to_be_bytes()))
                    }
                    (_, Some(Value::Str(s))) => {
                        if domain == SortKeyDomain::UndefOnly {
                            domain = SortKeyDomain::Str;
                        } else if domain != SortKeyDomain::Str {
                            return Ok(None);
                        }
                        str_prefix_order_key(s)
                    }
                    (_, Some(Value::Iri(s))) => {
                        if domain == SortKeyDomain::UndefOnly {
                            domain = SortKeyDomain::Iri;
                        } else if domain != SortKeyDomain::Iri {
                            return Ok(None);
                        }
                        str_prefix_order_key(s)
                    }
                    (_, Some(Value::BNode(s))) => {
                        if domain == SortKeyDomain::UndefOnly {
                            domain = SortKeyDomain::BNode;
                        } else if domain != SortKeyDomain::BNode {
                            return Ok(None);
                        }
                        str_prefix_order_key(s)
                    }
                    _ => return Ok(None),
                }
            };
            entry.key = raw_key ^ flip;
        }
    }

    let strict = match domain {
        SortKeyDomain::UndefOnly
        | SortKeyDomain::Double
        | SortKeyDomain::Float
        | SortKeyDomain::Bool => true,
        SortKeyDomain::Int | SortKeyDomain::BaseIri => !saw_saturated,
        SortKeyDomain::Decimal
        | SortKeyDomain::DateTime
        | SortKeyDomain::Date
        | SortKeyDomain::Time
        | SortKeyDomain::Str
        | SortKeyDomain::Iri
        | SortKeyDomain::BNode => false,
    };
    Ok(Some(strict))
}

/// Stable 8-bit LSD radix sort on `(u64, u32)` with single-pass histogramming,
/// constant-byte skipping, and bounded cancellation polling.
///
/// Returns `Ok(true)` if the sorted output resides in `dst`, or `Ok(false)` if it
/// resides in `src`.
fn lsd_radix_sort(ctx: &Ctx, src: &mut [RadixEntry], dst: &mut [RadixEntry]) -> Result<bool> {
    let n = src.len();
    debug_assert_eq!(n, dst.len());
    if n <= 1 {
        return Ok(false);
    }

    // Single pass over `src` builds all 8 byte histograms at once.
    let mut counts = [[0u32; 256]; 8];
    for chunk in src.chunks(RADIX_CHECK_INTERVAL) {
        ctx.check()?;
        for entry in chunk {
            let k = entry.key;
            counts[0][(k & 0xFF) as usize] += 1;
            counts[1][((k >> 8) & 0xFF) as usize] += 1;
            counts[2][((k >> 16) & 0xFF) as usize] += 1;
            counts[3][((k >> 24) & 0xFF) as usize] += 1;
            counts[4][((k >> 32) & 0xFF) as usize] += 1;
            counts[5][((k >> 40) & 0xFF) as usize] += 1;
            counts[6][((k >> 48) & 0xFF) as usize] += 1;
            counts[7][((k >> 56) & 0xFF) as usize] += 1;
        }
    }

    let first_key = src[0].key;
    let n_u32 = n as u32;
    let mut in_dst = false;

    for (byte_idx, hist) in counts.iter().enumerate() {
        let shift = byte_idx * 8;
        let first_bucket = ((first_key >> shift) & 0xFF) as usize;
        // Skip constant bytes (all entries fall in one bucket).
        if hist[first_bucket] == n_u32 {
            continue;
        }

        let mut offsets = [0usize; 256];
        let mut sum = 0usize;
        for (slot, &c) in offsets.iter_mut().zip(hist.iter()) {
            *slot = sum;
            sum += c as usize;
        }

        let (from, to): (&[RadixEntry], &mut [RadixEntry]) =
            if in_dst { (dst, src) } else { (src, dst) };

        for chunk in from.chunks(RADIX_CHECK_INTERVAL) {
            ctx.check()?;
            for &entry in chunk {
                let bucket = ((entry.key >> shift) & 0xFF) as usize;
                let pos = offsets[bucket];
                offsets[bucket] = pos + 1;
                to[pos] = entry;
            }
        }
        in_dst = !in_dst;
    }

    Ok(in_dst)
}

/// In-place, zero-allocation heapsort on `run` with bounded cancellation polling every
/// [`RADIX_CHECK_INTERVAL`] sift steps.
///
/// `cmp` must break ties by [`RadixEntry::pos`] so the order is total and matches
/// stable comparison sort without allocating an auxiliary merge buffer.
fn heapsort_entries_fallible<F>(ctx: &Ctx, run: &mut [RadixEntry], cmp: &F) -> Result<()>
where
    F: Fn(&RadixEntry, &RadixEntry) -> Ordering,
{
    let n = run.len();
    if n < 2 {
        return Ok(());
    }

    // Linear orderedness check with bounded cancellation polling: preserves O(N)
    // behavior on already-ordered or identical equal-key runs with zero allocation.
    let mut ordered = true;
    for (idx, w) in run.windows(2).enumerate() {
        if idx.is_multiple_of(RADIX_CHECK_INTERVAL) {
            ctx.check()?;
        }
        if cmp(&w[0], &w[1]) == Ordering::Greater {
            ordered = false;
            break;
        }
    }
    if ordered {
        return Ok(());
    }

    let mut steps = 0usize;

    let sift_down =
        |slice: &mut [RadixEntry], mut root: usize, end: usize, steps: &mut usize| -> Result<()> {
            loop {
                *steps += 1;
                if (*steps).is_multiple_of(RADIX_CHECK_INTERVAL) {
                    ctx.check()?;
                }
                let left = 2 * root + 1;
                if left >= end {
                    break;
                }
                let right = left + 1;
                let mut swap = root;
                if cmp(&slice[swap], &slice[left]) == Ordering::Less {
                    swap = left;
                }
                if right < end && cmp(&slice[swap], &slice[right]) == Ordering::Less {
                    swap = right;
                }
                if swap == root {
                    break;
                }
                slice.swap(root, swap);
                root = swap;
            }
            Ok(())
        };

    for start in (0..n / 2).rev() {
        sift_down(run, start, n, &mut steps)?;
    }
    for end in (1..n).rev() {
        run.swap(0, end);
        sift_down(run, 0, end, &mut steps)?;
    }
    Ok(())
}

/// Resolve equal-key runs after radix sorting, recursing onto subsequent radix-eligible
/// sort keys when a strict-key run is large, or sorting runs in place with the exact
/// comparator (zero extra heap allocation and bounded cancellation polling).
#[allow(clippy::too_many_arguments)]
fn resolve_radix_runs<E, F>(
    ctx: &Ctx,
    sorted: &mut [RadixEntry],
    scratch: &mut [RadixEntry],
    key_idx: usize,
    strict: bool,
    num_keys: usize,
    extract_next: &E,
    cmp: &F,
) -> Result<()>
where
    E: Fn(&Ctx, usize, &mut [RadixEntry]) -> Result<Option<bool>>,
    F: Fn(usize, usize) -> Ordering + Sync,
{
    if strict && key_idx + 1 >= num_keys {
        return Ok(());
    }

    let n = sorted.len();
    let mut i = 0usize;
    let mut next_check = RADIX_CHECK_INTERVAL;

    while i < n {
        if i >= next_check {
            ctx.check()?;
            next_check = i.saturating_add(RADIX_CHECK_INTERVAL);
        }
        let run_key = sorted[i].key;
        let start = i;
        i += 1;
        while i < n && sorted[i].key == run_key {
            if i >= next_check {
                ctx.check()?;
                next_check = i.saturating_add(RADIX_CHECK_INTERVAL);
            }
            i += 1;
        }
        let run_len = i - start;
        if run_len < 2 {
            continue;
        }

        // For large runs where all rows are strictly equal on `key_idx`, recursively
        // radix-sort on `key_idx + 1` reusing the already-charged scratch slice.
        if strict
            && key_idx + 1 < num_keys
            && run_len >= RADIX_THRESHOLD
            && let Some(next_strict) = extract_next(ctx, key_idx + 1, &mut sorted[start..i])?
        {
            let in_dst = lsd_radix_sort(ctx, &mut sorted[start..i], &mut scratch[start..i])?;
            if in_dst {
                for (dst_chunk, src_chunk) in sorted[start..i]
                    .chunks_mut(RADIX_CHECK_INTERVAL)
                    .zip(scratch[start..i].chunks(RADIX_CHECK_INTERVAL))
                {
                    ctx.check()?;
                    dst_chunk.copy_from_slice(src_chunk);
                }
            }
            resolve_radix_runs(
                ctx,
                &mut sorted[start..i],
                &mut scratch[start..i],
                key_idx + 1,
                next_strict,
                num_keys,
                extract_next,
                cmp,
            )?;
            continue;
        }

        let run = &mut sorted[start..i];
        let entry_cmp = |a: &RadixEntry, b: &RadixEntry| {
            cmp(a.pos as usize, b.pos as usize).then(a.pos.cmp(&b.pos))
        };
        if run_len >= RADIX_CHECK_INTERVAL {
            heapsort_entries_fallible(ctx, run, &entry_cmp)?;
        } else {
            run.sort_unstable_by(entry_cmp);
        }
    }

    Ok(())
}

/// Sort row positions `0..n` by `key_vals` (one [`Column<Option<Value>>`] per ORDER BY
/// key) with directions `asc`, breaking ties by input position.
///
/// For `n >= RADIX_THRESHOLD` on homogeneous radix-eligible primary keys, charges the
/// scratch buffers to `ctx` via [`Ctx::try_charge_optional`] and runs a stable 8-bit LSD
/// radix sort with exact tie-breaking. Falls back cleanly to in-place comparison sort
/// when `n < RADIX_THRESHOLD`, when the primary key is heterogeneous or outside the
/// fast-key domain, or when `ctx`'s memory budget refuses the radix scratch buffer.
pub(super) fn sort_positions_by_keys(
    ctx: &Ctx,
    n: usize,
    key_vals: &[Column<Option<Value>>],
    asc: &[bool],
) -> Result<Vec<usize>> {
    debug_assert_eq!(key_vals.len(), asc.len());
    ctx.check()?;
    if n <= 1 || asc.is_empty() {
        return Ok((0..n).collect());
    }

    let cmp = |a: usize, b: usize| {
        for (col, &up) in key_vals.iter().zip(asc) {
            let o = order_cmp(col.get(a).as_ref(), col.get(b).as_ref());
            let o = if up { o } else { o.reverse() };
            if o != Ordering::Equal {
                return o;
            }
        }
        Ordering::Equal
    };

    if n >= RADIX_THRESHOLD
        && n <= u32::MAX as usize
        && let Some(_scratch_charge) =
            ctx.try_charge_optional((n as u64).saturating_mul(2 * size_of::<RadixEntry>() as u64))
    {
        let mut src: Vec<RadixEntry> = Vec::with_capacity(n);
        for chunk_start in (0..n).step_by(RADIX_CHECK_INTERVAL) {
            ctx.check()?;
            let chunk_end = (chunk_start + RADIX_CHECK_INTERVAL).min(n);
            src.extend((chunk_start..chunk_end).map(|i| RadixEntry {
                key: 0,
                pos: i as u32,
            }));
        }

        if let Some(strict) = extract_value_keys(ctx, &key_vals[0], asc[0], &mut src)? {
            let mut dst = vec![RadixEntry { key: 0, pos: 0 }; n];
            let in_dst = lsd_radix_sort(ctx, &mut src, &mut dst)?;
            let (sorted, scratch) = if in_dst {
                (&mut dst[..], &mut src[..])
            } else {
                (&mut src[..], &mut dst[..])
            };

            resolve_radix_runs(
                ctx,
                sorted,
                scratch,
                0,
                strict,
                asc.len(),
                &|c, k, slice| extract_value_keys(c, &key_vals[k], asc[k], slice),
                &cmp,
            )?;

            let mut out = Vec::with_capacity(n);
            for chunk in sorted.chunks(RADIX_CHECK_INTERVAL) {
                ctx.check()?;
                out.extend(chunk.iter().map(|e| e.pos as usize));
            }
            drop(src);
            drop(dst);
            return Ok(out);
        }
        drop(src);
    }

    let order = sort_positions(n, cmp);
    ctx.check()?;
    Ok(order)
}

/// Sort row positions `0..keys.len()` by pre-classified [`SortKey`] slices with
/// directions `asc`, breaking ties by input position.
///
/// Uses the same charged 8-bit LSD radix fast path as [`sort_positions_by_keys`]
/// (including `Prim::BaseIri` ordinals), falling back cleanly to comparison sort when
/// ineligible or when the memory budget refuses the scratch buffer.
pub fn sort_positions_by_sortkeys(
    ctx: &Ctx,
    keys: &[&[SortKey]],
    asc: &[bool],
) -> Result<Vec<usize>> {
    let n = keys.len();
    ctx.check()?;
    if n <= 1 || asc.is_empty() {
        return Ok((0..n).collect());
    }

    let cmp = |a: usize, b: usize| cmp_keys(keys[a], keys[b], asc);

    if n >= RADIX_THRESHOLD
        && n <= u32::MAX as usize
        && let Some(_scratch_charge) =
            ctx.try_charge_optional((n as u64).saturating_mul(2 * size_of::<RadixEntry>() as u64))
    {
        let mut src: Vec<RadixEntry> = Vec::with_capacity(n);
        for chunk_start in (0..n).step_by(RADIX_CHECK_INTERVAL) {
            ctx.check()?;
            let chunk_end = (chunk_start + RADIX_CHECK_INTERVAL).min(n);
            src.extend((chunk_start..chunk_end).map(|i| RadixEntry {
                key: 0,
                pos: i as u32,
            }));
        }

        if let Some(strict) = extract_sortkey_keys(ctx, keys, 0, asc[0], &mut src)? {
            let mut dst = vec![RadixEntry { key: 0, pos: 0 }; n];
            let in_dst = lsd_radix_sort(ctx, &mut src, &mut dst)?;
            let (sorted, scratch) = if in_dst {
                (&mut dst[..], &mut src[..])
            } else {
                (&mut src[..], &mut dst[..])
            };

            resolve_radix_runs(
                ctx,
                sorted,
                scratch,
                0,
                strict,
                asc.len(),
                &|c, k, slice| extract_sortkey_keys(c, keys, k, asc[k], slice),
                &cmp,
            )?;

            let mut out = Vec::with_capacity(n);
            for chunk in sorted.chunks(RADIX_CHECK_INTERVAL) {
                ctx.check()?;
                out.extend(chunk.iter().map(|e| e.pos as usize));
            }
            drop(src);
            drop(dst);
            return Ok(out);
        }
        drop(src);
    }

    let order = sort_positions(n, cmp);
    ctx.check()?;
    Ok(order)
}

/// Direct inline-`Id` radix sort for a single-key `ORDER BY ?v` column.
///
/// Returns `Ok(Some(order))` when `ids.len() >= RADIX_THRESHOLD`, the memory budget
/// admits the radix scratch buffer, and every non-`UNDEF` id belongs to one homogeneous
/// inline domain (`Tag::Int`, `Tag::Double`, `Tag::Bool`, `Tag::Decimal`, same-timezone
/// `Tag::DateTime`, or same-timezone `Tag::Date`). Returns `Ok(None)` otherwise so the
/// caller falls back to decoded value sorting.
pub fn sort_positions_by_ids(ctx: &Ctx, ids: &[Id], asc: bool) -> Result<Option<Vec<usize>>> {
    let n = ids.len();
    ctx.check()?;
    if n < RADIX_THRESHOLD || n > u32::MAX as usize {
        return Ok(None);
    }

    let Some(_scratch_charge) =
        ctx.try_charge_optional((n as u64).saturating_mul(2 * size_of::<RadixEntry>() as u64))
    else {
        return Ok(None);
    };

    let flip = if asc { 0u64 } else { u64::MAX };
    let mut domain = IdDomain::UndefOnly;
    let mut src: Vec<RadixEntry> = Vec::with_capacity(n);

    for (chunk_idx, chunk) in ids.chunks(RADIX_CHECK_INTERVAL).enumerate() {
        ctx.check()?;
        let base = chunk_idx * RADIX_CHECK_INTERVAL;
        for (offset, &id) in chunk.iter().enumerate() {
            let raw_key = match id.tag() {
                Tag::Undef => 0u64,
                Tag::Int => {
                    if domain == IdDomain::UndefOnly {
                        domain = IdDomain::Int;
                    } else if domain != IdDomain::Int {
                        return Ok(None);
                    }
                    i64_to_order_key(id.as_i64())
                }
                Tag::Double => {
                    if domain == IdDomain::UndefOnly {
                        domain = IdDomain::Double;
                    } else if domain != IdDomain::Double {
                        return Ok(None);
                    }
                    f64_to_order_key(id.as_f64())
                }
                Tag::Bool => {
                    if domain == IdDomain::UndefOnly {
                        domain = IdDomain::Bool;
                    } else if domain != IdDomain::Bool {
                        return Ok(None);
                    }
                    bool_to_order_key(id.as_bool())
                }
                Tag::Decimal => {
                    if domain == IdDomain::UndefOnly {
                        domain = IdDomain::Decimal;
                    } else if domain != IdDomain::Decimal {
                        return Ok(None);
                    }
                    let raw = i128::from_be_bytes(unpack_decimal(id.payload()).to_be_bytes());
                    i128_to_coarse_order_key(raw)
                }
                Tag::DateTime => {
                    let p = id.payload();
                    let tz = p & 0x7F;
                    match domain {
                        IdDomain::UndefOnly => domain = IdDomain::DateTime { tz },
                        IdDomain::DateTime { tz: expected } if expected == tz => {}
                        _ => return Ok(None),
                    }
                    p + 1
                }
                Tag::Date => {
                    let p = id.payload();
                    let tz = p & 0x7F;
                    match domain {
                        IdDomain::UndefOnly => domain = IdDomain::Date { tz },
                        IdDomain::Date { tz: expected } if expected == tz => {}
                        _ => return Ok(None),
                    }
                    p + 1
                }
                Tag::Special | Tag::BNode | Tag::Vocab | Tag::Delta | Tag::Local => {
                    return Ok(None);
                }
            };
            src.push(RadixEntry {
                key: raw_key ^ flip,
                pos: (base + offset) as u32,
            });
        }
    }

    if domain == IdDomain::UndefOnly {
        drop(src);
        return Ok(Some((0..n).collect()));
    }

    let mut dst = vec![RadixEntry { key: 0, pos: 0 }; n];
    let in_dst = lsd_radix_sort(ctx, &mut src, &mut dst)?;
    let sorted = if in_dst { &mut dst[..] } else { &mut src[..] };

    if domain == IdDomain::Decimal {
        let mut i = 0usize;
        let mut next_check = RADIX_CHECK_INTERVAL;
        while i < n {
            if i >= next_check {
                ctx.check()?;
                next_check = i.saturating_add(RADIX_CHECK_INTERVAL);
            }
            let run_key = sorted[i].key;
            let start = i;
            i += 1;
            while i < n && sorted[i].key == run_key {
                if i >= next_check {
                    ctx.check()?;
                    next_check = i.saturating_add(RADIX_CHECK_INTERVAL);
                }
                i += 1;
            }
            let run_len = i - start;
            if run_len < 2 {
                continue;
            }
            let cmp_dec = |a: &RadixEntry, b: &RadixEntry| {
                let ia = ids[a.pos as usize];
                let ib = ids[b.pos as usize];
                let o = match (ia.tag(), ib.tag()) {
                    (Tag::Undef, Tag::Undef) => Ordering::Equal,
                    (Tag::Undef, _) => Ordering::Less,
                    (_, Tag::Undef) => Ordering::Greater,
                    _ => {
                        let va = i128::from_be_bytes(unpack_decimal(ia.payload()).to_be_bytes());
                        let vb = i128::from_be_bytes(unpack_decimal(ib.payload()).to_be_bytes());
                        va.cmp(&vb)
                    }
                };
                let o = if asc { o } else { o.reverse() };
                o.then(a.pos.cmp(&b.pos))
            };
            if run_len >= RADIX_CHECK_INTERVAL {
                heapsort_entries_fallible(ctx, &mut sorted[start..i], &cmp_dec)?;
            } else {
                sorted[start..i].sort_unstable_by(cmp_dec);
            }
        }
    }

    let mut out = Vec::with_capacity(n);
    for chunk in sorted.chunks(RADIX_CHECK_INTERVAL) {
        ctx.check()?;
        out.extend(chunk.iter().map(|e| e.pos as usize));
    }
    drop(src);
    drop(dst);
    Ok(Some(out))
}

/// One row kept by a [`TopK`]: its keys, its position in the input, and what the caller
/// keeps for it.
pub struct Entry<P> {
    pub keys: Vec<SortKey>,
    pub seq: u64,
    pub payload: P,
}

/// What [`TopK::screen`] says about a row from its first key alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    /// The row is worse than every kept row, so it cannot be among the first k.
    Reject,
    /// The row may be kept. Its other keys decide.
    Evaluate,
}

/// The best `k` rows of a sequence under the order of several keys, ties broken by
/// arrival (see the module documentation). The worst kept row is at the root of a
/// binary heap, so a row that cannot enter costs one comparison.
pub struct TopK<P> {
    k: usize,
    asc: Vec<bool>,
    heap: Vec<Entry<P>>,
    seen: u64,
}

impl<P> TopK<P> {
    pub fn new(k: usize, asc: Vec<bool>) -> Self {
        Self {
            k,
            asc,
            heap: Vec::new(),
            seen: 0,
        }
    }

    /// The number of rows kept now.
    pub fn kept(&self) -> usize {
        self.heap.len()
    }

    /// The number of rows kept at most.
    pub fn k(&self) -> usize {
        self.k
    }

    /// Whether the heap holds `k` rows, so that a new row must beat the worst of them.
    pub fn is_full(&self) -> bool {
        self.heap.len() >= self.k
    }

    fn worse(&self, a: &Entry<P>, b: &Entry<P>) -> bool {
        match cmp_keys(&a.keys, &b.keys, &self.asc) {
            Ordering::Equal => a.seq > b.seq,
            o => o == Ordering::Greater,
        }
    }

    /// Whether the next row, with this first key, can enter. A row whose first key is
    /// worse than the worst kept row's has at least k rows ahead of it, so its other keys
    /// need not be evaluated.
    pub fn screen(&self, first: &SortKey) -> Screen {
        if self.k == 0 {
            return Screen::Reject;
        }
        if !self.is_full() {
            return Screen::Evaluate;
        }
        let worst = &self.heap[0];
        match cmp_first(first, &worst.keys[0], self.asc[0]) {
            Ordering::Greater => Screen::Reject,
            _ => Screen::Evaluate,
        }
    }

    /// Count a row that [`TopK::screen`] rejected.
    pub fn skip(&mut self) {
        self.seen += 1;
    }

    /// With two keys, compare a candidate's base IRI id against the worst row's
    /// only when the primary keys tie. Equal secondary keys lose by arrival order.
    pub(super) fn rejects_base_iri_tie(&self, first: &SortKey, id: u64) -> bool {
        let [_, asc] = self.asc.as_slice() else {
            return false;
        };
        if !self.is_full() {
            return false;
        }
        let Some(worst) = self.heap.first() else {
            return false;
        };
        let Prim::BaseIri(other) = worst.keys[1].prim else {
            return false;
        };
        (if *asc { id >= other } else { id <= other }) && worst.keys[0].cmp(first).is_eq()
    }

    /// Offer the next row with all its keys. Returns the entry that left the heap: the
    /// evicted worst row, or the offered row itself when it does not enter.
    pub fn offer(&mut self, keys: Vec<SortKey>, payload: P) -> Option<Entry<P>> {
        let entry = Entry {
            keys,
            seq: self.seen,
            payload,
        };
        self.seen += 1;
        if self.k == 0 {
            return Some(entry);
        }
        if !self.is_full() {
            self.heap.push(entry);
            self.sift_up(self.heap.len() - 1);
            return None;
        }
        if !self.worse(&self.heap[0], &entry) {
            return Some(entry);
        }
        let out = std::mem::replace(&mut self.heap[0], entry);
        self.sift_down(0);
        Some(out)
    }

    fn sift_up(&mut self, mut i: usize) {
        while i > 0 {
            let parent = (i - 1) / 2;
            if !self.worse(&self.heap[i], &self.heap[parent]) {
                break;
            }
            self.heap.swap(i, parent);
            i = parent;
        }
    }

    fn sift_down(&mut self, mut i: usize) {
        let n = self.heap.len();
        loop {
            let (l, r) = (2 * i + 1, 2 * i + 2);
            let mut top = i;
            if l < n && self.worse(&self.heap[l], &self.heap[top]) {
                top = l;
            }
            if r < n && self.worse(&self.heap[r], &self.heap[top]) {
                top = r;
            }
            if top == i {
                break;
            }
            self.heap.swap(i, top);
            i = top;
        }
    }

    /// The kept rows, best first. When at most `k` rows were offered, every row is kept,
    /// and they are sorted as the full sort sorts them: by the keys, ties by arrival,
    /// with the same parallel merge sort over the rows in input order. Otherwise the heap
    /// is emptied worst first, which needs no total order to terminate or stay
    /// deterministic.
    pub fn into_sorted(mut self) -> Vec<Entry<P>>
    where
        P: Send,
    {
        if self.seen <= self.k as u64 {
            let mut entries = self.heap;
            entries.sort_unstable_by_key(|e| e.seq);
            let keys: Vec<&[SortKey]> = entries.iter().map(|e| e.keys.as_slice()).collect();
            let order = sort_positions(keys.len(), |a, b| cmp_keys(keys[a], keys[b], &self.asc));
            let mut slots: Vec<Option<Entry<P>>> = entries.into_iter().map(Some).collect();
            return order
                .into_iter()
                .map(|i| slots[i].take().expect("each position once"))
                .collect();
        }
        let mut out = Vec::with_capacity(self.heap.len());
        while !self.heap.is_empty() {
            let last = self.heap.len() - 1;
            self.heap.swap(0, last);
            out.push(self.heap.pop().expect("a kept row"));
            self.sift_down(0);
        }
        out.reverse();
        out
    }

    /// Like [`TopK::into_sorted`], but uses the charged radix fast path with cancellation
    /// polling when every offered row was kept (`seen <= k`).
    pub fn into_sorted_with_ctx(mut self, ctx: &Ctx) -> Result<Vec<Entry<P>>>
    where
        P: Send,
    {
        if self.seen <= self.k as u64 {
            let mut entries = self.heap;
            entries.sort_unstable_by_key(|e| e.seq);
            let keys: Vec<&[SortKey]> = entries.iter().map(|e| e.keys.as_slice()).collect();
            let order = sort_positions_by_sortkeys(ctx, &keys, &self.asc)?;
            let mut slots: Vec<Option<Entry<P>>> = entries.into_iter().map(Some).collect();
            return Ok(order
                .into_iter()
                .map(|i| slots[i].take().expect("each position once"))
                .collect());
        }
        let mut out = Vec::with_capacity(self.heap.len());
        while !self.heap.is_empty() {
            if out.len().is_multiple_of(RADIX_CHECK_INTERVAL) {
                ctx.check()?;
            }
            let last = self.heap.len() - 1;
            self.heap.swap(0, last);
            out.push(self.heap.pop().expect("a kept row"));
            self.sift_down(0);
        }
        out.reverse();
        Ok(out)
    }
}

/// Flat row-ID storage for bounded top-k heaps that outlive their input batches.
///
/// Each kept row occupies one fixed-width slot in `ids`; evicted slots are returned to
/// `free` and reused on later inserts. Both eager ordered-top-k morsel merging and the
/// streaming `TopK` cursor share this storage layout and payload-byte accounting.
pub(super) struct RowSlots {
    pub(super) width: usize,
    pub(super) ids: Vec<crate::id::Id>,
    pub(super) free: Vec<u32>,
    pub(super) key_bytes: u64,
}

impl RowSlots {
    #[inline]
    pub(super) fn new(width: usize) -> Self {
        Self {
            width,
            ids: Vec::new(),
            free: Vec::new(),
            key_bytes: 0,
        }
    }

    #[inline]
    pub(super) fn used_slots(&self) -> usize {
        self.ids.len() / self.width.max(1)
    }

    #[inline]
    pub(super) fn reserve_slots(&mut self, extra: usize) {
        self.ids.reserve(extra * self.width);
    }

    #[inline]
    fn alloc_slot(&mut self) -> u32 {
        match self.free.pop() {
            Some(slot) => slot,
            None => {
                let slot = (self.ids.len() / self.width.max(1)) as u32;
                self.ids
                    .resize(self.ids.len() + self.width, crate::id::Id::UNDEF);
                slot
            }
        }
    }

    #[inline]
    pub(super) fn insert_direct(
        &mut self,
        table: &super::table::Table,
        row: usize,
        added_key_bytes: u64,
    ) -> u32 {
        let slot = self.alloc_slot();
        let at = slot as usize * self.width;
        for (j, col) in table.cols.iter().enumerate() {
            self.ids[at + j] = col[row];
        }
        self.key_bytes = self.key_bytes.saturating_add(added_key_bytes);
        slot
    }

    #[inline]
    pub(super) fn insert_mapped(
        &mut self,
        table: &super::table::Table,
        row: usize,
        cols: &[Option<usize>],
        added_key_bytes: u64,
    ) -> u32 {
        let slot = self.alloc_slot();
        let at = slot as usize * self.width;
        for (j, col) in cols.iter().enumerate() {
            self.ids[at + j] = col.map_or(crate::id::Id::UNDEF, |c| table.cols[c][row]);
        }
        self.key_bytes = self.key_bytes.saturating_add(added_key_bytes);
        slot
    }

    #[inline]
    pub(super) fn release_entry(&mut self, entry: Entry<u32>) {
        let freed = entry.keys.iter().map(SortKey::payload_bytes).sum::<u64>();
        let slot = entry.payload;
        // Drop evicted sort keys before shrinking key_bytes / credit.
        drop(entry);
        self.key_bytes = self.key_bytes.saturating_sub(freed);
        self.free.push(slot);
    }

    pub(super) fn scatter_into(&self, entries: &[Entry<u32>], table: &mut super::table::Table) {
        let width = self.width;
        for (j, col) in table.cols.iter_mut().enumerate() {
            col.extend(
                entries
                    .iter()
                    .map(|e| self.ids[e.payload as usize * width + j]),
            );
        }
        table.len = entries.len();
    }
}

#[cfg(test)]
#[path = "sortkey_tests.rs"]
mod tests;
