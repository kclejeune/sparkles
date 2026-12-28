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
use rayon::prelude::*;
use std::cmp::Ordering;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

/// Minimum row count for which the full `ORDER BY` radix fast path is attempted.
pub const RADIX_THRESHOLD: usize = 4_096;

/// Minimum row count for which the parallel radix/tie-resolution path is used when
/// multiple Rayon threads are active.
pub const PAR_SORT_THRESHOLD: usize = super::exec::PAR_THRESHOLD;

/// Cancellation polling stride (in rows or sift steps) across key extraction, histogram,
/// scatter, run-scan, and tie-break passes.
const RADIX_CHECK_INTERVAL: usize = 4_096;

/// Cancellation polling stride (in comparisons) inside in-place fallible introsort,
/// chosen smaller than `RADIX_CHECK_INTERVAL` so parallel partitions abort promptly.
const INTROSORT_CHECK_INTERVAL: usize = 1_024;

/// Minimum string/IRI/BNode tie-run length for multi-word 8-byte prefix radix refinement.
const STRING_PREFIX_RUN_MIN: usize = 64;

/// Exclusive byte-offset cap for multi-word string prefix refinement (up to 64 bytes).
const STRING_PREFIX_MAX_OFFSET: usize = 64;

/// Maximum chunk count for one safe two-phase parallel MSB radix partition step.
/// Bounds admitted histogram and scatter storage independently of the Rayon pool size.
const MAX_PAR_MSB_CHUNKS: usize = 24;

/// Minimum slice length for a disjoint side of a parallel run-boundary split to be
/// worth spawning on Rayon.
const PAR_RUN_SPLIT_MIN: usize = 2_048;

