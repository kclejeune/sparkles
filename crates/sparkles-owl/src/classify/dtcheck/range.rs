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

use super::super::dl_reduce::dr_retained_bytes_poll;
use super::bcp47;
use super::sets::{CAP, Dense, Disc, End, Rat, Size, Step};
use super::value::{self, DVal, NAN, Unsupported, double_key, float_key};
use crate::datatypes;
use crate::model::{DataRange, Datatype, Literal};
use crate::vocab;
use num_bigint::BigInt;
use rustc_hash::FxHashMap;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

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
    over: BTreeMap<String, Len>,
}

impl Tags {
    fn uniform(l: Len) -> Tags {
        Tags {
            default: l,
            over: BTreeMap::new(),
        }
    }
    /// The set of the longest key that matches `tag`, among the proper prefixes of the
    /// tag when `proper`.
    fn eff(&self, tag: &str, proper: bool) -> &Len {
        let mut t = tag;
        if proper {
            match t.rfind('-') {
                Some(i) => t = &t[..i],
                None => return &self.default,
            }
        }
        loop {
            if let Some(l) = self.over.get(t) {
                return l;
            }
            match t.rfind('-') {
                Some(i) => t = &t[..i],
                None => return &self.default,
            }
        }
    }
    fn map2(&self, o: &Tags, f: impl Fn(&Len, &Len) -> Len) -> Tags {
        let keys: BTreeSet<&String> = self.over.keys().chain(o.over.keys()).collect();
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
        let drop: Vec<String> = self
            .over
            .iter()
            .filter(|(k, l)| self.eff(k, true) == *l)
            .map(|(k, _)| k.clone())
            .collect();
        for k in drop {
            self.over.remove(&k);
        }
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
            let longer = self.over.keys().filter(|o| *o != k && bcp47::prefix(k, o));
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
    inc: BTreeSet<DVal>,
    exc: BTreeSet<DVal>,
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
            inc: BTreeSet::new(),
            exc: BTreeSet::new(),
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
            inc: BTreeSet::new(),
            exc: BTreeSet::new(),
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
        if self.inc.contains(v) {
            return true;
        }
        if self.exc.contains(v) {
            return false;
        }
        self.base_contains(v)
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
        n.insert_point(v);
        n
    }

