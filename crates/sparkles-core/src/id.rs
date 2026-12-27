//! 64-bit term identifiers.
//!
//! Layout (QLever `ValueId`-style): the top 4 bits are a [`Tag`], the low 60 bits are
//! a payload whose meaning depends on the tag. Small values (integers, doubles,
//! booleans) are stored *inline* in the id, so they never touch the vocabulary and can
//! be compared/aggregated without a dictionary lookup (like Jena TDB2's inline NodeIds).
//!
//! Inlining only happens when the literal's lexical form is already canonical, which
//! keeps the mapping term ⇄ id bijective: `"1"^^xsd:integer` is inline, `"01"^^xsd:integer`
//! lives in the vocabulary. Two ids are equal iff the RDF terms are identical
//! (`sameTerm`).

use oxrdf::vocab::xsd;
use oxrdf::{BlankNode, Literal, NamedNode, Term};
use std::fmt;

pub const TAG_BITS: u32 = 4;
pub const PAYLOAD_BITS: u32 = 64 - TAG_BITS;
pub const PAYLOAD_MASK: u64 = (1 << PAYLOAD_BITS) - 1;

#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
#[repr(u8)]
pub enum Tag {
    /// Unbound variable (id 0).
    Undef = 0,
    /// Special markers (e.g. the default graph).
    Special = 1,
    Bool = 2,
    /// Inline `xsd:integer` in 60-bit two's complement.
    Int = 3,
    /// Inline `xsd:double` whose low 4 mantissa bits are zero.
    Double = 4,
    /// Blank node. Payloads with bit 59 set are query-local (`BNODE()`).
    BNode = 5,
    /// Ordered label in the immutable base vocabulary. Translate through its rank map.
    Vocab = 6,
    /// Index into the append-only delta vocabulary (terms added by updates).
    Delta = 7,
    /// Index into a per-query local vocabulary (computed terms not in the store).
    Local = 8,
    /// Inline `xsd:decimal`: 4-bit scale + 56-bit two's complement mantissa (TDB2 `DecimalNode56`).
    Decimal = 9,
    /// Inline `xsd:dateTime` (packed calendar fields, see [`pack_date_time`]).
    DateTime = 10,
    /// Inline `xsd:date`.
    Date = 11,
}

impl Tag {
    #[inline]
    fn from_u8(v: u8) -> Tag {
        match v {
            0 => Tag::Undef,
            1 => Tag::Special,
            2 => Tag::Bool,
            3 => Tag::Int,
            4 => Tag::Double,
            5 => Tag::BNode,
            6 => Tag::Vocab,
            7 => Tag::Delta,
            8 => Tag::Local,
            9 => Tag::Decimal,
            10 => Tag::DateTime,
            11 => Tag::Date,
            _ => Tag::Undef,
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Default)]
#[repr(transparent)]
pub struct Id(pub u64);

impl Id {
    pub const UNDEF: Id = Id(0);
    pub const DEFAULT_GRAPH: Id = Id::new(Tag::Special, 0);
    /// The largest id value.
    pub const MAX: Id = Id(u64::MAX);

    pub const LOCAL_BNODE_BIT: u64 = 1 << (PAYLOAD_BITS - 1);

    #[inline]
    pub const fn new(tag: Tag, payload: u64) -> Id {
        Id(((tag as u64) << PAYLOAD_BITS) | (payload & PAYLOAD_MASK))
    }
    #[inline]
    pub fn tag(self) -> Tag {
        Tag::from_u8((self.0 >> PAYLOAD_BITS) as u8)
    }
    #[inline]
    pub fn payload(self) -> u64 {
        self.0 & PAYLOAD_MASK
    }
    #[inline]
    pub fn is_undef(self) -> bool {
        self.0 == 0
    }
    #[inline]
    pub fn is_inline(self) -> bool {
        matches!(
            self.tag(),
            Tag::Bool | Tag::Int | Tag::Double | Tag::Decimal | Tag::DateTime | Tag::Date
        )
    }
    #[inline]
    pub fn delta(i: u64) -> Id {
        Id::new(Tag::Delta, i)
    }
    #[inline]
    pub fn local(i: u64) -> Id {
        Id::new(Tag::Local, i)
    }
    #[inline]
    pub fn bnode(i: u64) -> Id {
        Id::new(Tag::BNode, i)
    }
    #[inline]
    pub fn from_bool(b: bool) -> Id {
        Id::new(Tag::Bool, b as u64)
    }
    /// Inline integer, if it fits into 60 bits.
    #[inline]
    pub fn from_i64(i: i64) -> Option<Id> {
        const MIN: i64 = -(1 << (PAYLOAD_BITS - 1));
        const MAX: i64 = (1 << (PAYLOAD_BITS - 1)) - 1;
        (MIN..=MAX)
            .contains(&i)
            .then(|| Id::new(Tag::Int, i as u64))
    }
    /// Inline double, if it is representable without loss.
    #[inline]
    pub fn from_f64(f: f64) -> Option<Id> {
        let bits = f.to_bits();
        (bits & 0xF == 0).then(|| Id::new(Tag::Double, bits >> TAG_BITS))
    }
    #[inline]
    pub fn as_i64(self) -> i64 {
        ((self.payload() << TAG_BITS) as i64) >> TAG_BITS
    }
    #[inline]
    pub fn as_f64(self) -> f64 {
        f64::from_bits(self.payload() << TAG_BITS)
    }
    #[inline]
    pub fn as_bool(self) -> bool {
        self.payload() != 0
    }
}

impl fmt::Debug for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.tag() {
            Tag::Undef => f.write_str("UNDEF"),
            Tag::Special => write!(f, "S:{}", self.payload()),
            Tag::Bool => write!(f, "B:{}", self.as_bool()),
            Tag::Int => write!(f, "I:{}", self.as_i64()),
            Tag::Double => write!(f, "D:{}", self.as_f64()),
            Tag::BNode => write!(f, "_:{}", self.payload()),
            Tag::Vocab => write!(f, "V:{}", self.payload()),
            Tag::Delta => write!(f, "Δ:{}", self.payload()),
            Tag::Local => write!(f, "L:{}", self.payload()),
            Tag::Decimal => write!(f, "Dec:{}", unpack_decimal(self.payload())),
            Tag::DateTime | Tag::Date => write!(f, "T:{:x}", self.payload()),
        }
    }
}

