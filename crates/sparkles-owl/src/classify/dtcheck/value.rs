//! Data values compared by identity, and the value of a literal.
//!
//! Identity is what cardinalities and functional data properties count (Structural
//! Specification §9.3.6), so `+0` and `-0` of the floating-point datatypes are two
//! values and two date-times with the same instant and different offsets are two values
//! (§4.2 and §4.7). The order that facets use is kept beside identity in the range
//! normal forms.

use super::super::RANGE_POLL_STEP;
use super::bcp47;
use super::sets::Rat;
use crate::datatypes;
use crate::model::Literal;
use crate::vocab;
use num_bigint::BigInt;
use num_traits::Num;
use std::cmp::Ordering;
use std::io::Write;

/// Why a literal or a data range is not decided by the checker. Its axioms are reported
/// as used in part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unsupported {
    /// a literal whose lexical form is outside its datatype's lexical space (§5.7)
    IllTyped,
    /// a datatype outside the OWL 2 datatype map
    Datatype(String),
    /// the `xsd:pattern` facet, which needs an automaton
    Pattern,
    /// a facet pair outside the facet space, or a facet the checker does not take
    Facet(String),
    /// a value beyond the checker's representation, such as a year beyond i64
    Large,
}

/// The key of a floating-point value in the datatype's order, with `-0` just below
/// `+0`. NaN has the key [`NAN`], outside the order.
pub const NAN: u64 = u64::MAX;

pub fn float_key(f: f32) -> u64 {
    if f.is_nan() {
        return NAN;
    }
    let b = f.to_bits();
    u64::from(if b >> 31 == 1 { !b } else { b | 1 << 31 })
}

pub fn double_key(f: f64) -> u64 {
    if f.is_nan() {
        return NAN;
    }
    let b = f.to_bits();
    if b >> 63 == 1 { !b } else { b | 1 << 63 }
}

/// A data value of the OWL 2 datatype map, compared by identity.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DVal {
    /// a value of `owl:real` that a literal can denote, a rational
    Real(Rat),
    Float(u64),
    Double(u64),
    Str(String),
    /// a string and its language tag in lower case
    Lang(String, String),
    Uri(String),
    Hex(Vec<u8>),
    B64(Vec<u8>),
    Bool(bool),
    /// a date-time: the seconds of its instant on the time line, or of its local time
    /// read as if it were UTC when it has no offset, and its offset in minutes
    Time(Rat, Option<i16>),
    /// an XML value of `rdf:XMLLiteral`, by its exclusive canonical form, which RDF
    /// Concepts 2004 §5.1 maps one-to-one onto the XML values
    Xml(String),
}

impl DVal {
    pub fn bytes(&self) -> usize {
        size_of::<DVal>()
            + match self {
                DVal::Real(q) | DVal::Time(q, _) => q.bytes(),
                DVal::Str(s) | DVal::Uri(s) | DVal::Xml(s) => s.capacity(),
                DVal::Lang(s, t) => s.capacity() + t.capacity(),
                DVal::Hex(b) | DVal::B64(b) => b.capacity(),
                _ => 0,
            }
    }
}

fn integer(s: &str) -> BigInt {
    let s = s.strip_prefix('+').unwrap_or(s);
    BigInt::from_str_radix(s, 10).expect("checked lexical form")
}

/// `(\+|-)?([0-9]+(\.[0-9]*)?|\.[0-9]+)` as an exact number.
pub fn decimal(s: &str) -> Rat {
    let (neg, u) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let (i, f) = u.split_once('.').unwrap_or((u, ""));
    let digits = format!("{}{f}", if i.is_empty() { "0" } else { i });
    let mut n = BigInt::from_str_radix(&digits, 10).expect("checked lexical form");
    if neg {
        n = -n;
    }
    Rat::new(n, BigInt::from(10u32).pow(f.len() as u32))
}

/// Whether the `xsd:` datatype with local name `l` is `xsd:decimal` or an integer type.
fn real_value_name(l: &str) -> bool {
    matches!(
        l,
        "decimal"
            | "integer"
            | "nonNegativeInteger"
            | "nonPositiveInteger"
            | "positiveInteger"
            | "negativeInteger"
            | "long"
            | "int"
            | "short"
            | "byte"
            | "unsignedLong"
            | "unsignedInt"
            | "unsignedShort"
            | "unsignedByte"
    )
}

