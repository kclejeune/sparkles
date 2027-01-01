//! Data ranges in normal form over the whole OWL 2 datatype map.
//!
//! A normal form is a base, a union over the families of the map of sets that each
//! family represents exactly, together with finite sets of values included beyond the
//! base and excluded from it. Values that a family's base represents as points, the
//! numbers, the floating-point and Boolean values, the date-times without an offset and
//! the strings of the classes with at most three members, are never held in the
//! exceptions. Equal ranges then intern to one id except when a larger finite class,
//! such as `xsd:hexBinary` of length 1, is held in the base by one and in the exceptions
//! by the other. Ids are therefore cache keys: whether one range is within another is
//! decided through sizes, never by comparing ids.

use super::super::{RANGE_POLL_STEP, dl_reduce::dr_retained_bytes_poll};
use super::bcp47;
use super::sets::{CAP, Dense, Disc, End, Rat, Size, Step, search_by};
use super::value::{self, DVal, NAN, Unsupported, double_key, float_key};
use crate::datatypes;
use crate::model::{DataRange, Datatype, Literal};
use crate::vocab;
use num_bigint::BigInt;
use rustc_hash::{FxHashMap, FxHasher};
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, OnceLock};

/// The cells of the string chain `string ⊃ normalizedString ⊃ token ⊃ NMTOKEN ⊃ Name ⊃
/// NCName ⊃ language`: cell `i` holds the strings at level `i` and not at level `i + 1`.
pub const CELLS: usize = 7;

/// The number of characters of XML 1.0, the size of each string position.
pub const XML_CHARS: u128 = 1_112_033;

/// The offsets of a date-time from -14:00 to +14:00 in minutes.
pub const OFFSETS: u128 = 1681;

/// Fourteen hours in seconds, the widest offset.
const FOURTEEN_HOURS: i64 = 14 * 3600;

type Len = Disc<u64>;

fn len_all() -> Len {
    len_from(0)
}
fn len_not(l: &Len) -> Len {
    l.not(&End::At(0), &End::Max)
}
fn len_from(lo: u64) -> Len {
    Disc::range(End::At(lo), End::Max)
}
fn len_not_from(l: &Len, lo: u64) -> Len {
    l.not(&End::At(lo), &End::Max)
}

/// The shortest length that each cell of the string chain holds in its base. The
/// shorter strings of a cell are a class of at most three members held as [`Tiny`]
/// bits: the tab, line feed and carriage return in cell 0, the space in cell 1, the
/// empty string in cell 2 and `:` in cell 4. The cells with no string of length 0 or 1
/// start where their strings do.
const CELL_MIN: [u64; CELLS] = [2, 2, 1, 1, 2, 1, 1];

/// The shortest length of `xsd:anyURI`, `xsd:hexBinary` and `xsd:base64Binary` in the
/// base, whose single values of length 0 are [`Tiny`] bits.
const BIN_MIN: u64 = 1;

/// The members of the classes of at most three values, one bit each.
struct Tiny;

impl Tiny {
    const TAB: u16 = 1 << 0;
    const LF: u16 = 1 << 1;
    const CR: u16 = 1 << 2;
    const SPACE: u16 = 1 << 3;
    const EMPTY: u16 = 1 << 4;
    const COLON: u16 = 1 << 5;
    const URI: u16 = 1 << 6;
    const HEX: u16 = 1 << 7;
    const B64: u16 = 1 << 8;
    const ALL: u16 = (1 << 9) - 1;
    /// the bits of the plain strings, by cell and length
    const STR: [(u16, usize, u64); 6] = [
        (Tiny::TAB, 0, 1),
        (Tiny::LF, 0, 1),
        (Tiny::CR, 0, 1),
        (Tiny::SPACE, 1, 1),
        (Tiny::EMPTY, 2, 0),
        (Tiny::COLON, 4, 1),
    ];
    const PLAIN: u16 = Tiny::TAB | Tiny::LF | Tiny::CR | Tiny::SPACE | Tiny::EMPTY | Tiny::COLON;
    fn of(v: &DVal) -> Option<u16> {
        Some(match v {
            DVal::Str(s) => match s.as_str() {
                "\t" => Tiny::TAB,
                "\n" => Tiny::LF,
                "\r" => Tiny::CR,
                " " => Tiny::SPACE,
                "" => Tiny::EMPTY,
                ":" => Tiny::COLON,
                _ => return None,
            },
            DVal::Uri(s) if s.is_empty() => Tiny::URI,
            DVal::Hex(b) if b.is_empty() => Tiny::HEX,
            DVal::B64(b) if b.is_empty() => Tiny::B64,
            _ => return None,
        })
    }
    /// The plain string bits of the cells from `k` on.
    fn from_level(k: usize) -> u16 {
        Tiny::STR
            .iter()
            .filter(|(_, c, _)| *c >= k)
            .fold(0, |a, (b, _, _)| a | b)
    }
}

fn dec_m(q: &Rat) -> bool {
    q.is_decimal() && !q.is_int()
}
fn rat_m(q: &Rat) -> bool {
    !q.is_decimal()
}
fn irr_m(_: &Rat) -> bool {
    false
}
fn time_m(q: &Rat) -> bool {
    q.is_decimal()
}

fn float_dom() -> (End<u64>, End<u64>) {
    (
        End::At(float_key(f32::NEG_INFINITY)),
        End::At(float_key(f32::INFINITY)),
    )
}
fn double_dom() -> (End<u64>, End<u64>) {
    (
        End::At(double_key(f64::NEG_INFINITY)),
        End::At(double_key(f64::INFINITY)),
    )
}

/// The strings with language tags: a set of lengths for each tag, the set of the
/// longest basic language range in `over` that matches the tag, or `default`. No entry
/// of `over` equals the set it overrides, so the form is unique.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Tags {
    default: Len,
    // Each key occurs once, in bytewise lexical order.
    over: Vec<(String, Len)>,
}

impl Tags {
    fn uniform(l: Len) -> Tags {
        Tags {
            default: l,
            over: Vec::new(),
        }
    }
    /// The set of the longest key that matches `tag`, among the proper prefixes of the
    /// tag when `proper`.
    fn eff(&self, tag: &str, proper: bool) -> &Len {
        let tag = if proper {
            let Some((prefix, _)) = tag.rsplit_once('-') else {
                return &self.default;
            };
            prefix
        } else {
            tag
        };
        self.eff_checked(tag, &mut |_| Ok::<_, std::convert::Infallible>(()))
            .unwrap_or_else(|never| match never {})
    }

    /// The sorted slice holds exactly the keys with the prefix consumed so far.
    /// Each pair of binary searches inspects only the next byte, so even nested
    /// overrides do not repeatedly compare a long shared prefix.
    fn eff_checked<E>(
        &self,
        tag: &str,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<&Len, E> {
        let mut candidates = self.over.as_slice();
        let mut found = &self.default;
        let bytes = tag.as_bytes();
        for (i, &byte) in bytes.iter().enumerate() {
            let Some((first, len)) = candidates.first() else {
                break;
            };
            if candidates.len() == 1 {
                let n = first.len();
                if (n == bytes.len() || bytes.get(n) == Some(&b'-'))
                    && value::eq_bytes_checked(&first.as_bytes()[i..], &bytes[i..n], tick)?
                {
                    found = len;
                }
                return Ok(found);
            }
            if first.len() == i && byte == b'-' {
                found = len;
            }
            let mut probes = 0;
            let lo = candidates.partition_point(|(key, _)| {
                probes += 1;
                key.as_bytes().get(i) < Some(&byte)
            });
            let tail = &candidates[lo..];
            let count = tail.partition_point(|(key, _)| {
                probes += 1;
                key.as_bytes().get(i) == Some(&byte)
            });
            tick(probes)?;
            candidates = &tail[..count];
        }
        if let Some((key, len)) = candidates.first()
            && key.len() == bytes.len()
        {
            found = len;
        }
        Ok(found)
    }

    fn map2(&self, o: &Tags, f: impl Fn(&Len, &Len) -> Len) -> Tags {
        let keys: BTreeSet<&String> = self
            .over
            .iter()
            .chain(&o.over)
            .map(|(key, _)| key)
            .collect();
        let mut r = Tags {
            default: f(&self.default, &o.default),
            over: keys
                .into_iter()
                .map(|k| (k.clone(), f(self.eff(k, false), o.eff(k, false))))
                .collect(),
        };
        r.canon();
        r
    }
    fn map1(&self, f: impl Fn(&Len) -> Len) -> Tags {
        let mut r = Tags {
            default: f(&self.default),
            over: self.over.iter().map(|(k, l)| (k.clone(), f(l))).collect(),
        };
        r.canon();
        r
    }
    fn canon(&mut self) {
        let keep: Vec<bool> = self
            .over
            .iter()
            .map(|(k, l)| self.eff(k, true) != l)
            .collect();
        let mut keep = keep.into_iter();
        self.over
            .retain(|_| keep.next().expect("one decision per override"));
    }
    /// The number of tagged strings. A tag is one of the irregular grandfathered tags,
    /// which are counted one by one, or one of the infinitely many others. The tags that
    /// no key matches include infinitely many others while there are fewer keys than
    /// primary subtags of two letters, and a key whose range matches other tags governs
    /// infinitely many of them unless longer keys cover the extensions of its
    /// [`bcp47::open_completion`], which the count of fewer than 36 keys rules out. A
    /// case outside these is not known.
    fn size(&self) -> Size {
        let mut s = Size::ZERO;
        for g in bcp47::IRREGULAR {
            s = s.add(sum_lengths(self.eff(g, false), |n| exact_pow(XML_CHARS, n)));
        }
        if !self.default.is_empty() {
            s = s.add(if self.over.len() < 26 * 26 {
                Size::INFINITE
            } else {
                Size::UNKNOWN
            });
        }
        for (k, l) in &self.over {
            if l.is_empty() {
                continue;
            }
            let Some(c) = bcp47::open_completion(k) else {
                continue;
            };
            let longer = self
                .over
                .iter()
                .map(|(key, _)| key)
                .filter(|o| *o != k && bcp47::prefix(k, o));
            let between = longer.clone().any(|o| bcp47::prefix(o, &c));
            let beyond = longer.filter(|o| bcp47::prefix(&c, o)).count();
            s = s.add(if !between && beyond < 36 {
                Size::INFINITE
            } else {
                Size::UNKNOWN
            });
        }
        s
    }
}

/// A data range in normal form.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Nf {
    int: Disc<BigInt>,
    dec: Dense,
    rat: Dense,
    irr: Dense,
    float: Disc<u64>,
    float_nan: bool,
    double: Disc<u64>,
    double_nan: bool,
    cells: [Len; CELLS],
    tags: Tags,
    uri: Len,
    hex: Len,
    b64: Len,
    /// bit 0 for false, bit 1 for true
    boolean: u8,
    /// the members of the classes of at most three values, by [`Tiny`] bit
    tiny: u16,
    /// date-times with an offset, by the instant
    toff: Dense,
    /// date-times without an offset, by the local time read as UTC
    tloc: Dense,
    xml: bool,
    /// the values of the data domain outside every datatype of the map, which the
    /// Direct Semantics allows (§2.2): `rdfs:Literal` is the whole domain
    other: bool,
    // Both exception lists are strictly increasing in DVal order.
    inc: Vec<DVal>,
    exc: Vec<DVal>,
}

#[derive(Clone, Copy)]
enum Op {
    Meet,
    Join,
}

impl Op {
    fn b(self, a: bool, b: bool) -> bool {
        match self {
            Op::Meet => a && b,
            Op::Join => a || b,
        }
    }
    fn disc<T: Step>(self, a: &Disc<T>, b: &Disc<T>) -> Disc<T> {
        match self {
            Op::Meet => a.meet(b),
            Op::Join => a.join(b),
        }
    }
    fn dense(self, a: &Dense, b: &Dense, m: fn(&Rat) -> bool) -> Dense {
        a.op(b, |x, y| self.b(x, y), m)
    }
}

fn chars(s: &str) -> u64 {
    s.chars().count() as u64
}

/// The cell of the string chain that holds `s`, a string of XML characters.
pub fn cell_of(s: &str) -> usize {
    if !datatypes::normalized(s) {
        0
    } else if !datatypes::token(s) {
        1
    } else if s.is_empty() || !s.chars().all(datatypes::is_name_char) {
        2
    } else if !datatypes::name(s, true) {
        3
    } else if !datatypes::name(s, false) {
        4
    } else if !datatypes::language_tag(s) {
        5
    } else {
        6
    }
}

fn text_chunks<E>(
    mut text: &str,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
    mut visit: impl FnMut(&str),
) -> Result<(), E> {
    while !text.is_empty() {
        let (chunk, rest) = text.split_at(text.floor_char_boundary(RANGE_POLL_STEP));
        tick(chunk.len())?;
        visit(chunk);
        text = rest;
    }
    Ok(())
}

fn chars_checked<E>(text: &str, tick: &mut impl FnMut(usize) -> Result<(), E>) -> Result<u64, E> {
    let mut len = 0;
    text_chunks(text, tick, |chunk| len += chars(chunk))?;
    Ok(len)
}