/// Proven upper bound on peak heap allocation (including `String` growth scratch and
/// owned `Term` storage) when decoding or canonically formatting an inline `xsd:double`.
///
/// An inline subnormal such as `f64::from_bits(0x10)` formats via `Display` to 325+
/// decimal bytes, allocating a 528-byte formatting buffer (with up to ~792 bytes live
/// briefly during buffer growth) plus the datatype IRI.
pub const INLINE_DOUBLE_DECODE_PEAK_BYTES: usize = 1024;

/// Proven upper bound on peak heap allocation when decoding or canonically formatting
/// any non-double inline `Id` (`Bool`, `Int`, `Decimal`, `DateTime`, `Date`) or `BNode`.
pub const INLINE_OTHER_DECODE_PEAK_BYTES: usize = 256;

/// Proven upper bound on peak heap allocation when decoding an inline or blank-node `Id`
/// into an owned `Term`.
#[inline]
pub const fn inline_decode_peak_bytes(tag: Tag) -> usize {
    match tag {
        Tag::Double => INLINE_DOUBLE_DECODE_PEAK_BYTES,
        _ => INLINE_OTHER_DECODE_PEAK_BYTES,
    }
}

/// Proven upper bound on temporary heap allocation made by [`inline_id`] while checking
/// whether `term` has a canonical inline spelling.
pub fn inline_id_scratch_bytes(term: &Term) -> usize {
    let Term::Literal(l) = term else {
        return 0;
    };
    let dt = l.datatype().as_str();
    if dt == xsd::DOUBLE.as_str() {
        INLINE_DOUBLE_DECODE_PEAK_BYTES
    } else if dt == xsd::INTEGER.as_str()
        || dt == xsd::DECIMAL.as_str()
        || dt == xsd::DATE_TIME.as_str()
        || dt == xsd::DATE.as_str()
    {
        INLINE_OTHER_DECODE_PEAK_BYTES
    } else {
        0
    }
}

/// Try to encode a term as an inline id (no vocabulary involved).
pub fn inline_id(term: &Term) -> Option<Id> {
    match term {
        Term::Literal(l) => inline_literal(l.value(), l.datatype().as_str()),
        _ => None,
    }
}

/// [`inline_id`] of the literal that a vocabulary key holds. It reads the key's own
/// bytes, so a long literal is not copied to find that it has no inline id.
pub(crate) fn key_inline_id(key: &[u8]) -> Option<Id> {
    match TextKey::parse(key)? {
        TextKey::Typed(lex, datatype) => inline_literal(lex, datatype),
        _ => None,
    }
}

// Compare the canonical spelling as it is formatted. This also handles
// doubles whose decimal expansion would overflow a fixed stack buffer.
fn canonical(lex: &str, value: impl std::fmt::Display) -> bool {
    struct Match<'a>(&'a str);
    impl std::fmt::Write for Match<'_> {
        fn write_str(&mut self, part: &str) -> std::fmt::Result {
            self.0 = self.0.strip_prefix(part).ok_or(std::fmt::Error)?;
            Ok(())
        }
    }
    use std::fmt::Write;
    let mut remaining = Match(lex);
    write!(remaining, "{value}").is_ok() && remaining.0.is_empty()
}

#[inline]
fn is_canonical_i64(lex: &str) -> bool {
    match lex.as_bytes() {
        [b'0'] => true,
        [b'1'..=b'9', rest @ ..] => rest.iter().all(u8::is_ascii_digit),
        [b'-', b'1'..=b'9', rest @ ..] => rest.iter().all(u8::is_ascii_digit),
        _ => false,
    }
}