fn real_value(dt: &str, lex: &str) -> Rat {
    if dt == vocab::OWL_RATIONAL {
        let (n, d) = lex.split_once('/').expect("checked rational");
        Rat::new(integer(n), integer(d))
    } else if dt.strip_prefix(vocab::XSD) == Some("decimal") {
        decimal(lex)
    } else {
        Rat::int(integer(lex))
    }
}

fn special(lex: &str) -> Option<f64> {
    Some(match lex {
        "INF" | "+INF" => f64::INFINITY,
        "-INF" => f64::NEG_INFINITY,
        "NaN" => f64::NAN,
        _ => return None,
    })
}

/// The value of an `xsd:dateTime` lexical form of XML Schema 1.1 §3.3.7,
/// `-?yyyy-mm-ddThh:mm:ss(.s+)?(Z|(+|-)hh:mm)?`, with years of any length and seconds
/// of any precision, or why it has none.
pub fn date_time(lex: &str) -> Result<DVal, Unsupported> {
    let p = datatypes::date_time_parts(lex).map_err(|e| match e {
        datatypes::DateTimeError::IllTyped => Unsupported::IllTyped,
        datatypes::DateTimeError::Large => Unsupported::Large,
    })?;
    let sec = decimal(p.seconds);
    let base = datatypes::days_from_civil(p.year, i64::from(p.month), i64::from(p.day)) * 86400
        + i128::from(i64::from(p.hour) * 3600 + i64::from(p.minute) * 60);
    let mut at = Rat::int(base).add(&sec);
    if let Some(o) = p.offset {
        at = at.plus(-i64::from(o) * 60);
    }
    Ok(DVal::Time(at, p.offset))
}

/// The longest lexical form of a number or a date-time that the checker reads exactly.
/// A longer one makes the axioms that use it used in part, which bounds the cost of the
/// exact arithmetic on it.
pub const MAX_DIGITS: usize = 4096;

/// Select the decoder before admitting scratch. Refusals carry no owned datatype IRI.
#[derive(Clone, Copy)]
enum Decoder<'a> {
    Tagged(&'a str),
    Plain,
    Xml,
    Uri,
    Hex,
    Base64,
    Floating { single: bool },
    Exact,
    Time { stamp: bool },
    String(&'a str),
    Boolean,
    Large,
    IllTyped,
    Unknown,
}

impl<'a> Decoder<'a> {
    fn for_literal(lit: &'a Literal) -> Self {
        if let Some(tag) = lit.language() {
            return Self::Tagged(tag);
        }
        let kind = match lit.datatype() {
            vocab::RDF_PLAIN_LITERAL => Self::Plain,
            vocab::RDF_XML_LITERAL => Self::Xml,
            vocab::OWL_RATIONAL => Self::Exact,
            vocab::OWL_REAL | vocab::RDF_LANG_STRING => Self::IllTyped,
            dt => match dt.strip_prefix(vocab::XSD) {
                Some("anyURI") => Self::Uri,
                Some("hexBinary") if lit.value().len().is_multiple_of(2) => Self::Hex,
                Some("hexBinary") => Self::IllTyped,
                Some("base64Binary") => Self::Base64,
                Some(local @ ("float" | "double")) => Self::Floating {
                    single: local == "float",
                },
                Some(local @ ("dateTime" | "dateTimeStamp")) => Self::Time {
                    stamp: local == "dateTimeStamp",
                },
                Some(
                    kind @ ("string" | "normalizedString" | "token" | "language" | "Name"
                    | "NCName" | "NMTOKEN"),
                ) => Self::String(kind),
                Some("boolean") => Self::Boolean,
                Some(local) if real_value_name(local) => Self::Exact,
                _ => Self::Unknown,
            },
        };
        if matches!(kind, Self::Exact | Self::Time { .. }) && lit.value().len() > MAX_DIGITS {
            Self::Large
        } else {
            kind
        }
    }
}

/// A spelling that represents its own value after validation.
pub(in super::super) enum BorrowedSpelling<'a> {
    String { kind: &'a str, text: &'a str },
    Xml(&'a str),
}

pub(in super::super) fn borrowed_spelling(lit: &Literal) -> Option<BorrowedSpelling<'_>> {
    let text = lit.value();
    match Decoder::for_literal(lit) {
        Decoder::Xml => Some(BorrowedSpelling::Xml(text)),
        Decoder::String(kind) => Some(BorrowedSpelling::String { kind, text }),
        Decoder::Plain => text.strip_suffix('@').map(|text| BorrowedSpelling::String {
            kind: "string",
            text,
        }),
        _ => None,
    }
}