/// The decoded value already consists of XML characters. Count its scalar values and
/// decide the same string-chain cell as `cell_of` without rescanning entire strings.
fn string_cell_checked<E>(
    text: &str,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<(usize, u64), E> {
    let mut len = 0;
    let mut normalized = true;
    let mut token = !text.starts_with(' ') && !text.ends_with(' ');
    let mut previous_space = false;
    let mut nmtoken = !text.is_empty();
    let mut name = text.chars().next().is_some_and(|ch| {
        let mut utf8 = [0; 4];
        datatypes::name(ch.encode_utf8(&mut utf8), true)
    });
    let mut no_colon = true;
    let mut language = true;
    let mut first_subtag = true;
    let mut subtag = 0;
    text_chunks(text, tick, |chunk| {
        for ch in chunk.chars() {
            len += 1;
            normalized &= !matches!(ch, '\r' | '\n' | '\t');
            token &= !(previous_space && ch == ' ');
            previous_space = ch == ' ';
            nmtoken &= datatypes::is_name_char(ch);
            no_colon &= ch != ':';
            if language {
                if ch == '-' && subtag > 0 {
                    first_subtag = false;
                    subtag = 0;
                } else if subtag < 8
                    && (ch.is_ascii_alphabetic() || (!first_subtag && ch.is_ascii_digit()))
                {
                    subtag += 1;
                } else {
                    language = false;
                }
            }
        }
    })?;
    name &= nmtoken;
    let cell = if !normalized {
        0
    } else if !token {
        1
    } else if !nmtoken {
        2
    } else if !name {
        3
    } else if !no_colon {
        4
    } else if !language || subtag == 0 {
        5
    } else {
        6
    };
    Ok((cell, len))
}

impl Nf {
    pub fn empty() -> Nf {
        Nf {
            int: Disc::empty(),
            dec: Dense::empty(),
            rat: Dense::empty(),
            irr: Dense::empty(),
            float: Disc::empty(),
            float_nan: false,
            double: Disc::empty(),
            double_nan: false,
            cells: std::array::from_fn(|_| Disc::empty()),
            tags: Tags::uniform(Disc::empty()),
            uri: Disc::empty(),
            hex: Disc::empty(),
            b64: Disc::empty(),
            boolean: 0,
            tiny: 0,
            toff: Dense::empty(),
            tloc: Dense::empty(),
            xml: false,
            other: false,
            inc: Vec::new(),
            exc: Vec::new(),
        }
    }

    /// `rdfs:Literal`, every data value.
    pub fn full() -> Nf {
        let (flo, fhi) = float_dom();
        let (dlo, dhi) = double_dom();
        Nf {
            int: Disc::range(End::Min, End::Max),
            dec: Dense::full(),
            rat: Dense::full(),
            irr: Dense::full(),
            float: Disc::range(flo, fhi),
            float_nan: true,
            double: Disc::range(dlo, dhi),
            double_nan: true,
            cells: std::array::from_fn(|i| len_from(CELL_MIN[i])),
            tags: Tags::uniform(len_all()),
            uri: len_from(BIN_MIN),
            hex: len_from(BIN_MIN),
            b64: len_from(BIN_MIN),
            boolean: 3,
            tiny: Tiny::ALL,
            toff: Dense::full(),
            tloc: Dense::full(),
            xml: true,
            other: true,
            inc: Vec::new(),
            exc: Vec::new(),
        }
    }

    fn base_contains(&self, v: &DVal) -> bool {
        if let Some(b) = Tiny::of(v) {
            return self.tiny & b != 0;
        }
        match v {
            DVal::Real(q) => {
                if q.is_int() {
                    self.int.contains(&q.floor())
                } else if q.is_decimal() {
                    self.dec.contains(q)
                } else {
                    self.rat.contains(q)
                }
            }
            DVal::Float(k) => {
                if *k == NAN {
                    self.float_nan
                } else {
                    self.float.contains(k)
                }
            }
            DVal::Double(k) => {
                if *k == NAN {
                    self.double_nan
                } else {
                    self.double.contains(k)
                }
            }
            DVal::Str(s) => self.cells[cell_of(s)].contains(&chars(s)),
            DVal::Lang(s, t) => self.tags.eff(t, false).contains(&chars(s)),
            DVal::Uri(s) => self.uri.contains(&chars(s)),
            DVal::Hex(b) => self.hex.contains(&(b.len() as u64)),
            DVal::B64(b) => self.b64.contains(&(b.len() as u64)),
            DVal::Bool(b) => self.boolean & (1 << u8::from(*b)) != 0,
            DVal::Time(q, Some(_)) => self.toff.contains(q),
            DVal::Time(q, None) => self.tloc.contains(q),
            DVal::Xml(_) => self.xml,
        }
    }

    pub fn contains(&self, v: &DVal) -> bool {
        if self.inc.binary_search(v).is_ok() {
            return true;
        }
        if self.exc.binary_search(v).is_ok() {
            return false;
        }
        self.base_contains(v)
    }

    fn contains_checked<E>(&self, v: &DVal, check: &RangeCheck<'_, E>) -> Result<bool, E> {
        let checked_search = match v {
            DVal::Str(s) | DVal::Uri(s) | DVal::Xml(s) => s.len() > RANGE_POLL_STEP,
            DVal::Lang(s, t) => s.len().saturating_add(t.len()) > RANGE_POLL_STEP,
            DVal::Hex(b) | DVal::B64(b) => b.len() > RANGE_POLL_STEP,
            DVal::Real(_) | DVal::Time(..) => true,
            _ => false,
        };
        for (points, included) in [(&self.inc, true), (&self.exc, false)] {
            let found = if checked_search {
                search_by(points, |point| check.point_order(point, v))?.is_ok()
            } else {
                points.binary_search(v).is_ok()
            };
            if found {
                return Ok(included);
            }
        }
        self.base_contains_checked(v, check)
    }

    fn base_contains_checked<E>(&self, v: &DVal, check: &RangeCheck<'_, E>) -> Result<bool, E> {
        if let Some(bit) = Tiny::of(v) {
            return Ok(self.tiny & bit != 0);
        }
        let mut tick = |units| (check.work)(units);
        Ok(match v {
            DVal::Real(q) => {
                if let Some(integer) = q.integer() {
                    self.int.contains_integer_checked(integer, check.work)?
                } else if let (Some(decimal), Some(rational)) =
                    (self.dec.constant(), self.rat.constant())
                    && decimal == rational
                {
                    decimal
                } else {
                    let decimal = check.scratch(q.bytes(), || q.is_decimal_checked(&mut tick))?;
                    let family = if decimal { &self.dec } else { &self.rat };
                    family.contains_checked(|bound| check.rat_order(bound, q))?
                }
            }
            DVal::Time(q, offset) => {
                let family = if offset.is_some() {
                    &self.toff
                } else {
                    &self.tloc
                };
                family.contains_checked(|bound| check.rat_order(bound, q))?
            }
            DVal::Str(text) => {
                let (cell, len) = string_cell_checked(text, &mut tick)?;
                self.cells[cell].contains(&len)
            }
            DVal::Lang(text, tag) => self
                .tags
                .eff_checked(tag, &mut tick)?
                .contains(&chars_checked(text, &mut tick)?),
            DVal::Uri(text) => self.uri.contains(&chars_checked(text, &mut tick)?),
            _ => self.base_contains(v),
        })
    }

    /// Whether this is the normal form of the entire xsd:string value space.
    pub(in super::super) fn is_string_space(&self) -> bool {
        self.tiny == Tiny::PLAIN
            && self.inc.is_empty()
            && self.int.is_empty()
            && self.only_scalar_parts()
            && self
                .cells
                .iter()
                .zip(CELL_MIN)
                .all(|(cell, min)| cell.iv.as_slice() == [(End::At(min), End::Max)])
    }

    /// The kind of a canonical singleton in the scalar component grammar. The two
    /// string representations are disjoint and integer points have one closed interval,
    /// so two such singletons have the same value exactly when they intern to one ID.
    pub(in super::super) fn scalar_point_is_string(&self) -> Option<bool> {
        if !self.cells.iter().all(Disc::is_empty) || !self.only_scalar_parts() {
            return None;
        }
        if self.int.is_empty() {
            if self.inc.is_empty() && self.tiny.count_ones() == 1 && self.tiny & Tiny::PLAIN != 0 {
                return Some(true);
            }
            if self.tiny == 0
                && self.inc.len() == 1
                && let Some(v @ DVal::Str(_)) = self.inc.first()
                && Tiny::of(v).is_none()
            {
                return Some(true);
            }
        } else if self.tiny == 0
            && self.inc.is_empty()
            && let [(End::At(lo), End::At(hi))] = self.int.iv.as_slice()
            && lo == hi
        {
            return Some(false);
        }
        None
    }

    /// The only populated parts may be the integer, plain string and inclusion fields.
    fn only_scalar_parts(&self) -> bool {
        self.exc.is_empty()
            && self.dec.is_empty()
            && self.rat.is_empty()
            && self.irr.is_empty()
            && self.float.is_empty()
            && !self.float_nan
            && self.double.is_empty()
            && !self.double_nan
            && self.tags.default.is_empty()
            && self.tags.over.is_empty()
            && self.uri.is_empty()
            && self.hex.is_empty()
            && self.b64.is_empty()
            && self.boolean == 0
            && self.toff.is_empty()
            && self.tloc.is_empty()
            && !self.xml
            && !self.other
    }

    /// The range of one value.
    pub fn point(v: &DVal) -> Nf {
        let mut n = Nf::empty();
        if !n.insert_base_point(v) {
            n.inc = vec![v.clone()];
        }
        n
    }

    /// Insert a point represented in a base family. The caller collects the
    /// remaining points in the sorted, duplicate-free exception slice.
    fn insert_base_point(&mut self, v: &DVal) -> bool {
        match v {
            DVal::Real(q) => {
                if q.is_int() {
                    self.int = Op::Join.disc(&self.int, &Disc::point(q.floor()));
                } else if q.is_decimal() {
                    self.dec = Op::Join.dense(&self.dec, &Dense::point(q.clone(), dec_m), dec_m);
                } else {
                    self.rat = Op::Join.dense(&self.rat, &Dense::point(q.clone(), rat_m), rat_m);
                }
            }
            DVal::Float(k) if *k == NAN => self.float_nan = true,
            DVal::Float(k) => self.float = Op::Join.disc(&self.float, &Disc::point(*k)),
            DVal::Double(k) if *k == NAN => self.double_nan = true,
            DVal::Double(k) => self.double = Op::Join.disc(&self.double, &Disc::point(*k)),
            DVal::Bool(b) => self.boolean |= 1 << u8::from(*b),
            DVal::Time(q, None) => {
                self.tloc = Op::Join.dense(&self.tloc, &Dense::point(q.clone(), time_m), time_m);
            }
            _ if Tiny::of(v).is_some() => {
                self.tiny |= Tiny::of(v).expect("a tiny value");
            }
            _ => return false,
        }
        true
    }

    fn base(&self, o: &Nf, op: Op, tags: Tags) -> Nf {
        Nf {
            int: op.disc(&self.int, &o.int),
            dec: op.dense(&self.dec, &o.dec, dec_m),
            rat: op.dense(&self.rat, &o.rat, rat_m),
            irr: op.dense(&self.irr, &o.irr, irr_m),
            float: op.disc(&self.float, &o.float),
            float_nan: op.b(self.float_nan, o.float_nan),
            double: op.disc(&self.double, &o.double),
            double_nan: op.b(self.double_nan, o.double_nan),
            cells: std::array::from_fn(|i| op.disc(&self.cells[i], &o.cells[i])),
            tags,
            uri: op.disc(&self.uri, &o.uri),
            hex: op.disc(&self.hex, &o.hex),
            b64: op.disc(&self.b64, &o.b64),
            boolean: match op {
                Op::Meet => self.boolean & o.boolean,
                Op::Join => self.boolean | o.boolean,
            },
            tiny: match op {
                Op::Meet => self.tiny & o.tiny,
                Op::Join => self.tiny | o.tiny,
            },
            toff: op.dense(&self.toff, &o.toff, time_m),
            tloc: op.dense(&self.tloc, &o.tloc, time_m),
            xml: op.b(self.xml, o.xml),
            other: op.b(self.other, o.other),
            inc: Vec::new(),
            exc: Vec::new(),
        }
    }

    fn combine(&self, o: &Nf, op: Op) -> Nf {
        let tags = self.tags.map2(&o.tags, |a, b| op.disc(a, b));
        let mut r = self.base(o, op, tags);
        let cands: BTreeSet<&DVal> = self
            .inc
            .iter()
            .chain(&self.exc)
            .chain(&o.inc)
            .chain(&o.exc)
            .collect();
        for v in cands {
            let m = op.b(self.contains(v), o.contains(v));
            let b = r.base_contains(v);
            if m && !b {
                r.inc.push(v.clone());
            } else if !m && b {
                r.exc.push(v.clone());
            }
        }
        r
    }

    pub fn meet(&self, o: &Nf) -> Nf {
        self.combine(o, Op::Meet)
    }
    pub fn join(&self, o: &Nf) -> Nf {
        self.combine(o, Op::Join)
    }

    /// The complement within the data domain (Direct Semantics, Table 3).
    pub fn not(&self) -> Nf {
        let mut n = self.not_base(self.tags.map1(len_not));
        n.inc = self.exc.clone();
        n.exc = self.inc.clone();
        n
    }

    fn not_base(&self, tags: Tags) -> Nf {
        let (flo, fhi) = float_dom();
        let (dlo, dhi) = double_dom();
        Nf {
            int: self.int.not(&End::Min, &End::Max),
            dec: self.dec.not(dec_m),
            rat: self.rat.not(rat_m),
            irr: self.irr.not(irr_m),
            float: self.float.not(&flo, &fhi),
            float_nan: !self.float_nan,
            double: self.double.not(&dlo, &dhi),
            double_nan: !self.double_nan,
            cells: std::array::from_fn(|i| len_not_from(&self.cells[i], CELL_MIN[i])),
            tags,
            uri: len_not_from(&self.uri, BIN_MIN),
            hex: len_not_from(&self.hex, BIN_MIN),
            b64: len_not_from(&self.b64, BIN_MIN),
            boolean: !self.boolean & 3,
            tiny: !self.tiny & Tiny::ALL,
            toff: self.toff.not(time_m),
            tloc: self.tloc.not(time_m),
            xml: !self.xml,
            other: !self.other,
            inc: Vec::new(),
            exc: Vec::new(),
        }
    }

    pub fn size(&self) -> Size {
        let mut s = self.int.size();
        for d in [&self.dec, &self.rat, &self.irr] {
            s = s.add(d.size(1));
        }
        s = s
            .add(self.float.size())
            .add(Size::exact(u128::from(self.float_nan)));
        s = s
            .add(self.double.size())
            .add(Size::exact(u128::from(self.double_nan)));
        for (i, c) in self.cells.iter().enumerate() {
            s = s.add(sum_lengths(c, |n| string_cell(i, n)));
        }
        s = s.add(self.tags.size());
        s = s.add(sum_lengths(&self.uri, uri_length));
        for b in [&self.hex, &self.b64] {
            s = s.add(sum_lengths(b, |n| exact_pow(256, n)));
        }
        s = s.add(Size::exact(u128::from(self.boolean.count_ones())));
        s = s.add(Size::exact(u128::from(self.tiny.count_ones())));
        s = s.add(self.toff.size(OFFSETS)).add(self.tloc.size(1));
        if self.xml || self.other {
            s = s.add(Size::INFINITE);
        }
        s.minus(self.exc.len() as u128)
            .add(Size::exact(self.inc.len() as u128))
    }

    fn base_bytes(&self) -> usize {
        let lens = self
            .cells
            .iter()
            .chain([&self.uri, &self.hex, &self.b64, &self.tags.default])
            .map(Disc::bytes)
            .sum::<usize>();
        size_of::<Nf>()
            + self.int.bytes()
            + self.float.bytes()
            + self.double.bytes()
            + lens
            + [&self.dec, &self.rat, &self.irr, &self.toff, &self.tloc]
                .iter()
                .map(|d| d.bytes())
                .sum::<usize>()
    }

    /// The heap and inline bytes of the form, for the run's memory budget.
    pub fn bytes(&self) -> usize {
        self.base_bytes()
            + self
                .tags
                .over
                .iter()
                .map(|(_, len)| len.bytes())
                .sum::<usize>()
            + self
                .inc
                .iter()
                .chain(&self.exc)
                .map(DVal::bytes)
                .sum::<usize>()
            + (self.inc.capacity() - self.inc.len() + self.exc.capacity() - self.exc.len())
                * size_of::<DVal>()
            + self.tags.over.capacity() * size_of::<(String, Len)>()
            + self
                .tags
                .over
                .iter()
                .map(|(key, _)| key.capacity())
                .sum::<usize>()
    }
}

/// `b^e` saturating at [`CAP`].
fn spow(b: u128, e: u64) -> u128 {
    let mut r: u128 = 1;
    for _ in 0..e {
        r = r.saturating_mul(b);
        if r >= CAP {
            return CAP;
        }
    }
    r
}

fn exact_pow(b: u128, e: u64) -> Size {
    Size::exact(spow(b, e))
}

fn bounds(lo: u128, hi: u128) -> Size {
    Size {
        lo: lo.min(CAP),
        hi: (hi < CAP).then_some(hi),
        inf: false,
    }
}

/// The sizes of a set of lengths, summed over the lengths it holds.
fn sum_lengths(l: &Len, f: impl Fn(u64) -> Size) -> Size {
    // Every length from the shortest a family holds in its base on has a value, so a
    // set of lengths without an upper end is infinitely many values.
    if l.iv.last().is_some_and(|(_, b)| *b == End::Max) {
        return Size::INFINITE;
    }
    let mut s = Size::ZERO;
    for (a, b) in &l.iv {
        let (End::At(a), End::At(b)) = (a, b) else {
            unreachable!("lengths start at a length and end below the last interval")
        };
        for n in *a..=*b {
            s = s.add(f(n));
            if s.lo >= CAP && s.hi.is_none() {
                // a saturated finite count
                return s;
            }
        }
    }
    s
}

struct CharCounts {
    /// the strings of length 1 in each cell
    one: [u128; CELLS],
    name_chars: u128,
}

fn char_counts() -> &'static CharCounts {
    static C: OnceLock<CharCounts> = OnceLock::new();
    C.get_or_init(|| {
        let mut one = [0u128; CELLS];
        let mut name_chars = 0;
        let mut buf = [0u8; 4];
        for u in 0..=0x10FFFFu32 {
            let Some(c) = char::from_u32(u) else { continue };
            let s = c.encode_utf8(&mut buf);
            if !datatypes::xml_chars(s) {
                continue;
            }
            one[cell_of(s)] += 1;
            if datatypes::is_name_char(c) {
                name_chars += 1;
            }
        }
        CharCounts { one, name_chars }
    })
}

/// The `xsd:language` strings of each length: `[a-zA-Z]{1,8}(-[a-zA-Z0-9]{1,8})*`.
fn language_count(n: u64) -> u128 {
    if n > 100 {
        return CAP;
    }
    let n = n as usize;
    // t[m]: the continuations `(-[a-zA-Z0-9]{1,8})*` of length m
    let mut t = vec![0u128; n + 1];
    t[0] = 1;
    for m in 1..=n {
        let mut v: u128 = 0;
        for k in 1..=8usize {
            if k < m {
                v = v.saturating_add(spow(62, k as u64).saturating_mul(t[m - 1 - k]));
            }
        }
        t[m] = v.min(CAP);
    }
    let mut l: u128 = 0;
    for k in 1..=8usize.min(n) {
        l = l.saturating_add(spow(52, k as u64).saturating_mul(t[n - k]));
    }
    l.min(CAP)
}

/// The strings of length `n` in cell `i` of the string chain: exact at lengths 0 and 1
/// and for `language`, and otherwise bounded below by an explicit family of members
/// and above by every string of that length.
pub fn string_cell(i: usize, n: u64) -> Size {
    if i == 6 {
        return Size::exact(language_count(n));
    }
    if n == 0 {
        return Size::exact(u128::from(i == 2));
    }
    let cc = char_counts();
    if n == 1 {
        return Size::exact(cc.one[i]);
    }
    let nc = cc.name_chars;
    let lo = match i {
        // a tab first
        0 => spow(XML_CHARS, n - 1).saturating_mul(3),
        // a space first, then characters of normalizedString
        1 => spow(XML_CHARS - 3, n - 1),
        // `!` first, then name characters
        2 => spow(nc, n - 1),
        // a digit first, then name characters
        3 => spow(nc, n - 1).saturating_mul(10),
        // `:` first, or `_` first, then name characters other than `:`
        _ => spow(nc - 1, n - 1),
    };
    bounds(lo, spow(XML_CHARS, n))
}

/// The values of `xsd:anyURI` of length `n`. XML Schema 1.1 makes every string of
/// characters a value and OWL 2 §4.6 calls the value space the set of IRIs, so the
/// count is bounded below by the strings of ASCII letters, which are relative IRIs,
/// and above by every string.
fn uri_length(n: u64) -> Size {
    bounds(spow(26, n), spow(XML_CHARS, n))
}

/// The value of an integer datatype's bounds, by local name.
fn integer_bounds(l: &str) -> Option<(End<BigInt>, End<BigInt>)> {
    let b = |x: i128| End::At(BigInt::from(x));
    Some(match l {
        "integer" => (End::Min, End::Max),
        "nonNegativeInteger" => (b(0), End::Max),
        "nonPositiveInteger" => (End::Min, b(0)),
        "positiveInteger" => (b(1), End::Max),
        "negativeInteger" => (End::Min, b(-1)),
        "long" => (b(i64::MIN.into()), b(i64::MAX.into())),
        "int" => (b(i32::MIN.into()), b(i32::MAX.into())),
        "short" => (b(i16::MIN.into()), b(i16::MAX.into())),
        "byte" => (b(i8::MIN.into()), b(i8::MAX.into())),
        "unsignedLong" => (b(0), b(u64::MAX.into())),
        "unsignedInt" => (b(0), b(u32::MAX.into())),
        "unsignedShort" => (b(0), b(u16::MAX.into())),
        "unsignedByte" => (b(0), b(u8::MAX.into())),
        _ => return None,
    })
}

/// The family of a datatype that facets restrict.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fam {
    Real,
    Float,
    Double,
    Plain,
    Uri,
    Binary,
    Time,
    None,
}

/// The range of a datatype of the map, and the family its facets restrict.
fn datatype_nf(iri: &str) -> Result<(Nf, Fam), Unsupported> {
    known_datatype_nf(iri).ok_or_else(|| Unsupported::Datatype(iri.to_owned()))
}

fn known_datatype_nf(iri: &str) -> Option<(Nf, Fam)> {
    let mut n = Nf::empty();
    if iri == vocab::RDFS_LITERAL {
        return Some((Nf::full(), Fam::None));
    }
    let f = Nf::full();
    if iri == vocab::OWL_REAL || iri == vocab::OWL_RATIONAL {
        n.int = f.int;
        n.dec = f.dec;
        n.rat = f.rat;
        if iri == vocab::OWL_REAL {
            n.irr = f.irr;
        }
        return Some((n, Fam::Real));
    }
    if iri == vocab::RDF_PLAIN_LITERAL {
        n.cells = f.cells;
        n.tags = f.tags;
        n.tiny = Tiny::PLAIN;
        return Some((n, Fam::Plain));
    }
    if iri == vocab::RDF_LANG_STRING {
        n.tags = f.tags;
        return Some((n, Fam::Plain));
    }
    if iri == vocab::RDF_XML_LITERAL {
        n.xml = true;
        return Some((n, Fam::None));
    }
    let l = iri.strip_prefix(vocab::XSD)?;
    if let Some((lo, hi)) = integer_bounds(l) {
        n.int = Disc::range(lo, hi);
        return Some((n, Fam::Real));
    }
    let level = |k: usize| -> [Len; CELLS] {
        std::array::from_fn(|i| {
            if i >= k {
                f.cells[i].clone()
            } else {
                Disc::empty()
            }
        })
    };
    let fam = match l {
        "decimal" => {
            n.int = f.int;
            n.dec = f.dec;
            Fam::Real
        }
        "double" => {
            n.double = f.double;
            n.double_nan = true;
            Fam::Double
        }
        "float" => {
            n.float = f.float;
            n.float_nan = true;
            Fam::Float
        }
        "string" => {
            n.cells = level(0);
            n.tiny = Tiny::from_level(0);
            Fam::Plain
        }
        "normalizedString" => {
            n.cells = level(1);
            n.tiny = Tiny::from_level(1);
            Fam::Plain
        }
        "token" => {
            n.cells = level(2);
            n.tiny = Tiny::from_level(2);
            Fam::Plain
        }
        "NMTOKEN" => {
            n.cells = level(3);
            n.tiny = Tiny::from_level(3);
            Fam::Plain
        }
        "Name" => {
            n.cells = level(4);
            n.tiny = Tiny::from_level(4);
            Fam::Plain
        }
        "NCName" => {
            n.cells = level(5);
            n.tiny = Tiny::from_level(5);
            Fam::Plain
        }
        "language" => {
            n.cells = level(6);
            n.tiny = Tiny::from_level(6);
            Fam::Plain
        }
        "anyURI" => {
            n.uri = f.uri;
            n.tiny = Tiny::URI;
            Fam::Uri
        }
        "hexBinary" => {
            n.hex = f.hex;
            n.tiny = Tiny::HEX;
            Fam::Binary
        }
        "base64Binary" => {
            n.b64 = f.b64;
            n.tiny = Tiny::B64;
            Fam::Binary
        }
        "boolean" => {
            n.boolean = 3;
            Fam::None
        }
        "dateTime" => {
            n.toff = f.toff;
            n.tloc = f.tloc;
            Fam::Time
        }
        "dateTimeStamp" => {
            n.toff = f.toff;
            Fam::Time
        }
        _ => return None,
    };
    Some((n, fam))
}

/// A bound facet: lower or upper, inclusive or not.
#[derive(Clone, Copy)]
struct Bound {
    lower: bool,
    incl: bool,
}

fn dense_bound(q: Rat, b: Bound, m: fn(&Rat) -> bool) -> Dense {
    if b.lower {
        Dense::interval(Some((q, b.incl)), None, m)
    } else {
        Dense::interval(None, Some((q, b.incl)), m)
    }
}

fn key_bound(
    k: u64,
    zero: Option<(u64, u64)>,
    b: Bound,
    lo: &End<u64>,
    hi: &End<u64>,
) -> Disc<u64> {
    // the two zeros are equal, so a bound at either cuts at both
    let (kl, kh) = zero.unwrap_or((k, k));
    let at = |x: u64| End::At(x);
    match (b.lower, b.incl) {
        (true, true) => Disc::range(at(kl), hi.clone()),
        (true, false) => match hi {
            End::At(h) if kh >= *h => Disc::empty(),
            _ => Disc::range(at(kh + 1), hi.clone()),
        },
        (false, true) => Disc::range(lo.clone(), at(kh)),
        (false, false) => match lo {
            End::At(l) if kl <= *l => Disc::empty(),
            _ => Disc::range(lo.clone(), at(kl - 1)),
        },
    }
}