pub fn inline_literal(lex: &str, datatype: &str) -> Option<Id> {
    const XSD_PREFIX: &str = "http://www.w3.org/2001/XMLSchema#";
    let suffix = datatype.strip_prefix(XSD_PREFIX)?;
    match suffix {
        "integer" => {
            if !is_canonical_i64(lex) {
                return None;
            }
            let i: i64 = lex.parse().ok()?;
            Id::from_i64(i)
        }
        "double" => {
            let d = crate::sparql::value::parse_double(lex)?;
            canonical(lex, d).then_some(())?;
            Id::from_f64(d.into())
        }
        "boolean" => match lex {
            "true" => Some(Id::from_bool(true)),
            "false" => Some(Id::from_bool(false)),
            _ => None,
        },
        "decimal" => {
            let d: oxsdatatypes::Decimal = lex.parse().ok()?;
            canonical(lex, d).then_some(())?;
            pack_decimal(d).map(|p| Id::new(Tag::Decimal, p))
        }
        "dateTime" => {
            let d: oxsdatatypes::DateTime = lex.parse().ok()?;
            let p = pack_date_time(
                d.year(),
                d.month(),
                d.day(),
                d.hour(),
                d.minute(),
                d.second(),
                tz_minutes(d.timezone_offset()),
            )?;
            canonical(lex, PackedDate(p, false)).then(|| Id::new(Tag::DateTime, p))
        }
        "date" => {
            let d: oxsdatatypes::Date = lex.parse().ok()?;
            let p = pack_date_time(
                d.year(),
                d.month(),
                d.day(),
                0,
                0,
                0.into(),
                tz_minutes(d.timezone_offset()),
            )?;
            canonical(lex, PackedDate(p, true)).then(|| Id::new(Tag::Date, p))
        }
        _ => None,
    }
}

fn tz_minutes(tz: Option<oxsdatatypes::TimezoneOffset>) -> Option<i16> {
    tz.map(|t| i16::from_be_bytes(t.to_be_bytes()))
}

const DEC_MANTISSA_BITS: u32 = 56;

/// Pack a decimal as `scale (4 bits) | mantissa (56 bits)`, value = mantissa / 10^scale.
pub fn pack_decimal(d: oxsdatatypes::Decimal) -> Option<u64> {
    // oxsdatatypes stores decimals as i128 with 18 fractional digits
    let v = i128::from_be_bytes(d.to_be_bytes());
    for scale in 0..16u32 {
        let div = 10i128.pow(18 - scale);
        if v % div == 0 {
            let m = v / div;
            let lim = 1i128 << (DEC_MANTISSA_BITS - 1);
            if m < -lim || m >= lim {
                return None;
            }
            return Some(
                ((scale as u64) << DEC_MANTISSA_BITS) | (m as u64 & ((1 << DEC_MANTISSA_BITS) - 1)),
            );
        }
    }
    None
}

pub fn unpack_decimal(p: u64) -> oxsdatatypes::Decimal {
    let scale = (p >> DEC_MANTISSA_BITS) as u32 & 0xF;
    let m = (((p << (64 - DEC_MANTISSA_BITS)) as i64) >> (64 - DEC_MANTISSA_BITS)) as i128;
    let v = m * 10i128.pow(18 - scale);
    oxsdatatypes::Decimal::from_be_bytes(v.to_be_bytes())
}

// dateTime layout (57 bits, most significant first):
//   year+8192 (14) | month (4) | day (5) | hour (5) | minute (6) | millis of minute (16) | tz (7)
// tz = 0: no timezone, else offset/15min + 64. Payload order is chronological for
// values in the same timezone.
fn pack_date_time(
    year: i64,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: oxsdatatypes::Decimal,
    tz: Option<i16>,
) -> Option<u64> {
    let y = year + 8192;
    if !(0..16384).contains(&y) {
        return None;
    }
    // milliseconds, only if the seconds have at most 3 fractional digits
    let sv = i128::from_be_bytes(second.to_be_bytes());
    let unit = 10i128.pow(15);
    if sv % unit != 0 {
        return None;
    }
    let ms = (sv / unit) as u64;
    if ms >= 60_000 {
        return None;
    }
    let tz = match tz {
        None => 0u64,
        Some(m) if m % 15 == 0 && (-56 * 15..=56 * 15).contains(&m) => (m / 15 + 64) as u64,
        Some(_) => return None,
    };
    Some(
        (y as u64) << 43
            | (month as u64) << 39
            | (day as u64) << 34
            | (hour as u64) << 29
            | (minute as u64) << 23
            | ms << 7
            | tz,
    )
}

/// The year, month, day, hour and minute of a packed dateTime (or date). An inline id
/// holds only canonical forms, so these are the components of its value.
pub fn date_time_fields(p: u64) -> (i64, u8, u8, u8, u8) {
    (
        ((p >> 43) & 0x3FFF) as i64 - 8192,
        ((p >> 39) & 0xF) as u8,
        ((p >> 34) & 0x1F) as u8,
        ((p >> 29) & 0x1F) as u8,
        ((p >> 23) & 0x3F) as u8,
    )
}

/// Canonical lexical form of a packed dateTime (or date).
pub fn unpack_date_time(p: u64, date_only: bool) -> String {
    PackedDate(p, date_only).to_string()
}

struct PackedDate(u64, bool);

impl std::fmt::Display for PackedDate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self(p, date_only) = *self;
        let year = ((p >> 43) & 0x3FFF) as i64 - 8192;
        let month = (p >> 39) & 0xF;
        let day = (p >> 34) & 0x1F;
        let hour = (p >> 29) & 0x1F;
        let minute = (p >> 23) & 0x3F;
        let ms = (p >> 7) & 0xFFFF;
        let tz = (p & 0x7F) as i64;
        if year < 0 {
            f.write_str("-")?;
        }
        write!(f, "{:04}-{month:02}-{day:02}", year.abs())?;
        if !date_only {
            write!(f, "T{hour:02}:{minute:02}:{:02}", ms / 1000)?;
            let frac = ms % 1000;
            if frac != 0 {
                if frac.is_multiple_of(100) {
                    write!(f, ".{}", frac / 100)?;
                } else if frac.is_multiple_of(10) {
                    write!(f, ".{:02}", frac / 10)?;
                } else {
                    write!(f, ".{frac:03}")?;
                }
            }
        }
        if tz != 0 {
            let off = (tz - 64) * 15;
            if off == 0 {
                f.write_str("Z")?;
            } else {
                let a = off.abs();
                write!(
                    f,
                    "{}{:02}:{:02}",
                    if off < 0 { '-' } else { '+' },
                    a / 60,
                    a % 60
                )?;
            }
        }
        Ok(())
    }
}