#[inline]
fn use_parallel(len: usize) -> bool {
    len >= PAR_SORT_THRESHOLD && rayon::current_num_threads() > 1
}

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

    /// An internal tie key compared only with other scan IDs. Raw ID order
    /// matches the original permutation, including noncanonical equal values.
    pub(super) fn scan_id(id: Id) -> Self {
        Self {
            class: IRI,
            prim: Prim::BaseIri(id.0),
            value: None,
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

    /// Whether [`order_cmp`] orders the key's value totally with every other value for
    /// which this holds. [`totally_ordered`] leaves out further kinds, whose sorts keep
    /// the general path. Dates, times and durations compare by an instant or by a length
    /// that extends their partial order, NaN stands after the other numbers, and ties
    /// compare by lexical form. Composite literals may be incomparable, and a triple term
    /// may hold one.
    pub fn orders_totally(&self) -> bool {
        match &self.value {
            Some(Value::Triple(_)) => false,
            Some(Value::Other { dt, .. }) => !super::cdt::is_cdt(dt),
            _ => true,
        }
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

/// Whether a value belongs to the kinds on which [`order_cmp`] is a total order: unbound,
/// blank nodes, IRIs, strings, language-tagged strings, integers, decimals, booleans and
/// floats and doubles other than NaN. Dates, times and durations are only partially
/// ordered, and the remaining kinds are left out to be safe. A sort or selection that
/// needs a total order checks its values with this first.
#[inline]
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

/// The composite order of several keys, each ascending or descending.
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

/// Weakly monotonic 8-byte big-endian UTF-8 slice key starting at byte `offset`.
///
/// For any two strings `a`, `b` whose bytes `0..offset` match (with implicit zero padding
/// past string end), `key(a) < key(b)` strictly implies `a < b`, even in the presence of
/// embedded NUL bytes and `UNDEF` (which maps to `0`).
#[inline]
fn str_prefix_order_key_at(s: &str, offset: usize) -> u64 {
    let bytes = s.as_bytes();
    if offset >= bytes.len() {
        return 0;
    }
    let tail = &bytes[offset..];
    if tail.len() >= 8 {
        u64::from_be_bytes([
            tail[0], tail[1], tail[2], tail[3], tail[4], tail[5], tail[6], tail[7],
        ])
    } else {
        let mut buf = [0u8; 8];
        buf[..tail.len()].copy_from_slice(tail);
        u64::from_be_bytes(buf)
    }
}

/// Weakly monotonic 8-byte big-endian UTF-8 prefix key.
#[inline]
fn str_prefix_order_key(s: &str) -> u64 {
    str_prefix_order_key_at(s, 0)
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExtractKind {
    /// Equal `u64` keys guarantee primary-key equality under `order_cmp`.
    Strict,
    /// Weakly monotonic `u64` keys (e.g. Decimal, temporal, saturated Int/BaseIri):
    /// equal keys may still differ on the primary key and are resolved by `cmp`.
    Coarse,
    /// Weakly monotonic 8-byte UTF-8 prefix keys (`Str`, `Iri`, or `BNode` plus optional
    /// `UNDEF`): tie runs can be refined on subsequent 8-byte prefix words before falling
    /// back to `cmp`.
    Text,
}

#[inline]
fn value_text(v: &Option<Value>) -> Option<&str> {
    match v {
        None => None,
        Some(Value::Str(s) | Value::Iri(s) | Value::BNode(s)) => Some(s),
        _ => unreachable!("homogeneous text domain verified during extraction"),
    }
}

#[inline]
fn merge_value_domain(
    a: Option<(ValueDomain, bool)>,
    b: Option<(ValueDomain, bool)>,
) -> Option<(ValueDomain, bool)> {
    let (da, fa) = a?;
    let (db, fb) = b?;
    let merged = match (da, db) {
        (ValueDomain::UndefOnly, d) | (d, ValueDomain::UndefOnly) => d,
        (x, y) if x == y => x,
        _ => return None,
    };
    Some((merged, fa || fb))
}

#[inline]
fn value_domain_kind(domain: ValueDomain, saw_i64_max: bool) -> ExtractKind {
    match domain {
        ValueDomain::UndefOnly | ValueDomain::Double | ValueDomain::Float | ValueDomain::Bool => {
            ExtractKind::Strict
        }
        ValueDomain::Int => {
            if saw_i64_max {
                ExtractKind::Coarse
            } else {
                ExtractKind::Strict
            }
        }
        ValueDomain::Decimal | ValueDomain::DateTime | ValueDomain::Date | ValueDomain::Time => {
            ExtractKind::Coarse
        }
        ValueDomain::Str | ValueDomain::Iri | ValueDomain::BNode => ExtractKind::Text,
    }
}

#[inline]
fn extract_one_value(
    v: &Option<Value>,
    domain: &mut ValueDomain,
    saw_i64_max: &mut bool,
) -> Option<u64> {
    Some(match v {
        None => 0u64,
        Some(Value::Integer(i)) => {
            if *domain == ValueDomain::UndefOnly {
                *domain = ValueDomain::Int;
            } else if *domain != ValueDomain::Int {
                return None;
            }
            let v = i64::from(*i);
            if v == i64::MAX {
                *saw_i64_max = true;
            }
            i64_to_order_key(v)
        }
        Some(Value::Double(d)) => {
            if *domain == ValueDomain::UndefOnly {
                *domain = ValueDomain::Double;
            } else if *domain != ValueDomain::Double {
                return None;
            }
            f64_to_order_key(f64::from(*d))
        }
        Some(Value::Float(f)) => {
            if *domain == ValueDomain::UndefOnly {
                *domain = ValueDomain::Float;
            } else if *domain != ValueDomain::Float {
                return None;
            }
            f64_to_order_key(f64::from(f32::from(*f)))
        }
        Some(Value::Decimal(d)) => {
            if *domain == ValueDomain::UndefOnly {
                *domain = ValueDomain::Decimal;
            } else if *domain != ValueDomain::Decimal {
                return None;
            }
            i128_to_coarse_order_key(i128::from_be_bytes(d.to_be_bytes()))
        }
        Some(Value::Bool(b)) => {
            if *domain == ValueDomain::UndefOnly {
                *domain = ValueDomain::Bool;
            } else if *domain != ValueDomain::Bool {
                return None;
            }
            bool_to_order_key(*b)
        }
        Some(Value::DateTime(dt)) => {
            if *domain == ValueDomain::UndefOnly {
                *domain = ValueDomain::DateTime;
            } else if *domain != ValueDomain::DateTime {
                return None;
            }
            i128_to_coarse_order_key(temporal_instant(dt.to_be_bytes()))
        }
        Some(Value::Date(d)) => {
            if *domain == ValueDomain::UndefOnly {
                *domain = ValueDomain::Date;
            } else if *domain != ValueDomain::Date {
                return None;
            }
            i128_to_coarse_order_key(temporal_instant(d.to_be_bytes()))
        }
        Some(Value::Time(t)) => {
            if *domain == ValueDomain::UndefOnly {
                *domain = ValueDomain::Time;
            } else if *domain != ValueDomain::Time {
                return None;
            }
            i128_to_coarse_order_key(temporal_instant(t.to_be_bytes()))
        }
        Some(Value::Str(s)) => {
            if *domain == ValueDomain::UndefOnly {
                *domain = ValueDomain::Str;
            } else if *domain != ValueDomain::Str {
                return None;
            }
            str_prefix_order_key(s)
        }
        Some(Value::Iri(s)) => {
            if *domain == ValueDomain::UndefOnly {
                *domain = ValueDomain::Iri;
            } else if *domain != ValueDomain::Iri {
                return None;
            }
            str_prefix_order_key(s)
        }
        Some(Value::BNode(s)) => {
            if *domain == ValueDomain::UndefOnly {
                *domain = ValueDomain::BNode;
            } else if *domain != ValueDomain::BNode {
                return None;
            }
            str_prefix_order_key(s)
        }
        Some(_) => return None,
    })
}

fn extract_value_chunk(
    col: &Column<Option<Value>>,
    flip: u64,
    init_pos: bool,
    base: usize,
    chunk: &mut [RadixEntry],
) -> Option<(ValueDomain, bool)> {
    let mut domain = ValueDomain::UndefOnly;
    let mut saw_i64_max = false;
    match col {
        Column::Rows { vals, .. } => {
            if init_pos {
                for (offset, entry) in chunk.iter_mut().enumerate() {
                    let pos = base + offset;
                    let raw = extract_one_value(&vals[pos], &mut domain, &mut saw_i64_max)?;
                    entry.key = raw ^ flip;
                    entry.pos = pos as u32;
                }
            } else {
                for entry in chunk.iter_mut() {
                    let raw = extract_one_value(
                        &vals[entry.pos as usize],
                        &mut domain,
                        &mut saw_i64_max,
                    )?;
                    entry.key = raw ^ flip;
                }
            }
        }
        Column::Values(_) => {
            if init_pos {
                for (offset, entry) in chunk.iter_mut().enumerate() {
                    let pos = base + offset;
                    let raw = extract_one_value(col.get(pos), &mut domain, &mut saw_i64_max)?;
                    entry.key = raw ^ flip;
                    entry.pos = pos as u32;
                }
            } else {
                for entry in chunk.iter_mut() {
                    let raw = extract_one_value(
                        col.get(entry.pos as usize),
                        &mut domain,
                        &mut saw_i64_max,
                    )?;
                    entry.key = raw ^ flip;
                }
            }
        }
    }
    Some((domain, saw_i64_max))
}

/// Extract order-preserving `u64` keys for one `Column<Option<Value>>` into `entries`,
/// optionally initializing `entry.pos` to sequential row positions in the same pass.
fn extract_value_keys_kind(
    ctx: &Ctx,
    col: &Column<Option<Value>>,
    asc: bool,
    init_pos: bool,
    entries: &mut [RadixEntry],
) -> Result<Option<ExtractKind>> {
    let flip = if asc { 0u64 } else { u64::MAX };

    if use_parallel(entries.len()) {
        let aborted = AtomicBool::new(false);
        let reduced = entries
            .par_chunks_mut(RADIX_CHECK_INTERVAL)
            .enumerate()
            .try_fold(
                || Some((ValueDomain::UndefOnly, false)),
                |acc, (chunk_idx, chunk)| -> Result<Option<(ValueDomain, bool)>> {
                    ctx.check()?;
                    if aborted.load(AtomicOrdering::Relaxed) || acc.is_none() {
                        return Ok(None);
                    }
                    let base = chunk_idx * RADIX_CHECK_INTERVAL;
                    let res = extract_value_chunk(col, flip, init_pos, base, chunk);
                    let merged = merge_value_domain(acc, res);
                    if merged.is_none() {
                        aborted.store(true, AtomicOrdering::Relaxed);
                    }
                    Ok(merged)
                },
            )
            .try_reduce(
                || Some((ValueDomain::UndefOnly, false)),
                |a, b| Ok(merge_value_domain(a, b)),
            )?;
        let Some((domain, saw_i64_max)) = reduced else {
            return Ok(None);
        };
        return Ok(Some(value_domain_kind(domain, saw_i64_max)));
    }

    let mut acc = Some((ValueDomain::UndefOnly, false));
    for (chunk_idx, chunk) in entries.chunks_mut(RADIX_CHECK_INTERVAL).enumerate() {
        ctx.check()?;
        let base = chunk_idx * RADIX_CHECK_INTERVAL;
        let res = extract_value_chunk(col, flip, init_pos, base, chunk);
        acc = merge_value_domain(acc, res);
        if acc.is_none() {
            return Ok(None);
        }
    }
    let Some((domain, saw_i64_max)) = acc else {
        return Ok(None);
    };
    Ok(Some(value_domain_kind(domain, saw_i64_max)))
}

/// Extract order-preserving `u64` keys for one `Column<Option<Value>>` into `entries`.
///
/// Returns `Ok(Some(strict))` if the column is homogeneous (plus optional `UNDEF`) and
/// mapped cleanly, where `strict` indicates whether equal `u64` keys guarantee primary-key
/// equality under `order_cmp`. Returns `Ok(None)` when the column is heterogeneous or
/// contains values that require the general comparator.
#[cfg_attr(not(test), allow(dead_code))]
fn extract_value_keys(
    ctx: &Ctx,
    col: &Column<Option<Value>>,
    asc: bool,
    entries: &mut [RadixEntry],
) -> Result<Option<bool>> {
    Ok(extract_value_keys_kind(ctx, col, asc, false, entries)?.map(|k| k == ExtractKind::Strict))
}

/// Extract the next 8-byte UTF-8 prefix slice at byte `offset` for a homogeneous text
/// (`Str` / `Iri` / `BNode` + optional `UNDEF`) column. Returns `Ok(true)` if at least one
/// row in `entries` has length strictly greater than `offset`.
fn extract_value_str_prefix(
    ctx: &Ctx,
    col: &Column<Option<Value>>,
    asc: bool,
    offset: usize,
    entries: &mut [RadixEntry],
) -> Result<bool> {
    let flip = if asc { 0u64 } else { u64::MAX };

    let process_chunk = |chunk: &mut [RadixEntry]| -> bool {
        let mut any_longer = false;
        match col {
            Column::Rows { vals, .. } => {
                for entry in chunk.iter_mut() {
                    let raw = match value_text(&vals[entry.pos as usize]) {
                        None => 0u64,
                        Some(s) => {
                            if s.len() > offset {
                                any_longer = true;
                            }
                            str_prefix_order_key_at(s, offset)
                        }
                    };
                    entry.key = raw ^ flip;
                }
            }
            Column::Values(_) => {
                for entry in chunk.iter_mut() {
                    let raw = match value_text(col.get(entry.pos as usize)) {
                        None => 0u64,
                        Some(s) => {
                            if s.len() > offset {
                                any_longer = true;
                            }
                            str_prefix_order_key_at(s, offset)
                        }
                    };
                    entry.key = raw ^ flip;
                }
            }
        }
        any_longer
    };

    if use_parallel(entries.len()) {
        return entries
            .par_chunks_mut(RADIX_CHECK_INTERVAL)
            .try_fold(
                || false,
                |acc, chunk| -> Result<bool> {
                    ctx.check()?;
                    Ok(process_chunk(chunk) || acc)
                },
            )
            .try_reduce(|| false, |a, b| Ok(a || b));
    }

    let mut any_longer = false;
    for chunk in entries.chunks_mut(RADIX_CHECK_INTERVAL) {
        ctx.check()?;
        any_longer |= process_chunk(chunk);
    }
    Ok(any_longer)
}

#[inline]
fn merge_sortkey_domain(
    a: Option<(SortKeyDomain, bool)>,
    b: Option<(SortKeyDomain, bool)>,
) -> Option<(SortKeyDomain, bool)> {
    let (da, fa) = a?;
    let (db, fb) = b?;
    let merged = match (da, db) {
        (SortKeyDomain::UndefOnly, d) | (d, SortKeyDomain::UndefOnly) => d,
        (x, y) if x == y => x,
        _ => return None,
    };
    Some((merged, fa || fb))
}

#[inline]
fn sortkey_domain_kind(domain: SortKeyDomain, saw_saturated: bool) -> ExtractKind {
    match domain {
        SortKeyDomain::UndefOnly
        | SortKeyDomain::Double
        | SortKeyDomain::Float
        | SortKeyDomain::Bool => ExtractKind::Strict,
        SortKeyDomain::Int | SortKeyDomain::BaseIri => {
            if saw_saturated {
                ExtractKind::Coarse
            } else {
                ExtractKind::Strict
            }
        }
        SortKeyDomain::Decimal
        | SortKeyDomain::DateTime
        | SortKeyDomain::Date
        | SortKeyDomain::Time => ExtractKind::Coarse,
        SortKeyDomain::Str | SortKeyDomain::Iri | SortKeyDomain::BNode => ExtractKind::Text,
    }
}

#[inline]
fn extract_one_sortkey(
    sk: &SortKey,
    domain: &mut SortKeyDomain,
    saw_saturated: &mut bool,
) -> Option<u64> {
    if sk.class == NULL {
        return Some(0u64);
    }
    Some(match (sk.prim, &sk.value) {
        (Prim::BaseIri(id), _) => {
            if *domain == SortKeyDomain::UndefOnly {
                *domain = SortKeyDomain::BaseIri;
            } else if *domain != SortKeyDomain::BaseIri {
                return None;
            }
            if id == u64::MAX {
                *saw_saturated = true;
            }
            id.saturating_add(1)
        }
        (_, Some(Value::Integer(i))) => {
            if *domain == SortKeyDomain::UndefOnly {
                *domain = SortKeyDomain::Int;
            } else if *domain != SortKeyDomain::Int {
                return None;
            }
            let v = i64::from(*i);
            if v == i64::MAX {
                *saw_saturated = true;
            }
            i64_to_order_key(v)
        }
        (_, Some(Value::Double(d))) => {
            if *domain == SortKeyDomain::UndefOnly {
                *domain = SortKeyDomain::Double;
            } else if *domain != SortKeyDomain::Double {
                return None;
            }
            f64_to_order_key(f64::from(*d))
        }
        (_, Some(Value::Float(f))) => {
            if *domain == SortKeyDomain::UndefOnly {
                *domain = SortKeyDomain::Float;
            } else if *domain != SortKeyDomain::Float {
                return None;
            }
            f64_to_order_key(f64::from(f32::from(*f)))
        }
        (_, Some(Value::Decimal(d))) => {
            if *domain == SortKeyDomain::UndefOnly {
                *domain = SortKeyDomain::Decimal;
            } else if *domain != SortKeyDomain::Decimal {
                return None;
            }
            i128_to_coarse_order_key(i128::from_be_bytes(d.to_be_bytes()))
        }
        (_, Some(Value::Bool(b))) => {
            if *domain == SortKeyDomain::UndefOnly {
                *domain = SortKeyDomain::Bool;
            } else if *domain != SortKeyDomain::Bool {
                return None;
            }
            bool_to_order_key(*b)
        }
        (_, Some(Value::DateTime(dt))) => {
            if *domain == SortKeyDomain::UndefOnly {
                *domain = SortKeyDomain::DateTime;
            } else if *domain != SortKeyDomain::DateTime {
                return None;
            }
            i128_to_coarse_order_key(temporal_instant(dt.to_be_bytes()))
        }
        (_, Some(Value::Date(d))) => {
            if *domain == SortKeyDomain::UndefOnly {
                *domain = SortKeyDomain::Date;
            } else if *domain != SortKeyDomain::Date {
                return None;
            }
            i128_to_coarse_order_key(temporal_instant(d.to_be_bytes()))
        }
        (_, Some(Value::Time(t))) => {
            if *domain == SortKeyDomain::UndefOnly {
                *domain = SortKeyDomain::Time;
            } else if *domain != SortKeyDomain::Time {
                return None;
            }
            i128_to_coarse_order_key(temporal_instant(t.to_be_bytes()))
        }
        (_, Some(Value::Str(s))) => {
            if *domain == SortKeyDomain::UndefOnly {
                *domain = SortKeyDomain::Str;
            } else if *domain != SortKeyDomain::Str {
                return None;
            }
            str_prefix_order_key(s)
        }
        (_, Some(Value::Iri(s))) => {
            if *domain == SortKeyDomain::UndefOnly {
                *domain = SortKeyDomain::Iri;
            } else if *domain != SortKeyDomain::Iri {
                return None;
            }
            str_prefix_order_key(s)
        }
        (_, Some(Value::BNode(s))) => {
            if *domain == SortKeyDomain::UndefOnly {
                *domain = SortKeyDomain::BNode;
            } else if *domain != SortKeyDomain::BNode {
                return None;
            }
            str_prefix_order_key(s)
        }
        _ => return None,
    })
}

fn extract_sortkey_chunk(
    keys: &[&[SortKey]],
    key_idx: usize,
    flip: u64,
    init_pos: bool,
    base: usize,
    chunk: &mut [RadixEntry],
) -> Option<(SortKeyDomain, bool)> {
    let mut domain = SortKeyDomain::UndefOnly;
    let mut saw_saturated = false;
    if init_pos {
        for (offset, entry) in chunk.iter_mut().enumerate() {
            let pos = base + offset;
            let raw = extract_one_sortkey(&keys[pos][key_idx], &mut domain, &mut saw_saturated)?;
            entry.key = raw ^ flip;
            entry.pos = pos as u32;
        }
    } else {
        for entry in chunk.iter_mut() {
            let raw = extract_one_sortkey(
                &keys[entry.pos as usize][key_idx],
                &mut domain,
                &mut saw_saturated,
            )?;
            entry.key = raw ^ flip;
        }
    }
    Some((domain, saw_saturated))
}

/// Extract order-preserving `u64` keys for key column `key_idx` of `keys: &[&[SortKey]]`.
fn extract_sortkey_keys_kind(
    ctx: &Ctx,
    keys: &[&[SortKey]],
    key_idx: usize,
    asc: bool,
    init_pos: bool,
    entries: &mut [RadixEntry],
) -> Result<Option<ExtractKind>> {
    let flip = if asc { 0u64 } else { u64::MAX };

    if use_parallel(entries.len()) {
        let aborted = AtomicBool::new(false);
        let reduced = entries
            .par_chunks_mut(RADIX_CHECK_INTERVAL)
            .enumerate()
            .try_fold(
                || Some((SortKeyDomain::UndefOnly, false)),
                |acc, (chunk_idx, chunk)| -> Result<Option<(SortKeyDomain, bool)>> {
                    ctx.check()?;
                    if aborted.load(AtomicOrdering::Relaxed) || acc.is_none() {
                        return Ok(None);
                    }
                    let base = chunk_idx * RADIX_CHECK_INTERVAL;
                    let res = extract_sortkey_chunk(keys, key_idx, flip, init_pos, base, chunk);
                    let merged = merge_sortkey_domain(acc, res);
                    if merged.is_none() {
                        aborted.store(true, AtomicOrdering::Relaxed);
                    }
                    Ok(merged)
                },
            )
            .try_reduce(
                || Some((SortKeyDomain::UndefOnly, false)),
                |a, b| Ok(merge_sortkey_domain(a, b)),
            )?;
        let Some((domain, saw_saturated)) = reduced else {
            return Ok(None);
        };
        return Ok(Some(sortkey_domain_kind(domain, saw_saturated)));
    }

    let mut acc = Some((SortKeyDomain::UndefOnly, false));
    for (chunk_idx, chunk) in entries.chunks_mut(RADIX_CHECK_INTERVAL).enumerate() {
        ctx.check()?;
        let base = chunk_idx * RADIX_CHECK_INTERVAL;
        let res = extract_sortkey_chunk(keys, key_idx, flip, init_pos, base, chunk);
        acc = merge_sortkey_domain(acc, res);
        if acc.is_none() {
            return Ok(None);
        }
    }
    let Some((domain, saw_saturated)) = acc else {
        return Ok(None);
    };
    Ok(Some(sortkey_domain_kind(domain, saw_saturated)))
}

fn extract_sortkey_str_prefix(
    ctx: &Ctx,
    keys: &[&[SortKey]],
    key_idx: usize,
    asc: bool,
    offset: usize,
    entries: &mut [RadixEntry],
) -> Result<bool> {
    let flip = if asc { 0u64 } else { u64::MAX };

    let process_chunk = |chunk: &mut [RadixEntry]| -> bool {
        let mut any_longer = false;
        for entry in chunk.iter_mut() {
            let sk = &keys[entry.pos as usize][key_idx];
            let raw = match value_text(&sk.value) {
                None => 0u64,
                Some(s) => {
                    if s.len() > offset {
                        any_longer = true;
                    }
                    str_prefix_order_key_at(s, offset)
                }
            };
            entry.key = raw ^ flip;
        }
        any_longer
    };

    if use_parallel(entries.len()) {
        return entries
            .par_chunks_mut(RADIX_CHECK_INTERVAL)
            .try_fold(
                || false,
                |acc, chunk| -> Result<bool> {
                    ctx.check()?;
                    Ok(process_chunk(chunk) || acc)
                },
            )
            .try_reduce(|| false, |a, b| Ok(a || b));
    }

    let mut any_longer = false;
    for chunk in entries.chunks_mut(RADIX_CHECK_INTERVAL) {
        ctx.check()?;
        any_longer |= process_chunk(chunk);
    }
    Ok(any_longer)
}

#[inline]
fn merge_id_domain(a: Option<IdDomain>, b: Option<IdDomain>) -> Option<IdDomain> {
    let da = a?;
    let db = b?;
    match (da, db) {
        (IdDomain::UndefOnly, d) | (d, IdDomain::UndefOnly) => Some(d),
        (x, y) if x == y => Some(x),
        _ => None,
    }
}

fn extract_id_chunk(
    ids: &[Id],
    flip: u64,
    base: usize,
    chunk: &mut [RadixEntry],
) -> Option<IdDomain> {
    let mut domain = IdDomain::UndefOnly;
    for (offset, (&id, entry)) in ids.iter().zip(chunk.iter_mut()).enumerate() {
        let raw_key = match id.tag() {
            Tag::Undef => 0u64,
            Tag::Int => {
                if domain == IdDomain::UndefOnly {
                    domain = IdDomain::Int;
                } else if domain != IdDomain::Int {
                    return None;
                }
                i64_to_order_key(id.as_i64())
            }
            Tag::Double => {
                if domain == IdDomain::UndefOnly {
                    domain = IdDomain::Double;
                } else if domain != IdDomain::Double {
                    return None;
                }
                f64_to_order_key(id.as_f64())
            }
            Tag::Bool => {
                if domain == IdDomain::UndefOnly {
                    domain = IdDomain::Bool;
                } else if domain != IdDomain::Bool {
                    return None;
                }
                bool_to_order_key(id.as_bool())
            }
            Tag::Decimal => {
                if domain == IdDomain::UndefOnly {
                    domain = IdDomain::Decimal;
                } else if domain != IdDomain::Decimal {
                    return None;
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
                    _ => return None,
                }
                p + 1
            }
            Tag::Date => {
                let p = id.payload();
                let tz = p & 0x7F;
                match domain {
                    IdDomain::UndefOnly => domain = IdDomain::Date { tz },
                    IdDomain::Date { tz: expected } if expected == tz => {}
                    _ => return None,
                }
                p + 1
            }
            Tag::Special | Tag::BNode | Tag::Vocab | Tag::Delta | Tag::Local => return None,
        };
        entry.key = raw_key ^ flip;
        entry.pos = (base + offset) as u32;
    }
    Some(domain)
}

fn alloc_entries(ctx: &Ctx, n: usize) -> Result<Vec<RadixEntry>> {
    let mut entries = Vec::new();
    entries
        .try_reserve_exact(n)
        .map_err(|_| ctx.memory_exceeded(u64::MAX))?;
    if use_parallel(n) {
        (0..n)
            .into_par_iter()
            .with_min_len(RADIX_CHECK_INTERVAL)
            .map(|_| RadixEntry { key: 0, pos: 0 })
            .collect_into_vec(&mut entries);
    } else {
        entries.resize(n, RadixEntry { key: 0, pos: 0 });
    }
    Ok(entries)
}

fn copy_entries_checked(ctx: &Ctx, dst: &mut [RadixEntry], src: &[RadixEntry]) -> Result<()> {
    debug_assert_eq!(dst.len(), src.len());
    if use_parallel(dst.len()) {
        dst.par_chunks_mut(RADIX_CHECK_INTERVAL)
            .zip(src.par_chunks(RADIX_CHECK_INTERVAL))
            .try_for_each(|(d, s)| -> Result<()> {
                ctx.check()?;
                d.copy_from_slice(s);
                Ok(())
            })
    } else {
        for (d, s) in dst
            .chunks_mut(RADIX_CHECK_INTERVAL)
            .zip(src.chunks(RADIX_CHECK_INTERVAL))
        {
            ctx.check()?;
            d.copy_from_slice(s);
        }
        Ok(())
    }
}

fn collect_positions_checked(ctx: &Ctx, sorted: &[RadixEntry]) -> Result<Vec<usize>> {
    let n = sorted.len();
    let mut out = Vec::new();
    out.try_reserve_exact(n)
        .map_err(|_| ctx.memory_exceeded(u64::MAX))?;
    if use_parallel(n) {
        out.resize(n, 0usize);
        out.par_chunks_mut(RADIX_CHECK_INTERVAL)
            .zip(sorted.par_chunks(RADIX_CHECK_INTERVAL))
            .try_for_each(|(dst_chunk, src_chunk)| -> Result<()> {
                ctx.check()?;
                for (slot, entry) in dst_chunk.iter_mut().zip(src_chunk.iter()) {
                    *slot = entry.pos as usize;
                }
                Ok(())
            })?;
        return Ok(out);
    }
    for chunk in sorted.chunks(RADIX_CHECK_INTERVAL) {
        ctx.check()?;
        out.extend(chunk.iter().map(|e| e.pos as usize));
    }
    Ok(out)
}

/// Stable 8-bit LSD radix sort on `(u64, u32)` restricted to bytes selected by
/// `candidate_mask`, with single-pass histogramming, constant-byte skipping, and bounded
/// cancellation polling.
///
/// Returns `Ok(true)` if the sorted output resides in `dst`, or `Ok(false)` if it
/// resides in `src`.
#[inline(never)]
fn lsd_radix_sort_masked(
    ctx: &Ctx,
    src: &mut [RadixEntry],
    dst: &mut [RadixEntry],
    candidate_mask: u8,
) -> Result<bool> {
    let n = src.len();
    debug_assert_eq!(n, dst.len());
    if n <= 1 || candidate_mask == 0 {
        return Ok(false);
    }

    // A Rayon worker may reach the sequential kernel inside a recursive
    // partition. If the full histogram cannot be admitted, count a byte at
    // a time in the scatter offsets, with no further allocation.
    let credit = ctx.try_charge_optional(size_of::<[[u32; 256]; 8]>() as u64);
    let mut storage = Vec::new();
    if credit.is_some() && storage.try_reserve_exact(8).is_ok() {
        storage.resize(8, [0u32; 256]);
        let counts = &mut storage.as_chunks_mut::<8>().0[0];
        if candidate_mask == u8::MAX {
            // Unrolled full 8-byte single-pass histogram for the top-level single-threaded path.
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
        } else {
            let mut active = [0usize; 8];
            let mut num_active = 0usize;
            for byte_idx in 0..8 {
                if (candidate_mask >> byte_idx) & 1 != 0 {
                    active[num_active] = byte_idx;
                    num_active += 1;
                }
            }
            let active = &active[..num_active];
            for chunk in src.chunks(RADIX_CHECK_INTERVAL) {
                ctx.check()?;
                for entry in chunk {
                    let k = entry.key;
                    for &byte_idx in active {
                        counts[byte_idx][((k >> (byte_idx * 8)) & 0xFF) as usize] += 1;
                    }
                }
            }
        }
    }

    let first_key = src[0].key;
    let mut in_dst = false;

    for byte_idx in 0..8 {
        if (candidate_mask >> byte_idx) & 1 == 0 {
            continue;
        }
        let shift = byte_idx * 8;
        let first_bucket = ((first_key >> shift) & 0xFF) as usize;
        let (from, to): (&[RadixEntry], &mut [RadixEntry]) =
            if in_dst { (dst, src) } else { (src, dst) };
        let mut one_byte;
        let offsets = if let Some(hist) = storage.get_mut(byte_idx) {
            hist
        } else {
            one_byte = [0u32; 256];
            for chunk in from.chunks(RADIX_CHECK_INTERVAL) {
                ctx.check()?;
                for entry in chunk {
                    one_byte[((entry.key >> shift) & 0xFF) as usize] += 1;
                }
            }
            &mut one_byte
        };
        if offsets[first_bucket] == n as u32 {
            continue;
        }
        // Radix inputs have at most u32::MAX entries. Reuse each histogram
        // in place once it becomes the current pass.
        let mut sum = 0;
        for slot in offsets.iter_mut() {
            let count = *slot;
            *slot = sum;
            sum += count;
        }

        for chunk in from.chunks(RADIX_CHECK_INTERVAL) {
            ctx.check()?;
            for &entry in chunk {
                let bucket = ((entry.key >> shift) & 0xFF) as usize;
                let pos = offsets[bucket];
                offsets[bucket] = pos + 1;
                to[pos as usize] = entry;
            }
        }
        in_dst = !in_dst;
    }

    Ok(in_dst)
}

/// Stable 8-bit LSD radix sort on `(u64, u32)` with single-pass histogramming,
/// constant-byte skipping, and bounded cancellation polling.
///
/// Returns `Ok(true)` if the sorted output resides in `dst`, or `Ok(false)` if it
/// resides in `src`.
fn lsd_radix_sort(ctx: &Ctx, src: &mut [RadixEntry], dst: &mut [RadixEntry]) -> Result<bool> {
    lsd_radix_sort_masked(ctx, src, dst, u8::MAX)
}

/// Scatter each stripe locally and record its cumulative bucket ends.
fn scatter_stripes(
    ctx: &Ctx,
    src: &[RadixEntry],
    dst: &mut [RadixEntry],
    shift: usize,
    chunk_len: usize,
    local_ends: &mut [[u32; 256]],
) -> Result<()> {
    // Phase A: parallel local scatter `src -> dst` inside disjoint chunks.
    src.par_chunks(chunk_len)
        .zip(dst.par_chunks_mut(chunk_len))
        .zip(local_ends.par_iter_mut())
        .try_for_each(|((s_chunk, d_chunk), l_ends)| -> Result<()> {
            let mut l_counts = [0u32; 256];
            for sub in s_chunk.chunks(RADIX_CHECK_INTERVAL) {
                ctx.check()?;
                for entry in sub {
                    l_counts[((entry.key >> shift) & 0xFF) as usize] += 1;
                }
            }
            let mut write_pos = [0u32; 256];
            let mut sum = 0u32;
            for (slot, &c) in write_pos.iter_mut().zip(l_counts.iter()) {
                *slot = sum;
                sum += c;
            }
            for sub in s_chunk.chunks(RADIX_CHECK_INTERVAL) {
                ctx.check()?;
                for &entry in sub {
                    let b = ((entry.key >> shift) & 0xFF) as usize;
                    let idx = write_pos[b] as usize;
                    write_pos[b] = (idx + 1) as u32;
                    d_chunk[idx] = entry;
                }
            }
            *l_ends = write_pos;
            Ok(())
        })
}

/// Gather each bucket in stripe order, preserving the original order of equal keys.
fn gather_stripes(
    ctx: &Ctx,
    src_buckets: &mut [&mut [RadixEntry]],
    dst: &[RadixEntry],
    chunk_len: usize,
    local_ends_ref: &[[u32; 256]],
) -> Result<()> {
    src_buckets
        .par_iter_mut()
        .enumerate()
        .try_for_each(|(b, out_bucket)| -> Result<()> {
            if out_bucket.is_empty() {
                return Ok(());
            }
            let mut write = 0usize;
            for (c, ends) in local_ends_ref.iter().enumerate() {
                let end_local = ends[b] as usize;
                let start_local = if b == 0 { 0 } else { ends[b - 1] as usize };
                let cnt = end_local - start_local;
                if cnt == 0 {
                    continue;
                }
                let c_base = c * chunk_len;
                let src_slice = &dst[c_base + start_local..c_base + end_local];
                let dst_slice = &mut out_bucket[write..write + cnt];
                if cnt <= RADIX_CHECK_INTERVAL {
                    ctx.check()?;
                    dst_slice.copy_from_slice(src_slice);
                } else {
                    for (d_sub, s_sub) in dst_slice
                        .chunks_mut(RADIX_CHECK_INTERVAL)
                        .zip(src_slice.chunks(RADIX_CHECK_INTERVAL))
                    {
                        ctx.check()?;
                        d_sub.copy_from_slice(s_sub);
                    }
                }
                write += cnt;
            }
            Ok(())
        })
}

/// Stable parallel MSB/LSD hybrid radix sort on `(u64, u32)` restricted to bytes in
/// `candidate_mask`. Returns the same buffer flag as the sequential kernel.
fn par_radix_sort_masked(
    ctx: &Ctx,
    src: &mut [RadixEntry],
    dst: &mut [RadixEntry],
    candidate_mask: u8,
) -> Result<bool> {
    let n = src.len();
    debug_assert_eq!(n, dst.len());
    if n <= 1 || candidate_mask == 0 {
        return Ok(false);
    }

    // Rayon may retain a reduction state at every split on a worker stack. Lend each
    // stripe its own heap slice instead, even for sparse masks in recursive calls.
    ctx.check()?;
    let stripes = rayon::current_num_threads()
        .min(MAX_PAR_MSB_CHUNKS)
        .min(n.div_ceil(RADIX_CHECK_INTERVAL));
    let chunk_len = n.div_ceil(stripes);
    let stripes = n.div_ceil(chunk_len);
    let descriptors = 2 * 256 * size_of::<&mut [RadixEntry]>();
    let counters = stripes * 9 * size_of::<[u32; 256]>();
    let Some(_buckets) = ctx.try_charge_optional(descriptors as u64) else {
        return lsd_radix_sort_masked(ctx, src, dst, candidate_mask);
    };
    let Some(histograms) = ctx.try_charge_optional(counters as u64) else {
        return lsd_radix_sort_masked(ctx, src, dst, candidate_mask);
    };
    let mut src_buckets = Vec::new();
    let mut dst_buckets = Vec::new();
    let mut storage = Vec::new();
    if src_buckets.try_reserve_exact(256).is_err()
        || dst_buckets.try_reserve_exact(256).is_err()
        || storage.try_reserve_exact(stripes * 9).is_err()
    {
        return lsd_radix_sort_masked(ctx, src, dst, candidate_mask);
    }
    storage.resize(stripes * 9, [0u32; 256]);
    let (hist, ends) = storage.split_at_mut(stripes * 8);
    hist.par_chunks_mut(8)
        .zip(src.par_chunks(chunk_len))
        .try_for_each(|(local, stripe)| -> Result<()> {
            for chunk in stripe.chunks(RADIX_CHECK_INTERVAL) {
                ctx.check()?;
                if candidate_mask == u8::MAX {
                    for entry in chunk {
                        for (lane, byte) in local.iter_mut().zip(entry.key.to_le_bytes()) {
                            lane[byte as usize] += 1;
                        }
                    }
                } else {
                    for entry in chunk {
                        let mut bits = candidate_mask;
                        while bits != 0 {
                            let lane = bits.trailing_zeros() as usize;
                            local[lane][entry.key.to_le_bytes()[lane] as usize] += 1;
                            bits &= bits - 1;
                        }
                    }
                }
            }
            Ok(())
        })?;
    // Stripes partition a slice of at most u32::MAX entries.
    let (counts, rest) = hist.split_at_mut(8);
    for stripe in rest.as_chunks::<8>().0 {
        for (sum, part) in counts.iter_mut().flatten().zip(stripe.iter().flatten()) {
            *sum += part;
        }
    }
    let first_key = src[0].key;
    let n_u32 = n as u32;
    let mut active_mask = 0u8;
    let mut msb_byte = None;
    for byte_idx in (0..8).rev() {
        if (candidate_mask >> byte_idx) & 1 == 0 {
            continue;
        }
        let shift = byte_idx * 8;
        let first_bucket = ((first_key >> shift) & 0xFF) as usize;
        if counts[byte_idx][first_bucket] != n_u32 {
            active_mask |= 1u8 << byte_idx;
            if msb_byte.is_none() {
                msb_byte = Some(byte_idx);
            }
        }
    }

    let Some(top_byte) = msb_byte else {
        // Every remaining candidate byte is constant: `src` is already sorted.
        return Ok(false);
    };

    scatter_stripes(ctx, src, dst, top_byte * 8, chunk_len, ends)?;
    let mut s_rest = src;
    for &len in &counts[top_byte] {
        let (bucket, tail) = s_rest.split_at_mut(len as usize);
        src_buckets.push(bucket);
        s_rest = tail;
    }
    gather_stripes(ctx, &mut src_buckets, dst, chunk_len, ends)?;
    drop(storage);
    drop(histograms);

    let remaining_mask = active_mask & !(1u8 << top_byte);
    if remaining_mask == 0 {
        return Ok(false);
    }
    let mut d_rest = dst;
    for bucket in &src_buckets {
        let (scratch, tail) = d_rest.split_at_mut(bucket.len());
        dst_buckets.push(scratch);
        d_rest = tail;
    }

    src_buckets
        .par_iter_mut()
        .zip(dst_buckets.par_iter_mut())
        .try_for_each(|(s_bucket, d_bucket)| -> Result<()> {
            let len = s_bucket.len();
            if len <= 1 {
                return Ok(());
            }
            ctx.check()?;
            let in_dst = if use_parallel(len) {
                par_radix_sort_masked(ctx, s_bucket, d_bucket, remaining_mask)?
            } else {
                lsd_radix_sort_masked(ctx, s_bucket, d_bucket, remaining_mask)?
            };
            if in_dst {
                copy_entries_checked(ctx, s_bucket, d_bucket)?;
            }
            Ok(())
        })?;

    Ok(false)
}

/// Stable radix sort on `(u64, u32)`: uses the parallel MSB/LSD hybrid on multi-threaded
/// large inputs (`use_parallel`) and the fast single-threaded 8-bit LSD radix sort
/// otherwise.
fn radix_sort_entries(ctx: &Ctx, src: &mut [RadixEntry], dst: &mut [RadixEntry]) -> Result<bool> {
    if use_parallel(src.len()) {
        par_radix_sort_masked(ctx, src, dst, u8::MAX)
    } else {
        lsd_radix_sort(ctx, src, dst)
    }
}

/// In-place, zero-allocation heapsort on `run` with bounded cancellation polling every
/// [`RADIX_CHECK_INTERVAL`] sift steps.
///
/// `cmp` must break ties by [`RadixEntry::pos`] so the order is total and matches
/// stable comparison sort without allocating an auxiliary merge buffer.
#[cfg_attr(not(test), allow(dead_code))]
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

    heapsort_entries_unchecked_order(ctx, run, cmp)
}

fn heapsort_entries_unchecked_order<F>(ctx: &Ctx, run: &mut [RadixEntry], cmp: &F) -> Result<()>
where
    F: Fn(&RadixEntry, &RadixEntry) -> Ordering,
{
    let n = run.len();
    if n < 2 {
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

fn is_ordered_checked<F>(ctx: &Ctx, run: &mut [RadixEntry], cmp: &F) -> Result<bool>
where
    F: Fn(&RadixEntry, &RadixEntry) -> Ordering + Sync,
{
    ctx.check()?;
    let n = run.len();
    if n < 2 {
        return Ok(true);
    }
    // Fast probe on the first 16 adjacent pairs rejects unsorted inputs in O(1).
    let probe = n.min(17);
    for w in run[..probe].windows(2) {
        if cmp(&w[0], &w[1]) == Ordering::Greater {
            return Ok(false);
        }
    }
    if n <= probe {
        return Ok(true);
    }

    if use_parallel(n) {
        let disordered = AtomicBool::new(false);
        let run_ref: &[RadixEntry] = run;
        let num_chunks = n.div_ceil(RADIX_CHECK_INTERVAL);
        (0..num_chunks)
            .into_par_iter()
            .try_for_each(|c| -> Result<()> {
                ctx.check()?;
                if disordered.load(AtomicOrdering::Relaxed) {
                    return Ok(());
                }
                let start = c * RADIX_CHECK_INTERVAL;
                let end = (start + RADIX_CHECK_INTERVAL).min(n);
                let check_end = (end + 1).min(n);
                for w in run_ref[start..check_end].windows(2) {
                    if cmp(&w[0], &w[1]) == Ordering::Greater {
                        disordered.store(true, AtomicOrdering::Relaxed);
                        return Ok(());
                    }
                }
                Ok(())
            })?;
        return Ok(!disordered.load(AtomicOrdering::Relaxed));
    }

    for (idx, w) in run[probe - 1..].windows(2).enumerate() {
        if idx.is_multiple_of(RADIX_CHECK_INTERVAL) {
            ctx.check()?;
        }
        if cmp(&w[0], &w[1]) == Ordering::Greater {
            return Ok(false);
        }
    }
    Ok(true)
}

#[inline]
fn median_of_three<F>(a: RadixEntry, b: RadixEntry, c: RadixEntry, cmp: &F) -> RadixEntry
where
    F: Fn(&RadixEntry, &RadixEntry) -> Ordering,
{
    if cmp(&a, &b) == Ordering::Less {
        if cmp(&b, &c) == Ordering::Less {
            b
        } else if cmp(&a, &c) == Ordering::Less {
            c
        } else {
            a
        }
    } else if cmp(&a, &c) == Ordering::Less {
        a
    } else if cmp(&b, &c) == Ordering::Less {
        c
    } else {
        b
    }
}

/// In-place, zero-allocation parallel 3-way introsort with bounded cancellation polling
/// and `heapsort_entries_unchecked_order` worst-case fallback.
fn introsort_entries_fallible<F>(ctx: &Ctx, run: &mut [RadixEntry], cmp: &F) -> Result<()>
where
    F: Fn(&RadixEntry, &RadixEntry) -> Ordering + Sync,
{
    let n = run.len();
    if n < 2 {
        return Ok(());
    }
    if is_ordered_checked(ctx, run, cmp)? {
        return Ok(());
    }
    let depth_limit = 2 * (usize::BITS - n.leading_zeros());
    introsort_recurse(ctx, run, depth_limit, cmp)
}

fn introsort_recurse<F>(
    ctx: &Ctx,
    mut slice: &mut [RadixEntry],
    mut depth_limit: u32,
    cmp: &F,
) -> Result<()>
where
    F: Fn(&RadixEntry, &RadixEntry) -> Ordering + Sync,
{
    loop {
        let len = slice.len();
        if len <= 32 {
            // In-place insertion sort for tiny subarrays.
            for i in 1..len {
                let mut j = i;
                while j > 0 && cmp(&slice[j - 1], &slice[j]) == Ordering::Greater {
                    slice.swap(j - 1, j);
                    j -= 1;
                }
            }
            return Ok(());
        }
        if depth_limit == 0 {
            return heapsort_entries_unchecked_order(ctx, slice, cmp);
        }
        ctx.check()?;
        depth_limit -= 1;

        let pivot = median_of_three(slice[0], slice[len / 2], slice[len - 1], cmp);
        let mut lt = 0usize;
        let mut i = 0usize;
        let mut gt = len;
        let mut steps = 0usize;
        while i < gt {
            steps += 1;
            if steps.is_multiple_of(INTROSORT_CHECK_INTERVAL) {
                ctx.check()?;
            }
            match cmp(&slice[i], &pivot) {
                Ordering::Less => {
                    slice.swap(lt, i);
                    lt += 1;
                    i += 1;
                }
                Ordering::Greater => {
                    gt -= 1;
                    slice.swap(i, gt);
                }
                Ordering::Equal => {
                    i += 1;
                }
            }
        }

        let (left, rest) = slice.split_at_mut(lt);
        let (_, right) = rest.split_at_mut(gt - lt);

        if use_parallel(len)
            && left.len() >= RADIX_CHECK_INTERVAL
            && right.len() >= RADIX_CHECK_INTERVAL
        {
            let (r_left, r_right) = rayon::join(
                || introsort_recurse(ctx, left, depth_limit, cmp),
                || introsort_recurse(ctx, right, depth_limit, cmp),
            );
            r_left?;
            r_right?;
            return Ok(());
        }

        // Tail-recurse on the larger side to keep stack depth O(log N).
        if left.len() < right.len() {
            introsort_recurse(ctx, left, depth_limit, cmp)?;
            slice = right;
        } else {
            introsort_recurse(ctx, right, depth_limit, cmp)?;
            slice = left;
        }
    }
}

/// Resolve one equal-key run `run` (length >= 2) via multi-word string prefix refinement,
/// secondary-key radix recursion, or in-place fallible (parallel) introsort.
#[allow(clippy::too_many_arguments)]
fn resolve_single_run<E, P, F>(
    ctx: &Ctx,
    run: &mut [RadixEntry],
    scratch: &mut [RadixEntry],
    key_idx: usize,
    kind: ExtractKind,
    prefix_offset: usize,
    num_keys: usize,
    extract_next: &E,
    extract_text_prefix: Option<&P>,
    cmp: &F,
) -> Result<()>
where
    E: Fn(&Ctx, usize, &mut [RadixEntry]) -> Result<Option<ExtractKind>> + Sync,
    P: Fn(&Ctx, usize, usize, &mut [RadixEntry]) -> Result<bool> + Sync,
    F: Fn(usize, usize) -> Ordering + Sync,
{
    let run_len = run.len();
    if run_len < 2 {
        return Ok(());
    }

    // Refine large text tie runs on subsequent 8-byte UTF-8 prefix words before falling
    // back to exact comparison sort. Reuses the already-charged `scratch` slice.
    let next_offset = prefix_offset + 8;
    if kind == ExtractKind::Text
        && run_len >= STRING_PREFIX_RUN_MIN
        && next_offset < STRING_PREFIX_MAX_OFFSET
        && let Some(extract_prefix) = extract_text_prefix
    {
        let any_longer = extract_prefix(ctx, key_idx, next_offset, run)?;
        if any_longer {
            let in_dst = radix_sort_entries(ctx, run, scratch)?;
            if in_dst {
                copy_entries_checked(ctx, run, scratch)?;
            }
            return resolve_radix_runs_inner(
                ctx,
                run,
                scratch,
                key_idx,
                ExtractKind::Text,
                next_offset,
                num_keys,
                extract_next,
                extract_text_prefix,
                cmp,
            );
        }
    }

    // For large runs where all rows are strictly equal on `key_idx`, recursively
    // radix-sort on `key_idx + 1` reusing the already-charged scratch slice.
    if kind == ExtractKind::Strict
        && key_idx + 1 < num_keys
        && run_len >= RADIX_THRESHOLD
        && let Some(next_kind) = extract_next(ctx, key_idx + 1, run)?
    {
        let in_dst = radix_sort_entries(ctx, run, scratch)?;
        if in_dst {
            copy_entries_checked(ctx, run, scratch)?;
        }
        return resolve_radix_runs_inner(
            ctx,
            run,
            scratch,
            key_idx + 1,
            next_kind,
            0,
            num_keys,
            extract_next,
            extract_text_prefix,
            cmp,
        );
    }

    let entry_cmp = |a: &RadixEntry, b: &RadixEntry| {
        cmp(a.pos as usize, b.pos as usize).then(a.pos.cmp(&b.pos))
    };
    if run_len >= RADIX_CHECK_INTERVAL {
        introsort_entries_fallible(ctx, run, &entry_cmp)?;
    } else {
        run.sort_unstable_by(entry_cmp);
    }
    Ok(())
}

/// Resolve equal-key runs after radix sorting, splitting across run boundaries in parallel
/// on multi-threaded large inputs with zero extra heap allocation.
#[allow(clippy::too_many_arguments)]
fn resolve_radix_runs_inner<E, P, F>(
    ctx: &Ctx,
    sorted: &mut [RadixEntry],
    scratch: &mut [RadixEntry],
    key_idx: usize,
    kind: ExtractKind,
    prefix_offset: usize,
    num_keys: usize,
    extract_next: &E,
    extract_text_prefix: Option<&P>,
    cmp: &F,
) -> Result<()>
where
    E: Fn(&Ctx, usize, &mut [RadixEntry]) -> Result<Option<ExtractKind>> + Sync,
    P: Fn(&Ctx, usize, usize, &mut [RadixEntry]) -> Result<bool> + Sync,
    F: Fn(usize, usize) -> Ordering + Sync,
{
    if kind == ExtractKind::Strict && key_idx + 1 >= num_keys {
        return Ok(());
    }

    let n = sorted.len();
    if n < 2 {
        return Ok(());
    }

    if use_parallel(n) {
        ctx.check()?;
        let mid = n / 2;
        let mid_key = sorted[mid].key;

        let mut left = mid;
        let mut steps = 0usize;
        while left > 0 && sorted[left - 1].key == mid_key {
            left -= 1;
            steps += 1;
            if steps.is_multiple_of(RADIX_CHECK_INTERVAL) {
                ctx.check()?;
            }
        }
        let mut right = mid + 1;
        while right < n && sorted[right].key == mid_key {
            right += 1;
            steps += 1;
            if steps.is_multiple_of(RADIX_CHECK_INTERVAL) {
                ctx.check()?;
            }
        }

        if left > 0 || right < n {
            let (s_left, s_rest) = sorted.split_at_mut(left);
            let (s_mid, s_right) = s_rest.split_at_mut(right - left);
            let (sc_left, sc_rest) = scratch.split_at_mut(left);
            let (sc_mid, sc_right) = sc_rest.split_at_mut(right - left);

            let left_big = s_left.len() >= PAR_RUN_SPLIT_MIN;
            let mid_big = s_mid.len() >= PAR_RUN_SPLIT_MIN;
            let right_big = s_right.len() >= PAR_RUN_SPLIT_MIN;
            let big_count = usize::from(left_big) + usize::from(mid_big) + usize::from(right_big);

            let run_left = |s: &mut [RadixEntry], sc: &mut [RadixEntry]| {
                resolve_radix_runs_inner(
                    ctx,
                    s,
                    sc,
                    key_idx,
                    kind,
                    prefix_offset,
                    num_keys,
                    extract_next,
                    extract_text_prefix,
                    cmp,
                )
            };
            let run_mid = |s: &mut [RadixEntry], sc: &mut [RadixEntry]| {
                resolve_single_run(
                    ctx,
                    s,
                    sc,
                    key_idx,
                    kind,
                    prefix_offset,
                    num_keys,
                    extract_next,
                    extract_text_prefix,
                    cmp,
                )
            };
            let run_right = |s: &mut [RadixEntry], sc: &mut [RadixEntry]| {
                resolve_radix_runs_inner(
                    ctx,
                    s,
                    sc,
                    key_idx,
                    kind,
                    prefix_offset,
                    num_keys,
                    extract_next,
                    extract_text_prefix,
                    cmp,
                )
            };

            if big_count < 2 {
                run_left(s_left, sc_left)?;
                run_mid(s_mid, sc_mid)?;
                run_right(s_right, sc_right)?;
                return Ok(());
            }

            if !left_big {
                run_left(s_left, sc_left)?;
                let (r2, r3) =
                    rayon::join(|| run_mid(s_mid, sc_mid), || run_right(s_right, sc_right));
                r2?;
                r3?;
            } else if !right_big {
                let (r1, r2) = rayon::join(|| run_left(s_left, sc_left), || run_mid(s_mid, sc_mid));
                r1?;
                r2?;
                run_right(s_right, sc_right)?;
            } else if !mid_big {
                let (r12, r3) = rayon::join(
                    || {
                        run_left(s_left, sc_left)?;
                        run_mid(s_mid, sc_mid)
                    },
                    || run_right(s_right, sc_right),
                );
                r12?;
                r3?;
            } else {
                let (r1, (r2, r3)) = rayon::join(
                    || run_left(s_left, sc_left),
                    || rayon::join(|| run_mid(s_mid, sc_mid), || run_right(s_right, sc_right)),
                );
                r1?;
                r2?;
                r3?;
            }
            return Ok(());
        } else {
            return resolve_single_run(
                ctx,
                sorted,
                scratch,
                key_idx,
                kind,
                prefix_offset,
                num_keys,
                extract_next,
                extract_text_prefix,
                cmp,
            );
        }
    }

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

        resolve_single_run(
            ctx,
            &mut sorted[start..i],
            &mut scratch[start..i],
            key_idx,
            kind,
            prefix_offset,
            num_keys,
            extract_next,
            extract_text_prefix,
            cmp,
        )?;
    }

    Ok(())
}

/// Dummy function-pointer type used when passing `None` for the optional text prefix
/// refinement callback in [`resolve_radix_runs_inner`].
type PrefixExtractorFn = fn(&Ctx, usize, usize, &mut [RadixEntry]) -> Result<bool>;

const NO_PREFIX: Option<&PrefixExtractorFn> = None;

/// Resolve equal-key runs after radix sorting, recursing onto subsequent radix-eligible
/// sort keys when a strict-key run is large, or sorting runs in place with the exact
/// comparator (zero extra heap allocation and bounded cancellation polling).
#[cfg_attr(not(test), allow(dead_code))]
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
    E: Fn(&Ctx, usize, &mut [RadixEntry]) -> Result<Option<bool>> + Sync,
    F: Fn(usize, usize) -> Ordering + Sync,
{
    let kind = if strict {
        ExtractKind::Strict
    } else {
        ExtractKind::Coarse
    };
    resolve_radix_runs_inner(
        ctx,
        sorted,
        scratch,
        key_idx,
        kind,
        0,
        num_keys,
        &|c, k, slice| {
            Ok(extract_next(c, k, slice)?.map(|s| {
                if s {
                    ExtractKind::Strict
                } else {
                    ExtractKind::Coarse
                }
            }))
        },
        NO_PREFIX,
        cmp,
    )
}

/// Sort row positions `0..n` by `key_vals` (one [`Column<Option<Value>>`] per ORDER BY
/// key) with directions `asc`, breaking ties by input position.
///
/// For `n >= RADIX_THRESHOLD` on homogeneous radix-eligible primary keys, charges the
/// scratch buffers to `ctx` via [`Ctx::try_charge_optional`] and runs a stable radix sort
/// (parallel MSB/LSD hybrid on multi-threaded large inputs, single-threaded 8-bit LSD
/// otherwise) with exact tie-breaking. Falls back cleanly to in-place comparison sort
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
        let mut src = alloc_entries(ctx, n)?;

        if let Some(kind) = extract_value_keys_kind(ctx, &key_vals[0], asc[0], true, &mut src)? {
            let mut dst = alloc_entries(ctx, n)?;
            let in_dst = radix_sort_entries(ctx, &mut src, &mut dst)?;
            let (sorted, scratch) = if in_dst {
                (&mut dst[..], &mut src[..])
            } else {
                (&mut src[..], &mut dst[..])
            };

            let extract_next = |c: &Ctx, k: usize, slice: &mut [RadixEntry]| {
                extract_value_keys_kind(c, &key_vals[k], asc[k], false, slice)
            };
            let extract_prefix = |c: &Ctx, k: usize, offset: usize, slice: &mut [RadixEntry]| {
                extract_value_str_prefix(c, &key_vals[k], asc[k], offset, slice)
            };

            if asc.len() == 1 && kind == ExtractKind::Text {
                let col0 = &key_vals[0];
                let up0 = asc[0];
                let cmp_text = |a: usize, b: usize| {
                    let o = value_text(col0.get(a)).cmp(&value_text(col0.get(b)));
                    if up0 { o } else { o.reverse() }
                };
                resolve_radix_runs_inner(
                    ctx,
                    sorted,
                    scratch,
                    0,
                    kind,
                    0,
                    1,
                    &extract_next,
                    Some(&extract_prefix),
                    &cmp_text,
                )?;
            } else {
                resolve_radix_runs_inner(
                    ctx,
                    sorted,
                    scratch,
                    0,
                    kind,
                    0,
                    asc.len(),
                    &extract_next,
                    Some(&extract_prefix),
                    &cmp,
                )?;
            }

            let out = collect_positions_checked(ctx, sorted)?;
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
/// Uses the same charged radix fast path as [`sort_positions_by_keys`] (including
/// `Prim::BaseIri` ordinals), falling back cleanly to comparison sort when ineligible or
/// when the memory budget refuses the scratch buffer.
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
        let mut src = alloc_entries(ctx, n)?;

        if let Some(kind) = extract_sortkey_keys_kind(ctx, keys, 0, asc[0], true, &mut src)? {
            let mut dst = alloc_entries(ctx, n)?;
            let in_dst = radix_sort_entries(ctx, &mut src, &mut dst)?;
            let (sorted, scratch) = if in_dst {
                (&mut dst[..], &mut src[..])
            } else {
                (&mut src[..], &mut dst[..])
            };

            let extract_next = |c: &Ctx, k: usize, slice: &mut [RadixEntry]| {
                extract_sortkey_keys_kind(c, keys, k, asc[k], false, slice)
            };
            let extract_prefix = |c: &Ctx, k: usize, offset: usize, slice: &mut [RadixEntry]| {
                extract_sortkey_str_prefix(c, keys, k, asc[k], offset, slice)
            };

            if asc.len() == 1 && kind == ExtractKind::Text {
                let up0 = asc[0];
                let cmp_text = |a: usize, b: usize| {
                    let o = value_text(&keys[a][0].value).cmp(&value_text(&keys[b][0].value));
                    if up0 { o } else { o.reverse() }
                };
                resolve_radix_runs_inner(
                    ctx,
                    sorted,
                    scratch,
                    0,
                    kind,
                    0,
                    1,
                    &extract_next,
                    Some(&extract_prefix),
                    &cmp_text,
                )?;
            } else {
                resolve_radix_runs_inner(
                    ctx,
                    sorted,
                    scratch,
                    0,
                    kind,
                    0,
                    asc.len(),
                    &extract_next,
                    Some(&extract_prefix),
                    &cmp,
                )?;
            }

            let out = collect_positions_checked(ctx, sorted)?;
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

    // Fast pre-check before charging/allocating scratch: reject non-inline columns
    // (such as Tag::Vocab strings/IRIs) immediately with zero allocation.
    for &id in &ids[..n.min(64)] {
        if matches!(
            id.tag(),
            Tag::Special | Tag::BNode | Tag::Vocab | Tag::Delta | Tag::Local
        ) {
            return Ok(None);
        }
    }

    let Some(_scratch_charge) =
        ctx.try_charge_optional((n as u64).saturating_mul(2 * size_of::<RadixEntry>() as u64))
    else {
        return Ok(None);
    };

    let flip = if asc { 0u64 } else { u64::MAX };
    let mut src = alloc_entries(ctx, n)?;

    let domain = if use_parallel(n) {
        let aborted = AtomicBool::new(false);
        let reduced = src
            .par_chunks_mut(RADIX_CHECK_INTERVAL)
            .zip(ids.par_chunks(RADIX_CHECK_INTERVAL))
            .enumerate()
            .try_fold(
                || Some(IdDomain::UndefOnly),
                |acc, (chunk_idx, (dst_chunk, id_chunk))| -> Result<Option<IdDomain>> {
                    ctx.check()?;
                    if aborted.load(AtomicOrdering::Relaxed) || acc.is_none() {
                        return Ok(None);
                    }
                    let base = chunk_idx * RADIX_CHECK_INTERVAL;
                    let res = extract_id_chunk(id_chunk, flip, base, dst_chunk);
                    let merged = merge_id_domain(acc, res);
                    if merged.is_none() {
                        aborted.store(true, AtomicOrdering::Relaxed);
                    }
                    Ok(merged)
                },
            )
            .try_reduce(
                || Some(IdDomain::UndefOnly),
                |a, b| Ok(merge_id_domain(a, b)),
            )?;
        let Some(d) = reduced else {
            drop(src);
            return Ok(None);
        };
        d
    } else {
        let mut acc = Some(IdDomain::UndefOnly);
        for (chunk_idx, (dst_chunk, id_chunk)) in src
            .chunks_mut(RADIX_CHECK_INTERVAL)
            .zip(ids.chunks(RADIX_CHECK_INTERVAL))
            .enumerate()
        {
            ctx.check()?;
            let base = chunk_idx * RADIX_CHECK_INTERVAL;
            let res = extract_id_chunk(id_chunk, flip, base, dst_chunk);
            acc = merge_id_domain(acc, res);
            if acc.is_none() {
                drop(src);
                return Ok(None);
            }
        }
        let Some(d) = acc else {
            drop(src);
            return Ok(None);
        };
        d
    };

    if domain == IdDomain::UndefOnly {
        drop(src);
        return Ok(Some((0..n).collect()));
    }

    let mut dst = alloc_entries(ctx, n)?;
    let in_dst = radix_sort_entries(ctx, &mut src, &mut dst)?;
    let (sorted, scratch) = if in_dst {
        (&mut dst[..], &mut src[..])
    } else {
        (&mut src[..], &mut dst[..])
    };

    if domain == IdDomain::Decimal {
        let cmp_dec = |a: usize, b: usize| {
            let ia = ids[a];
            let ib = ids[b];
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
            if asc { o } else { o.reverse() }
        };
        resolve_radix_runs_inner(
            ctx,
            sorted,
            scratch,
            0,
            ExtractKind::Coarse,
            0,
            1,
            &|_, _, _| Ok(None),
            NO_PREFIX,
            &cmp_dec,
        )?;
    }

    let out = collect_positions_checked(ctx, sorted)?;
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

    /// Short-circuit only a strictly worse pair of integer first keys.
    /// Ties and mixed numeric types still go through the full comparator.
    #[inline]
    pub(super) fn rejects_integer(&self, value: i64) -> bool {
        if self.heap.len() < self.k || self.k == 0 {
            return false;
        }
        let Some(Value::Integer(worst)) = &self.heap[0].keys[0].value else {
            return false;
        };
        if self.asc[0] {
            value > i64::from(*worst)
        } else {
            value < i64::from(*worst)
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

    fn sift_down(&mut self, i: usize) {
        self.sift_down_to(i, self.heap.len());
    }

    fn sift_down_to(&mut self, mut i: usize, n: usize) {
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

    /// Drain the already admitted heap in place, even when every row fit.
    /// Each extraction fixes the worst remaining entry at the end. The
    /// sequence number in `worse` keeps equal keys in arrival order.
    pub(super) fn into_sorted_in_place(
        mut self,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<Vec<Entry<P>>> {
        for end in (1..self.heap.len()).rev() {
            if end.is_multiple_of(256) {
                check()?;
            }
            self.heap.swap(0, end);
            self.sift_down_to(0, end);
        }
        Ok(self.heap)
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
    pub(super) fn reserve_slots(&mut self, extra: usize) -> Result<()> {
        let rows = self.used_slots().saturating_add(extra);
        super::table::row_end(rows)?;
        self.ids
            .try_reserve(extra.saturating_mul(self.width))
            .map_err(|_| crate::Error::invalid("top-k row storage exceeds allocation limits"))
    }

    #[inline]
    fn alloc_slot(&mut self) -> Result<u32> {
        if let Some(slot) = self.free.pop() {
            return Ok(slot);
        }
        let slot = super::table::row_slot(self.used_slots())?;
        if self.ids.capacity() - self.ids.len() < self.width {
            self.reserve_slots(1)?;
        }
        self.ids
            .resize(self.ids.len() + self.width, crate::id::Id::UNDEF);
        Ok(slot)
    }

    #[inline]
    pub(super) fn insert_direct(
        &mut self,
        table: &super::table::Table,
        row: usize,
        added_key_bytes: u64,
    ) -> Result<u32> {
        let slot = self.alloc_slot()?;
        let at = slot as usize * self.width;
        for (j, col) in table.cols.iter().enumerate() {
            self.ids[at + j] = col[row];
        }
        self.key_bytes = self.key_bytes.saturating_add(added_key_bytes);
        Ok(slot)
    }

    #[inline]
    pub(super) fn insert_mapped(
        &mut self,
        table: &super::table::Table,
        row: usize,
        cols: &[Option<usize>],
        added_key_bytes: u64,
    ) -> Result<u32> {
        let slot = self.alloc_slot()?;
        let at = slot as usize * self.width;
        for (j, col) in cols.iter().enumerate() {
            self.ids[at + j] = col.map_or(crate::id::Id::UNDEF, |c| table.cols[c][row]);
        }
        self.key_bytes = self.key_bytes.saturating_add(added_key_bytes);
        Ok(slot)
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