/// The set a facet pair restricts its family to, with every other family full.
fn facet_nf(fam: Fam, facet: &str, value: &Literal, build: &RangeBuild<'_>) -> Result<Nf, Fail> {
    let read = |literal: &Literal| -> Result<DVal, Fail> {
        if build.work.is_some() {
            // The checked facet callers only read numeric or time values.
            // XML points use the membership decoder's separate parser grant.
            if matches!(
                value::borrowed_spelling(literal),
                Some(value::BorrowedSpelling::Xml(_))
            ) {
                return Err(Unsupported::IllTyped.into());
            }
            value::of_literal_checked(literal, &mut |n| build.tick(n))?
                .ok_or_else(|| Unsupported::IllTyped.into())
        } else {
            Ok(value::of_literal(literal)?)
        }
    };
    let name = facet.strip_prefix(vocab::XSD).unwrap_or(facet);
    let mut n = Nf::full();
    let bound = match name {
        "minInclusive" => Some(Bound {
            lower: true,
            incl: true,
        }),
        "minExclusive" => Some(Bound {
            lower: true,
            incl: false,
        }),
        "maxInclusive" => Some(Bound {
            lower: false,
            incl: true,
        }),
        "maxExclusive" => Some(Bound {
            lower: false,
            incl: false,
        }),
        _ => None,
    };
    if let Some(b) = bound {
        let v = read(value)?;
        match (fam, v) {
            (Fam::Real, DVal::Real(q)) => {
                n.int = match (b.lower, b.incl) {
                    (true, true) => Disc::range(End::At(q.ceil()), End::Max),
                    (true, false) => Disc::range(End::At(q.floor() + 1), End::Max),
                    (false, true) => Disc::range(End::Min, End::At(q.floor())),
                    (false, false) => Disc::range(End::Min, End::At(q.ceil() - 1)),
                };
                n.dec = dense_bound(q.clone(), b, dec_m);
                n.rat = dense_bound(q.clone(), b, rat_m);
                n.irr = dense_bound(q, b, irr_m);
            }
            (Fam::Float, DVal::Float(k)) => {
                n.float_nan = false;
                let z = (float_key(-0.0), float_key(0.0));
                let (lo, hi) = float_dom();
                n.float = if k == NAN {
                    Disc::empty()
                } else {
                    key_bound(k, (k == z.0 || k == z.1).then_some(z), b, &lo, &hi)
                };
            }
            (Fam::Double, DVal::Double(k)) => {
                n.double_nan = false;
                let z = (double_key(-0.0), double_key(0.0));
                let (lo, hi) = double_dom();
                n.double = if k == NAN {
                    Disc::empty()
                } else {
                    key_bound(k, (k == z.0 || k == z.1).then_some(z), b, &lo, &hi)
                };
            }
            (Fam::Time, DVal::Time(q, off)) => {
                // A value with an offset and one without are never equal. One without
                // is below one with only when it is with -14:00 imputed, the latest
                // instant it can be, and above it only with +14:00, the earliest
                // (Structural Specification §4.7).
                let strict = Bound { incl: false, ..b };
                let shift = if b.lower {
                    FOURTEEN_HOURS
                } else {
                    -FOURTEEN_HOURS
                };
                if off.is_some() {
                    n.toff = dense_bound(q.clone(), b, time_m);
                    n.tloc = dense_bound(q.plus(shift), strict, time_m);
                } else {
                    n.tloc = dense_bound(q.clone(), b, time_m);
                    n.toff = dense_bound(q.plus(shift), strict, time_m);
                }
            }
            _ => return Err(Unsupported::Facet(facet.to_string()).into()),
        }
        return Ok(n);
    }
    match name {
        "length" | "minLength" | "maxLength" => {
            let DVal::Real(q) = read(value)? else {
                return Err(Unsupported::Facet(facet.to_string()).into());
            };
            let k = u64::try_from(q.floor()).map_err(|_| Unsupported::Large)?;
            if !q.is_int() || k == u64::MAX {
                return Err(Unsupported::Large.into());
            }
            let l = match name {
                "length" => Disc::point(k),
                "minLength" => Disc::range(End::At(k), End::Max),
                _ => Disc::range(End::At(0), End::At(k)),
            };
            let zero = |bit: u16| if l.contains(&0) { bit } else { 0 };
            match fam {
                Fam::Plain => {
                    n.cells = std::array::from_fn(|i| l.meet(&len_from(CELL_MIN[i])));
                    let strs = Tiny::STR
                        .iter()
                        .filter(|(_, _, len)| l.contains(len))
                        .fold(0, |a, (b, _, _)| a | b);
                    n.tiny = (n.tiny & !Tiny::PLAIN) | strs;
                    n.tags = Tags::uniform(l);
                }
                Fam::Uri => {
                    n.uri = l.meet(&len_from(BIN_MIN));
                    n.tiny = (n.tiny & !Tiny::URI) | zero(Tiny::URI);
                }
                Fam::Binary => {
                    n.hex = l.meet(&len_from(BIN_MIN));
                    n.b64 = n.hex.clone();
                    let bits = Tiny::HEX | Tiny::B64;
                    n.tiny = (n.tiny & !bits) | zero(bits);
                }
                _ => return Err(Unsupported::Facet(facet.to_string()).into()),
            }
            Ok(n)
        }
        "pattern" => Err(Unsupported::Pattern.into()),
        _ if facet == vocab::RDF_LANG_RANGE && fam == Fam::Plain => {
            let r = if value.language().is_none() && value.datatype() == vocab::XSD_STRING {
                value.value().to_ascii_lowercase()
            } else {
                match read(value)? {
                    DVal::Str(s) => s.to_ascii_lowercase(),
                    _ => return Err(Unsupported::Facet(facet.to_string()).into()),
                }
            };
            n.cells = std::array::from_fn(|_| Disc::empty());
            n.tiny &= !Tiny::PLAIN;
            if r == "*" {
                n.tags = Tags::uniform(len_all());
            } else if r.contains('*') {
                // OWL 2 §4.3 supports basic language ranges only
                return Err(Unsupported::Facet(facet.to_string()).into());
            } else {
                let mut t = Tags::uniform(Disc::empty());
                t.over.push((r, len_all()));
                n.tags = t;
            }
            Ok(n)
        }
        _ => Err(Unsupported::Facet(facet.to_string()).into()),
    }
}

fn lang_range_membership(literal: &Literal, build: &RangeBuild<'_>) -> Result<Nf, Fail> {
    let bad = || Unsupported::IllTyped;
    let Some(value::BorrowedSpelling::String { kind, text }) = value::borrowed_spelling(literal)
    else {
        return Err(bad().into());
    };
    if !value::valid_string(kind, text, &mut |n| build.tick(n))? {
        return Err(bad().into());
    }
    let mut n = Nf::full();
    n.cells = std::array::from_fn(|_| Disc::empty());
    n.tiny &= !Tiny::PLAIN;
    if text != "*" {
        // Basic ranges have the same lexical grammar as xsd:language.
        if !value::valid_string("language", text, &mut |n| build.tick(n))? {
            return Err(bad().into());
        }
        let mut key = String::with_capacity(text.len());
        for chunk in text.as_bytes().chunks(RANGE_POLL_STEP) {
            build.tick(chunk.len())?;
            key.extend(
                chunk
                    .iter()
                    .map(|byte| char::from(byte.to_ascii_lowercase())),
            );
        }
        n.tags = Tags::uniform(Disc::empty());
        n.tags.over.push((key, len_all()));
    }
    Ok(n)
}

/// Whether a facet pair can restrict `xsd:dateTime` or `xsd:dateTimeStamp`: a bound
/// whose value is a date-time, with an offset when it restricts `xsd:dateTimeStamp`.
fn time_facet(dt: &str, facet: &str, value: &Literal) -> Result<(), Unsupported> {
    let bad = || Unsupported::Facet(facet.to_string());
    let name = facet.strip_prefix(vocab::XSD).ok_or_else(bad)?;
    let vt = value.datatype();
    let time = |l: &str| vt.strip_prefix(vocab::XSD) == Some(l);
    if !matches!(
        name,
        "minInclusive" | "minExclusive" | "maxInclusive" | "maxExclusive"
    ) || !(time("dateTime") || time("dateTimeStamp"))
    {
        return Err(bad());
    }
    match value::of_literal(value)? {
        DVal::Time(_, None) if dt.ends_with("#dateTimeStamp") => Err(bad()),
        _ => Ok(()),
    }
}

/// An interned range.
pub type Rid = u32;

/// Exact upper bound on the power-of-two bucket count hashbrown allocates for `cap`.
pub(in super::super) fn map_buckets_for(cap: usize) -> usize {
    match sparkles_budget::sizes::checked_buckets(cap) {
        Some(0) => 0,
        Some(buckets) => buckets.max(8),
        None => usize::MAX,
    }
}

/// Backing bucket + control byte allocation of a hashbrown `FxHashMap` (preserved by `clone`).
pub(in super::super) fn map_backing_bytes<K, V>(m: &FxHashMap<K, V>) -> usize {
    table_backing_bytes::<(K, V)>(m.capacity())
}

pub(in super::super) fn table_backing_bytes<T>(capacity: usize) -> usize {
    let buckets = map_buckets_for(capacity);
    if buckets == 0 {
        0
    } else {
        buckets
            .saturating_mul(std::mem::size_of::<T>() + 1)
            .saturating_add(16)
    }
}

/// Worst-case allocation when inserting into `m` at its capacity boundary (covers the
/// doubled destination table during rehash).
pub(in super::super) fn map_growth<K, V>(m: &FxHashMap<K, V>) -> usize {
    table_growth::<(K, V)>(m.len(), m.capacity())
}

pub(in super::super) fn table_growth<T>(len: usize, capacity: usize) -> usize {
    if len == capacity {
        let next_buckets = map_buckets_for(capacity).saturating_mul(2).max(8);
        next_buckets
            .saturating_mul(std::mem::size_of::<T>() + 1)
            .saturating_add(16)
    } else {
        0
    }
}

fn vec_growth<T>(v: &Vec<T>) -> usize {
    sparkles_budget::sizes::vec_growth(v.capacity(), v.len(), 1, size_of::<T>())
}

/// Shared work and temporary storage controls for warm lookup and cold point algebra.
pub(in super::super) struct RangeCheck<'a, E> {
    pub work: &'a dyn Fn(usize) -> Result<(), E>,
    pub admit: &'a dyn Fn(usize) -> Result<(), E>,
    pub release: &'a dyn Fn(usize),
}

impl<E> RangeCheck<'_, E> {
    fn scratch<T>(&self, value_bytes: usize, run: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
        // Bounded exact operands may need operand copies and intermediate products.
        let bytes = value_bytes.saturating_mul(8);
        (self.admit)(bytes)?;
        let result = run();
        (self.release)(bytes);
        result
    }

    fn rat_order(&self, a: &Rat, b: &Rat) -> Result<Ordering, E> {
        match (a.integer(), b.integer()) {
            (Some(a), Some(b)) => {
                (self.work)((a.bits().min(b.bits()) as usize).div_ceil(8).max(1))?;
                Ok(a.cmp(b))
            }
            _ => self.scratch(a.bytes().saturating_add(b.bytes()), || {
                a.cmp_checked(b, &mut |n| (self.work)(n))
            }),
        }
    }

    fn point_order(&self, a: &DVal, b: &DVal) -> Result<Ordering, E> {
        (self.work)(1)?;
        match (a, b) {
            (DVal::Real(a), DVal::Real(b)) => self.rat_order(a, b),
            (DVal::Time(a, ao), DVal::Time(b, bo)) => {
                Ok(self.rat_order(a, b)?.then_with(|| ao.cmp(bo)))
            }
            _ => a.cmp_checked(b, &mut |n| (self.work)(n)),
        }
    }
}

type ReadLiteral<'a> = dyn Fn(&Literal) -> Result<DVal, Fail> + 'a;

pub(in super::super) struct RangeBuild<'a> {
    stop: &'a dyn Fn() -> bool,
    admit: &'a dyn Fn(usize) -> bool,
    release: &'a dyn Fn(usize),
    read_literal: Option<&'a ReadLiteral<'a>>,
    work: Option<&'a dyn Fn(usize) -> Result<(), Fail>>,
    memo_name: Option<(&'a str, u64)>,
}

impl<'a> RangeBuild<'a> {
    pub(in super::super) fn membership(
        stop: &'a dyn Fn() -> bool,
        admit: &'a dyn Fn(usize) -> bool,
        release: &'a dyn Fn(usize),
        read_literal: &'a ReadLiteral<'a>,
        work: &'a dyn Fn(usize) -> Result<(), Fail>,
    ) -> Self {
        Self {
            stop,
            admit,
            release,
            read_literal: Some(read_literal),
            work: Some(work),
            memo_name: None,
        }
    }

    pub(in super::super) fn with_memo_key(mut self, key: MemoKey<'a>) -> Self {
        self.memo_name = key.name;
        self
    }

    fn memo_digest(&self, name: &str) -> Option<u64> {
        self.memo_name
            .and_then(|(key, digest)| std::ptr::eq(key, name).then_some(digest))
    }

    fn reserve(&self, bytes: usize) -> Result<(), Fail> {
        (self.admit)(bytes).then_some(()).ok_or(Fail::Memory)
    }

    fn tick(&self, units: usize) -> Result<(), Fail> {
        self.work.map_or(Ok(()), |work| work(units))
    }

    fn push<T>(&self, dst: &mut Vec<T>, item: T) -> Result<(), Fail> {
        let bytes = super::super::dl_clause::vec_grow_bound(dst).ok_or(Fail::Memory)?;
        self.reserve(bytes)?;
        let before = dst.capacity();
        dst.push(item);
        let kept = (dst.capacity() - before) * size_of::<T>();
        (self.release)(bytes - kept);
        Ok(())
    }

    fn text_order(&self, a: &str, b: &str) -> Result<Ordering, Fail> {
        self.tick(1)?;
        value::cmp_bytes_checked(a.as_bytes(), b.as_bytes(), &mut |n| self.tick(n))
    }

    fn check<T>(
        &self,
        run: impl FnOnce(&RangeCheck<'_, Fail>) -> Result<T, Fail>,
    ) -> Result<T, Fail> {
        run(&RangeCheck {
            work: &|units| self.tick(units),
            admit: &|bytes| self.reserve(bytes),
            release: self.release,
        })
    }

    fn point_order(&self, a: &DVal, b: &DVal) -> Result<Ordering, Fail> {
        self.check(|check| check.point_order(a, b))
    }

    fn push_point(&self, dst: &mut Vec<DVal>, point: &DVal) -> Result<(), Fail> {
        self.tick(1)?;
        let bytes = point.bytes() - size_of::<DVal>();
        self.reserve(bytes)?;
        let point = point.copy_checked(&mut |n| self.tick(n))?;
        let kept = point.bytes() - size_of::<DVal>();
        (self.release)(bytes - kept);
        self.push(dst, point)
    }
}

impl Tags {
    fn copy_override(&mut self, key: &str, len: Len, build: &RangeBuild<'_>) -> Result<(), Fail> {
        build.reserve(key.len())?;
        let key = value::copy_charged_text(key, &mut |n| build.tick(n))?;
        build.push(&mut self.over, (key, len))
    }

    fn combine_membership(
        &self,
        other: &Self,
        op: Op,
        build: &RangeBuild<'_>,
    ) -> Result<Self, Fail> {
        let mut out = Self::uniform(op.disc(&self.default, &other.default));
        let (mut i, mut j) = (0, 0);
        while i < self.over.len() || j < other.over.len() {
            build.tick(1)?;
            let key = match (self.over.get(i), other.over.get(j)) {
                (Some((a, _)), Some((b, _))) => match build.text_order(a, b)? {
                    Ordering::Less => {
                        i += 1;
                        a
                    }
                    Ordering::Greater => {
                        j += 1;
                        b
                    }
                    Ordering::Equal => {
                        i += 1;
                        j += 1;
                        a
                    }
                },
                (Some((a, _)), None) => {
                    i += 1;
                    a
                }
                (None, Some((b, _))) => {
                    j += 1;
                    b
                }
                (None, None) => unreachable!(),
            };
            let a = self.eff_checked(key, &mut |n| build.tick(n))?;
            let b = other.eff_checked(key, &mut |n| build.tick(n))?;
            let credit = 4usize.saturating_mul(a.bytes().saturating_add(b.bytes()));
            build.reserve(credit)?;
            let len = op.disc(a, b);
            // Sorted construction ensures the output already contains every
            // possible proper prefix of this key and does not contain the key.
            let kept = if len != *out.eff_checked(key, &mut |n| build.tick(n))? {
                let bytes = len.bytes();
                out.copy_override(key, len, build)?;
                bytes
            } else {
                drop(len);
                0
            };
            (build.release)(credit - kept);
        }
        Ok(out)
    }

    fn not_membership(&self, build: &RangeBuild<'_>) -> Result<Self, Fail> {
        let mut out = Self::uniform(len_not(&self.default));
        for (key, len) in &self.over {
            build.tick(1)?;
            let credit = 4usize.saturating_mul(len.bytes()).saturating_add(128);
            build.reserve(credit)?;
            // Complement is injective on length sets, so a canonical override
            // still differs from its inherited length set after complement.
            let len = len_not(len);
            let kept = len.bytes();
            out.copy_override(key, len, build)?;
            (build.release)(credit - kept);
        }
        Ok(out)
    }
}

impl Nf {
    fn combine_membership(
        &self,
        other: &Self,
        op: Op,
        build: &RangeBuild<'_>,
    ) -> Result<Self, Fail> {
        let base = self.base_bytes().saturating_add(other.base_bytes());
        build.tick(base)?;
        let credit = base.saturating_mul(8);
        build.reserve(credit)?;
        let tags = self.tags.combine_membership(&other.tags, op, build)?;
        let mut out = self.base(other, op, tags);
        (build.release)(credit - (out.base_bytes() - size_of::<Nf>()));
        let mut points = [
            self.inc.as_slice(),
            self.exc.as_slice(),
            other.inc.as_slice(),
            other.exc.as_slice(),
        ];
        loop {
            let (mut candidate, mut equal) = (None, 0);
            for (i, values) in points.iter().enumerate() {
                let Some(point) = values.first() else {
                    continue;
                };
                let order = match candidate {
                    Some(current) => build.point_order(point, current)?,
                    None => Ordering::Less,
                };
                if order == Ordering::Less {
                    candidate = Some(point);
                    equal = 1 << i;
                } else if order == Ordering::Equal {
                    equal |= 1 << i;
                }
            }
            let Some(point) = candidate else { break };
            build.tick(1)?;
            let base_contains =
                |nf: &Nf| build.check(|check| nf.base_contains_checked(point, check));
            let a = if equal & 3 == 0 {
                base_contains(self)?
            } else {
                equal & 1 != 0
            };
            let b = if equal & 12 == 0 {
                base_contains(other)?
            } else {
                equal & 4 != 0
            };
            let member = op.b(a, b);
            if member != base_contains(&out)? {
                build.push_point(if member { &mut out.inc } else { &mut out.exc }, point)?;
            }
            for (i, values) in points.iter_mut().enumerate() {
                if equal & (1 << i) != 0 {
                    *values = &values[1..];
                }
            }
        }
        Ok(out)
    }

    fn not_membership(&self, build: &RangeBuild<'_>) -> Result<Self, Fail> {
        let base = self.base_bytes();
        build.tick(base)?;
        let credit = base.saturating_mul(8);
        build.reserve(credit)?;
        let tags = self.tags.not_membership(build)?;
        let mut out = self.not_base(tags);
        (build.release)(credit - (out.base_bytes() - size_of::<Nf>()));
        self.copy_points(&mut out, build)?;
        Ok(out)
    }

    fn membership_bytes(&self, build: &RangeBuild<'_>) -> Result<usize, Fail> {
        let mut bytes = self.base_bytes()
            + (self.inc.capacity() + self.exc.capacity()) * size_of::<DVal>()
            + self.tags.over.capacity() * size_of::<(String, Len)>();
        for point in self.inc.iter().chain(&self.exc) {
            build.tick(1)?;
            bytes += point.bytes() - size_of::<DVal>();
        }
        for (key, len) in &self.tags.over {
            build.tick(1)?;
            bytes += key.capacity() + len.bytes();
        }
        Ok(bytes)
    }