fn tight_literal(mut lex: String, datatype: oxrdf::NamedNodeRef<'_>) -> Literal {
    lex.shrink_to_fit();
    Literal::new_typed_literal(lex, datatype)
}

/// Decode an inline id back into a literal.
pub fn inline_to_literal(id: Id) -> Option<Literal> {
    Some(match id.tag() {
        Tag::Bool => {
            Literal::new_typed_literal(if id.as_bool() { "true" } else { "false" }, xsd::BOOLEAN)
        }
        Tag::Int => tight_literal(id.as_i64().to_string(), xsd::INTEGER),
        Tag::Double => tight_literal(
            oxsdatatypes::Double::from(id.as_f64()).to_string(),
            xsd::DOUBLE,
        ),
        Tag::Decimal => tight_literal(unpack_decimal(id.payload()).to_string(), xsd::DECIMAL),
        Tag::DateTime => tight_literal(unpack_date_time(id.payload(), false), xsd::DATE_TIME),
        Tag::Date => tight_literal(unpack_date_time(id.payload(), true), xsd::DATE),
        _ => return None,
    })
}

// ---------------------------------------------------------------------------------
// Vocabulary keys
// ---------------------------------------------------------------------------------
//
// Terms that are not inlined are stored in the vocabulary as byte strings:
//   IRI      : '<' iri
//   literal  : '"' lexical 0xFF [ '@' lang | '^' datatype-iri ]   (xsd:string: no suffix)
// 0xFF never occurs in UTF-8 so it is an unambiguous separator. Byte order groups all
// literals before all IRIs, and literals by lexical form — the base vocabulary is sorted
// by this key.

pub const KEY_SEP: u8 = 0xFF;

pub fn term_key(term: &Term) -> Vec<u8> {
    let mut out = Vec::new();
    write_term_key(term, &mut out);
    out
}

/// The label of a blank node id's payload. A blank node of the store is `b<hex>`. One that
/// a query minted (`BNODE()`, a CONSTRUCT template, a SERVICE result), whose payload has
/// [`Id::LOCAL_BNODE_BIT`] set, is `q<hex>`, so it never reads as a stored node's label.
/// The hex digits are lowercase without leading zeros.
pub fn bnode_label(payload: u64) -> String {
    if payload & Id::LOCAL_BNODE_BIT != 0 {
        format!("q{:x}", payload & !Id::LOCAL_BNODE_BIT)
    } else {
        format!("b{payload:x}")
    }
}

/// The payload of a label exactly as [`bnode_label`] writes it, and `None` for any other
/// label: other spellings of the same number (`b01f`, `b1F`) and numbers too large for
/// the payload name nothing.
pub fn parse_bnode_payload(label: &str) -> Option<u64> {
    let (minted, hex) = match label.as_bytes().first()? {
        b'b' => (false, &label[1..]),
        b'q' => (true, &label[1..]),
        _ => return None,
    };
    let canonical = !hex.is_empty()
        && hex.len() <= 15
        && (hex == "0" || !hex.starts_with('0'))
        && hex.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'));
    let v = u64::from_str_radix(hex, 16)
        .ok()
        .filter(|&v| canonical && v < Id::LOCAL_BNODE_BIT)?;
    Some(if minted { v | Id::LOCAL_BNODE_BIT } else { v })
}

/// Blank node → id used inside triple-term keys when no store scope is available:
/// labels from [`bnode_label`] map back to their id, other labels hash into the space
/// of minted blank nodes, which the store never holds.
pub fn default_bnode_id(b: &BlankNode) -> u64 {
    default_bnode_ref_id(b.as_ref())
}

fn default_bnode_ref_id(b: oxrdf::BlankNodeRef<'_>) -> u64 {
    if let Some(id) = parse_bnode_payload(b.as_str()) {
        return id;
    }
    let h = b.as_str().bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, c| {
        (h ^ c as u64).wrapping_mul(0x100_0000_01b3)
    });
    (h & (PAYLOAD_MASK >> 1)) | Id::LOCAL_BNODE_BIT
}

fn varint_len(mut n: usize) -> usize {
    let mut len = 1;
    while n >= 128 {
        len += 1;
        n >>= 7;
    }
    len
}

/// Exact encoded byte length of [`write_term_ref_key`] for `term`, computed without
/// allocating so callers can admit the vocabulary-key buffer before building it.
pub fn term_key_len(term: oxrdf::TermRef<'_>) -> Option<usize> {
    match term {
        oxrdf::TermRef::NamedNode(n) => n.as_str().len().checked_add(1),
        oxrdf::TermRef::BlankNode(_) => Some(9),
        oxrdf::TermRef::Literal(l) => {
            let mut n = l.value().len().checked_add(2)?;
            if let Some(lang) = l.language() {
                n = n.checked_add(lang.len())?.checked_add(1)?;
                if l.direction().is_some() {
                    n = n.checked_add(5)?;
                }
            } else if l.datatype() != xsd::STRING {
                n = n.checked_add(l.datatype().as_str().len())?.checked_add(1)?;
            }
            Some(n)
        }
        oxrdf::TermRef::Triple(t) => {
            let mut n = 1usize;
            for child in [
                t.subject.as_ref().into(),
                t.predicate.as_ref().into(),
                t.object.as_ref(),
            ] {
                let part = term_key_len(child)?;
                n = n.checked_add(varint_len(part))?.checked_add(part)?;
            }
            Some(n)
        }
    }
}

