//! Data values compared by identity, and the value of a literal.
//!
//! Identity is what cardinalities and functional data properties count (Structural
//! Specification §9.3.6), so `+0` and `-0` of the floating-point datatypes are two
//! values and two date-times with the same instant and different offsets are two values
//! (§4.2 and §4.7). The order that facets use is kept beside identity in the range
//! normal forms.

use super::bcp47;
use super::sets::Rat;
use crate::datatypes;
use crate::model::Literal;
use crate::vocab;
use num_bigint::BigInt;
use num_traits::Num;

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
                DVal::Str(s) | DVal::Uri(s) | DVal::Xml(s) => s.len(),
                DVal::Lang(s, t) => s.len() + t.len(),
                DVal::Hex(b) | DVal::B64(b) => b.len(),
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

fn real_value(dt: &str, lex: &str) -> Option<Rat> {
    if dt == vocab::OWL_RATIONAL {
        let (n, d) = lex.split_once('/')?;
        return Some(Rat::new(integer(n), integer(d)));
    }
    let l = dt.strip_prefix(vocab::XSD)?;
    if !real_value_name(l) {
        return None;
    }
    match l {
        "decimal" => Some(decimal(lex)),
        "integer" | "nonNegativeInteger" | "nonPositiveInteger" | "positiveInteger"
        | "negativeInteger" | "long" | "int" | "short" | "byte" | "unsignedLong"
        | "unsignedInt" | "unsignedShort" | "unsignedByte" => Some(Rat::int(integer(lex))),
        _ => None,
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

fn hex(lex: &str) -> Vec<u8> {
    lex.as_bytes()
        .chunks(2)
        .map(|c| u8::from_str_radix(std::str::from_utf8(c).expect("ascii"), 16).expect("hex"))
        .collect()
}

fn base64(lex: &str) -> Vec<u8> {
    let mut bits = 0u32;
    let mut n = 0;
    let mut out = Vec::new();
    for b in lex.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        bits = bits << 6 | u32::from(v);
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
            bits &= (1 << n) - 1;
        }
    }
    out
}

/// The longest lexical form of a number or a date-time that the checker reads exactly.
/// A longer one makes the axioms that use it used in part, which bounds the cost of the
/// exact arithmetic on it.
pub const MAX_DIGITS: usize = 4096;

/// A string with a language tag, when the string is of XML characters and the tag is a
/// well-formed language tag (RDF 1.1 §3.3 and BCP 47).
fn tagged(text: &str, tag: &str) -> Result<DVal, Unsupported> {
    if datatypes::xml_chars(text) && bcp47::well_formed(tag) {
        Ok(DVal::Lang(text.to_string(), tag.to_ascii_lowercase()))
    } else {
        Err(Unsupported::IllTyped)
    }
}

/// The value of a literal, or why the checker keeps it opaque.
pub fn of_literal(l: &Literal) -> Result<DVal, Unsupported> {
    let lex = l.value();
    if let Some(tag) = l.language() {
        return tagged(lex, tag);
    }
    let dt = l.datatype();
    let numeric = dt == vocab::OWL_RATIONAL
        || dt
            .strip_prefix(vocab::XSD)
            .is_some_and(|l| matches!(l, "dateTime" | "dateTimeStamp") || real_value_name(l));
    if numeric && lex.len() > MAX_DIGITS {
        return Err(Unsupported::Large);
    }
    if dt == vocab::RDF_XML_LITERAL {
        // the value is the exclusive canonical form (RDF Concepts 2004 §5.1)
        if datatypes::lexical(dt, lex) != Some(true) {
            return Err(Unsupported::IllTyped);
        }
        return datatypes::xml_literal_value(lex)
            .map(|form| DVal::Xml(form.into_owned()))
            .ok_or(Unsupported::Large);
    }
    let local = dt.strip_prefix(vocab::XSD).unwrap_or("");
    if matches!(local, "dateTime" | "dateTimeStamp") {
        // checked here, since `datatypes::lexical` refuses fractions of a second past
        // eighteen digits, which XML Schema 1.1 allows
        return match date_time(lex)? {
            DVal::Time(_, None) if local == "dateTimeStamp" => Err(Unsupported::IllTyped),
            v => Ok(v),
        };
    }
    match datatypes::lexical(dt, lex) {
        None => return Err(Unsupported::Datatype(dt.to_string())),
        Some(false) => return Err(Unsupported::IllTyped),
        Some(true) => {}
    }
    if dt == vocab::RDF_PLAIN_LITERAL {
        let (text, tag) = lex.rsplit_once('@').ok_or(Unsupported::IllTyped)?;
        return if tag.is_empty() {
            Ok(DVal::Str(text.to_string()))
        } else {
            tagged(text, tag)
        };
    }
    if dt == vocab::RDF_LANG_STRING {
        // a langString without a tag has no value
        return Err(Unsupported::IllTyped);
    }
    if let Some(q) = real_value(dt, lex) {
        return Ok(DVal::Real(q));
    }
    Ok(match local {
        "string" | "normalizedString" | "token" | "language" | "Name" | "NCName" | "NMTOKEN" => {
            DVal::Str(lex.to_string())
        }
        "boolean" => DVal::Bool(matches!(lex, "true" | "1")),
        "double" => DVal::Double(double_key(
            special(lex).unwrap_or_else(|| lex.parse().expect("checked lexical form")),
        )),
        "float" => DVal::Float(float_key(match special(lex) {
            Some(f) => f as f32,
            None => lex.parse().expect("checked lexical form"),
        })),
        "anyURI" => DVal::Uri(lex.to_string()),
        "hexBinary" => DVal::Hex(hex(lex)),
        "base64Binary" => DVal::B64(base64(lex)),
        _ => return Err(Unsupported::Datatype(dt.to_string())),
    })
}