    fn copy_points(&self, complement: &mut Self, build: &RangeBuild<'_>) -> Result<(), Fail> {
        for (src, dst) in [
            (&self.inc, &mut complement.exc),
            (&self.exc, &mut complement.inc),
        ] {
            for point in src {
                build.push_point(dst, point)?;
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Ranges {
    nfs: Vec<Nf>,
    ids: FxHashMap<Nf, Rid>,
    meets: FxHashMap<(Rid, Rid), Rid>,
    joins: FxHashMap<(Rid, Rid), Rid>,
    nots: FxHashMap<Rid, Rid>,
    sizes: FxHashMap<Rid, Size>,
    bytes: usize,
}

#[cfg(test)]
thread_local! {
    static RANGES_NEW_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The bytes that converting literal `l` to a value and keeping it as a point may hold
/// before the point is interned, `extra` included: its spelling and language tag, and
/// for an XML literal the scratch of building its canonical form, as the lattice of the
/// EL data checks admits it, with the copy of that form the point keeps.
fn literal_est(l: &Literal, extra: usize) -> usize {
    let base = l
        .value()
        .len()
        .saturating_add(l.language().map_or(0, str::len))
        .saturating_add(extra);
    if l.language().is_none() && l.datatype() == vocab::RDF_XML_LITERAL {
        base.saturating_add(datatypes::xml_value_scratch(l.value()))
            .saturating_add(datatypes::xml_canonical_cap(l.value()))
    } else {
        base
    }
}

/// Builds the normal form used by the ordinary native enumeration reader.
struct Enumeration {
    form: Nf,
    points: BTreeSet<DVal>,
}

impl Enumeration {
    fn new() -> Self {
        Self {
            form: Nf::empty(),
            points: BTreeSet::new(),
        }
    }

    fn insert(&mut self, value: DVal) {
        if !self.form.insert_base_point(&value) {
            self.points.insert(value);
        }
    }

    fn finish(
        mut self,
        stop: &dyn Fn() -> bool,
        admit: &dyn Fn(usize) -> bool,
    ) -> Result<Nf, Fail> {
        if !self.points.is_empty() {
            if !admit(self.points.len().saturating_mul(size_of::<DVal>())) {
                return Err(Fail::Memory);
            }
            self.form.inc.reserve_exact(self.points.len());
            for (i, point) in self.points.into_iter().enumerate() {
                if i.is_multiple_of(RANGE_POLL_STEP) && stop() {
                    return Err(Fail::Stopped);
                }
                self.form.inc.push(point);
            }
        }
        Ok(self.form)
    }
}

impl Ranges {
    pub const EMPTY: Rid = 0;
    pub const FULL: Rid = 1;

    #[cfg(test)]
    pub(in super::super) fn reset_new_calls() {
        RANGES_NEW_CALLS.with(|c| c.set(0));
    }

    #[cfg(test)]
    pub(in super::super) fn new_calls() -> usize {
        RANGES_NEW_CALLS.with(|c| c.get())
    }

    pub fn new() -> Ranges {
        #[cfg(test)]
        RANGES_NEW_CALLS.with(|c| c.set(c.get() + 1));
        let mut r = Ranges {
            nfs: Vec::new(),
            ids: FxHashMap::default(),
            meets: FxHashMap::default(),
            joins: FxHashMap::default(),
            nots: FxHashMap::default(),
            sizes: FxHashMap::default(),
            bytes: 0,
        };
        r.intern(Nf::empty());
        r.intern(Nf::full());
        r
    }
    /// SWRL's outer syntax and definition memos handle reuse. Membership needs no
    /// canonical ID for equivalent normal forms, and owns each form only once.
    pub(in super::super) fn membership() -> Ranges {
        let nfs = vec![Nf::empty(), Nf::full()];
        let bytes = nfs.iter().map(Nf::bytes).sum();
        Ranges {
            nfs,
            bytes,
            ids: FxHashMap::default(),
            meets: FxHashMap::default(),
            joins: FxHashMap::default(),
            nots: FxHashMap::default(),
            sizes: FxHashMap::default(),
        }
    }

    pub(in super::super) const fn membership_bytes() -> usize {
        let nf_size = size_of::<Nf>();
        2 * nf_size
            + 10
            + size_of::<(End<BigInt>, End<BigInt>)>()
            + (CELLS + 6) * size_of::<(End<u64>, End<u64>)>()
    }

    fn membership_datatype(name: &str, build: &RangeBuild<'_>) -> Result<(Nf, Fam), Fail> {
        let credit = Self::membership_bytes();
        build.reserve(credit)?;
        let (nf, fam) = known_datatype_nf(name).ok_or(Unsupported::IllTyped)?;
        (build.release)(credit - (nf.base_bytes() - size_of::<Nf>()));
        Ok((nf, fam))
    }

    fn keep_membership(&mut self, nf: Nf, build: &RangeBuild<'_>) -> Result<Rid, Fail> {
        build.tick(1)?;
        let bytes = nf.membership_bytes(build)?;
        for id in [Self::EMPTY, Self::FULL] {
            if nf == *self.nf(id) {
                drop(nf);
                (build.release)(bytes - size_of::<Nf>());
                return Ok(id);
            }
        }
        let id = self.nfs.len() as Rid;
        build.push(&mut self.nfs, nf)?;
        self.bytes += bytes;
        Ok(id)
    }

    fn points_membership(
        &mut self,
        literals: &BTreeSet<Literal>,
        build: &RangeBuild<'_>,
    ) -> Result<Rid, Fail> {
        if literals.is_empty() {
            return Ok(Self::EMPTY);
        }
        build.reserve(
            literals
                .len()
                .saturating_mul(size_of::<DVal>())
                .saturating_add(5),
        )?;
        let mut n = Nf::empty();
        n.inc = Vec::with_capacity(literals.len());
        let read_literal = build.read_literal.expect("membership decoder");
        for literal in literals {
            if (build.stop)() {
                return Err(Fail::Stopped);
            }
            n.inc.push(read_literal(literal)?);
        }
        sparkles_budget::sort_checked_by(
            &mut n.inc,
            || build.tick(1),
            |a, b| build.point_order(a, b),
        )?;
        let mut unique = 1;
        for i in 1..n.inc.len() {
            if build.point_order(&n.inc[i], &n.inc[unique - 1])? != Ordering::Equal {
                n.inc.swap(i, unique);
                unique += 1;
            }
        }
        for duplicate in n.inc.drain(unique..) {
            build.tick(1)?;
            let bytes = duplicate.bytes() - size_of::<DVal>();
            drop(duplicate);
            (build.release)(bytes);
        }
        self.keep_membership(n, build)
    }

    fn combine_membership(
        &mut self,
        a: Rid,
        b: Rid,
        op: Op,
        build: &RangeBuild<'_>,
    ) -> Result<Rid, Fail> {
        match op {
            Op::Meet if a == Self::EMPTY || b == Self::EMPTY => Ok(Self::EMPTY),
            Op::Join if a == Self::FULL || b == Self::FULL => Ok(Self::FULL),
            Op::Meet if a == Self::FULL => Ok(b),
            Op::Meet if b == Self::FULL || a == b => Ok(a),
            Op::Join if a == Self::EMPTY => Ok(b),
            Op::Join if b == Self::EMPTY || a == b => Ok(a),
            _ => {
                let nf = self.nf(a).combine_membership(self.nf(b), op, build)?;
                self.keep_membership(nf, build)
            }
        }
    }

    fn not_membership(&mut self, id: Rid, build: &RangeBuild<'_>) -> Result<Rid, Fail> {
        match id {
            Self::EMPTY => Ok(Self::FULL),
            Self::FULL => Ok(Self::EMPTY),
            _ => {
                let nf = self.nf(id).not_membership(build)?;
                self.keep_membership(nf, build)
            }
        }
    }

    pub fn intern(&mut self, nf: Nf) -> Rid {
        if let Some(id) = self.ids.get(&nf) {
            return *id;
        }
        let id = self.nfs.len() as Rid;
        self.bytes += 2 * nf.bytes();
        self.nfs.push(nf.clone());
        self.ids.insert(nf, id);
        id
    }
    pub fn intern_bounded(&mut self, nf: Nf, admit: &dyn Fn(usize) -> bool) -> Result<Rid, Fail> {
        if let Some(id) = self.ids.get(&nf) {
            return Ok(*id);
        }
        let add = (2 * nf.bytes())
            .saturating_add(vec_growth(&self.nfs))
            .saturating_add(map_growth(&self.ids))
            .saturating_add(64);
        if !admit(add) {
            return Err(Fail::Memory);
        }
        let id = self.nfs.len() as Rid;
        self.bytes += 2 * nf.bytes();
        self.nfs.push(nf.clone());
        self.ids.insert(nf, id);
        Ok(id)
    }
}

impl Default for Ranges {
    fn default() -> Ranges {
        Ranges::new()
    }
}

impl Ranges {
    pub fn nf(&self, id: Rid) -> &Nf {
        &self.nfs[id as usize]
    }
    /// Exact [`Ranges::bytes`] of a freshly constructed [`Ranges::new`], computed at
    /// compile time with zero heap allocation so admission can price `unwrap_or_default()`
    /// before constructing a table.
    pub(in super::super) const fn default_bytes() -> usize {
        let nf_size = size_of::<Nf>();
        let empty_nf = nf_size + 5;
        let full_nf = nf_size
            + size_of::<(End<BigInt>, End<BigInt>)>()
            + (CELLS + 6) * size_of::<(End<u64>, End<u64>)>()
            + 5;
        // `Ranges::new()` interns `empty` and `full` into `nfs` (cap 4 if `nf_size <= 1024`,
        // else 2) and `ids` (8 hashbrown buckets).
        let min_vec_cap = if nf_size <= 1024 { 4 } else { 2 };
        let spare_nfs = (min_vec_cap - 2) * nf_size;
        let ids_backing = 8 * (size_of::<(Nf, Rid)>() + 1) + 16 - 2 * nf_size;
        2 * (empty_nf + full_nf) + spare_nfs + ids_backing
    }
    /// The bytes the table retains, including allocated vector and hash-table bucket
    /// capacities preserved by [`Clone`], for the run's memory budget.
    pub fn bytes(&self) -> usize {
        let nf_size = std::mem::size_of::<Nf>();
        let spare_nfs = self
            .nfs
            .capacity()
            .saturating_sub(self.nfs.len())
            .saturating_mul(nf_size);
        let ids_backing =
            map_backing_bytes(&self.ids).saturating_sub(self.ids.len().saturating_mul(nf_size));
        self.bytes
            .saturating_add(spare_nfs)
            .saturating_add(ids_backing)
            .saturating_add(map_backing_bytes(&self.meets))
            .saturating_add(map_backing_bytes(&self.joins))
            .saturating_add(map_backing_bytes(&self.nots))
            .saturating_add(map_backing_bytes(&self.sizes))
    }
    pub fn meet(&mut self, a: Rid, b: Rid) -> Rid {
        let k = (a.min(b), a.max(b));
        if let Some(r) = self.meets.get(&k) {
            return *r;
        }
        let r = self.nf(a).meet(self.nf(b));
        let r = self.intern(r);
        self.meets.insert(k, r);
        r
    }
    pub fn meet_bounded(
        &mut self,
        a: Rid,
        b: Rid,
        admit: &dyn Fn(usize) -> bool,
    ) -> Result<Rid, Fail> {
        let k = (a.min(b), a.max(b));
        if let Some(r) = self.meets.get(&k) {
            return Ok(*r);
        }
        let est = self
            .nf(a)
            .bytes()
            .saturating_add(self.nf(b).bytes())
            .saturating_add(map_growth(&self.meets))
            .saturating_add(48);
        if !admit(est) {
            return Err(Fail::Memory);
        }
        let r = self.nf(a).meet(self.nf(b));
        let r = self.intern_bounded(r, admit)?;
        self.meets.insert(k, r);
        Ok(r)
    }
    pub fn join(&mut self, a: Rid, b: Rid) -> Rid {
        let k = (a.min(b), a.max(b));
        if let Some(r) = self.joins.get(&k) {
            return *r;
        }
        let r = self.nf(a).join(self.nf(b));
        let r = self.intern(r);
        self.joins.insert(k, r);
        r
    }
    pub fn join_bounded(
        &mut self,
        a: Rid,
        b: Rid,
        admit: &dyn Fn(usize) -> bool,
    ) -> Result<Rid, Fail> {
        let k = (a.min(b), a.max(b));
        if let Some(r) = self.joins.get(&k) {
            return Ok(*r);
        }
        let est = self
            .nf(a)
            .bytes()
            .saturating_add(self.nf(b).bytes())
            .saturating_add(map_growth(&self.joins))
            .saturating_add(48);
        if !admit(est) {
            return Err(Fail::Memory);
        }
        let r = self.nf(a).join(self.nf(b));
        let r = self.intern_bounded(r, admit)?;
        self.joins.insert(k, r);
        Ok(r)
    }
    pub fn not(&mut self, a: Rid) -> Rid {
        if let Some(r) = self.nots.get(&a) {
            return *r;
        }
        let r = self.nf(a).not();
        let r = self.intern(r);
        self.nots.insert(a, r);
        self.nots.insert(r, a);
        r
    }
    pub fn not_bounded(&mut self, a: Rid, admit: &dyn Fn(usize) -> bool) -> Result<Rid, Fail> {
        if let Some(r) = self.nots.get(&a) {
            return Ok(*r);
        }
        let nots_growth = if self.nots.len().saturating_add(2) > self.nots.capacity() {
            let next_buckets = map_buckets_for(self.nots.capacity())
                .saturating_mul(2)
                .max(8);
            next_buckets
                .saturating_mul(std::mem::size_of::<(Rid, Rid)>() + 1)
                .saturating_add(16)
        } else {
            0
        };
        let est = self
            .nf(a)
            .bytes()
            .saturating_add(nots_growth)
            .saturating_add(96);
        if !admit(est) {
            return Err(Fail::Memory);
        }
        let r = self.nf(a).not();
        let r = self.intern_bounded(r, admit)?;
        self.nots.insert(a, r);
        self.nots.insert(r, a);
        Ok(r)
    }
    pub fn size(&mut self, a: Rid) -> Size {
        if let Some(s) = self.sizes.get(&a) {
            return *s;
        }
        let s = self.nf(a).size();
        self.sizes.insert(a, s);
        s
    }
    pub fn size_bounded(&mut self, a: Rid, admit: &dyn Fn(usize) -> bool) -> Result<Size, Fail> {
        if let Some(s) = self.sizes.get(&a) {
            return Ok(*s);
        }
        let est = map_growth(&self.sizes).saturating_add(48);
        if !admit(est) {
            return Err(Fail::Memory);
        }
        let s = self.nf(a).size();
        self.sizes.insert(a, s);
        Ok(s)
    }
    /// Whether the range is empty, or `None` when its size is not known well enough.
    pub fn is_empty(&mut self, a: Rid) -> Option<bool> {
        let s = self.size(a);
        if s.lo > 0 {
            Some(false)
        } else if s.hi == Some(0) {
            Some(true)
        } else {
            None
        }
    }
    /// [`Ranges::is_empty`], admitting size-cache growth through `admit` first.
    pub fn is_empty_bounded(
        &mut self,
        a: Rid,
        admit: &dyn Fn(usize) -> bool,
    ) -> Result<Option<bool>, Fail> {
        let s = self.size_bounded(a, admit)?;
        Ok(if s.lo > 0 {
            Some(false)
        } else if s.hi == Some(0) {
            Some(true)
        } else {
            None
        })
    }
    /// Whether every value of `a` is a value of `b`, or `None` when not known.
    pub fn within(&mut self, a: Rid, b: Rid) -> Option<bool> {
        let nb = self.not(b);
        let m = self.meet(a, nb);
        self.is_empty(m)
    }
    pub fn contains(&self, a: Rid, v: &DVal) -> bool {
        self.nf(a).contains(v)
    }
    pub(in super::super) fn contains_checked<E>(
        &self,
        a: Rid,
        v: &DVal,
        check: &RangeCheck<'_, E>,
    ) -> Result<bool, E> {
        self.nf(a).contains_checked(v, check)
    }

    pub fn literal_bounded(
        &mut self,
        l: &Literal,
        admit: &dyn Fn(usize) -> bool,
    ) -> Result<Rid, Fail> {
        if !admit(literal_est(l, std::mem::size_of::<Nf>() + 64)) {
            return Err(Fail::Memory);
        }
        let v = value::of_literal(l)?;
        self.intern_bounded(Nf::point(&v), admit)
    }
    pub fn datatype_bounded(
        &mut self,
        iri: &str,
        admit: &dyn Fn(usize) -> bool,
    ) -> Result<Rid, Fail> {
        let (n, _) = datatype_nf(iri)?;
        self.intern_bounded(n, admit)
    }
    /// The range of a data range of the ontology.
    pub fn of(&mut self, r: &DataRange) -> Result<Rid, Unsupported> {
        match self.of_stopping(r, &|| false) {
            Ok(x) => Ok(x),
            Err(Fail::Unsupported(u)) => Err(u),
            Err(Fail::Stopped | Fail::Memory) => unreachable!("the flag is never set"),
        }
    }

    /// The range of a data range of the ontology, stopping once `stop` returns true. The
    /// flag is read before each operand, since an enumeration of n literals costs n joins.
    pub fn of_stopping(&mut self, r: &DataRange, stop: &dyn Fn() -> bool) -> Result<Rid, Fail> {
        self.of_in(
            r,
            &mut RangeDefs::None,
            0,
            &RangeBuild {
                stop,
                admit: &|_| true,
                release: &|_| (),
                read_literal: None,
                work: None,
                memo_name: None,
            },
        )
    }

    /// [`Ranges::of_stopping`], with each datatype that `defs` defines standing for its
    /// definition and admitting memory growth via `admit` before each allocation. Each
    /// definition is converted once, so definitions shared by many ranges or nested in
    /// each other cost their size and not the size of their expansion. `defs` must be
    /// used with this table only, since it keeps its ids.
    pub fn of_defined_bounded(
        &mut self,
        r: &DataRange,
        defs: &mut Defs,
        stop: &dyn Fn() -> bool,
        admit: &dyn Fn(usize) -> bool,
    ) -> Result<Rid, Fail> {
        self.of_in(
            r,
            &mut RangeDefs::Shared(defs),
            0,
            &RangeBuild {
                stop,
                admit,
                release: &|_| (),
                read_literal: None,
                work: None,
                memo_name: None,
            },
        )
    }

    pub(in super::super) fn of_membership(
        &mut self,
        r: &DataRange,
        defs: &mut MembershipDefs,
        build: &RangeBuild<'_>,
    ) -> Result<Rid, Fail> {
        self.of_in(r, &mut RangeDefs::Membership(defs), 0, build)
    }

    fn one_of(
        &mut self,
        literals: &BTreeSet<Literal>,
        stop: &dyn Fn() -> bool,
        admit: &dyn Fn(usize) -> bool,
    ) -> Result<Rid, Fail> {
        let mut enumeration = Enumeration::new();
        for literal in literals {
            if stop() {
                return Err(Fail::Stopped);
            }
            if !admit(literal_est(literal, size_of::<DVal>() + 32)) {
                return Err(Fail::Memory);
            }
            enumeration.insert(value::of_literal(literal)?);
        }
        self.intern_bounded(enumeration.finish(stop, admit)?, admit)
    }

    fn of_in(
        &mut self,
        r: &DataRange,
        defs: &mut RangeDefs<'_>,
        depth: usize,
        build: &RangeBuild<'_>,
    ) -> Result<Rid, Fail> {
        if (build.stop)() {
            return Err(Fail::Stopped);
        }
        let admit = build.admit;
        Ok(match r {
            DataRange::Datatype(d) => match defs {
                RangeDefs::Shared(defs)
                    if !vocab::is_reserved(d.as_str()) && defs.map.contains_key(d) =>
                {
                    return self.of_shared_definition(d, defs, depth, build);
                }
                RangeDefs::Membership(defs) => {
                    if let Some(index) = defs.lookup(d.as_str(), build)? {
                        return self.of_membership_definition(defs, index, depth, build);
                    }
                    let (n, _) = Self::membership_datatype(d.as_str(), build)?;
                    self.keep_membership(n, build)?
                }
                _ => self.datatype_bounded(d.as_str(), admit)?,
            },
            DataRange::IntersectionOf(rs) => {
                let mut acc = Ranges::FULL;
                for x in rs {
                    let x = self.of_in(x, defs, depth, build)?;
                    acc = if build.work.is_some() {
                        self.combine_membership(acc, x, Op::Meet, build)?
                    } else {
                        self.meet_bounded(acc, x, admit)?
                    };
                }
                acc
            }
            DataRange::UnionOf(rs) => {
                let mut acc = Ranges::EMPTY;
                for x in rs {
                    let x = self.of_in(x, defs, depth, build)?;
                    acc = if build.work.is_some() {
                        self.combine_membership(acc, x, Op::Join, build)?
                    } else {
                        self.join_bounded(acc, x, admit)?
                    };
                }
                acc
            }
            DataRange::ComplementOf(x) => {
                let x = self.of_in(x, defs, depth, build)?;
                if build.work.is_some() {
                    self.not_membership(x, build)?
                } else {
                    self.not_bounded(x, admit)?
                }
            }
            DataRange::OneOf(ls) if build.work.is_some() => self.points_membership(ls, build)?,
            DataRange::OneOf(ls) => self.one_of(ls, build.stop, admit)?,
            DataRange::DatatypeRestriction(d, fs) => {
                let dt = d.0.as_str();
                let (mut n, fam) = if build.work.is_some() {
                    Self::membership_datatype(dt, build)?
                } else {
                    datatype_nf(dt)?
                };
                for f in fs {
                    if (build.stop)() {
                        return Err(Fail::Stopped);
                    }
                    let facet = f.facet.as_str();
                    let checked = build.work.is_some();
                    if checked {
                        if !datatypes::facets(dt).is_some_and(|facets| facets.contains(&facet)) {
                            return Err(Unsupported::IllTyped.into());
                        }
                        if facet.strip_prefix(vocab::XSD) == Some("pattern") {
                            return Err(Unsupported::Pattern.into());
                        }
                    }
                    let facet_est = f
                        .value
                        .value()
                        .len()
                        .saturating_mul(if checked { 16 } else { 3 })
                        .saturating_add(f.value.language().map_or(0, str::len).saturating_mul(3))
                        .saturating_add(if checked {
                            2 * f.value.datatype().len()
                        } else {
                            0
                        })
                        .saturating_add(n.bytes().saturating_mul(2))
                        .saturating_add(std::mem::size_of::<Nf>().saturating_mul(2))
                        .saturating_add(256);
                    if !admit(facet_est) {
                        return Err(Fail::Memory);
                    }
                    if checked && facet == vocab::RDF_LANG_RANGE {
                        let restriction = lang_range_membership(&f.value, build)?;
                        let old = n.bytes() - size_of::<Nf>();
                        n = n.combine_membership(&restriction, Op::Meet, build)?;
                        drop(restriction);
                        (build.release)(old + facet_est);
                        continue;
                    }
                    if checked {
                        build.tick(f.value.value().len())?;
                    }
                    let checked_length = checked
                        && matches!(
                            facet.strip_prefix(vocab::XSD),
                            Some("length" | "minLength" | "maxLength")
                        );
                    if fam == Fam::Time {
                        // checked here, since `datatypes::facet_problem` reads date-times
                        // with a parser that refuses fractions past eighteen digits
                        time_facet(dt, facet, &f.value)?;
                    } else if !checked_length
                        && let Some(p) = datatypes::facet_problem(dt, facet, &f.value)
                    {
                        return Err(Fail::Unsupported(Unsupported::Facet(p)));
                    }
                    let facet = facet_nf(fam, facet, &f.value, build)?;
                    if checked {
                        let old = n.bytes() - size_of::<Nf>();
                        n = n.combine_membership(&facet, Op::Meet, build)?;
                        drop(facet);
                        (build.release)(old + facet_est);
                    } else {
                        n = n.meet(&facet);
                    }
                }
                if build.work.is_some() {
                    self.keep_membership(n, build)?
                } else {
                    self.intern_bounded(n, admit)?
                }
            }
        })
    }

    fn of_shared_definition(
        &mut self,
        d: &Datatype,
        defs: &mut Defs,
        depth: usize,
        build: &RangeBuild<'_>,
    ) -> Result<Rid, Fail> {
        match defs.memo.get(d) {
            Some(Some(Ok(id))) => return Ok(*id),
            Some(Some(Err(reason))) => return Err(Fail::Unsupported(reason.clone())),
            // OWL 2 forbids a definition from naming itself.
            Some(None) => return Err(Unsupported::Datatype(d.as_str().to_owned()).into()),
            None => {}
        }
        if depth >= Defs::MAX_DEPTH {
            return Err(Unsupported::Datatype(d.as_str().to_owned()).into());
        }
        let memo_est = map_growth(&defs.memo)
            .saturating_add(d.as_str().len())
            .saturating_add(size_of::<(Datatype, Option<Result<Rid, Unsupported>>)>())
            .saturating_add(16);
        build.reserve(memo_est)?;
        defs.memo.insert(d.clone(), None);
        defs.memo_names += d.as_str().len();
        let range = Arc::clone(&defs.map[d]);
        let result = self.of_in(&range, &mut RangeDefs::Shared(defs), depth + 1, build);
        match &result {
            Ok(id) => *defs.memo.get_mut(d).expect("active definition") = Some(Ok(*id)),
            Err(Fail::Unsupported(reason)) => {
                *defs.memo.get_mut(d).expect("active definition") = Some(Err(reason.clone()));
            }
            Err(Fail::Stopped | Fail::Memory) => {
                defs.memo.remove(d);
                defs.memo_names -= d.as_str().len();
            }
        }
        result
    }

    fn of_membership_definition(
        &mut self,
        defs: &mut MembershipDefs,
        index: usize,
        depth: usize,
        build: &RangeBuild<'_>,
    ) -> Result<Rid, Fail> {
        match defs.entries[index].state {
            DefinitionState::Ready(id) => return Ok(id),
            DefinitionState::Active | DefinitionState::Unsupported => {
                return Err(Unsupported::IllTyped.into());
            }
            DefinitionState::Pending => {}
        }
        if depth >= Defs::MAX_DEPTH {
            return Err(Unsupported::IllTyped.into());
        }
        defs.entries[index].state = DefinitionState::Active;
        let range = Arc::clone(&defs.entries[index].range);
        let result = self.of_in(&range, &mut RangeDefs::Membership(defs), depth + 1, build);
        defs.entries[index].state = match &result {
            Ok(id) => DefinitionState::Ready(*id),
            Err(Fail::Unsupported(_)) => DefinitionState::Unsupported,
            Err(Fail::Stopped | Fail::Memory) => DefinitionState::Pending,
        };
        result
    }
}

enum RangeDefs<'a> {
    None,
    Shared(&'a mut Defs),
    Membership(&'a mut MembershipDefs),
}

#[derive(Clone, Copy)]
enum DefinitionState {
    Pending,
    Active,
    Ready(Rid),
    Unsupported,
}

struct MembershipDefinition {
    digest: u64,
    // Collision group index, or usize::MAX for a unique key.
    collision_slot: usize,
    name: Datatype,
    range: Arc<DataRange>,
    state: DefinitionState,
}

impl MembershipDefinition {
    fn key(&self) -> (u64, usize) {
        (self.digest, self.name.as_str().len())
    }
}

/// One edge per non-largest child, in byte order. The largest child is
/// implicit and comes last. Zero edges encode a uniform negative filter.
#[derive(Clone, Copy)]
struct NameSplit {
    offset: usize,
    end: std::num::NonZeroUsize,
    byte: u8,
    largest: u8,
    edges: u8,
}

#[derive(Clone, Copy, Default)]
struct NameBucket {
    head: usize,
    count: usize,
}

#[derive(Default)]
struct CollisionGroup {
    start: usize,
    hashed: usize,
    offset: usize,
    hash: FxHasher,
    miss_work: usize,
    sorted: bool,
    previous_hit: bool,
    try_prefix: bool,
    history_len: u8,
    history_next: u8,
    recovery_level: u8,
    recovery_step: u16,
}

impl CollisionGroup {
    fn hashing(&self, entries: &[MembershipDefinition], additional: usize) -> bool {
        self.sorted
            || self.miss_work.saturating_add(additional)
                >= entries.len().saturating_mul(entries[0].name.as_str().len())
    }

    /// Count only the spelling bytes and candidate visits of completed
    /// uniform replacements. Bucket setup and publication still spend the
    /// work budget, but their representation must not schedule a full index.
    /// Once hashing starts the heads and first links become digests and a
    /// permutation. Even after interruption, never use the old lists again.
    fn advance(
        &mut self,
        work: usize,
        candidates: &mut [usize],
        digests: &mut [u64],
        entries: &[MembershipDefinition],
        build: &RangeBuild<'_>,
    ) -> Result<(), Fail> {
        self.miss_work = self.miss_work.saturating_add(work);
        if !self.hashing(entries, 0) {
            return Ok(());
        }
        while let Some(digest) = digests.get_mut(self.hashed) {
            if self.offset == 0 {
                build.tick(1)?;
                candidates[self.hashed] = self.hashed;
            }
            let bytes = entries[self.hashed].name.as_str().as_bytes();
            let end = self.offset.saturating_add(RANGE_POLL_STEP).min(bytes.len());
            let chunk = &bytes[self.offset..end];
            build.tick(chunk.len())?;
            if self.offset == 0 {
                bytes.len().hash(&mut self.hash);
            }
            self.hash.write(chunk);
            self.offset += chunk.len();
            if self.offset == bytes.len() {
                *digest = self.hash.finish();
                self.hashed += 1;
                self.offset = 0;
                self.hash = FxHasher::default();
            }
        }
        Ok(())
    }

    // A short attempt costs at most 1/16 of one spelling hash. A full
    // attempt needs 16 times its worst-case cost in failed hash bytes.
    const REFRESH_FACTOR: usize = 16;

    // After sorting, the second link array can hold displaced uniform
    // offsets. Each lookup spends at most another 1/16 of a spelling
    // hash on this ring, including two units per check and one write.
    // Charge the write before changing either proof or the cursor.
    fn replace_filter(
        &mut self,
        history: &mut [usize],
        width: usize,
        slot: &mut Option<NameSplit>,
        filter: NameSplit,
        build: &RangeBuild<'_>,
    ) -> Result<(), Fail> {
        let limit = (width / Self::REFRESH_FACTOR).saturating_sub(1) / 2;
        let capacity = u8::try_from(limit.min(history.len())).unwrap_or(u8::MAX);
        if capacity != 0
            && let Some(old) = *slot
        {
            build.tick(1)?;
            history[usize::from(self.history_next)] = old.offset;
            self.history_next = (self.history_next + 1) % capacity;
            self.history_len = self.history_len.saturating_add(1).min(capacity);
        }
        *slot = Some(filter);
        Ok(())
    }

    // Break the fixed spacing of rising checks, even if a useful
    // mismatch first appears in a later round. After the first pair,
    // take two ordinary checks and save half then three quarters of a
    // threshold. Later rounds repeat the ordinary and half steps.
    // Two extra steps still fit the largest round in a u16 cursor.
    fn reserve_quarters(run: usize) -> &'static [usize] {
        match run {
            1 | 2 => &[],
            4 => &[4, 4, 6, 7],
            _ => &[4, 6],
        }
    }

    // A periodic nonuniform first mismatch can take every full check.
    // After a failure, save for runs of 2, 4, 8, ... consecutive checks.
    // After any initial reserve steps, a run of four requires 2, 3, 4,
    // 3, 2, 1 thresholds but debits just one. We still check at most
    // two thresholds apart. Descending thresholds fund adjacent misses.
    fn refresh_remainder(&self, count: usize, width: usize) -> Option<(usize, usize)> {
        let threshold = width
            .checked_add(count)?
            .checked_add(1)?
            .checked_mul(Self::REFRESH_FACTOR)?;
        if self.recovery_level != 0 {
            let run = 1usize << self.recovery_level;
            let step = usize::from(self.recovery_step);
            let reserve = Self::reserve_quarters(run);
            let required = if let Some(&quarters) = reserve.get(step) {
                // REFRESH_FACTOR makes the division exact.
                (threshold / 4).checked_mul(quarters)?
            } else {
                let step = step - reserve.len();
                threshold.checked_mul((step + 2).min(2 * run - 2 - step))?
            };
            if self.miss_work < required {
                return None;
            }
        }
        Some((self.miss_work.checked_sub(threshold)?, threshold))
    }

    fn failed_refresh(&mut self, threshold: usize) {
        let run = 1usize << self.recovery_level;
        let steps = Self::reserve_quarters(run).len() + 2 * run - 2;
        if usize::from(self.recovery_step) + 1 < steps {
            self.recovery_step += 1;
        } else {
            self.recovery_step = 0;
            // Repeat the largest round whose step and peak credit fit.
            if self.recovery_level < 15 && threshold.checked_mul(2 * run).is_some() {
                self.recovery_level += 1;
            }
        }
    }

    fn refresh_filter(
        entries: &[MembershipDefinition],
        name: &[u8],
        full: bool,
        build: &RangeBuild<'_>,
    ) -> Result<Option<NameSplit>, Fail> {
        let limit = if full {
            name.len()
        } else {
            (name.len() / Self::REFRESH_FACTOR).saturating_sub(entries.len().saturating_add(1))
        };
        if limit == 0 {
            return Ok(None);
        }
        let pivot = entries[0].name.as_str().as_bytes();
        let Some((offset, _)) = first_mismatch(&name[..limit], &pivot[..limit], build)? else {
            return Ok(None);
        };
        build.tick(1)?;
        let byte = pivot[offset];
        for entry in &entries[1..] {
            build.tick(1)?;
            if entry.name.as_str().as_bytes()[offset] != byte {
                return Ok(None);
            }
        }
        build.tick(1)?;
        Ok(Some(NameSplit {
            offset,
            end: std::num::NonZeroUsize::new(entries.len()).unwrap(),
            byte,
            largest: byte,
            edges: 0,
        }))
    }

    fn lookup_hashed(
        &mut self,
        candidates: &mut [usize],
        digests: &[u64],
        entries: &[MembershipDefinition],
        name: &str,
        build: &RangeBuild<'_>,
    ) -> Result<Option<usize>, Fail> {
        // On a stopped sort the next call resumes here, with a permutation
        // of the same stable entry numbers. No old split is consulted again.
        if !self.sorted {
            sparkles_budget::sort_checked_by(
                candidates,
                || build.tick(1),
                |&a, &b| {
                    let order = digests[a].cmp(&digests[b]);
                    if order.is_eq() {
                        build.text_order(entries[a].name.as_str(), entries[b].name.as_str())
                    } else {
                        Ok(order)
                    }
                },
            )?;
            self.sorted = true;
            self.miss_work = 0;
        }
        // Only the very same spelling can reuse the paid memo scan.
        // Nested names still need their own checked hash. A digest match
        // always requires exact comparison, even for the original probe.
        let digest = match build.memo_digest(name) {
            Some(digest) => digest,
            None => {
                let mut hash = FxHasher::default();
                hash_text_checked(name, &mut hash, &mut |n| build.tick(n))?;
                hash.finish()
            }
        };
        let index = search_by(candidates, |&entry| {
            build.tick(1)?;
            let order = digests[entry].cmp(&digest);
            if order.is_eq() {
                build.text_order(entries[entry].name.as_str(), name)
            } else {
                Ok(order)
            }
        })?;
        Ok(index.ok().map(|i| candidates[i]))
    }
}

/// SWRL definition names and conversion states share a fixed table ordered by a
/// bounded digest and length. Only colliding names need partition storage. The
/// conversion slots stay fixed even when a nested lookup refines their partition.
#[derive(Default)]
pub(in super::super) struct MembershipDefs {
    entries: Vec<MembershipDefinition>,
    // Each leaf reads one list and stages a split in the opposite links.
    links: [Vec<usize>; 2],
    splits: Vec<Option<NameSplit>>,
    heads: Vec<u64>,
    groups: Vec<CollisionGroup>,
}

impl MembershipDefs {
    pub(in super::super) fn storage_bytes(count: usize) -> usize {
        count.saturating_mul(size_of::<MembershipDefinition>())
    }

    /// The caller admits the entry vector while the original map is still live.
    pub(in super::super) fn from_defs<E>(
        defs: Defs,
        mut tick: impl FnMut(usize) -> Result<(), E>,
        admit_collisions: impl FnOnce(usize) -> Result<(), E>,
    ) -> Result<Self, E> {
        let mut entries = Vec::with_capacity(defs.map.len());
        for (name, range) in defs.map {
            tick(1)?;
            entries.push(MembershipDefinition {
                digest: definition_digest(name.as_str(), &mut tick)?,
                collision_slot: usize::MAX,
                name,
                range,
                state: DefinitionState::Pending,
            });
        }
        if !entries.is_empty() {
            sparkles_budget::sort_checked_by(
                &mut entries,
                || tick(1),
                |a, b| Ok(a.key().cmp(&b.key())),
            )?;
        }
        Self::from_sorted(entries, tick, admit_collisions)
    }

    fn from_sorted<E>(
        mut entries: Vec<MembershipDefinition>,
        mut tick: impl FnMut(usize) -> Result<(), E>,
        admit: impl FnOnce(usize) -> Result<(), E>,
    ) -> Result<Self, E> {
        let mut count = 0usize;
        let mut group_count = 0usize;
        for i in 0..entries.len() {
            tick(1)?;
            let key = entries[i].key();
            let continues = i > 0 && entries[i - 1].key() == key;
            if continues || entries.get(i + 1).is_some_and(|next| next.key() == key) {
                if !continues {
                    group_count += 1;
                }
                entries[i].collision_slot = group_count - 1;
                count += 1;
            }
        }
        let per_entry = 2 * size_of::<usize>() + size_of::<Option<NameSplit>>() + size_of::<u64>();
        admit(
            count
                .saturating_mul(per_entry)
                .saturating_add(group_count.saturating_mul(size_of::<CollisionGroup>())),
        )?;
        let mut links = [Vec::with_capacity(count), Vec::with_capacity(count)];
        let mut splits = Vec::with_capacity(count);
        let mut heads = Vec::with_capacity(count);
        let mut groups = Vec::with_capacity(group_count);
        if count > 0 {
            for entry in &entries {
                tick(1)?;
                if entry.collision_slot != usize::MAX {
                    if entry.collision_slot == groups.len() {
                        groups.push(CollisionGroup {
                            start: heads.len(),
                            ..Default::default()
                        });
                    }
                    // The population bounds every walk. The last link is unused.
                    links[0].push(heads.len() - groups[entry.collision_slot].start + 1);
                    links[1].push(0);
                    splits.push(None);
                    heads.push(0);
                }
            }
        }
        Ok(Self {
            entries,
            links,
            splits,
            heads,
            groups,
        })
    }

    fn lookup(&mut self, name: &str, build: &RangeBuild<'_>) -> Result<Option<usize>, Fail> {
        if self.entries.is_empty() || vocab::is_reserved(name) {
            return Ok(None);
        }
        let key = (definition_digest(name, &mut |n| build.tick(n))?, name.len());
        let start = self.entries.partition_point(|entry| entry.key() < key);
        let Some(first) = self.entries.get(start).filter(|entry| entry.key() == key) else {
            return Ok(None);
        };
        if first.collision_slot == usize::MAX {
            build.tick(1)?;
            return Ok(value::eq_bytes_checked(
                name.as_bytes(),
                first.name.as_str().as_bytes(),
                &mut |n| build.tick(n),
            )?
            .then_some(start));
        }
        let slot = first.collision_slot;
        let end = self
            .groups
            .get(slot + 1)
            .map_or(self.heads.len(), |next| next.start);
        let group = &mut self.groups[slot];
        let base = group.start;
        let found = Self::lookup_collision(
            &self.entries[start..start + (end - base)],
            self.links.each_mut().map(|links| &mut links[base..end]),
            &mut self.splits[base..end],
            &mut self.heads[base..end],
            group,
            name,
            build,
        )?;
        Ok(found.map(|i| start + i))
    }

    fn lookup_collision(
        entries: &[MembershipDefinition],
        links: [&mut [usize]; 2],
        slots: &mut [Option<NameSplit>],
        heads: &mut [u64],
        group: &mut CollisionGroup,
        spelling: &str,
        build: &RangeBuild<'_>,
    ) -> Result<Option<usize>, Fail> {
        let name = spelling.as_bytes();
        // A tree on n entries uses at most n-1 slots. The last slot can
        // retain a second group-wide proof across interrupted promotion.
        let (previous, mut splits) = slots.split_last_mut().unwrap();
        if group.hashing(entries, 0) {
            build.tick(1)?;
            if let Some(filter) = splits[0]
                && filter.edges == 0
            {
                if name[filter.offset] != filter.largest {
                    group.previous_hit = false;
                    return Ok(None);
                }
                if let Some(other) = previous {
                    build.tick(1)?;
                    if name[other.offset] != other.largest {
                        group.previous_hit = true;
                        return Ok(None);
                    }
                }
            }
            group.advance(0, links[0], heads, entries, build)?;
            let nested = splits[0].is_some_and(|root| root.edges == 0)
                && build.memo_digest(spelling).is_none();
            if !nested {
                return group.lookup_hashed(links[0], heads, entries, spelling, build);
            }
            // Until sorting completes the history is empty. Only verified
            // group-wide offsets enter it, so the first immutable spelling
            // supplies the common byte. Agreement still needs exact search.
            for saved in &links[1][..usize::from(group.history_len)] {
                build.tick(2)?;
                let offset = *saved;
                if name[offset] != entries[0].name.as_str().as_bytes()[offset] {
                    return Ok(None);
                }
            }
            // Preserve the most recently useful proof in either slot.
            let slot = if group.previous_hit {
                &mut splits[0]
            } else {
                previous
            };
            if group.try_prefix
                && let Some(filter) = CollisionGroup::refresh_filter(entries, name, false, build)?
            {
                group.replace_filter(links[1], name.len(), slot, filter, build)?;
                return Ok(None);
            }

            let found = group.lookup_hashed(links[0], heads, entries, spelling, build)?;
            build.tick(1)?;
            // A member ends speculative prefix checks. Only a confirmed
            // miss can earn failed hash bytes or consume a full scan.
            if found.is_some() {
                group.try_prefix = false;
                return Ok(found);
            }
            if group.recovery_level != 0 {
                build.tick(1)?;
            }
            if let Some((remaining, threshold)) = group.refresh_remainder(entries.len(), name.len())
            {
                // Keep both proofs and the earned credit intact on a stop.
                let filter = CollisionGroup::refresh_filter(entries, name, true, build)?;
                if filter.is_none() || group.recovery_level != 0 {
                    build.tick(1)?;
                }
                if let Some(filter) = filter {
                    group.replace_filter(links[1], name.len(), slot, filter, build)?;
                    group.recovery_level = 0;
                    group.recovery_step = 0;
                    group.miss_work = remaining;
                    group.try_prefix = false;
                    return Ok(None);
                }
                group.failed_refresh(threshold);
                group.miss_work = remaining;
            }
            group.try_prefix = true;
            group.miss_work = group.miss_work.saturating_add(name.len());
            return Ok(None);
        }
        let mut start = 0;
        let mut odd = false;
        let [even_links, odd_links] = links;
        loop {
            build.tick(1)?;
            let head = heads[start] as usize;
            let Some(saved) = splits.first().copied() else {
                return Ok(value::eq_bytes_checked(
                    name,
                    entries[head].name.as_str().as_bytes(),
                    &mut |n| build.tick(n),
                )?
                .then_some(head));
            };
            let split = match saved {
                Some(split) if split.edges != 0 => split,
                Some(filter) if name[filter.offset] != filter.largest => return Ok(None),
                _ => {
                    let candidate = entries[head].name.as_str().as_bytes();
                    let Some((offset, compared)) = first_mismatch(name, candidate, build)? else {
                        return Ok(Some(head));
                    };
                    let len = splits.len() + 1;
                    let (current, staged) = if odd {
                        (&*odd_links, &mut *even_links)
                    } else {
                        (&*even_links, &mut *odd_links)
                    };
                    let work = compared.saturating_add(len);
                    if len == entries.len() && saved.is_some() && group.hashing(entries, work) {
                        // Stage only a root proof, before promotion can stop.
                        // An interrupted scan leaves this spare slot unused.
                        build.tick(1)?;
                        *previous = saved;
                    }
                    let mut leaf = NameLeaf {
                        entries,
                        current,
                        staged,
                        splits,
                        heads: &mut heads[start..start + len],
                    };
                    let split = leaf.partition(offset, build)?;
                    if split.edges == 0 {
                        if saved.is_some() {
                            // Promotion always initializes the group's first link
                            // array, regardless of this leaf's depth.
                            group.advance(work, even_links, heads, entries, build)?;
                        }
                        return Ok(None);
                    }
                    split
                }
            };
            let degree = usize::from(split.edges);
            let edges = &splits[..degree];
            let byte = name[split.offset];
            let child = if byte == split.largest {
                degree
            } else {
                let Ok(child) = search_by(edges, |edge| {
                    build.tick(1)?;
                    Ok::<_, Fail>(edge.unwrap().byte.cmp(&byte))
                })?
                else {
                    return Ok(None);
                };
                child
            };
            let lo = if child == 0 {
                0
            } else {
                edges[child - 1].unwrap().end.get()
            };
            let hi = if child == degree {
                splits.len() + 1
            } else {
                edges[child].unwrap().end.get()
            };
            // A child of n entries needs n-1 slots. Earlier children occupy
            // lo-child slots after the directory, regardless of later splits.
            let base = degree + lo - child;
            splits = &mut splits[base..base + (hi - lo - 1)];
            start += lo;
            odd = !odd;
        }
    }
}

/// The old list and filter remain valid until the bounded publication step.
/// No sibling shares an entry, and a published parent never walks its list.
struct NameLeaf<'a> {
    entries: &'a [MembershipDefinition],
    current: &'a [usize],
    staged: &'a mut [usize],
    splits: &'a mut [Option<NameSplit>],
    heads: &'a mut [u64],
}

impl NameLeaf<'_> {
    fn partition(&mut self, offset: usize, build: &RangeBuild<'_>) -> Result<NameSplit, Fail> {
        let len = self.heads.len();
        let mut entry = self.heads[0] as usize;
        // A small leaf can have at most one label per entry. Avoid clearing
        // the full alphabet when a short sorted list is sufficient.
        if len <= u8::BITS as usize {
            build.tick(3 * u8::BITS as usize)?;
            let mut bins = [(0u8, NameBucket::default()); u8::BITS as usize];
            let mut used = 0;
            for _ in 0..len {
                build.tick(1)?;
                let byte = self.entries[entry].name.as_str().as_bytes()[offset];
                let mut slot = 0;
                while slot < used {
                    build.tick(1)?;
                    if bins[slot].0 >= byte {
                        break;
                    }
                    slot += 1;
                }
                if slot == used || bins[slot].0 != byte {
                    build.tick(used - slot + 1)?;
                    bins.copy_within(slot..used, slot + 1);
                    bins[slot] = (byte, NameBucket::default());
                    used += 1;
                }
                let bucket = &mut bins[slot].1;
                self.staged[entry] = bucket.head;
                bucket.head = entry;
                bucket.count += 1;
                entry = self.current[entry];
            }
            build.tick(2 * used)?;
            let bins = &bins[..used];
            let &(byte, bucket) = bins.iter().max_by_key(|(_, b)| b.count).unwrap();
            return Ok(self.publish(offset, byte, bucket, bins.iter().copied()));
        }
        // A large population can still have only one or two byte values.
        // Split the alphabet by nibble so an untouched page has no buckets
        // to initialize. A page holds both the count and head for each label.
        const PAGE: usize = 16;
        // Use references to independent slots. Repeating a large None
        // value in an array can copy the unused payload in a debug build.
        // Charge the references and the empty discriminants separately.
        build.tick(2 * PAGE)?;
        let pages: [&mut Option<[NameBucket; PAGE]>; PAGE] = [
            &mut None, &mut None, &mut None, &mut None, &mut None, &mut None, &mut None, &mut None,
            &mut None, &mut None, &mut None, &mut None, &mut None, &mut None, &mut None, &mut None,
        ];
        let mut initialized = 0;
        let mut largest = 0;
        let mut biggest = NameBucket::default();
        for _ in 0..len {
            build.tick(1)?;
            let byte = self.entries[entry].name.as_str().as_bytes()[offset];
            let page = &mut *pages[usize::from(byte) / PAGE];
            let bins = match page {
                Some(bins) => bins,
                None => {
                    build.tick(1 + 2 * PAGE)?;
                    initialized += 1;
                    page.insert([NameBucket::default(); PAGE])
                }
            };
            let bin = &mut bins[usize::from(byte) % PAGE];
            self.staged[entry] = bin.head;
            bin.head = entry;
            bin.count += 1;
            if bin.count > biggest.count {
                biggest = *bin;
                largest = byte;
            }
            entry = self.current[entry];
        }
        // A uniform filter needs no label traversal. Otherwise pay for the
        // directory and every slot of every initialized page before publishing.
        let publication = if biggest.count == len {
            1
        } else {
            PAGE + initialized * PAGE
        };
        build.tick(publication)?;
        let bins = pages
            .iter()
            .enumerate()
            .filter_map(|(i, page)| page.as_ref().map(|bins| (i, bins)))
            .flat_map(|(i, bins)| {
                bins.iter()
                    .enumerate()
                    .map(move |(j, &bin)| ((i * PAGE + j) as u8, bin))
            });
        Ok(self.publish(offset, largest, biggest, bins))
    }

    fn publish(
        &mut self,
        offset: usize,
        largest: u8,
        biggest: NameBucket,
        bins: impl Iterator<Item = (u8, NameBucket)>,
    ) -> NameSplit {
        let mut root = NameSplit {
            offset,
            end: std::num::NonZeroUsize::new(self.heads.len()).unwrap(),
            byte: largest,
            largest,
            edges: 0,
        };
        if biggest.count != self.heads.len() {
            let mut start = 0;
            for (byte, bucket) in bins {
                if byte == largest || bucket.count == 0 {
                    continue;
                }
                self.heads[start] = bucket.head as u64;
                start += bucket.count;
                let edge = NameSplit {
                    byte,
                    end: std::num::NonZeroUsize::new(start).unwrap(),
                    ..root
                };
                if root.edges == 0 {
                    root = edge;
                }
                self.splits[usize::from(root.edges)] = Some(edge);
                root.edges += 1;
            }
            self.heads[start] = biggest.head as u64;
        }
        self.splits[0] = Some(root);
        root
    }
}

/// Discover a discriminator or prove exact spelling in a single checked pass.
fn first_mismatch(
    a: &[u8],
    b: &[u8],
    build: &RangeBuild<'_>,
) -> Result<Option<(usize, usize)>, Fail> {
    // The first set bit in the little-endian XOR identifies the differing
    // byte without a second traversal of the mismatching polling chunk.
    let (left, tail) = a.as_chunks::<8>();
    let (right, rest) = b.as_chunks::<8>();
    for (i, (x, y)) in left.iter().zip(right).enumerate() {
        build.tick(8)?;
        let difference = u64::from_le_bytes(*x) ^ u64::from_le_bytes(*y);
        if difference != 0 {
            let start = i * 8;
            return Ok(Some((
                start + difference.trailing_zeros() as usize / 8,
                start + 8,
            )));
        }
    }
    if !tail.is_empty() {
        build.tick(tail.len())?;
        if let Some(within) = tail.iter().zip(rest).position(|(x, y)| x != y) {
            return Ok(Some((a.len() - tail.len() + within, a.len())));
        }
    }
    Ok(None)
}

fn definition_digest<E>(
    name: &str,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<u64, E> {
    // Facts rebuilds this index under the work budget used to evaluate rules.
    // Bound setup work per name even when the rule never references it.
    const SAMPLE: usize = 32;
    let name = name.as_bytes();
    let mut hash = FxHasher::default();
    name.len().hash(&mut hash);
    tick(name.len().clamp(1, 2 * SAMPLE))?;
    if name.len() <= 2 * SAMPLE {
        hash.write(name);
    } else {
        hash.write(&name[..SAMPLE]);
        hash.write(&name[name.len() - SAMPLE..]);
    }
    Ok(hash.finish())
}

fn hash_text_checked<E>(
    value: &str,
    hash: &mut FxHasher,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<(), E> {
    value.len().hash(hash);
    for chunk in value.as_bytes().chunks(RANGE_POLL_STEP) {
        tick(chunk.len())?;
        hash.write(chunk);
    }
    Ok(())
}

/// The datatype definitions of a run, with the range of each defined datatype in one
/// [`Ranges`] table once [`Ranges::of_defined_bounded`] has converted it.
#[derive(Clone, Debug, Default)]
pub struct Defs {
    map: FxHashMap<Datatype, std::sync::Arc<DataRange>>,
    /// `None` while the definition is being converted
    memo: FxHashMap<Datatype, Option<Result<Rid, Unsupported>>>,
    memo_names: usize,
}

impl Defs {
    /// The deepest nesting of definitions a conversion follows.
    pub const MAX_DEPTH: usize = 64;

    pub fn new(mut map: FxHashMap<Datatype, std::sync::Arc<DataRange>>) -> Defs {
        // OWL 2 forbids redefining reserved datatype IRIs; never let an illegal
        // definition shadow a built-in datatype.
        map.retain(|d, _| !vocab::is_reserved(d.as_str()));
        Self::from_non_reserved(map)
    }

    /// Uses a map already filtered while its definitions were collected.
    pub(in crate::classify) fn from_non_reserved(
        map: FxHashMap<Datatype, std::sync::Arc<DataRange>>,
    ) -> Defs {
        Defs {
            map,
            memo: FxHashMap::default(),
            memo_names: 0,
        }
    }

    pub fn map(&self) -> &FxHashMap<Datatype, std::sync::Arc<DataRange>> {
        &self.map
    }

    /// The definitions without the ranges converted so far, sharing the immutable ASTs.
    pub fn unconverted(&self) -> Defs {
        Defs::new(self.map.clone())
    }

    /// Estimated bytes of a shallow [`Defs::unconverted`] clone (full hash-table bucket
    /// allocation and cloned datatype IRI strings, sharing the immutable `DataRange` ASTs).
    pub fn shallow_bytes(&self) -> usize {
        map_backing_bytes(&self.map)
            .saturating_add(self.map.keys().map(|d| d.as_str().len()).sum::<usize>())
    }

    /// The bytes of the definition map and shared `DataRange` ASTs (immutable after
    /// construction).
    pub fn map_bytes(&self) -> usize {
        self.map_bytes_poll(&mut || Ok::<(), std::convert::Infallible>(()))
            .unwrap_or_else(|e| match e {})
    }

    /// [`Defs::map_bytes`], calling `tick` once for each definition and each node of its
    /// range.
    pub fn map_bytes_poll<E>(&self, tick: &mut impl FnMut() -> Result<(), E>) -> Result<usize, E> {
        let mut total = map_backing_bytes(&self.map);
        // Count the Arc's root slot and header beside the range's owned backing storage.
        let root_bytes = std::mem::size_of::<DataRange>() + 16;
        for (d, r) in &self.map {
            tick()?;
            total = total
                .saturating_add(d.as_str().len())
                .saturating_add(root_bytes)
                .saturating_add(dr_retained_bytes_poll(r, &mut |_| tick())?);
        }
        Ok(total)
    }

    /// The bytes of the memoized conversions table.
    pub fn memo_bytes(&self) -> usize {
        map_backing_bytes(&self.memo).saturating_add(self.memo_names)
    }

    /// The bytes the definitions (including full bucket capacities and shared `DataRange`
    /// ASTs) and converted ranges take.
    pub fn bytes(&self) -> usize {
        self.map_bytes().saturating_add(self.memo_bytes())
    }
}

/// The memo checks structural equality after a digest hit. Keep the
/// separate spelling digest only for a bare datatype operand.
pub(in super::super) struct MemoKey<'a> {
    pub(in super::super) hash: u64,
    name: Option<(&'a str, u64)>,
}

pub(in super::super) fn memo_key_checked<'a, E>(
    range: &'a DataRange,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<MemoKey<'a>, E> {
    fn literal<E>(
        value: &Literal,
        hash: &mut FxHasher,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<(), E> {
        tick(1)?;
        hash_text_checked(value.value(), hash, tick)?;
        hash_text_checked(value.datatype(), hash, tick)?;
        if let Some(language) = value.language() {
            hash_text_checked(language, hash, tick)?;
        }
        Ok(())
    }

    fn scan<E>(
        range: &DataRange,
        hash: &mut FxHasher,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<(), E> {
        tick(1)?;
        std::mem::discriminant(range).hash(hash);
        match range {
            DataRange::Datatype(dt) => hash_text_checked(dt.as_str(), hash, tick)?,
            DataRange::IntersectionOf(parts) | DataRange::UnionOf(parts) => {
                parts.len().hash(hash);
                for part in parts {
                    scan(part, hash, tick)?;
                }
            }
            DataRange::ComplementOf(inner) => scan(inner, hash, tick)?,
            DataRange::OneOf(values) => {
                values.len().hash(hash);
                for value in values {
                    literal(value, hash, tick)?;
                }
            }
            DataRange::DatatypeRestriction(dt, facets) => {
                hash_text_checked(dt.as_str(), hash, tick)?;
                facets.len().hash(hash);
                for facet in facets {
                    hash_text_checked(facet.facet.as_str(), hash, tick)?;
                    literal(&facet.value, hash, tick)?;
                }
            }
        }
        Ok(())
    }

    let mut hash = FxHasher::default();
    let name = if let DataRange::Datatype(dt) = range {
        // Append the tag after the text so the collision index can use
        // exactly the same chunked spelling hash before the tag is added.
        tick(1)?;
        hash_text_checked(dt.as_str(), &mut hash, tick)?;
        let digest = hash.finish();
        std::mem::discriminant(range).hash(&mut hash);
        Some((dt.as_str(), digest))
    } else {
        scan(range, &mut hash, tick)?;
        None
    };
    Ok(MemoKey {
        hash: hash.finish(),
        name,
    })
}

/// Recursive size estimate of a [`DataRange`] AST (strings, nested operands and facets),
/// used to pre-admit definition copies before cloning them.
pub fn data_range_bytes(r: &DataRange) -> usize {
    let base = std::mem::size_of::<DataRange>();
    match r {
        DataRange::Datatype(d) => base + d.as_str().len(),
        DataRange::IntersectionOf(rs) | DataRange::UnionOf(rs) => {
            base + rs.iter().map(data_range_bytes).sum::<usize>()
        }
        DataRange::ComplementOf(x) => base + data_range_bytes(x),
        DataRange::OneOf(ls) => {
            base + ls
                .iter()
                .map(|l| {
                    std::mem::size_of::<Literal>()
                        + l.value().len()
                        + l.datatype().len()
                        + l.language().map_or(0, str::len)
                })
                .sum::<usize>()
        }
        DataRange::DatatypeRestriction(d, fs) => {
            base + d.as_str().len()
                + fs.iter()
                    .map(|f| {
                        std::mem::size_of_val(f)
                            + f.facet.as_str().len()
                            + f.value.value().len()
                            + f.value.datatype().len()
                            + f.value.language().map_or(0, str::len)
                    })
                    .sum::<usize>()
        }
    }
}

/// [`data_range_bytes`], calling `tick` once for each node, literal and facet.
pub fn data_range_bytes_poll<E>(
    r: &DataRange,
    tick: &mut impl FnMut() -> Result<(), E>,
) -> Result<usize, E> {
    tick()?;
    let base = std::mem::size_of::<DataRange>();
    Ok(match r {
        DataRange::Datatype(d) => base + d.as_str().len(),
        DataRange::IntersectionOf(rs) | DataRange::UnionOf(rs) => {
            let mut total = base;
            for x in rs {
                total = total.saturating_add(data_range_bytes_poll(x, tick)?);
            }
            total
        }
        DataRange::ComplementOf(x) => base.saturating_add(data_range_bytes_poll(x, tick)?),
        DataRange::OneOf(ls) => {
            let mut total = base;
            for l in ls {
                tick()?;
                total = total.saturating_add(
                    std::mem::size_of::<Literal>()
                        + l.value().len()
                        + l.datatype().len()
                        + l.language().map_or(0, str::len),
                );
            }
            total
        }
        DataRange::DatatypeRestriction(d, fs) => {
            let mut total = base + d.as_str().len();
            for f in fs {
                tick()?;
                total = total.saturating_add(
                    std::mem::size_of_val(f)
                        + f.facet.as_str().len()
                        + f.value.value().len()
                        + f.value.datatype().len()
                        + f.value.language().map_or(0, str::len),
                );
            }
            total
        }
    })
}

/// Why [`Ranges::of_stopping`] gave no range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fail {
    /// the range is outside the checker, and its axiom is used in part
    Unsupported(Unsupported),
    /// the caller's stop flag was set
    Stopped,
    /// the caller's memory admission callback refused an allocation
    Memory,
}

impl From<Unsupported> for Fail {
    fn from(u: Unsupported) -> Fail {
        Fail::Unsupported(u)
    }
}

#[cfg(test)]
#[test]
fn scalar_recognition_rejects_both_language_tag_forms() {
    let (string, _) = datatype_nf(vocab::XSD_STRING).unwrap();
    let point = Nf::point(&DVal::Str("scalar".into()));
    let (tagged, _) = datatype_nf(vocab::RDF_LANG_STRING).unwrap();

    assert!(string.is_string_space());
    assert_eq!(point.scalar_point_is_string(), Some(true));
    for (mut with_default, mut with_override) in [(string.clone(), string), (point.clone(), point)]
    {
        with_default.tags.default = tagged.tags.default.clone();
        with_override
            .tags
            .over
            .push(("en".into(), tagged.tags.default.clone()));
        for range in [with_default, with_override] {
            assert!(!range.is_string_space());
            assert_eq!(range.scalar_point_is_string(), None);
        }
    }
}

#[cfg(test)]
#[test]
fn checked_string_membership_agrees_with_normal_form() {
    let samples = [
        String::new(),
        "a".repeat(2 * RANGE_POLL_STEP),
        format!("{}  tail", "a".repeat(RANGE_POLL_STEP - 1)),
        format!("{}\t", "n".repeat(RANGE_POLL_STEP)),
        format!("{}:x", "n".repeat(RANGE_POLL_STEP)),
        "de-1996".to_owned(),
        ":".to_owned(),
        " a ".to_owned(),
        "0alpha".to_owned(),
        "a-b-".to_owned(),
        "🌍é".to_owned(),
    ];
    let mut ranges = Ranges::new();
    for dt in [
        "string",
        "normalizedString",
        "token",
        "NMTOKEN",
        "Name",
        "NCName",
        "language",
    ] {
        let rid = ranges
            .datatype_bounded(&format!("{}{dt}", vocab::XSD), &|_| true)
            .unwrap();
        for s in &samples {
            let value = DVal::Str(s.clone());
            assert_eq!(
                ranges
                    .contains_checked(rid, &value, &unchecked_test_controls())
                    .unwrap(),
                ranges.contains(rid, &value),
                "{dt} {s:?}",
            );
        }
    }
}

#[cfg(test)]
#[test]
fn checked_tag_lookup_finds_longest_whole_prefix() {
    let mut tags = Tags::uniform(Disc::empty());
    // A thousand disjoint basic ranges, a parent override, and a deeper exception.
    tags.over = (0..1024)
        .map(|n| (format!("en-x-{n:04x}"), len_from(5)))
        .collect();
    tags.over.extend([
        ("en".to_owned(), len_from(1)),
        ("en-x-03ff-a".to_owned(), len_from(9)),
        ("x-a".to_owned(), len_from(3)),
    ]);
    tags.over.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    for (tag, want) in [
        ("fr", None),
        ("eng", None),
        ("en-us", Some(1)),
        ("en-x-03ff", Some(5)),
        ("en-x-03ff-aa", Some(5)),
        ("en-x-03ff-a-b", Some(9)),
        (&format!("x-a{}", "-a".repeat(8192)), Some(3)),
    ] {
        let mut work = 0;
        let len = tags
            .eff_checked(tag, &mut |n| {
                work += n;
                Ok::<_, ()>(())
            })
            .unwrap();
        assert_eq!(len, &want.map_or_else(Disc::empty, len_from));
        assert!(work < 256, "{tag}: {work} comparisons");
    }
    let prefix = format!("x{}", "-a".repeat(4096));
    tags.over = vec![(prefix.clone(), len_from(1))];
    let tag = format!("{prefix}-b");
    let mut work = 0;
    assert!(
        tags.eff_checked(&tag, &mut |n| {
            work += n;
            if work > RANGE_POLL_STEP {
                Err(())
            } else {
                Ok(())
            }
        })
        .is_err()
    );
}

#[cfg(test)]
#[test]
fn cold_membership_stops_inside_point_comparison_and_complement_copy() {
    use std::cell::Cell;

    let prefix = "a".repeat(8 * RANGE_POLL_STEP);
    let literals = [
        Literal::simple(format!("{prefix}b")),
        Literal::simple(format!("{prefix}c")),
    ];
    let points = DataRange::OneOf(literals.clone().into());
    let mut ranges = Ranges::membership();
    let initial = ranges.bytes();
    assert_eq!(initial, Ranges::membership_bytes());
    let decoded = Cell::new(0);
    let chunks = Cell::new(0);
    let read = |literal: &Literal| {
        decoded.set(decoded.get() + 1);
        Ok(value::of_literal(literal)?)
    };
    let work = |units| {
        if decoded.get() == 2 && units == RANGE_POLL_STEP {
            chunks.set(chunks.get() + 1);
            if chunks.get() == 2 {
                return Err(Fail::Stopped);
            }
        }
        Ok(())
    };
    let build = RangeBuild::membership(&|| false, &|_| true, &|_| (), &read, &work);
    assert_eq!(
        ranges.of_membership(&points, &mut MembershipDefs::default(), &build),
        Err(Fail::Stopped)
    );
    assert_eq!(chunks.get(), 2);
    assert_eq!(ranges.bytes(), initial);

    let uncancelled = RangeBuild::membership(&|| false, &|_| true, &|_| (), &read, &|_| Ok(()));
    let id = ranges
        .of_membership(&points, &mut MembershipDefs::default(), &uncancelled)
        .unwrap();
    let point_bytes = ranges.bytes();
    decoded.set(2);
    chunks.set(0);
    assert_eq!(ranges.not_membership(id, &build), Err(Fail::Stopped));
    assert_eq!(chunks.get(), 2);
    assert_eq!(ranges.bytes(), point_bytes);
    let excluded = ranges.not_membership(id, &uncancelled).unwrap();
    for literal in literals {
        let value = value::of_literal(&literal).unwrap();
        assert!(ranges.contains(id, &value));
        assert!(!ranges.contains(excluded, &value));
    }
}

#[cfg(test)]
#[test]
fn cold_membership_algebra_agrees_with_shared_normal_forms() {
    let dtype = |local: &str| format!("{}{local}", vocab::XSD);
    let literals = [
        Literal::lang("same text", "en-x-private").unwrap(),
        Literal::lang("same text", "en-x-other").unwrap(),
        Literal::typed("0A", &dtype("hexBinary")),
        Literal::typed("0a", &dtype("hexBinary")),
        Literal::typed("Cg==", &dtype("base64Binary")),
        Literal::typed("+1", &dtype("integer")),
        Literal::typed("1.00", &dtype("decimal")),
        Literal::typed("-0", &dtype("double")),
        Literal::typed("+0", &dtype("double")),
        Literal::typed("NaN", &dtype("double")),
        Literal::typed("2001-02-03T04:05:06", &dtype("dateTime")),
        Literal::typed("2001-02-03T04:05:06Z", &dtype("dateTime")),
        Literal::simple("extra"),
    ];
    let left = DataRange::OneOf(literals[..9].iter().cloned().collect());
    let right = DataRange::OneOf(literals[4..12].iter().cloned().collect());
    let except = DataRange::ComplementOf(Box::new(right));
    let lang = DataRange::DatatypeRestriction(
        Datatype::new(vocab::RDF_PLAIN_LITERAL),
        [crate::model::FacetRestriction {
            facet: crate::model::Iri::new(vocab::RDF_LANG_RANGE).unwrap(),
            value: Literal::simple("EN-x"),
        }]
        .into(),
    );
    let checked = RangeBuild::membership(
        &|| false,
        &|_| true,
        &|_| (),
        &|l| Ok(value::of_literal(l)?),
        &|_| Ok(()),
    );
    let mut shared = Ranges::new();
    let mut membership = Ranges::membership();
    let mut defs = MembershipDefs::default();
    for range in [
        left.clone(),
        except.clone(),
        DataRange::IntersectionOf([left.clone(), except.clone()].into()),
        DataRange::UnionOf([left, except.clone(), lang.clone()].into()),
        DataRange::ComplementOf(Box::new(except)),
        lang,
    ] {
        let shared_id = shared.of(&range).unwrap();
        let member_id = membership
            .of_membership(&range, &mut defs, &checked)
            .unwrap();
        for literal in &literals {
            let value = value::of_literal(literal).unwrap();
            assert_eq!(
                membership
                    .contains_checked(member_id, &value, &unchecked_test_controls())
                    .unwrap(),
                shared.contains(shared_id, &value),
                "{range:?}, {literal:?}",
            );
        }
    }
}

#[cfg(test)]
fn unchecked_test_controls() -> RangeCheck<'static, ()> {
    RangeCheck {
        work: &|_| Ok(()),
        admit: &|_| Ok(()),
        release: &|_| (),
    }
}

#[cfg(test)]
#[test]
fn cold_exact_algebra_stops_in_the_second_denominator_scan() {
    use std::cell::Cell;

    let denominator = BigInt::from(1) << 12_000usize;
    let points = [1, 3].map(|n| {
        value::of_literal(&Literal::typed(
            format!("{n}/{denominator}"),
            vocab::OWL_RATIONAL,
        ))
        .unwrap()
    });
    let DVal::Real(q) = &points[0] else {
        unreachable!();
    };
    let scan_credit = 8 * q.bytes();
    let (decimal, _) = datatype_nf(&format!("{}decimal", vocab::XSD)).unwrap();
    let mut explicit = Nf::empty();
    explicit.inc = Vec::from(points);

    let scans = Cell::new(0);
    let steps = Cell::new(0);
    let scanning = Cell::new(false);
    let admitted = Cell::new(0);
    let bytes_before_second_scan = Cell::new(0);
    let admit = |bytes| {
        if bytes == scan_credit {
            scans.set(scans.get() + 1);
            scanning.set(true);
            if scans.get() == 2 {
                bytes_before_second_scan.set(admitted.get());
            }
        }
        admitted.set(admitted.get() + bytes);
        true
    };
    let release = |bytes| {
        if bytes == scan_credit {
            scanning.set(false);
        }
        admitted.set(admitted.get() - bytes);
    };
    let work = |_| {
        if scanning.get() && scans.get() == 2 {
            steps.set(steps.get() + 1);
            if steps.get() == 32 {
                return Err(Fail::Stopped);
            }
        }
        Ok(())
    };
    let read = |_: &Literal| unreachable!();
    let build = RangeBuild::membership(&|| false, &admit, &release, &read, &work);
    assert!(matches!(
        decimal.combine_membership(&explicit, Op::Meet, &build),
        Err(Fail::Stopped)
    ));
    assert_eq!(scans.get(), 2);
    assert_eq!(steps.get(), 32);
    assert!(!scanning.get());
    assert_eq!(admitted.get(), bytes_before_second_scan.get());

    let retry = RangeBuild::membership(&|| false, &|_| true, &|_| (), &read, &|_| Ok(()));
    let result = decimal
        .combine_membership(&explicit, Op::Meet, &retry)
        .unwrap();
    assert!(explicit.inc.iter().all(|v| result.contains(v)));
}

#[cfg(test)]
#[test]
fn checked_integer_membership_borrows_large_interval_endpoints() {
    let mut nf = Nf::empty();
    let integer = BigInt::from(1) << 12_000usize;
    nf.int = Disc::range(End::At(&integer - 1), End::At(&integer + 1));
    let value = DVal::Real(Rat::int(integer));
    let work = std::cell::Cell::new(0);
    let check = RangeCheck {
        work: &|n| {
            work.set(work.get() + n);
            Ok::<_, ()>(())
        },
        admit: &|_| panic!("comparing borrowed integers needs no scratch"),
        release: &|_| unreachable!(),
    };
    let (member, allocated) =
        super::super::a1_probe_alloc::measure(|| nf.contains_checked(&value, &check));
    assert_eq!(member, Ok(true));
    assert!(work.get() >= 1500);
    assert_eq!(allocated.alloc_events, 0);
    assert_eq!(allocated.realloc_events, 0);
}

#[cfg(test)]
#[test]
fn definition_digest_collision_checks_full_name_and_retries() {
    use std::cell::Cell;

    let prefix = "a".repeat(4 * RANGE_POLL_STEP);
    let suffix = "z".repeat(RANGE_POLL_STEP);
    let wanted = format!("urn:membership:{prefix}w{suffix}");
    let other = format!("urn:membership:{prefix}o{suffix}");
    let shorter = "urn:membership:short";
    let absent = format!("urn:membership:{prefix}m{suffix}");
    let mut digest_work = 0;
    let digest = definition_digest(&wanted, &mut |n| {
        digest_work += n;
        Ok::<_, Fail>(())
    })
    .unwrap();
    let boolean = DataRange::Datatype(Datatype::new(vocab::XSD_BOOLEAN));
    let bad = DataRange::Datatype(Datatype::new("urn:membership:unknown"));
    let entry = |name: &str, range: DataRange| MembershipDefinition {
        digest,
        collision_slot: usize::MAX,
        name: Datatype::new(name),
        range: Arc::new(range),
        state: DefinitionState::Pending,
    };
    // Force a digest collision even for the shorter spelling. Equal-length
    // candidates then exercise the checked partition and the exact hit.
    let mut defs = MembershipDefs::from_sorted(
        vec![
            entry(shorter, boolean.clone()),
            entry(&other, bad),
            entry(&wanted, boolean),
        ],
        |_| Ok::<_, Fail>(()),
        |_| Ok(()),
    )
    .unwrap();
    let spent = Cell::new(0);
    let work = |n| {
        spent.set(spent.get() + n);
        if spent.get() >= digest_work + 2 * RANGE_POLL_STEP {
            Err(Fail::Stopped)
        } else {
            Ok(())
        }
    };
    let read = |_: &Literal| unreachable!();
    let stop = RangeBuild::membership(&|| false, &|_| true, &|_| (), &read, &work);
    let retry = RangeBuild::membership(&|| false, &|_| true, &|_| (), &read, &|_| Ok(()));
    let mut ranges = Ranges::membership();
    let wanted = DataRange::Datatype(Datatype::new(wanted));
    assert_eq!(
        ranges.of_membership(&wanted, &mut defs, &stop),
        Err(Fail::Stopped)
    );
    assert!(
        defs.entries
            .iter()
            .all(|entry| matches!(entry.state, DefinitionState::Pending))
    );

    assert!(matches!(
        ranges.of_membership_definition(&mut defs, 1, 0, &retry),
        Err(Fail::Unsupported(_))
    ));
    let id = ranges.of_membership(&wanted, &mut defs, &retry).unwrap();
    assert!(ranges.contains(id, &DVal::Bool(true)));
    assert!(matches!(
        defs.entries[1].state,
        DefinitionState::Unsupported
    ));
    assert!(matches!(defs.entries[0].state, DefinitionState::Pending));
    assert!(matches!(defs.entries[2].state, DefinitionState::Ready(ready) if ready == id));

    let absent_digest = definition_digest(&absent, &mut |_| Ok::<_, Fail>(())).unwrap();
    for entry in &mut defs.entries {
        entry.digest = absent_digest;
    }
    assert_eq!(defs.lookup(&absent, &retry).unwrap(), None);
}

#[cfg(test)]
#[test]
fn collision_partitions_retry_at_every_lookup_checkpoint() {
    use std::cell::Cell;

    // Three independent byte positions distinguish these spellings.
    let mut names: Vec<_> = (0..12)
        .map(|i| {
            let mut name = vec![b'a'; 3 * RANGE_POLL_STEP];
            name[..15].copy_from_slice(b"urn:membership:");
            name[65] += i & 1;
            name[1017] += (i >> 1) & 1;
            name[2049] += i >> 2;
            String::from_utf8(name).unwrap()
        })
        .collect();
    // The first probe differs at a byte shared by every candidate.
    let mut absent = names[0].as_bytes().to_vec();
    absent[43] = b'z';
    names.push(String::from_utf8(absent).unwrap());
    let boolean = Arc::new(DataRange::Datatype(Datatype::new(vocab::XSD_BOOLEAN)));
    let source = Defs::new(
        names[..10]
            .iter()
            .map(|s| (Datatype::new(s.clone()), Arc::clone(&boolean)))
            .collect(),
    );
    let make =
        || MembershipDefs::from_defs(source.clone(), |_| Ok::<_, Fail>(()), |_| Ok(())).unwrap();
    let check = |defs: &mut MembershipDefs, build: &RangeBuild<'_>, i: usize| -> Result<(), Fail> {
        let found = defs.lookup(&names[i], build)?;
        assert_eq!(
            found.map(|j| defs.entries[j].name.as_str()),
            (i < 10).then_some(names[i].as_str())
        );
        Ok(())
    };
    let read = |_: &Literal| unreachable!();
    let calls = Cell::new(0);
    let cutoff = Cell::new(usize::MAX);
    let work = |_| {
        calls.set(calls.get() + 1);
        if calls.get() == cutoff.get() {
            Err(Fail::Stopped)
        } else {
            Ok(())
        }
    };
    let build = RangeBuild::membership(&|| false, &|_| true, &|_| (), &read, &work);
    let mut defs = make();
    for i in (0..names.len()).rev() {
        check(&mut defs, &build, i).unwrap();
    }
    let total = calls.get();
    for stop in 1..=total {
        let mut defs = make();
        calls.set(0);
        cutoff.set(stop);
        assert_eq!(
            (0..names.len())
                .rev()
                .try_for_each(|i| check(&mut defs, &build, i)),
            Err(Fail::Stopped)
        );
        for i in 0..names.len() {
            check(&mut defs, &build, i).unwrap();
        }
    }
}

#[cfg(test)]
#[test]
fn secondary_definition_index_retries_at_each_checkpoint_and_checks_hash_ties() {
    use std::cell::Cell;

    let names: Vec<_> = (0..13)
        .map(|i| {
            format!(
                "urn:membership:{}{i:02}{}",
                "a".repeat(2400),
                "z".repeat(64)
            )
        })
        .collect();
    let boolean = Arc::new(DataRange::Datatype(Datatype::new(vocab::XSD_BOOLEAN)));
    let source = Defs::new(
        names[..12]
            .iter()
            .map(|s| (Datatype::new(s.clone()), Arc::clone(&boolean)))
            .collect(),
    );
    let read = |_: &Literal| unreachable!();
    let retry = RangeBuild::membership(
        &|| false,
        &|_| panic!("lookup allocates no index storage"),
        &|_| unreachable!(),
        &read,
        &|_| Ok(()),
    );
    let make = || {
        let mut defs =
            MembershipDefs::from_defs(source.clone(), |_| Ok::<_, Fail>(()), |_| Ok(())).unwrap();
        for name in &names[..4] {
            assert!(defs.lookup(name, &retry).unwrap().is_some());
        }
        assert!(defs.splits.iter().any(Option::is_some));
        defs
    };
    let check = |defs: &mut MembershipDefs, i: usize, build: &RangeBuild<'_>| {
        let found = defs.lookup(&names[i], build)?;
        assert_eq!(
            found.map(|j| defs.entries[j].name.as_str()),
            (i < 12).then_some(names[i].as_str())
        );
        Ok::<_, Fail>(())
    };
    let finish = |defs: &mut MembershipDefs, build: &RangeBuild<'_>| {
        defs.groups[0].advance(
            usize::MAX,
            &mut defs.links[0],
            &mut defs.heads,
            &defs.entries,
            build,
        )?;
        check(defs, 9, build)
    };
    let calls = Cell::new(0);
    let stop = Cell::new(usize::MAX);
    let work = |_| {
        calls.set(calls.get() + 1);
        if calls.get() == stop.get() {
            Err(Fail::Stopped)
        } else {
            Ok(())
        }
    };
    let build = RangeBuild::membership(
        &|| false,
        &|_| unreachable!(),
        &|_| unreachable!(),
        &read,
        &work,
    );
    finish(&mut make(), &build).unwrap();
    let steps = calls.get();
    for cutoff in 1..=steps {
        let mut defs = make();
        calls.set(0);
        stop.set(cutoff);
        assert_eq!(finish(&mut defs, &build), Err(Fail::Stopped));
        // Resume any partially written digests or interrupted permutation
        // before searching for a different spelling.
        check(&mut defs, 2, &retry).unwrap();
        finish(&mut defs, &retry).unwrap();
        for i in (0..names.len()).rev() {
            check(&mut defs, i, &retry).unwrap();
        }
    }

    // Force all full digests to equal the probe's actual digest. Every hit and
    // the absent probe must survive sorting and searching by spelling.
    for (i, name) in names.iter().enumerate() {
        let mut defs = make();
        let mut hash = FxHasher::default();
        hash_text_checked(name, &mut hash, &mut |_| Ok::<_, Fail>(())).unwrap();
        defs.groups[0]
            .advance(
                usize::MAX,
                &mut defs.links[0],
                &mut defs.heads,
                &defs.entries,
                &retry,
            )
            .unwrap();
        defs.heads.fill(hash.finish());
        check(&mut defs, i, &retry).unwrap();
    }
}

#[cfg(test)]
#[test]
fn sparse_byte_partitions_charge_only_the_pages_they_visit() {
    use std::cell::Cell;
    let boolean = Arc::new(DataRange::Datatype(Datatype::new(vocab::XSD_BOOLEAN)));
    let name = |i: usize, label: u8| {
        let mut bytes = vec![b'A'; 96];
        bytes[..15].copy_from_slice(b"urn:membership:");
        bytes[32] = label;
        bytes[36..40].copy_from_slice(format!("{i:04}").as_bytes());
        String::from_utf8(bytes).unwrap()
    };
    let read = |_: &Literal| unreachable!();
    for count in [9, 32, 1000] {
        for (labels, pages) in [(b"A".as_slice(), 1), (b"AC", 1), (b"Az", 2)] {
            let defs = Defs::new(
                (0..count)
                    .map(|i| {
                        let spelling = name(i, labels[i % labels.len()]);
                        (Datatype::new(spelling), Arc::clone(&boolean))
                    })
                    .collect(),
            );
            let mut defs =
                MembershipDefs::from_defs(defs, |_| Ok::<_, Fail>(()), |_| Ok(())).unwrap();
            let spent = Cell::new(0);
            let work = |n| {
                spent.set(spent.get() + n);
                Ok(())
            };
            let build = RangeBuild::membership(
                &|| false,
                &|_| unreachable!(),
                &|_| unreachable!(),
                &read,
                &work,
            );
            // The absent label first differs at byte 32. In the two-label
            // case a single edge comparison rejects it after publication.
            assert_eq!(defs.lookup(&name(0, b'Q'), &build).unwrap(), None);
            let publish = if labels.len() == 1 {
                1
            } else {
                16 + 16 * pages + 1
            };
            assert_eq!(spent.get(), 64 + 1 + 40 + 32 + count + 33 * pages + publish);
            assert_eq!(defs.groups[0].miss_work, 0);
        }
    }
}

#[cfg(test)]
#[test]
fn repeated_misses_index_only_the_probed_collision_group() {
    use std::cell::Cell;

    let name = |group: u8, i: usize| {
        let mut bytes = vec![b'A'; 256];
        bytes[..15].copy_from_slice(b"urn:membership:");
        bytes[15] = group;
        if i < 128 {
            bytes[64 + i] = b'C';
        } else {
            bytes[40] = b'X';
        }
        String::from_utf8(bytes).unwrap()
    };
    let boolean = Arc::new(DataRange::Datatype(Datatype::new(vocab::XSD_BOOLEAN)));
    let source = Defs::new(
        (b'A'..=b'B')
            .flat_map(|g| (0..128).map(move |i| name(g, i)))
            .map(|s| (Datatype::new(s), Arc::clone(&boolean)))
            .collect(),
    );
    let mut defs = MembershipDefs::from_defs(source, |_| Ok::<_, Fail>(()), |_| Ok(())).unwrap();
    let units = Cell::new(0usize);
    let read = |_: &Literal| unreachable!();
    let work = |n| {
        units.set(units.get() + n);
        Ok(())
    };
    let build = RangeBuild::membership(
        &|| false,
        &|_| unreachable!(),
        &|_| unreachable!(),
        &read,
        &work,
    );
    let absent = name(b'B', 128);
    assert_eq!(defs.lookup(&absent, &build).unwrap(), None);
    units.set(0);
    assert_eq!(defs.lookup(&absent, &build).unwrap(), None);
    assert!(units.get() <= 65);
    let mut other = absent.as_bytes().to_vec();
    other[40] = b'A';
    other[42] = b'X';
    let other = String::from_utf8(other).unwrap();
    for probe in [&other, &absent].into_iter().cycle().take(64) {
        assert_eq!(defs.lookup(probe, &build).unwrap(), None);
    }
    // The budget pays for page setup and publication too. Only the 48
    // spelling bytes and 128 visits per replacement count toward hashing.
    assert_eq!(
        defs.groups.iter().map(|g| g.miss_work).sum::<usize>(),
        64 * (48 + 128)
    );
    assert!(defs.groups.iter().all(|g| g.hashed == 0 && g.offset == 0));
    let mut fresh_miss = name(b'B', 128).into_bytes();
    fresh_miss[40] = b'A';
    fresh_miss[46] = b'X';
    let fresh_miss = String::from_utf8(fresh_miss).unwrap();
    units.set(0);
    assert_eq!(defs.lookup(&fresh_miss, &build).unwrap(), None);
    assert!(units.get() <= 64 + 1 + fresh_miss.len() + 8);
    // A replacement visits all 128 entries. Even those visits alone
    // cover the group in at most one spelling length of replacements.
    for probe in [&other, &absent].into_iter().cycle().take(absent.len() + 1) {
        assert_eq!(defs.lookup(probe, &build).unwrap(), None);
        if defs.groups.iter().any(|g| g.hashed == 128) {
            break;
        }
    }
    // Both alternating misses now bypass sorting. A fresh one forces it.
    assert_eq!(defs.groups.iter().filter(|g| g.hashed == 128).count(), 1);
    assert_eq!(defs.lookup(&fresh_miss, &build).unwrap(), None);
    assert_eq!(defs.groups.iter().filter(|g| g.sorted).count(), 1);
    assert!(defs.groups.iter().any(|g| g.hashed == 0 && g.offset == 0));
    // The second proof is checked only if the first passes.
    let mut cheapest = [&absent, &other].map(|probe| {
        units.set(0);
        assert_eq!(defs.lookup(probe, &build).unwrap(), None);
        units.get()
    });
    cheapest.sort_unstable();
    assert_eq!(cheapest, [65, 66]);
    units.set(0);
    assert_eq!(defs.lookup(&fresh_miss, &build).unwrap(), None);
    assert!(units.get() <= 64 + 2 + fresh_miss.len() + 8 + 1);
    for i in (0..128).rev() {
        for g in b'A'..=b'B' {
            let wanted = name(g, i);
            let slot = defs.lookup(&wanted, &build).unwrap().unwrap();
            assert_eq!(defs.entries[slot].name.as_str(), wanted);
        }
    }
}

#[cfg(test)]
#[test]
fn root_filters_survive_a_stop_before_the_first_digest() {
    use std::cell::Cell;

    let name = |i: usize, offset: usize| {
        let mut bytes = vec![b'A'; 72];
        bytes[..15].copy_from_slice(b"urn:membership:");
        bytes[38..40].copy_from_slice(format!("{i:02}").as_bytes());
        if offset != 0 {
            bytes[offset] = b'C';
        }
        String::from_utf8(bytes).unwrap()
    };
    let boolean = Arc::new(DataRange::Datatype(Datatype::new(vocab::XSD_BOOLEAN)));
    let read = |_: &Literal| unreachable!();
    for count in [2, 8, 9, 11] {
        let source = Defs::new(
            (0..count)
                .map(|i| (Datatype::new(name(i, 0)), Arc::clone(&boolean)))
                .collect(),
        );
        for offsets in [[32, 33], [33, 32]] {
            let mut defs =
                MembershipDefs::from_defs(source.clone(), |_| Ok::<_, Fail>(()), |_| Ok(()))
                    .unwrap();
            let units = Cell::new(0usize);
            let stop = Cell::new(usize::MAX);
            let tick = |n| {
                units.set(units.get() + n);
                if units.get() > stop.get() {
                    Err(Fail::Stopped)
                } else {
                    Ok(())
                }
            };
            let build = RangeBuild::membership(
                &|| false,
                &|_| unreachable!(),
                &|_| unreachable!(),
                &read,
                &tick,
            );
            // Discovery and visits determine the crossover on both sides of
            // the small-leaf boundary. The full bucket cost is still due.
            let replacements = (count * 72usize).div_ceil(40 + count);
            let scan = 64
                + 1
                + 40
                + if count <= 8 {
                    24 + 2 * count + 2
                } else {
                    count + 66
                };
            for i in 0..=replacements {
                units.set(0);
                let cost = scan + usize::from(i == replacements);
                if i == replacements {
                    stop.set(cost);
                }
                let found = defs.lookup(&name(i, offsets[i % 2]), &build);
                if i == replacements {
                    assert_eq!(found, Err(Fail::Stopped));
                    assert_eq!(units.get(), cost + 1);
                } else {
                    assert_eq!(found, Ok(None));
                    assert_eq!(units.get(), cost);
                }
                assert_eq!(defs.groups[0].miss_work, i * (40 + count));
                assert_eq!((defs.groups[0].hashed, defs.groups[0].offset), (0, 0));
            }
            stop.set(usize::MAX);
            for j in 0..2 {
                units.set(0);
                let offset = offsets[(replacements + j) % 2];
                assert_eq!(defs.lookup(&name(99, offset), &build), Ok(None));
                assert_eq!(units.get(), 65 + j);
            }
            for i in (0..count).rev() {
                let spelling = name(i, 0);
                let id = defs.lookup(&spelling, &build).unwrap().unwrap();
                assert_eq!(defs.entries[id].name.as_str(), spelling);
            }
            assert!(defs.groups[0].sorted);
        }
    }
}

#[cfg(test)]
#[test]
fn promoted_lookup_reuses_only_the_memoized_spelling_scan() {
    use std::cell::Cell;

    let name = |i| {
        format!(
            "urn:membership:{}{i}{}",
            "a".repeat(RANGE_POLL_STEP),
            "z".repeat(64)
        )
    };
    let boolean = Arc::new(DataRange::Datatype(Datatype::new(vocab::XSD_BOOLEAN)));
    let source = Defs::new(
        (0..4)
            .map(|i| (Datatype::new(name(i)), Arc::clone(&boolean)))
            .collect(),
    );
    let mut defs = MembershipDefs::from_defs(source, |_| Ok::<_, Fail>(()), |_| Ok(())).unwrap();
    let units = Cell::new(0usize);
    let read = |_: &Literal| unreachable!();
    let tick = |n| {
        units.set(units.get() + n);
        Ok(())
    };
    let build = || {
        RangeBuild::membership(
            &|| false,
            &|_| unreachable!(),
            &|_| unreachable!(),
            &read,
            &tick,
        )
    };
    defs.groups[0]
        .advance(
            usize::MAX,
            &mut defs.links[0],
            &mut defs.heads,
            &defs.entries,
            &build(),
        )
        .unwrap();
    assert_eq!(defs.lookup(&name(9), &build()), Ok(None));
    for i in 0..=4 {
        let operand = DataRange::Datatype(Datatype::new(name(i)));
        units.set(0);
        let key = memo_key_checked(&operand, &mut |n| tick(n)).unwrap();
        let DataRange::Datatype(dt) = &operand else {
            unreachable!()
        };
        let spelling = dt.as_str();
        assert_eq!(units.get(), 1 + spelling.len());
        let checked = build().with_memo_key(key);
        units.set(0);
        let found = defs.lookup(spelling, &checked).unwrap();
        assert_eq!(
            found.map(|id| defs.entries[id].name.as_str()),
            (i < 4).then_some(spelling)
        );
        let direct = units.get();
        // A nested operand, even with identical text in a new allocation,
        // has no prepaid digest. A different member must use its own hash.
        units.set(0);
        assert_eq!(defs.lookup(&name(i), &checked), Ok(found));
        assert_eq!(units.get(), direct + spelling.len());
        let other = name((i + 1) % 4);
        let id = defs.lookup(&other, &checked).unwrap().unwrap();
        assert_eq!(defs.entries[id].name.as_str(), other);
    }
}

#[cfg(test)]
#[test]
fn failed_refreshes_reserve_consecutive_checks() {
    let mut group = CollisionGroup::default();
    let threshold = 16 * (512 + 31 + 1);
    let mut attempts = Vec::new();
    for probe in 1..=501 {
        if let Some((remaining, cost)) = group.refresh_remainder(31, 512) {
            assert_eq!(cost, threshold);
            assert_eq!(remaining, group.miss_work - threshold);
            attempts.push(probe);
            group.failed_refresh(cost);
            group.miss_work = remaining;
        }
        group.miss_work += 512;
    }
    assert_eq!(
        &attempts[..13],
        &[18, 52, 53, 69, 86, 112, 133, 154, 188, 222, 223, 224, 225]
    );
    assert_eq!(&attempts[13..15], &[239, 265]);
    assert_eq!(&attempts[21..], &[494, 495, 496, 497, 498, 499, 500, 501]);
    assert_eq!(group.miss_work, 501 * 512 - attempts.len() * threshold);

    // Saturating the round length must never wrap the step or spend
    // unearned credit, even when the next peak is unrepresentable.
    group.recovery_level = 15;
    group.recovery_step = u16::MAX;
    group.failed_refresh(threshold);
    assert_eq!((group.recovery_level, group.recovery_step), (15, 0));
    group.recovery_level = 0;
    group.failed_refresh(usize::MAX);
    assert_eq!(group.recovery_level, 0);
    assert_eq!(group.refresh_remainder(31, usize::MAX), None);
}

#[cfg(test)]
#[test]
fn promoted_misses_refresh_only_complete_group_proofs() {
    use std::cell::Cell;

    let name = |i: usize, offset: usize| {
        let mut bytes = vec![b'A'; 96];
        bytes[..15].copy_from_slice(b"urn:membership:");
        bytes[48] = b'A' + i as u8;
        if offset != 0 {
            bytes[offset] = b'Z';
        }
        String::from_utf8(bytes).unwrap()
    };
    let boolean = Arc::new(DataRange::Datatype(Datatype::new(vocab::XSD_BOOLEAN)));
    let source = Defs::new(
        (0..9)
            .map(|i| (Datatype::new(name(i, 0)), Arc::clone(&boolean)))
            .collect(),
    );
    let read = |_: &Literal| unreachable!();
    let units = Cell::new(0usize);
    let cutoff = Cell::new(usize::MAX);
    let tick = |n| {
        units.set(units.get() + n);
        if units.get() > cutoff.get() {
            Err(Fail::Stopped)
        } else {
            Ok(())
        }
    };
    let build = RangeBuild::membership(
        &|| false,
        &|_| unreachable!(),
        &|_| unreachable!(),
        &read,
        &tick,
    );
    let make = || {
        let mut defs =
            MembershipDefs::from_defs(source.clone(), |_| Ok::<_, Fail>(()), |_| Ok(())).unwrap();
        for j in 0..=96 {
            assert_eq!(defs.lookup(&name(0, 32 + j % 2), &build), Ok(None));
            if defs.groups[0].hashed > 0 {
                break;
            }
        }
        assert_eq!(defs.groups[0].hashed, 9);
        defs
    };
    // A proof scan costs at most 96 + 9 + 1 units. Eighteen spelling
    // hashes cover this cost before the next probe.
    let rounds = (16 * 106usize).div_ceil(96);
    let shifted = name(0, 34);
    for keep in [32, 33] {
        let mut defs = make();
        assert_eq!(defs.lookup(&name(0, keep), &build), Ok(None));
        for _ in 0..=rounds {
            assert_eq!(defs.lookup(&shifted, &build), Ok(None));
        }
        for offset in [keep, 34] {
            units.set(0);
            assert_eq!(defs.lookup(&name(1, offset), &build), Ok(None));
            assert!(units.get() <= 66);
        }
        // A mismatch at the variable byte must never become a filter.
        for _ in 0..=rounds {
            assert_eq!(defs.lookup(&name(0, 48), &build), Ok(None));
        }
        for i in 0..9 {
            let member = name(i, 0);
            let id = defs.lookup(&member, &build).unwrap().unwrap();
            assert_eq!(defs.entries[id].name.as_str(), member);
        }
    }

    // On a wide spelling the first word containing a difference and
    // a full check of all nine entries fit inside 1/16 of a single hash.
    let wide = |i, offset| name(i, offset) + &"A".repeat(1024);
    let source = Defs::new(
        (0..9)
            .map(|i| (Datatype::new(wide(i, 0)), Arc::clone(&boolean)))
            .collect(),
    );
    let mut defs = MembershipDefs::from_defs(source, |_| Ok::<_, Fail>(()), |_| Ok(())).unwrap();
    for j in 0..=1120 {
        assert_eq!(defs.lookup(&wide(0, 32 + j % 2), &build), Ok(None));
        if defs.groups[0].hashed > 0 {
            break;
        }
    }
    assert_eq!(defs.groups[0].hashed, 9);
    assert_eq!(defs.lookup(&wide(0, 34), &build), Ok(None));
    units.set(0);
    assert_eq!(defs.lookup(&wide(0, 35), &build), Ok(None));
    assert_eq!(units.get(), 64 + 2 + 40 + 9 + 1 + 1);
    // Each prefix success replaces the spare. Fill its history, then
    // stop on the first overwrite and retry without losing a proof.
    for offset in 36..44 {
        assert_eq!(defs.lookup(&wide(0, offset), &build), Ok(None));
    }
    let displaced = defs.links[1][0];
    assert!(matches!(displaced, 32 | 33));
    let credit = defs.groups[0].miss_work;
    units.set(0);
    cutoff.set(64 + 2 + 2 * 9 + 48 + 9 + 1);
    assert_eq!(defs.lookup(&wide(0, 44), &build), Err(Fail::Stopped));
    assert_eq!(units.get(), cutoff.get() + 1);
    cutoff.set(usize::MAX);
    assert_eq!(defs.groups[0].miss_work, credit);
    assert_eq!(defs.groups[0].history_next, 0);
    for (offset, cost) in [(displaced, 68), (42, 84)] {
        units.set(0);
        assert_eq!(defs.lookup(&wide(0, offset), &build), Ok(None));
        assert_eq!(units.get(), cost);
    }
    assert_eq!(defs.lookup(&wide(0, 44), &build), Ok(None));
    assert_eq!(defs.groups[0].history_next, 1);
    assert_eq!(defs.groups[0].miss_work, credit);
    units.set(0);
    assert_eq!(defs.lookup(&wide(0, 43), &build), Ok(None));
    assert_eq!(units.get(), 68);
    for i in 0..9 {
        let spelling = wide(i, 0);
        let id = defs.lookup(&spelling, &build).unwrap().unwrap();
        assert_eq!(defs.entries[id].name.as_str(), spelling);
    }

    // Hits at any point, including when the full scan is due, must
    // preserve the credit. Try both a burst and an alternating stream.
    for position in (0..=rounds).map(Some).chain([None]) {
        let mut defs = make();
        for i in 0..=rounds {
            if position.is_none_or(|at| at == i) {
                for j in (0..9).rev() {
                    let member = name(j, 0);
                    let id = defs.lookup(&member, &build).unwrap().unwrap();
                    assert_eq!(defs.entries[id].name.as_str(), member);
                    assert_eq!(defs.groups[0].miss_work, i * 96);
                }
            }
            assert_eq!(defs.lookup(&shifted, &build), Ok(None));
        }
        assert_eq!(defs.groups[0].miss_work, rounds * 96 - 16 * 106);
        units.set(0);
        assert_eq!(defs.lookup(&name(1, 34), &build), Ok(None));
        assert!(units.get() <= 66);
    }

    let prepare = || {
        let mut defs = make();
        for _ in 0..rounds {
            assert_eq!(defs.lookup(&shifted, &build), Ok(None));
        }
        units.set(0);
        defs
    };
    // Two failed checks leave the second half of a pair due. A stop
    // during archival and an intervening member must preserve it.
    let pair = || {
        let mut defs = prepare();
        let variable = name(0, 48);
        // Starting with 18 failed hashes, the first and second attempts
        // need a total of three thresholds, or 53 hashes, before the last probe.
        let hashes = (3 * 16 * 106usize).div_ceil(96);
        for _ in rounds..=hashes {
            assert_eq!(defs.lookup(&variable, &build), Ok(None));
        }
        units.set(0);
        defs
    };
    let mut defs = pair();
    let state = |g: &CollisionGroup| (g.recovery_level, g.recovery_step, g.miss_work);
    assert_eq!(state(&defs.groups[0]), (1, 1, 1792));
    assert!(defs.lookup(&name(8, 0), &build).unwrap().is_some());
    assert_eq!(state(&defs.groups[0]), (1, 1, 1792));
    units.set(0);
    assert_eq!(defs.lookup(&shifted, &build), Ok(None));
    let recovery_cost = units.get();
    assert_eq!(state(&defs.groups[0]), (0, 0, 96));

    let mut defs = pair();
    cutoff.set(recovery_cost - 1);
    assert_eq!(defs.lookup(&shifted, &build), Err(Fail::Stopped));
    cutoff.set(usize::MAX);
    assert_eq!(state(&defs.groups[0]), (1, 1, 1792));
    assert_eq!(defs.groups[0].history_len, 0);
    assert!(defs.lookup(&name(8, 0), &build).unwrap().is_some());
    assert_eq!(defs.lookup(&shifted, &build), Ok(None));
    assert_eq!(state(&defs.groups[0]), (0, 0, 96));
    assert_eq!(defs.groups[0].history_len, 1);

    let mut defs = prepare();
    assert_eq!(defs.lookup(&shifted, &build), Ok(None));
    let full = units.get();
    // Include the hash, search, feedback and proof scan through publication.
    for stop in 0..full {
        let mut defs = prepare();
        cutoff.set(stop);
        assert_eq!(defs.lookup(&shifted, &build), Err(Fail::Stopped));
        cutoff.set(usize::MAX);
        assert_eq!(defs.groups[0].miss_work, rounds * 96);
        assert_eq!(defs.groups[0].history_len, 0);
        for offset in [32, 33] {
            units.set(0);
            assert_eq!(defs.lookup(&name(1, offset), &build), Ok(None));
            assert!(units.get() <= 66);
        }
        assert!(defs.lookup(&name(8, 0), &build).unwrap().is_some());
        assert_eq!(defs.groups[0].miss_work, rounds * 96);
        assert_eq!(defs.lookup(&shifted, &build), Ok(None));
        // The last rejection protected 33 and displaced 32.
        for (offset, maximum) in [(34, 66), (33, 66), (32, 68)] {
            units.set(0);
            assert_eq!(defs.lookup(&name(1, offset), &build), Ok(None));
            assert!(units.get() <= maximum);
        }
        for i in (0..9).rev() {
            let member = name(i, 0);
            let id = defs.lookup(&member, &build).unwrap().unwrap();
            assert_eq!(defs.entries[id].name.as_str(), member);
        }
    }
}

#[cfg(test)]
#[test]
fn skewed_hits_never_promote_a_positive_search() {
    const COUNT: usize = 64;
    const WIDTH: usize = RANGE_POLL_STEP + 128;
    let name = |i: usize| {
        let mut bytes = vec![b'A'; WIDTH];
        bytes[..15].copy_from_slice(b"urn:membership:");
        bytes[RANGE_POLL_STEP + i] = b'C';
        String::from_utf8(bytes).unwrap()
    };
    let boolean = Arc::new(DataRange::Datatype(Datatype::new(vocab::XSD_BOOLEAN)));
    let source = Defs::new(
        (0..COUNT)
            .map(|i| (Datatype::new(name(i)), Arc::clone(&boolean)))
            .collect(),
    );
    let mut defs = MembershipDefs::from_defs(source, |_| Ok::<_, Fail>(()), |_| Ok(())).unwrap();
    let read = |_: &Literal| unreachable!();
    let build = RangeBuild::membership(&|| false, &|_| true, &|_| (), &read, &|_| Ok(()));
    for i in (0..COUNT).chain((0..COUNT).rev()) {
        let slot = defs.lookup(&name(i), &build).unwrap().unwrap();
        assert_eq!(defs.entries[slot].name.as_str(), name(i));
        assert_eq!(defs.groups[0].miss_work, 0);
        assert_eq!((defs.groups[0].hashed, defs.groups[0].offset), (0, 0));
    }
}

#[cfg(test)]
#[test]
fn byte_partitions_resolve_every_label_and_sibling_after_stops() {
    use std::cell::Cell;

    // Force the same sample, with several secondary byte values in each
    // first-level child. Include UTF-8 continuation bytes and absent labels.
    let names: Vec<_> = (0..64)
        .flat_map(|i| {
            (0..4).map(move |j| {
                format!(
                    "urn:membership:{}{}{j}{}",
                    "a".repeat(32),
                    char::from_u32(0x400 + i).unwrap(),
                    "z".repeat(32)
                )
            })
        })
        .collect();
    let boolean = Arc::new(DataRange::Datatype(Datatype::new(vocab::XSD_BOOLEAN)));
    let source = Defs::new(
        names
            .iter()
            .enumerate()
            .filter(|(i, _)| i % 4 != 3 && i / 4 != 17)
            .map(|(_, s)| (Datatype::new(s.clone()), Arc::clone(&boolean)))
            .collect(),
    );
    let make =
        || MembershipDefs::from_defs(source.clone(), |_| Ok::<_, Fail>(()), |_| Ok(())).unwrap();
    let read = |_: &Literal| unreachable!();
    let retry = RangeBuild::membership(
        &|| false,
        &|_| unreachable!(),
        &|_| unreachable!(),
        &read,
        &|_| Ok(()),
    );
    let check = |defs: &mut MembershipDefs, i: usize, build: &RangeBuild<'_>| {
        let result = defs.lookup(&names[i], build)?;
        assert_eq!(
            result.map(|j| defs.entries[j].name.as_str()),
            (i % 4 != 3 && i / 4 != 17).then_some(names[i].as_str())
        );
        Ok::<_, Fail>(())
    };
    let calls = Cell::new(0);
    let stop = Cell::new(usize::MAX);
    let work = |_| {
        calls.set(calls.get() + 1);
        if calls.get() == stop.get() {
            Err(Fail::Stopped)
        } else {
            Ok(())
        }
    };
    let build = RangeBuild::membership(
        &|| false,
        &|_| unreachable!(),
        &|_| unreachable!(),
        &read,
        &work,
    );
    // The very first lookup is the missing first-level label. It always
    // discovers the full 63-way branch, regardless of map iteration order.
    let visit = |defs: &mut MembershipDefs| {
        for i in [17 * 4, 0, 1, 2, 3, 255] {
            check(defs, i, &build)?;
        }
        Ok::<_, Fail>(())
    };
    let mut defs = make();
    visit(&mut defs).unwrap();
    assert_eq!(defs.splits[0].unwrap().edges, 62);
    let steps = calls.get();
    assert!(steps > source.map.len());
    for cutoff in 1..=steps {
        let mut defs = make();
        calls.set(0);
        stop.set(cutoff);
        assert_eq!(visit(&mut defs), Err(Fail::Stopped));
        for j in 0..names.len() {
            check(&mut defs, (j * 97 + 254) % names.len(), &retry).unwrap();
        }
        assert_eq!(defs.groups[0].miss_work, 0);
    }
}

#[cfg(test)]
#[test]
fn negative_promotion_below_a_split_resumes_the_partial_digest() {
    use std::cell::Cell;
    let name = |i: usize| {
        let mut bytes = vec![b'a'; RANGE_POLL_STEP + 128];
        bytes[..15].copy_from_slice(b"urn:membership:");
        bytes[40] += (i % 2) as u8;
        bytes[80] += (i / 2) as u8;
        String::from_utf8(bytes).unwrap()
    };
    let boolean = Arc::new(DataRange::Datatype(Datatype::new(vocab::XSD_BOOLEAN)));
    let source = Defs::new(
        (0..32)
            .map(|i| (Datatype::new(name(i)), Arc::clone(&boolean)))
            .collect(),
    );
    let mut defs = MembershipDefs::from_defs(source, |_| Ok::<_, Fail>(()), |_| Ok(())).unwrap();
    let read = |_: &Literal| unreachable!();
    let retry = RangeBuild::membership(
        &|| false,
        &|_| unreachable!(),
        &|_| unreachable!(),
        &read,
        &|_| Ok(()),
    );
    // Enter a non-root child whose active links are in the second array.
    let other = if defs.entries[0].name.as_str().as_bytes()[40] == b'a' {
        1
    } else {
        0
    };
    let missing = [44, 45].map(|offset| {
        let mut bytes = name(other).into_bytes();
        bytes[offset] = b'z';
        String::from_utf8(bytes).unwrap()
    });
    assert_eq!(defs.lookup(&missing[1], &retry), Ok(None));
    assert_eq!(defs.splits[0].unwrap().offset, 40);
    // A 128-byte chunk only occurs in the second part of a full digest.
    // Each mismatch is in the first chunk, and each child has 16 members.
    let stopped = Cell::new(false);
    let work = |n| {
        if n == 128 {
            stopped.set(true);
            Err(Fail::Stopped)
        } else {
            Ok(())
        }
    };
    let build = RangeBuild::membership(
        &|| false,
        &|_| unreachable!(),
        &|_| unreachable!(),
        &read,
        &work,
    );
    // Each replacement visits the 16-member child. Bound the retry
    // sequence by those visits alone, independent of bucket setup work.
    let bound = defs.entries.len() * missing[0].len() / 16;
    for probe in missing.iter().cycle().take(bound) {
        match defs.lookup(probe, &build) {
            Err(Fail::Stopped) => break,
            result => assert_eq!(result, Ok(None)),
        }
    }
    assert!(stopped.get());
    assert_eq!(
        (defs.groups[0].hashed, defs.groups[0].offset),
        (0, RANGE_POLL_STEP)
    );
    for i in (0..32).rev() {
        let index = defs.lookup(&name(i), &retry).unwrap().unwrap();
        assert_eq!(defs.entries[index].name.as_str(), name(i));
    }
    assert!(defs.groups[0].sorted);
    for probe in &missing {
        assert_eq!(defs.lookup(probe, &retry), Ok(None));
    }
}

#[cfg(test)]
#[test]
fn word_discovery_checks_the_first_difference_and_the_tail_once() {
    use std::cell::Cell;
    let work = Cell::new(0);
    let tick = |n| {
        work.set(work.get() + n);
        Ok(())
    };
    let read = |_: &Literal| unreachable!();
    let build = RangeBuild::membership(
        &|| false,
        &|_| unreachable!(),
        &|_| unreachable!(),
        &read,
        &tick,
    );
    for len in [1, 7, 8, 9, 15, 16, RANGE_POLL_STEP + 7] {
        let left = vec![b'a'; len];
        work.set(0);
        assert_eq!(first_mismatch(&left, &left, &build).unwrap(), None);
        assert_eq!(work.get(), len);
        for i in 0..len {
            let mut right = left.clone();
            right[i..].fill(b'b');
            work.set(0);
            let charged = (i + 1).next_multiple_of(8).min(len);
            assert_eq!(
                first_mismatch(&left, &right, &build).unwrap(),
                Some((i, charged))
            );
            assert_eq!(work.get(), charged);
        }
    }
}