// Validate borrowed XML text in bounded UTF-8 chunks.
pub(in super::super) fn valid_string<E>(
    kind: &str,
    text: &str,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<bool, E> {
    if kind == "language" {
        // A valid subtag has at most eight ASCII bytes. Reject an oversized
        // subtag without searching an unbounded string for the next '-'.
        let mut first = true;
        let mut len = 0;
        for (i, b) in text.bytes().enumerate() {
            if i != 0 && i.is_multiple_of(RANGE_POLL_STEP) {
                tick(RANGE_POLL_STEP)?;
            }
            if b == b'-' && len > 0 {
                first = false;
                len = 0;
            } else if len < 8 && (b.is_ascii_alphabetic() || (!first && b.is_ascii_digit())) {
                len += 1;
            } else {
                return Ok(false);
            }
        }
        return Ok(len != 0);
    }
    if (kind == "token" && (text.starts_with(' ') || text.ends_with(' ')))
        || (text.is_empty() && matches!(kind, "Name" | "NCName" | "NMTOKEN"))
    {
        return Ok(false);
    }
    let mut rest = text;
    while !rest.is_empty() {
        let (chunk, tail) = rest.split_at(rest.floor_char_boundary(RANGE_POLL_STEP));
        let valid = match kind {
            "string" => datatypes::xml_chars(chunk),
            "normalizedString" => datatypes::normalized(chunk),
            "token" => {
                datatypes::normalized(chunk)
                    && !chunk.contains("  ")
                    && !(chunk.ends_with(' ') && tail.starts_with(' '))
            }
            "Name" | "NCName" if rest.len() == text.len() => datatypes::name(chunk, kind == "Name"),
            _ => chunk
                .chars()
                .all(|c| datatypes::is_name_char(c) && (kind != "NCName" || c != ':')),
        };
        if !valid {
            return Ok(false);
        }
        if !tail.is_empty() {
            tick(chunk.len())?;
        }
        rest = tail;
    }
    Ok(true)
}

pub(in super::super) fn copy_text<E>(
    mut text: &str,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<String, E> {
    let mut copy = String::with_capacity(text.len());
    while !text.is_empty() {
        let (chunk, rest) = text.split_at(text.floor_char_boundary(RANGE_POLL_STEP));
        copy.push_str(chunk);
        if !rest.is_empty() {
            tick(chunk.len())?;
        }
        text = rest;
    }
    Ok(copy)
}

/// Also account for the final chunk when copying a retained range payload.
pub(super) fn copy_charged_text<E>(
    text: &str,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<String, E> {
    let mut remaining = text.len();
    let copy = copy_text(text, &mut |n| {
        remaining -= n;
        tick(n)
    })?;
    tick(remaining)?;
    Ok(copy)
}

/// Heap workspace for non-borrowed operands.
pub(in super::super) fn decoder_scratch<E>(
    lit: &Literal,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<usize, E> {
    let len = lit.value().len();
    Ok(match Decoder::for_literal(lit) {
        Decoder::Unknown
        | Decoder::Large
        | Decoder::IllTyped
        | Decoder::Boolean
        | Decoder::Floating { .. } => 0,
        Decoder::Hex => len / 2,
        Decoder::Base64 => len / 4 * 3,
        Decoder::Tagged(tag) => len.saturating_add(tag.len()),
        Decoder::Xml => len.saturating_add(
            sparkles_ontology::xml_literal::lexical_scratch_checked(lit.value(), tick)?,
        ),
        Decoder::Exact if datatypes::lexical(lit.datatype(), lit.value()) != Some(true) => 0,
        Decoder::Time { .. } if datatypes::date_time_parts(lit.value()).is_err() => 0,
        Decoder::Exact | Decoder::Time { .. } => {
            len.saturating_add(size_of::<Literal>() + lit.datatype().len())
        }
        Decoder::Plain => {
            plain_parts(lit.value(), tick)?.map_or(0, |(text, tag)| text.len() + tag.len())
        }
        Decoder::String(_) | Decoder::Uri => len,
    })
}

// Cold enumeration also owns the exact-number construction intermediates.
pub(in super::super) fn enumeration_scratch(lit: &Literal, decoder_bytes: usize) -> usize {
    if decoder_bytes != 0
        && matches!(
            Decoder::for_literal(lit),
            Decoder::Exact | Decoder::Time { .. }
        )
    {
        decoder_bytes.saturating_mul(16).saturating_add(1024)
    } else {
        decoder_bytes
    }
}

/// The value of a literal, or why the checker keeps it opaque.
pub fn of_literal(lit: &Literal) -> Result<DVal, Unsupported> {
    let decoder = Decoder::for_literal(lit);
    match decoder {
        Decoder::String("string") | Decoder::Uri => {
            let lex = lit.value();
            if !datatypes::xml_chars(lex) {
                return Err(Unsupported::IllTyped);
            }
            Ok(if matches!(decoder, Decoder::Uri) {
                DVal::Uri(lex.to_owned())
            } else {
                DVal::Str(lex.to_owned())
            })
        }
        Decoder::Hex | Decoder::Base64 | Decoder::Plain
            if datatypes::lexical(lit.datatype(), lit.value()) != Some(true) =>
        {
            Err(Unsupported::IllTyped)
        }
        Decoder::Tagged(_) if !datatypes::xml_chars(lit.value()) => Err(Unsupported::IllTyped),
        Decoder::Unknown => Err(Unsupported::Datatype(lit.datatype().to_owned())),
        Decoder::Large => Err(Unsupported::Large),
        Decoder::Xml => {
            if datatypes::lexical(lit.datatype(), lit.value()) != Some(true) {
                return Err(Unsupported::IllTyped);
            }
            datatypes::xml_literal_value(lit.value())
                .map(|form| DVal::Xml(form.into_owned()))
                .ok_or(Unsupported::Large)
        }
        Decoder::Time { stamp } => time_value(lit.value(), stamp),
        _ => decode_checked(decoder, lit, &mut |_| Ok::<_, std::convert::Infallible>(()))
            .unwrap_or_else(|never| match never {})
            .ok_or(Unsupported::IllTyped),
    }
}

fn time_value(lex: &str, stamp: bool) -> Result<DVal, Unsupported> {
    match date_time(lex)? {
        DVal::Time(_, None) if stamp => Err(Unsupported::IllTyped),
        v => Ok(v),
    }
}

/// Compare variable-size value payloads without an uninterruptible shared-prefix scan.
pub(in super::super) fn cmp_bytes_checked<E>(
    a: &[u8],
    b: &[u8],
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<Ordering, E> {
    let common = a.len().min(b.len());
    for (left, right) in a[..common]
        .chunks(RANGE_POLL_STEP)
        .zip(b[..common].chunks(RANGE_POLL_STEP))
    {
        tick(left.len())?;
        let order = left.cmp(right);
        if order != Ordering::Equal {
            return Ok(order);
        }
    }
    Ok(a.len().cmp(&b.len()))
}

pub(in super::super) fn eq_bytes_checked<E>(
    a: &[u8],
    b: &[u8],
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<bool, E> {
    Ok(a.len() == b.len() && cmp_bytes_checked(a, b, tick)? == Ordering::Equal)
}

impl DVal {
    /// Match derived Ord, including text before tag for Lang. Cross-family comparisons
    /// and scalar payloads need no unbounded byte comparison.
    pub(super) fn cmp_checked<E>(
        &self,
        other: &Self,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<Ordering, E> {
        match (self, other) {
            (Self::Str(a), Self::Str(b))
            | (Self::Uri(a), Self::Uri(b))
            | (Self::Xml(a), Self::Xml(b)) => cmp_bytes_checked(a.as_bytes(), b.as_bytes(), tick),
            (Self::Lang(a, at), Self::Lang(b, bt)) => {
                let order = cmp_bytes_checked(a.as_bytes(), b.as_bytes(), tick)?;
                if order.is_eq() {
                    cmp_bytes_checked(at.as_bytes(), bt.as_bytes(), tick)
                } else {
                    Ok(order)
                }
            }
            (Self::Hex(a), Self::Hex(b)) | (Self::B64(a), Self::B64(b)) => {
                cmp_bytes_checked(a, b, tick)
            }
            _ => Ok(self.cmp(other)),
        }
    }

    pub(super) fn copy_checked<E>(
        &self,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<Self, E> {
        fn copy_binary<E>(
            bytes: &[u8],
            tick: &mut impl FnMut(usize) -> Result<(), E>,
        ) -> Result<Vec<u8>, E> {
            let mut out = Vec::with_capacity(bytes.len());
            for chunk in bytes.chunks(RANGE_POLL_STEP) {
                tick(chunk.len())?;
                out.extend_from_slice(chunk);
            }
            Ok(out)
        }
        Ok(match self {
            Self::Str(s) => Self::Str(copy_charged_text(s, tick)?),
            Self::Uri(s) => Self::Uri(copy_charged_text(s, tick)?),
            Self::Xml(s) => Self::Xml(copy_charged_text(s, tick)?),
            Self::Lang(s, tag) => {
                Self::Lang(copy_charged_text(s, tick)?, copy_charged_text(tag, tick)?)
            }
            Self::Hex(bytes) => Self::Hex(copy_binary(bytes, tick)?),
            Self::B64(bytes) => Self::B64(copy_binary(bytes, tick)?),
            _ => self.clone(),
        })
    }

    pub(in super::super) fn eq_checked<E>(
        &self,
        other: &Self,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<bool, E> {
        match (self, other) {
            (Self::Str(a), Self::Str(b))
            | (Self::Uri(a), Self::Uri(b))
            | (Self::Xml(a), Self::Xml(b)) => eq_bytes_checked(a.as_bytes(), b.as_bytes(), tick),
            (Self::Lang(a, at), Self::Lang(b, bt)) => {
                Ok(eq_bytes_checked(at.as_bytes(), bt.as_bytes(), tick)?
                    && eq_bytes_checked(a.as_bytes(), b.as_bytes(), tick)?)
            }
            (Self::Hex(a), Self::Hex(b)) | (Self::B64(a), Self::B64(b)) => {
                eq_bytes_checked(a, b, tick)
            }
            _ => Ok(self == other),
        }
    }
}

fn xml_text_checked<E>(
    mut text: &str,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<Option<String>, E> {
    let mut value = String::with_capacity(text.len());
    while !text.is_empty() {
        let (chunk, rest) = text.split_at(text.floor_char_boundary(RANGE_POLL_STEP));
        tick(chunk.len())?;
        if !datatypes::xml_chars(chunk) {
            return Ok(None);
        }
        value.push_str(chunk);
        text = rest;
    }
    Ok(Some(value))
}

fn plain_parts<'a, E>(
    lex: &'a str,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<Option<(&'a str, &'a str)>, E> {
    let mut end = lex.len();
    while end > 0 {
        let start = end.saturating_sub(RANGE_POLL_STEP);
        let bytes = &lex.as_bytes()[start..end];
        tick(bytes.len())?;
        if let Some(i) = bytes.iter().rposition(|&b| b == b'@') {
            let at = start + i;
            return Ok(Some((&lex[..at], &lex[at + 1..])));
        }
        end = start;
    }
    Ok(None)
}

fn tagged_checked<E>(
    text: &str,
    tag: &str,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<Option<DVal>, E> {
    let Some(tag) = bcp47::lower_tag_checked(tag, tick)? else {
        return Ok(None);
    };
    Ok(xml_text_checked(text, tick)?.map(|text| DVal::Lang(text, tag)))
}

fn hex_checked<E>(
    lex: &str,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<Option<DVal>, E> {
    if !lex.len().is_multiple_of(2) {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(lex.len() / 2);
    for chunk in lex.as_bytes().chunks(RANGE_POLL_STEP) {
        tick(chunk.len())?;
        for pair in chunk.as_chunks::<2>().0 {
            let (Some(high), Some(low)) = (
                char::from(pair[0]).to_digit(16),
                char::from(pair[1]).to_digit(16),
            ) else {
                return Ok(None);
            };
            out.push((high * 16 + low) as u8);
        }
    }
    Ok(Some(DVal::Hex(out)))
}

fn base64_checked<E>(
    lex: &str,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<Option<DVal>, E> {
    let mut value = Vec::with_capacity(lex.len() / 4 * 3);
    let mut space = true;
    let (mut bits, mut count, mut padding) = (0u32, 0, 0);
    for chunk in lex.as_bytes().chunks(RANGE_POLL_STEP) {
        tick(chunk.len())?;
        for &byte in chunk {
            if byte == b' ' {
                if space {
                    return Ok(None);
                }
                space = true;
                continue;
            }
            space = false;
            let digit = match byte {
                b'A'..=b'Z' => byte - b'A',
                b'a'..=b'z' => byte - b'a' + 26,
                b'0'..=b'9' => byte - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                b'=' if count >= 2 => {
                    padding += 1;
                    0
                }
                _ => return Ok(None),
            };
            if padding != 0 && byte != b'=' {
                return Ok(None);
            }
            bits = (bits << 6) | u32::from(digit);
            count += 1;
            if count == 4 {
                if (padding == 2 && bits & 0xffff != 0) || (padding == 1 && bits & 0xff != 0) {
                    return Ok(None);
                }
                value.push((bits >> 16) as u8);
                if padding < 2 {
                    value.push((bits >> 8) as u8);
                }
                if padding == 0 {
                    value.push(bits as u8);
                }
                bits = 0;
                count = 0;
            }
        }
    }
    let valid = count == 0 && (!space || lex.is_empty());
    Ok(valid.then_some(DVal::B64(value)))
}

const RETAINED_DIGITS: usize = 800;

/// Retain enough significant digits to round the original spelling with Rust's float parser.
/// A binary64 rounding midpoint has at most 768 significant decimal digits, bounded by a
/// 54-bit numerator times 5^1075. Binary32 needs fewer. Keeping more than that and appending
/// a nonzero digit when the omitted tail is nonzero preserves the side of every midpoint.
fn long_float_value<E>(
    lex: &str,
    single: bool,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<Option<DVal>, E> {
    let negative = lex.starts_with('-');
    let bytes = lex.strip_prefix(['-', '+']).unwrap_or(lex).as_bytes();
    // Leave room for the sign, sticky digit and the bounded exponent suffix.
    let mut digits = [0u8; RETAINED_DIGITS + 9];
    let start = usize::from(negative);
    digits[0] = b'-';
    let (mut kept, mut integer, mut leading) = (0, 0i128, 0i128);
    let (mut point, mut seen_digit, mut sticky) = (false, false, false);
    let (mut exponent, mut exp_negative, mut exp_start, mut exp_digit) =
        (0i128, false, false, false);
    let mut in_exponent = false;
    for chunk in bytes.chunks(RANGE_POLL_STEP) {
        tick(chunk.len())?;
        for &byte in chunk {
            if in_exponent {
                if exp_start && matches!(byte, b'+' | b'-') {
                    exp_negative = byte == b'-';
                } else if byte.is_ascii_digit() {
                    // core::num::dec2flt stops accumulating after the first digit
                    // that takes the exponent to 65536 or higher, but consumes the rest.
                    if exponent < 0x10000 {
                        exponent = exponent * 10 + i128::from(byte - b'0');
                    }
                    exp_digit = true;
                } else {
                    return Ok(None);
                }
                exp_start = false;
            } else if byte.is_ascii_digit() {
                seen_digit = true;
                integer += (!point) as i128;
                if kept == 0 && byte == b'0' {
                    leading += 1;
                } else if kept < RETAINED_DIGITS {
                    digits[start + kept] = byte;
                    kept += 1;
                } else {
                    sticky |= byte != b'0';
                }
            } else if byte == b'.' && !point {
                point = true;
            } else if matches!(byte, b'e' | b'E') && seen_digit {
                in_exponent = true;
                exp_start = true;
            } else {
                return Ok(None);
            }
        }
    }
    if !seen_digit || (in_exponent && !exp_digit) {
        return Ok(None);
    }
    if kept == 0 {
        return Ok(Some(float_value(if negative { "-0" } else { "0" }, single)));
    }
    let mut end = start + kept;
    if sticky {
        digits[end] = b'1';
        end += 1;
    }
    let exponent = if exp_negative { -exponent } else { exponent };
    // Beyond these exponents the result is already zero or infinity.
    let exponent = exponent
        .saturating_add(integer - leading - kept as i128 - sticky as i128)
        .clamp(-10_000, 10_000);
    let mut tail = &mut digits[end..];
    write!(tail, "e{exponent}").expect("space for e-10000");
    let len = RETAINED_DIGITS + 9 - tail.len();
    let short = std::str::from_utf8(&digits[..len]).expect("ASCII float");
    Ok(Some(float_value(short, single)))
}

fn float_value(lex: &str, single: bool) -> DVal {
    if single {
        DVal::Float(float_key(special(lex).map_or_else(
            || lex.parse().expect("checked lexical form"),
            |f| f as f32,
        )))
    } else {
        DVal::Double(double_key(
            special(lex).unwrap_or_else(|| lex.parse().expect("checked lexical form")),
        ))
    }
}

/// Both callers obtain the same datatype identity. SWRL discards diagnostic details,
/// so refusing an unknown datatype here does not need an owned copy of its IRI.
pub(in super::super) fn of_literal_checked<E>(
    lit: &Literal,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<Option<DVal>, E> {
    decode_checked(Decoder::for_literal(lit), lit, tick)
}

fn decode_checked<E>(
    decoder: Decoder<'_>,
    lit: &Literal,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<Option<DVal>, E> {
    let lex = lit.value();
    Ok(match decoder {
        Decoder::Tagged(tag) => tagged_checked(lex, tag, tick)?,
        Decoder::Plain => match plain_parts(lex, tick)? {
            Some((text, "")) => xml_text_checked(text, tick)?.map(DVal::Str),
            Some((text, tag)) => tagged_checked(text, tag, tick)?,
            None => None,
        },
        Decoder::Uri => xml_text_checked(lex, tick)?.map(DVal::Uri),
        Decoder::Hex => hex_checked(lex, tick)?,
        Decoder::Base64 => base64_checked(lex, tick)?,
        Decoder::Floating { single } if lex.len() > MAX_DIGITS => {
            long_float_value(lex, single, tick)?
        }
        Decoder::Floating { single } => (datatypes::lexical(lit.datatype(), lex) == Some(true))
            .then(|| float_value(lex, single)),
        Decoder::Xml => {
            if sparkles_ontology::xml_literal::lexical_checked(lex, tick)? {
                Some(DVal::Xml(copy_text(lex, tick)?))
            } else {
                None
            }
        }
        Decoder::Time { stamp } => time_value(lex, stamp).ok(),
        Decoder::Exact | Decoder::Boolean
            if datatypes::lexical(lit.datatype(), lex) != Some(true) =>
        {
            None
        }
        Decoder::Exact => Some(DVal::Real(real_value(lit.datatype(), lex))),
        Decoder::String("string") => xml_text_checked(lex, tick)?.map(DVal::Str),
        Decoder::String(kind) => {
            if valid_string(kind, lex, tick)? {
                Some(DVal::Str(copy_text(lex, tick)?))
            } else {
                None
            }
        }
        Decoder::Boolean => Some(DVal::Bool(matches!(lex, "true" | "1"))),
        Decoder::IllTyped | Decoder::Large | Decoder::Unknown => None,
    })
}

pub(in super::super) fn float_from_key(key: u64) -> f32 {
    if key == NAN {
        return f32::NAN;
    }
    let key = key as u32;
    f32::from_bits(if key >> 31 == 0 {
        !key
    } else {
        key ^ (1 << 31)
    })
}

pub(in super::super) fn double_from_key(key: u64) -> f64 {
    if key == NAN {
        return f64::NAN;
    }
    f64::from_bits(if key >> 63 == 0 {
        !key
    } else {
        key ^ (1 << 63)
    })
}

#[cfg(test)]
#[test]
fn long_floating_lexicals_keep_midpoint_rounding() {
    let zeros = "0".repeat(MAX_DIGITS);
    let double = format!("{}double", vocab::XSD);
    let half_subnormal = BigInt::from(5u32).pow(1075);
    let cases = [
        (
            format!("{half_subnormal}{zeros}e-{}", 1075 + zeros.len()),
            0.0f64,
        ),
        (
            format!("{half_subnormal}{zeros}1e-{}", 1076 + zeros.len()),
            f64::from_bits(1),
        ),
        (format!("-0.{zeros}e+{zeros}32767"), -0.0),
        (format!("1{zeros}e-{}", zeros.len()), 1.0),
    ];
    for (lex, expected) in cases {
        let lit = Literal::typed(lex, &double);
        assert_eq!(
            of_literal_checked(&lit, &mut |_| Ok::<_, ()>(())).unwrap(),
            Some(DVal::Double(double_key(expected)))
        );
        assert_eq!(of_literal(&lit), Ok(DVal::Double(double_key(expected))));
    }
    let bad = Literal::typed(format!("1{zeros}e+"), &double);
    assert_eq!(
        of_literal_checked(&bad, &mut |_| Ok::<_, ()>(())).unwrap(),
        None
    );
}

#[cfg(test)]
#[test]
fn long_floats_agree_with_pinned_parser() {
    for (leading, exponent) in [
        (65_535, 65_536),
        (655_359, 655_360),
        (65_536, 655_360),
        (99_999, 100_000),
    ] {
        let zeros = "0".repeat(leading);
        for lex in [
            format!("0.{zeros}1e{exponent}"),
            format!("-0.{zeros}1e{exponent}"),
            format!("1{zeros}0e-{exponent}"),
        ] {
            for (kind, expected) in [
                ("float", DVal::Float(float_key(lex.parse::<f32>().unwrap()))),
                (
                    "double",
                    DVal::Double(double_key(lex.parse::<f64>().unwrap())),
                ),
            ] {
                let lit = Literal::typed(&lex, &format!("{}{kind}", vocab::XSD));
                assert_eq!(of_literal(&lit).unwrap(), expected);
                assert_eq!(
                    of_literal_checked(&lit, &mut |_| Ok::<_, ()>(())).unwrap(),
                    Some(expected)
                );
            }
        }
    }
}

#[cfg(test)]
#[test]
fn long_literals_across_chunk_boundaries() {
    // The final two data characters precede the boundary; the padding follows it.
    let mut b64 = "AAAA".repeat(RANGE_POLL_STEP / 4 - 1);
    b64.push_str(" A Q==");
    let mut binary = vec![0; 3 * (RANGE_POLL_STEP / 4 - 1)];
    binary.push(1);
    let text = format!("{}é", "a".repeat(RANGE_POLL_STEP - 1));
    let tag = format!("x{}", "-a".repeat(2 * RANGE_POLL_STEP));
    for (lit, expected) in [
        (
            Literal::typed(b64, &format!("{}base64Binary", vocab::XSD)),
            Some(DVal::B64(binary)),
        ),
        (
            Literal::typed(format!("{text}\u{0001}@en"), vocab::RDF_PLAIN_LITERAL),
            None,
        ),
        (
            Literal::typed(format!("{text}@{tag}"), vocab::RDF_PLAIN_LITERAL),
            Some(DVal::Lang(text, tag)),
        ),
    ] {
        assert_eq!(
            of_literal_checked(&lit, &mut |_| Ok::<_, ()>(())).unwrap(),
            expected
        );
        assert_eq!(of_literal(&lit).ok(), expected);
    }
}

#[cfg(test)]
#[test]
fn shared_decoder_rejects_malformed_lexicals_before_allocating_payload() {
    let tail = "a".repeat(64 << 10);
    let dtype = |local: &str| format!("{}{local}", vocab::XSD);
    let lexicals = [
        Literal::typed(format!("!{tail}AAA"), &dtype("base64Binary")),
        Literal::typed(format!("gg{tail}"), &dtype("hexBinary")),
        Literal::simple(format!("\u{1}{tail}")),
        Literal::typed(format!("\u{1}{tail}"), &dtype("anyURI")),
        Literal::typed(
            format!("\u{1}@x{}", "-a".repeat(tail.len())),
            vocab::RDF_PLAIN_LITERAL,
        ),
    ];
    for literal in lexicals {
        let (result, sample) = super::super::a1_probe_alloc::measure(|| of_literal(&literal));
        assert_eq!(result, Err(Unsupported::IllTyped));
        assert_eq!(sample.alloc_events + sample.realloc_events, 0, "{sample:?}");
    }
}