/// Write the vocabulary key of a borrowed term directly into `out`, matching
/// [`write_term_key`] without temporary child buffers or subject/predicate clones.
pub fn write_term_ref_key(term: oxrdf::TermRef<'_>, out: &mut Vec<u8>) {
    match term {
        oxrdf::TermRef::NamedNode(n) => {
            out.push(b'<');
            out.extend_from_slice(n.as_str().as_bytes());
        }
        oxrdf::TermRef::Literal(l) => write_literal_ref_key(l, out),
        oxrdf::TermRef::BlankNode(b) => {
            out.push(b'_');
            out.extend_from_slice(&default_bnode_ref_id(b).to_be_bytes());
        }
        oxrdf::TermRef::Triple(t) => {
            out.push(b'(');
            for child in [
                t.subject.as_ref().into(),
                t.predicate.as_ref().into(),
                t.object.as_ref(),
            ] {
                let len = term_key_len(child).expect("term key length overflow");
                crate::vocab::write_varint(out, len as u64);
                write_term_ref_key(child, out);
            }
        }
    }
}

pub fn write_term_key(term: &Term, out: &mut Vec<u8>) {
    write_term_key_with(term, out, &mut default_bnode_id)
}

/// Write the vocabulary key of a term. Triple terms (RDF 1.2) are encoded as
/// `'(' (varint len, key){3}` with blank nodes inside them as `'_' u64-be id`, so the
/// key of a triple term is canonical for the store's blank node identities.
pub fn write_term_key_with(
    term: &Term,
    out: &mut Vec<u8>,
    bnode: &mut dyn FnMut(&BlankNode) -> u64,
) {
    match term {
        Term::NamedNode(n) => {
            out.push(b'<');
            out.extend_from_slice(n.as_str().as_bytes());
        }
        Term::Literal(l) => write_literal_key(l, out),
        Term::BlankNode(b) => {
            out.push(b'_');
            out.extend_from_slice(&bnode(b).to_be_bytes());
        }
        Term::Triple(t) => {
            out.push(b'(');
            let mut part = Vec::new();
            let subject: Term = t.subject.clone().into();
            let predicate: Term = t.predicate.clone().into();
            for c in [&subject, &predicate, &t.object] {
                part.clear();
                write_term_key_with(c, &mut part, bnode);
                crate::vocab::write_varint(out, part.len() as u64);
                out.extend_from_slice(&part);
            }
        }
    }
}

pub fn write_literal_key(l: &Literal, out: &mut Vec<u8>) {
    write_literal_ref_key(l.as_ref(), out)
}

/// The length of the vocabulary key of a literal, its language tag, direction or
/// datatype IRI included, computed without writing it.
pub fn literal_key_len(l: oxrdf::LiteralRef<'_>) -> usize {
    let suffix = if let Some(lang) = l.language() {
        1 + lang.len() + if l.direction().is_some() { 5 } else { 0 }
    } else if l.datatype() != xsd::STRING {
        1 + l.datatype().as_str().len()
    } else {
        0
    };
    2 + l.value().len() + suffix
}

/// [`write_literal_key`] for a borrowed literal, so that a lookup need not own its term.
pub fn write_literal_ref_key(l: oxrdf::LiteralRef<'_>, out: &mut Vec<u8>) {
    let needed = literal_key_len(l);
    if out.capacity() == 0 {
        out.reserve_exact(needed);
    } else {
        out.reserve(needed);
    }
    out.push(b'"');
    out.extend_from_slice(l.value().as_bytes());
    out.push(KEY_SEP);
    if let Some(lang) = l.language() {
        out.push(b'@');
        out.extend_from_slice(lang.as_bytes());
        if let Some(dir) = l.direction() {
            out.extend_from_slice(match dir {
                oxrdf::BaseDirection::Ltr => b"--ltr",
                oxrdf::BaseDirection::Rtl => b"--rtl",
            });
        }
    } else if l.datatype() != xsd::STRING {
        out.push(b'^');
        out.extend_from_slice(l.datatype().as_str().as_bytes());
    }
}

pub fn iri_key(iri: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(iri.len() + 1);
    out.push(b'<');
    out.extend_from_slice(iri.as_bytes());
    out
}

/// Language tag plus optional base direction from a key suffix (`en` / `en--ltr`).
fn lang_literal(lex: String, tag: &str) -> Literal {
    match tag.rsplit_once("--") {
        Some((lang, "ltr")) => Literal::new_directional_language_tagged_literal_unchecked(
            lex,
            lang,
            oxrdf::BaseDirection::Ltr,
        ),
        Some((lang, "rtl")) => Literal::new_directional_language_tagged_literal_unchecked(
            lex,
            lang,
            oxrdf::BaseDirection::Rtl,
        ),
        _ => Literal::new_language_tagged_literal_unchecked(lex, tag),
    }
}