    /// Inserts one value into a finite-union normal form built from [`Nf::empty`],
    /// mutating `self.inc` in place rather than cloning the existing prefix.
    pub fn insert_point(&mut self, v: &DVal) {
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
            _ => {
                self.inc.insert(v.clone());
            }
        }
    }

    fn base(&self, o: &Nf, op: Op) -> Nf {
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
            tags: self.tags.map2(&o.tags, |a, b| op.disc(a, b)),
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
            inc: BTreeSet::new(),
            exc: BTreeSet::new(),
        }
    }

    fn combine(&self, o: &Nf, op: Op) -> Nf {
        let mut r = self.base(o, op);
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
                r.inc.insert(v.clone());
            } else if !m && b {
                r.exc.insert(v.clone());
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
            tags: self.tags.map1(len_not),
            uri: len_not_from(&self.uri, BIN_MIN),
            hex: len_not_from(&self.hex, BIN_MIN),
            b64: len_not_from(&self.b64, BIN_MIN),
            boolean: !self.boolean & 3,
            tiny: !self.tiny & Tiny::ALL,
            toff: self.toff.not(time_m),
            tloc: self.tloc.not(time_m),
            xml: !self.xml,
            other: !self.other,
            inc: self.exc.clone(),
            exc: self.inc.clone(),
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

    /// The heap and inline bytes of the form, for the run's memory budget.
    pub fn bytes(&self) -> usize {
        let lens = self
            .cells
            .iter()
            .chain([&self.uri, &self.hex, &self.b64, &self.tags.default])
            .chain(self.tags.over.values())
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
            + self
                .inc
                .iter()
                .chain(&self.exc)
                .map(|v| DVal::bytes(v) + 32)
                .sum::<usize>()
            + self.tags.over.keys().map(|k| k.len() + 64).sum::<usize>()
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
    let mut n = Nf::empty();
    if iri == vocab::RDFS_LITERAL {
        return Ok((Nf::full(), Fam::None));
    }
    let f = Nf::full();
    if iri == vocab::OWL_REAL || iri == vocab::OWL_RATIONAL {
        n.int = f.int;
        n.dec = f.dec;
        n.rat = f.rat;
        if iri == vocab::OWL_REAL {
            n.irr = f.irr;
        }
        return Ok((n, Fam::Real));
    }
    if iri == vocab::RDF_PLAIN_LITERAL {
        n.cells = f.cells;
        n.tags = f.tags;
        n.tiny = Tiny::PLAIN;
        return Ok((n, Fam::Plain));
    }
    if iri == vocab::RDF_LANG_STRING {
        n.tags = f.tags;
        return Ok((n, Fam::Plain));
    }
    if iri == vocab::RDF_XML_LITERAL {
        n.xml = true;
        return Ok((n, Fam::None));
    }
    let Some(l) = iri.strip_prefix(vocab::XSD) else {
        return Err(Unsupported::Datatype(iri.to_string()));
    };
    if let Some((lo, hi)) = integer_bounds(l) {
        n.int = Disc::range(lo, hi);
        return Ok((n, Fam::Real));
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
        _ => return Err(Unsupported::Datatype(iri.to_string())),
    };
    Ok((n, fam))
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
fn facet_nf(fam: Fam, facet: &str, value: &Literal) -> Result<Nf, Unsupported> {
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
        let v = value::of_literal(value)?;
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
            _ => return Err(Unsupported::Facet(facet.to_string())),
        }
        return Ok(n);
    }
    match name {
        "length" | "minLength" | "maxLength" => {
            let DVal::Real(q) = value::of_literal(value)? else {
                return Err(Unsupported::Facet(facet.to_string()));
            };
            let k = u64::try_from(q.floor()).map_err(|_| Unsupported::Large)?;
            if !q.is_int() || k == u64::MAX {
                return Err(Unsupported::Large);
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
                _ => return Err(Unsupported::Facet(facet.to_string())),
            }
            Ok(n)
        }
        "pattern" => Err(Unsupported::Pattern),
        _ if facet == vocab::RDF_LANG_RANGE && fam == Fam::Plain => {
            let r = if value.language().is_none() && value.datatype() == vocab::XSD_STRING {
                value.value().to_ascii_lowercase()
            } else {
                match value::of_literal(value)? {
                    DVal::Str(s) => s.to_ascii_lowercase(),
                    _ => return Err(Unsupported::Facet(facet.to_string())),
                }
            };
            n.cells = std::array::from_fn(|_| Disc::empty());
            n.tiny &= !Tiny::PLAIN;
            if r == "*" {
                n.tags = Tags::uniform(len_all());
            } else if r.contains('*') {
                // OWL 2 §4.3 supports basic language ranges only
                return Err(Unsupported::Facet(facet.to_string()));
            } else {
                let mut t = Tags::uniform(Disc::empty());
                t.over.insert(r, len_all());
                n.tags = t;
            }
            Ok(n)
        }
        _ => Err(Unsupported::Facet(facet.to_string())),
    }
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
    if cap == 0 {
        0
    } else {
        cap.saturating_mul(8).div_ceil(7).next_power_of_two().max(8)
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
    if v.len() == v.capacity() {
        v.capacity().max(4).saturating_mul(std::mem::size_of::<T>())
    } else {
        0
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
        self.of_in(r, None, 0, stop, &|_| true)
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
        self.of_in(r, Some(defs), 0, stop, admit)
    }

    fn of_in(
        &mut self,
        r: &DataRange,
        mut defs: Option<&mut Defs>,
        depth: usize,
        stop: &dyn Fn() -> bool,
        admit: &dyn Fn(usize) -> bool,
    ) -> Result<Rid, Fail> {
        if stop() {
            return Err(Fail::Stopped);
        }
        Ok(match r {
            DataRange::Datatype(d) => match defs {
                Some(defs) if !vocab::is_reserved(d.as_str()) && defs.map.contains_key(d) => {
                    match defs.memo.get(d) {
                        Some(Some(Ok(id))) => return Ok(*id),
                        Some(Some(Err(u))) => return Err(Fail::Unsupported(u.clone())),
                        // a definition that names itself, which OWL 2 does not allow
                        Some(None) => {
                            return Err(Fail::Unsupported(Unsupported::Datatype(
                                d.0.as_str().to_string(),
                            )));
                        }
                        None => {}
                    }
                    if depth >= Defs::MAX_DEPTH {
                        return Err(Fail::Unsupported(Unsupported::Datatype(
                            d.0.as_str().to_string(),
                        )));
                    }
                    let memo_est = map_growth(&defs.memo)
                        .saturating_add(d.as_str().len())
                        .saturating_add(std::mem::size_of::<(
                            Datatype,
                            Option<Result<Rid, Unsupported>>,
                        )>())
                        .saturating_add(16);
                    if !admit(memo_est) {
                        return Err(Fail::Memory);
                    }
                    defs.memo.insert(d.clone(), None);
                    // Only bumps the Arc refcount; never deep-clones the DataRange AST.
                    let x = std::sync::Arc::clone(&defs.map[d]);
                    match self.of_in(&x, Some(&mut *defs), depth + 1, stop, admit) {
                        Ok(id) => {
                            defs.memo.insert(d.clone(), Some(Ok(id)));
                            id
                        }
                        Err(Fail::Unsupported(u)) => {
                            defs.memo.insert(d.clone(), Some(Err(u.clone())));
                            return Err(Fail::Unsupported(u));
                        }
                        Err(e @ (Fail::Stopped | Fail::Memory)) => {
                            defs.memo.remove(d);
                            return Err(e);
                        }
                    }
                }
                _ => self.datatype_bounded(d.0.as_str(), admit)?,
            },
            DataRange::IntersectionOf(rs) => {
                let mut acc = Ranges::FULL;
                for x in rs {
                    let x = self.of_in(x, defs.as_deref_mut(), depth, stop, admit)?;
                    acc = self.meet_bounded(acc, x, admit)?;
                }
                acc
            }
            DataRange::UnionOf(rs) => {
                let mut acc = Ranges::EMPTY;
                for x in rs {
                    let x = self.of_in(x, defs.as_deref_mut(), depth, stop, admit)?;
                    acc = self.join_bounded(acc, x, admit)?;
                }
                acc
            }
            DataRange::ComplementOf(x) => {
                let x = self.of_in(x, defs, depth, stop, admit)?;
                self.not_bounded(x, admit)?
            }
            DataRange::OneOf(ls) => {
                let mut n = Nf::empty();
                for l in ls {
                    if stop() {
                        return Err(Fail::Stopped);
                    }
                    if !admit(literal_est(l, std::mem::size_of::<DVal>() + 32)) {
                        return Err(Fail::Memory);
                    }
                    let v = value::of_literal(l)?;
                    n.insert_point(&v);
                }
                self.intern_bounded(n, admit)?
            }
            DataRange::DatatypeRestriction(d, fs) => {
                let dt = d.0.as_str();
                let (mut n, fam) = datatype_nf(dt)?;
                for f in fs {
                    if stop() {
                        return Err(Fail::Stopped);
                    }
                    let facet_est = f
                        .value
                        .value()
                        .len()
                        .saturating_mul(3)
                        .saturating_add(f.value.language().map_or(0, str::len).saturating_mul(3))
                        .saturating_add(n.bytes().saturating_mul(2))
                        .saturating_add(std::mem::size_of::<Nf>().saturating_mul(2))
                        .saturating_add(256);
                    if !admit(facet_est) {
                        return Err(Fail::Memory);
                    }
                    let facet = f.facet.as_str();
                    if fam == Fam::Time {
                        // checked here, since `datatypes::facet_problem` reads date-times
                        // with a parser that refuses fractions past eighteen digits
                        time_facet(dt, facet, &f.value)?;
                    } else if let Some(p) = datatypes::facet_problem(dt, facet, &f.value) {
                        return Err(Fail::Unsupported(Unsupported::Facet(p)));
                    }
                    n = n.meet(&facet_nf(fam, facet, &f.value)?);
                }
                self.intern_bounded(n, admit)?
            }
        })
    }
}

/// The datatype definitions of a run, with the range of each defined datatype in one
/// [`Ranges`] table once [`Ranges::of_defined_bounded`] has converted it.
#[derive(Clone, Debug, Default)]
pub struct Defs {
    map: FxHashMap<Datatype, std::sync::Arc<DataRange>>,
    /// `None` while the definition is being converted
    memo: FxHashMap<Datatype, Option<Result<Rid, Unsupported>>>,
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
        map_backing_bytes(&self.memo)
    }

    /// The bytes the definitions (including full bucket capacities and shared `DataRange`
    /// ASTs) and converted ranges take.
    pub fn bytes(&self) -> usize {
        self.map_bytes().saturating_add(self.memo_bytes())
    }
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
            .insert("en".into(), tagged.tags.default.clone());
        for range in [with_default, with_override] {
            assert!(!range.is_string_space());
            assert_eq!(range.scalar_point_is_string(), None);
        }
    }
}