/// An IRI or literal key whose text parts are all valid UTF-8, split once so that a
/// caller can size the term before it builds the same term as [`key_to_term`].
pub(crate) enum TextKey<'a> {
    Iri(&'a str),
    Simple(&'a str),
    Lang(&'a str, &'a str),
    Typed(&'a str, &'a str),
}

impl<'a> TextKey<'a> {
    /// The split key, or `None` for a blank-node or triple-term key and for any key
    /// whose text [`key_to_term`] would have to decode lossily.
    #[inline]
    pub(crate) fn parse(key: &'a [u8]) -> Option<Self> {
        match key.first() {
            Some(b'"') => {
                let sep = key.iter().rposition(|&b| b == KEY_SEP).unwrap_or(key.len());
                let lex = std::str::from_utf8(&key[1..sep]).ok()?;
                let suffix = key.get(sep + 1..).unwrap_or(&[]);
                match suffix.split_first() {
                    None => Some(Self::Simple(lex)),
                    Some((&b'@', tag)) => Some(Self::Lang(lex, std::str::from_utf8(tag).ok()?)),
                    Some((&first, iri)) if first.is_ascii() => {
                        Some(Self::Typed(lex, std::str::from_utf8(iri).ok()?))
                    }
                    Some(_) => None,
                }
            }
            Some(b'_' | b'(') => None,
            Some(b'<') => std::str::from_utf8(&key[1..]).ok().map(Self::Iri),
            _ => std::str::from_utf8(key).ok().map(Self::Iri),
        }
    }

    /// The term [`key_to_term`] gives for the parsed key.
    #[inline]
    pub(crate) fn into_term(self) -> Term {
        match self {
            Self::Iri(iri) => Term::NamedNode(NamedNode::new_unchecked(iri)),
            Self::Simple(lex) => Term::Literal(Literal::new_simple_literal(lex)),
            Self::Lang(lex, tag) => Term::Literal(lang_literal(lex.to_owned(), tag)),
            Self::Typed(lex, iri) => Term::Literal(Literal::new_typed_literal(
                lex,
                NamedNode::new_unchecked(iri),
            )),
        }
    }
}

/// Size the peak heap required to decode a vocabulary key, including component
/// storage for triple terms and temporary text used by the decoder.
pub fn key_decode_bytes(key: &[u8]) -> crate::error::Result<u64> {
    key_decode_bytes_with(key, || {
        crate::error::Error::invalid("term decode allocation size overflows")
    })
}

/// Validate RDF 1.2 triple-term key framing and nesting depth without allocating.
/// Ordinary non-triple keys pass immediately; truncated, overflowing, trailing or
/// over-depth triple-term keys return `Error::Corrupt`.
pub(crate) fn validate_key_framing(key: &[u8]) -> crate::error::Result<()> {
    if key.first() == Some(&b'(') {
        key_decode_bytes(key)?;
    }
    Ok(())
}

pub(crate) fn key_decode_bytes_with(
    key: &[u8],
    overflow: impl Fn() -> crate::error::Error,
) -> crate::error::Result<u64> {
    if key.first() == Some(&b'(') {
        return crate::sparql::depth::with_stack(crate::nesting::MAX_TRIPLE_TERMS, || {
            key_decode_bytes_inner(key, 0, &overflow)
        });
    }
    key_decode_bytes_inner(key, 0, &overflow)
}

fn key_decode_bytes_inner(
    key: &[u8],
    depth: usize,
    overflow: &impl Fn() -> crate::error::Error,
) -> crate::error::Result<u64> {
    use crate::error::Error;

    let malformed = || Error::Corrupt("invalid vocabulary triple-term key".into());
    if depth > crate::nesting::MAX_TRIPLE_TERMS {
        return Err(malformed());
    }
    if key.first() != Some(&b'(') {
        // UTF-8 text is copied into String. The fixed allowance covers
        // a datatype/language string, blank-node formatting and string construction.
        // A damaged key's lossy UTF-8 route can expand each byte to three bytes.
        let bytes = (key.len() as u64).checked_mul(3).ok_or_else(overflow)?;
        // Literal separators and blank-node binary IDs are not UTF-8 text.
        let mut overlap = 64u64;
        let valid = match key.first() {
            Some(b'"') => {
                let sep = key.iter().rposition(|&b| b == KEY_SEP).unwrap_or(key.len());
                let suffix = key.get(sep + 1..).unwrap_or(&[]);
                if suffix.first() == Some(&b'@') {
                    // lang_literal borrows a temporary decoded tag while oxrdf
                    // copies that tag into its final owned String.
                    let tag = &suffix[1..];
                    let copies = if std::str::from_utf8(tag).is_ok() {
                        1
                    } else {
                        3
                    };
                    overlap = overlap
                        .checked_add(
                            (tag.len() as u64)
                                .checked_mul(copies)
                                .ok_or_else(overflow)?,
                        )
                        .ok_or_else(overflow)?;
                }
                std::str::from_utf8(&key[1..sep]).is_ok() && std::str::from_utf8(suffix).is_ok()
            }
            Some(b'_') => true,
            _ => std::str::from_utf8(key).is_ok(),
        };
        return (if valid { key.len() as u64 } else { bytes })
            .checked_add(overlap)
            .ok_or_else(overflow);
    }
    let mut bytes =
        (3 * std::mem::size_of::<Term>()) as u64 + std::mem::size_of::<oxrdf::Triple>() as u64;
    let mut pos = 1usize;
    for _ in 0..3 {
        // Only existing three-component headers are walked, without allocation.
        // Invalid lengths are corruption; they are not relabeled budget failures.
        let mut len = 0u64;
        let mut shift = 0;
        loop {
            let next = *key.get(pos).ok_or_else(malformed)?;
            pos += 1;
            if shift == 63 && next > 1 {
                return Err(malformed());
            }
            len |= u64::from(next & 127)
                .checked_shl(shift)
                .ok_or_else(malformed)?;
            if next & 128 == 0 {
                break;
            }
            shift += 7;
            if shift >= 64 {
                return Err(malformed());
            }
        }
        let len = usize::try_from(len).map_err(|_| malformed())?;
        let end = pos.checked_add(len).ok_or_else(malformed)?;
        let part = key.get(pos..end).ok_or_else(malformed)?;
        bytes = bytes
            .checked_add(key_decode_bytes_inner(part, depth + 1, overflow)?)
            .ok_or_else(overflow)?;
        pos = end;
    }
    if pos != key.len() {
        return Err(malformed());
    }
    Ok(bytes)
}

/// Parse a vocabulary key back into a term.
pub fn key_to_term(key: &[u8]) -> Term {
    match key.first() {
        Some(b'<') => Term::NamedNode(NamedNode::new_unchecked(utf8(&key[1..]))),
        Some(b'"') => {
            let sep = key.iter().rposition(|&b| b == KEY_SEP).unwrap_or(key.len());
            let lex = utf8(&key[1..sep]);
            let suffix = key.get(sep + 1..).unwrap_or(&[]);
            match suffix.first() {
                None => Term::Literal(Literal::new_simple_literal(lex)),
                Some(b'@') => {
                    Term::Literal(lang_literal(lex, &String::from_utf8_lossy(&suffix[1..])))
                }
                Some(_) => Term::Literal(Literal::new_typed_literal(
                    lex,
                    NamedNode::new_unchecked(utf8(&suffix[1..])),
                )),
            }
        }
        Some(b'_') if key.len() == 9 => {
            let id = u64::from_be_bytes(key[1..9].try_into().unwrap());
            Term::BlankNode(BlankNode::new_unchecked(bnode_label(id & PAYLOAD_MASK)))
        }
        Some(b'(') => {
            let mut pos = 1;
            let mut comps = Vec::with_capacity(3);
            for _ in 0..3 {
                let len = crate::vocab::read_varint(key, &mut pos) as usize;
                comps.push(key_to_term(&key[pos..pos + len]));
                pos += len;
            }
            let o = comps.pop().unwrap();
            let p = comps.pop().unwrap();
            let s = comps.pop().unwrap();
            let subject = match s {
                Term::NamedNode(n) => oxrdf::NamedOrBlankNode::NamedNode(n),
                Term::BlankNode(b) => oxrdf::NamedOrBlankNode::BlankNode(b),
                _ => oxrdf::NamedOrBlankNode::BlankNode(BlankNode::new_unchecked("invalid")),
            };
            let Term::NamedNode(p) = p else {
                return Term::NamedNode(NamedNode::new_unchecked("urn:x-sparkles:invalid"));
            };
            Term::Triple(Box::new(oxrdf::Triple::new(subject, p, o)))
        }
        _ => Term::NamedNode(NamedNode::new_unchecked(utf8(key))),
    }
}

#[inline]
fn utf8(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

pub fn is_key_triple(key: &[u8]) -> bool {
    key.first() == Some(&b'(')
}

pub fn is_key_iri(key: &[u8]) -> bool {
    key.first() == Some(&b'<')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn int_roundtrip() {
        for i in [0i64, 1, -1, 42, -(1 << 59), (1 << 59) - 1] {
            assert_eq!(Id::from_i64(i).unwrap().as_i64(), i);
        }
        assert!(Id::from_i64(1 << 59).is_none());
    }

    #[test]
    fn inline_only_canonical() {
        assert!(inline_literal("1", xsd::INTEGER.as_str()).is_some());
        assert!(inline_literal("01", xsd::INTEGER.as_str()).is_none());
        assert!(inline_literal("+1", xsd::INTEGER.as_str()).is_none());
        assert!(inline_literal("true", xsd::BOOLEAN.as_str()).is_some());
        assert!(inline_literal("1", xsd::BOOLEAN.as_str()).is_none());
        let d = inline_literal("1.5", xsd::DOUBLE.as_str());
        assert!(d.is_some(), "{}", oxsdatatypes::Double::from(1.5));
        assert_eq!(d.unwrap().as_f64(), 1.5);
    }

    #[test]
    fn inline_decimal_and_dates() {
        for lex in [
            "0",
            "1.5",
            "-199999.02",
            "12345678.123456789",
            "0.000000000000001",
        ] {
            let id = inline_literal(lex, xsd::DECIMAL.as_str()).unwrap_or_else(|| panic!("{lex}"));
            assert_eq!(inline_to_literal(id).unwrap().value(), lex);
        }
        assert!(inline_literal("123456789.123456789", xsd::DECIMAL.as_str()).is_none());
        assert!(inline_literal("1.50", xsd::DECIMAL.as_str()).is_none());
        for lex in [
            "2020-03-04T10:00:00Z",
            "2006-08-23T09:00:00+01:00",
            "1999-12-31T23:59:59.5",
            "-0044-03-15T12:00:00-05:30",
        ] {
            let id =
                inline_literal(lex, xsd::DATE_TIME.as_str()).unwrap_or_else(|| panic!("{lex}"));
            assert_eq!(inline_to_literal(id).unwrap().value(), lex);
        }
        for lex in ["2001-01-01", "2006-08-23Z", "2006-08-23+00:00"] {
            if let Some(id) = inline_literal(lex, xsd::DATE.as_str()) {
                assert_eq!(inline_to_literal(id).unwrap().value(), lex);
            }
        }
        let a = inline_literal("2020-01-01T00:00:00Z", xsd::DATE_TIME.as_str()).unwrap();
        let b = inline_literal("2020-01-02T00:00:00Z", xsd::DATE_TIME.as_str()).unwrap();
        assert!(a < b);
    }

    #[test]
    fn rdf12_keys() {
        let t = Term::Triple(Box::new(oxrdf::Triple::new(
            BlankNode::new_unchecked("b2a"),
            NamedNode::new_unchecked("http://ex.org/p"),
            Term::Triple(Box::new(oxrdf::Triple::new(
                NamedNode::new_unchecked("http://ex.org/s"),
                NamedNode::new_unchecked("http://ex.org/q"),
                Literal::new_directional_language_tagged_literal_unchecked(
                    "hi",
                    "en",
                    oxrdf::BaseDirection::Rtl,
                ),
            ))),
        )));
        let k = term_key(&t);
        assert!(is_key_triple(&k));
        assert_eq!(key_to_term(&k), t);
        // literals < triple terms < IRIs in key order
        let lit = term_key(&Term::Literal(Literal::new_simple_literal("zzz")));
        let iri = term_key(&Term::NamedNode(NamedNode::new_unchecked("a:b")));
        assert!(lit < k && k < iri);
    }

    #[test]
    fn key_roundtrip() {
        let terms = [
            Term::NamedNode(NamedNode::new_unchecked("http://ex.org/a")),
            Term::Literal(Literal::new_simple_literal("hi \"there\"")),
            Term::Literal(Literal::new_language_tagged_literal_unchecked("chat", "fr")),
            Term::Literal(Literal::new_typed_literal("2020-01-01", xsd::DATE)),
        ];
        for t in terms {
            assert_eq!(key_to_term(&term_key(&t)), t);
        }
    }

    #[test]
    fn borrowed_term_key_matches_owned_and_reserves_exact_fresh_capacity() {
        let terms = [
            Term::NamedNode(NamedNode::new_unchecked("http://ex.org/a")),
            Term::BlankNode(BlankNode::new_unchecked("b2a")),
            Term::BlankNode(BlankNode::new_unchecked("custom-label")),
            Term::Literal(Literal::new_simple_literal("x".repeat(20_000))),
            Term::Literal(Literal::new_language_tagged_literal_unchecked("chat", "fr")),
            Term::Literal(Literal::new_directional_language_tagged_literal_unchecked(
                "hi",
                "en",
                oxrdf::BaseDirection::Rtl,
            )),
            Term::Literal(Literal::new_typed_literal("2020-01-01", xsd::DATE)),
            Term::Triple(Box::new(oxrdf::Triple::new(
                BlankNode::new_unchecked("b2a"),
                NamedNode::new_unchecked("http://ex.org/p"),
                Term::Literal(Literal::new_simple_literal("y".repeat(256))),
            ))),
        ];
        for t in &terms {
            let expected = term_key(t);
            let len = term_key_len(t.as_ref()).unwrap();
            assert_eq!(len, expected.len());
            let mut out = Vec::with_capacity(len);
            write_term_ref_key(t.as_ref(), &mut out);
            assert_eq!(out, expected);
            assert_eq!(out.capacity(), len);
            if let Term::Literal(l) = t {
                let mut lit_buf = Vec::new();
                write_literal_ref_key(l.as_ref(), &mut lit_buf);
                assert_eq!(lit_buf, expected);
                assert_eq!(lit_buf.capacity(), lit_buf.len());
            }
        }
    }

    #[test]
    fn inline_literal_integer_fast_path_edge_cases() {
        let int_dt = xsd::INTEGER.as_str();
        let min_in = -(1i64 << 59);
        let max_in = (1i64 << 59) - 1;
        let canonical_cases = [
            "0".to_string(),
            "-1".to_string(),
            "1".to_string(),
            "42".to_string(),
            "-9876543210".to_string(),
            min_in.to_string(),
            max_in.to_string(),
        ];
        for lex in &canonical_cases {
            let id =
                inline_literal(lex, int_dt).unwrap_or_else(|| panic!("expected inline: {lex}"));
            let round = inline_to_literal(id).unwrap();
            assert_eq!(round.value(), lex.as_str());
            assert_eq!(round.datatype(), xsd::INTEGER);
        }
        let non_canonical_or_oob = [
            "".to_string(),
            "-0".to_string(),
            "+0".to_string(),
            "+1".to_string(),
            "00".to_string(),
            "01".to_string(),
            "-01".to_string(),
            " 1".to_string(),
            "1 ".to_string(),
            "abc".to_string(),
            (min_in - 1).to_string(),
            (max_in + 1).to_string(),
            i64::MIN.to_string(),
            i64::MAX.to_string(),
            "99999999999999999999999".to_string(),
        ];
        for lex in &non_canonical_or_oob {
            assert!(
                inline_literal(lex, int_dt).is_none(),
                "must not inline non-canonical or out-of-range integer {lex:?}"
            );
        }
    }
}
