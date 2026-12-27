//! PackStream version 1 (spec F29 §3.1).
//!
//! The decoder reads a complete message. It checks a declared length against the bytes
//! that are left before it allocates, limits the nesting and charges each value at its
//! size in memory. The encoder writes the shortest form of each value to a [`Sink`].

use std::collections::HashSet;
use std::sync::Arc;

/// The most levels that lists, dictionaries and structures nest.
pub const MAX_NESTING: u32 = 64;

/// A dictionary of more entries looks its keys up in a table.
const FEW: usize = 16;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Boolean(bool),
    Integer(i64),
    Float(f64),
    Bytes(Vec<u8>),
    String(Arc<str>),
    List(Vec<Value>),
    Dictionary(Vec<(Arc<str>, Value)>),
    Structure(Structure),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Structure {
    pub tag: u8,
    pub fields: Vec<Value>,
}

impl Value {
    pub fn string(s: impl Into<Arc<str>>) -> Value {
        Value::String(s.into())
    }

    /// The name of the type, for messages.
    pub fn kind(&self) -> &'static str {
        match self {
            Value::Null => "Null",
            Value::Boolean(_) => "Boolean",
            Value::Integer(_) => "Integer",
            Value::Float(_) => "Float",
            Value::Bytes(_) => "Bytes",
            Value::String(_) => "String",
            Value::List(_) => "List",
            Value::Dictionary(_) => "Dictionary",
            Value::Structure(_) => "Structure",
        }
    }

    pub fn encode(&self, out: &mut (impl Sink + ?Sized)) {
        match self {
            Value::Null => null(out),
            Value::Boolean(b) => boolean(out, *b),
            Value::Integer(n) => integer(out, *n),
            Value::Float(x) => float(out, *x),
            Value::Bytes(b) => bytes(out, b),
            Value::String(s) => string(out, s),
            Value::List(items) => {
                list(out, items.len());
                items.iter().for_each(|v| v.encode(out));
            }
            Value::Dictionary(entries) => dictionary_of(out, entries),
            Value::Structure(s) => {
                structure(out, s.tag, s.fields.len());
                s.fields.iter().for_each(|v| v.encode(out));
            }
        }
    }
}

/// Write a dictionary of these entries.
pub fn dictionary_of<K: AsRef<str>>(out: &mut (impl Sink + ?Sized), entries: &[(K, Value)]) {
    dictionary(out, entries.len());
    for (k, v) in entries {
        string(out, k.as_ref());
        v.encode(out);
    }
}

// --------------------------------------------------------------------- writing ------

/// Where encoded bytes go.
pub trait Sink {
    fn put(&mut self, bytes: &[u8]);

    /// Whether the value in hand is refused already, so that the rest of it need not be
    /// written.
    fn full(&self) -> bool {
        false
    }
}

impl Sink for Vec<u8> {
    fn put(&mut self, bytes: &[u8]) {
        self.extend_from_slice(bytes);
    }
}

/// The most elements or bytes that a header can declare.
pub const MAX_LENGTH: usize = u32::MAX as usize;

/// A header with a size: `tiny` holds up to 15 in its marker, and the others follow with
/// 8, 16 or 32 bits. The caller keeps `len` within [`MAX_LENGTH`].
fn sized(out: &mut (impl Sink + ?Sized), tiny: Option<u8>, markers: [u8; 3], len: usize) {
    debug_assert!(len <= MAX_LENGTH);
    match (tiny, len) {
        (Some(t), 0..=15) => out.put(&[t | len as u8]),
        (_, 0..=0xFF) => out.put(&[markers[0], len as u8]),
        (_, 0x100..=0xFFFF) => {
            let [a, b] = (len as u16).to_be_bytes();
            out.put(&[markers[1], a, b]);
        }
        _ => {
            let [a, b, c, d] = (len as u32).to_be_bytes();
            out.put(&[markers[2], a, b, c, d]);
        }
    }
}

pub fn null(out: &mut (impl Sink + ?Sized)) {
    out.put(&[0xC0]);
}

pub fn boolean(out: &mut (impl Sink + ?Sized), b: bool) {
    out.put(&[if b { 0xC3 } else { 0xC2 }]);
}

pub fn integer(out: &mut (impl Sink + ?Sized), n: i64) {
    if (-16..=127).contains(&n) {
        out.put(&[n as i8 as u8]);
    } else if let Ok(n) = i8::try_from(n) {
        out.put(&[0xC8, n as u8]);
    } else if let Ok(n) = i16::try_from(n) {
        let [a, b] = n.to_be_bytes();
        out.put(&[0xC9, a, b]);
    } else if let Ok(n) = i32::try_from(n) {
        let [a, b, c, d] = n.to_be_bytes();
        out.put(&[0xCA, a, b, c, d]);
    } else {
        out.put(&[0xCB]);
        out.put(&n.to_be_bytes());
    }
}

pub fn float(out: &mut (impl Sink + ?Sized), x: f64) {
    out.put(&[0xC1]);
    out.put(&x.to_be_bytes());
}

pub fn bytes(out: &mut (impl Sink + ?Sized), b: &[u8]) {
    sized(out, None, [0xCC, 0xCD, 0xCE], b.len());
    out.put(b);
}

pub fn string(out: &mut (impl Sink + ?Sized), s: &str) {
    sized(out, Some(0x80), [0xD0, 0xD1, 0xD2], s.len());
    out.put(s.as_bytes());
}

/// The header of a list, whose elements follow.
pub fn list(out: &mut (impl Sink + ?Sized), len: usize) {
    sized(out, Some(0x90), [0xD4, 0xD5, 0xD6], len);
}

/// The header of a dictionary, whose entries follow as a string and a value each.
pub fn dictionary(out: &mut (impl Sink + ?Sized), len: usize) {
    sized(out, Some(0xA0), [0xD8, 0xD9, 0xDA], len);
}

/// The header of a structure of at most 15 fields, which follow.
pub fn structure(out: &mut (impl Sink + ?Sized), tag: u8, fields: usize) {
    debug_assert!(fields <= 15);
    out.put(&[0xB0 | (fields as u8 & 0x0F), tag]);
}

// --------------------------------------------------------------------- reading ------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// the message ends inside a value, or a length is larger than what is left
    Truncated,
    /// bytes follow the message's structure
    Trailing,
    Marker(u8),
    Utf8,
    /// a dictionary key that is not a string
    Key,
    Duplicate,
    Depth,
    /// the message is not a structure
    NotAMessage,
    /// the account refused the memory of the decoded values
    Memory,
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecodeError::Truncated => f.write_str("the message ends inside a value"),
            DecodeError::Trailing => f.write_str("bytes follow the message"),
            DecodeError::Marker(m) => write!(f, "{m:02X} is not a PackStream marker"),
            DecodeError::Utf8 => f.write_str("a string is not UTF-8"),
            DecodeError::Key => f.write_str("a dictionary key is not a string"),
            DecodeError::Duplicate => f.write_str("a dictionary has a key twice"),
            DecodeError::Depth => write!(f, "values nest deeper than {MAX_NESTING} levels"),
            DecodeError::NotAMessage => f.write_str("the message is not a structure"),
            DecodeError::Memory => f.write_str("the message needs too much memory"),
        }
    }
}

/// Decode a message, which is one structure. `charge` admits memory before it is
/// allocated.
pub fn decode_message(
    message: &[u8],
    charge: &mut dyn FnMut(usize) -> bool,
) -> Result<Structure, DecodeError> {
    let (mut d, marker) = Decoder::new(message, charge)?;
    let out = d.structure(marker, 0)?;
    d.end()?;
    Ok(out)
}

/// Make the same checks and charges as [`decode_message`] without allocating anything.
/// Only a key that occurs twice is not noticed.
pub fn measure_message(
    message: &[u8],
    charge: &mut dyn FnMut(usize) -> bool,
) -> Result<(), DecodeError> {
    let (mut d, marker) = Decoder::new(message, charge)?;
    d.skip_structure(marker, 0)?;
    d.end()
}

struct Decoder<'a, 'c> {
    rest: &'a [u8],
    /// the least bytes that the open lists, dictionaries and structures still need
    owed: usize,
    charge: &'c mut dyn FnMut(usize) -> bool,
}

impl<'a, 'c> Decoder<'a, 'c> {
    /// A decoder of a message and the marker of its structure.
    fn new(
        message: &'a [u8],
        charge: &'c mut dyn FnMut(usize) -> bool,
    ) -> Result<(Self, u8), DecodeError> {
        match message {
            [marker @ 0xB0..=0xBF, rest @ ..] => {
                let owed = 0;
                Ok((Decoder { rest, owed, charge }, *marker))
            }
            [] => Err(DecodeError::Truncated),
            _ => Err(DecodeError::NotAMessage),
        }
    }

    fn end(&self) -> Result<(), DecodeError> {
        if self.rest.is_empty() {
            Ok(())
        } else {
            Err(DecodeError::Trailing)
        }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        let (head, rest) = self
            .rest
            .split_at_checked(n)
            .ok_or(DecodeError::Truncated)?;
        self.rest = rest;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let (head, rest) = self
            .rest
            .split_first_chunk::<N>()
            .ok_or(DecodeError::Truncated)?;
        self.rest = rest;
        Ok(*head)
    }

    /// The size after a marker, by the width that the marker's place in its group says.
    fn size(&mut self, width: u8) -> Result<usize, DecodeError> {
        Ok(match width {
            0 => usize::from(u8::from_be_bytes(self.array()?)),
            1 => usize::from(u16::from_be_bytes(self.array()?)),
            _ => usize::try_from(u32::from_be_bytes(self.array()?))
                .map_err(|_| DecodeError::Truncated)?,
        })
    }

    fn admit(&mut self, count: usize, each: usize) -> Result<(), DecodeError> {
        if (self.charge)(count.saturating_mul(each)) {
            Ok(())
        } else {
            Err(DecodeError::Memory)
        }
    }

    /// Check that a value of `n` elements of at least `least` bytes each can be complete.
    /// The bytes that its enclosing values need are not available to it, so that nested
    /// headers cannot each claim the same bytes.
    fn open(&mut self, n: usize, least: usize) -> Result<(), DecodeError> {
        let owed = n
            .checked_mul(least)
            .and_then(|n| n.checked_add(self.owed))
            .filter(|owed| *owed <= self.rest.len())
            .ok_or(DecodeError::Truncated)?;
        self.owed = owed;
        Ok(())
    }

    fn value(&mut self, level: u32) -> Result<Value, DecodeError> {
        let [marker] = self.array()?;
        Ok(match marker {
            0x00..=0x7F | 0xF0..=0xFF => Value::Integer(i64::from(marker as i8)),
            0x80..=0x8F => Value::String(self.text(usize::from(marker & 0x0F))?),
            0x90..=0x9F => self.list(usize::from(marker & 0x0F), level)?,
            0xA0..=0xAF => self.dictionary(usize::from(marker & 0x0F), level)?,
            0xB0..=0xBF => Value::Structure(self.structure(marker, level + 1)?),
            0xC0 => Value::Null,
            0xC1 => Value::Float(f64::from_be_bytes(self.array()?)),
            0xC2 => Value::Boolean(false),
            0xC3 => Value::Boolean(true),
            0xC8 => Value::Integer(i64::from(i8::from_be_bytes(self.array()?))),
            0xC9 => Value::Integer(i64::from(i16::from_be_bytes(self.array()?))),
            0xCA => Value::Integer(i64::from(i32::from_be_bytes(self.array()?))),
            0xCB => Value::Integer(i64::from_be_bytes(self.array()?)),
            0xCC..=0xCE => {
                let n = self.size(marker - 0xCC)?;
                Value::Bytes(self.open_bytes(n)?.to_vec())
            }
            0xD0..=0xD2 => {
                let n = self.size(marker - 0xD0)?;
                Value::String(self.text(n)?)
            }
            0xD4..=0xD6 => {
                let n = self.size(marker - 0xD4)?;
                self.list(n, level)?
            }
            0xD8..=0xDA => {
                let n = self.size(marker - 0xD8)?;
                self.dictionary(n, level)?
            }
            m => return Err(DecodeError::Marker(m)),
        })
    }

    /// Read past a value with the checks and charges of [`Decoder::value`].
    fn skip(&mut self, level: u32) -> Result<(), DecodeError> {
        let [marker] = self.array()?;
        match marker {
            0x00..=0x7F | 0xF0..=0xFF | 0xC0 | 0xC2 | 0xC3 => {}
            0x80..=0x8F => {
                self.open_text(usize::from(marker & 0x0F))?;
            }
            0x90..=0x9F => self.skip_list(usize::from(marker & 0x0F), level)?,
            0xA0..=0xAF => self.skip_dictionary(usize::from(marker & 0x0F), level)?,
            0xB0..=0xBF => self.skip_structure(marker, level + 1)?,
            0xC8 => {
                self.array::<1>()?;
            }
            0xC9 => {
                self.array::<2>()?;
            }
            0xCA => {
                self.array::<4>()?;
            }
            0xC1 | 0xCB => {
                self.array::<8>()?;
            }
            0xCC..=0xCE => {
                let n = self.size(marker - 0xCC)?;
                self.open_bytes(n)?;
            }
            0xD0..=0xD2 => {
                let n = self.size(marker - 0xD0)?;
                self.open_text(n)?;
            }
            0xD4..=0xD6 => {
                let n = self.size(marker - 0xD4)?;
                self.skip_list(n, level)?;
            }
            0xD8..=0xDA => {
                let n = self.size(marker - 0xD8)?;
                self.skip_dictionary(n, level)?;
            }
            m => return Err(DecodeError::Marker(m)),
        }
        Ok(())
    }

    fn skip_list(&mut self, n: usize, level: u32) -> Result<(), DecodeError> {
        self.open_list(n, level)?;
        for _ in 0..n {
            self.owed -= 1;
            self.skip(level + 1)?;
        }
        Ok(())
    }

    fn skip_dictionary(&mut self, n: usize, level: u32) -> Result<(), DecodeError> {
        self.open_dictionary(n, level)?;
        for _ in 0..n {
            self.owed -= 2;
            self.open_key()?;
            self.skip(level + 1)?;
        }
        Ok(())
    }

    fn skip_structure(&mut self, marker: u8, level: u32) -> Result<(), DecodeError> {
        let (_, n) = self.open_structure(marker, level)?;
        for _ in 0..n {
            self.owed -= 1;
            self.skip(level)?;
        }
        Ok(())
    }

    // Each `open_` function checks and charges a value before anything is allocated for
    // it, whether the value is then kept or only measured.

    fn open_bytes(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        let bytes = self.take(n)?;
        self.admit(n, 1)?;
        Ok(bytes)
    }

    fn open_text(&mut self, n: usize) -> Result<&'a str, DecodeError> {
        let text = std::str::from_utf8(self.take(n)?).map_err(|_| DecodeError::Utf8)?;
        // the text and the counts of its owners
        self.admit(1, n + 2 * size_of::<usize>())?;
        Ok(text)
    }

    fn open_key(&mut self) -> Result<&'a str, DecodeError> {
        let [marker] = self.array()?;
        let n = match marker {
            0x80..=0x8F => usize::from(marker & 0x0F),
            0xD0..=0xD2 => self.size(marker - 0xD0)?,
            _ => return Err(DecodeError::Key),
        };
        self.open_text(n)
    }

    fn open_list(&mut self, n: usize, level: u32) -> Result<(), DecodeError> {
        if level >= MAX_NESTING {
            return Err(DecodeError::Depth);
        }
        self.open(n, 1)?;
        self.admit(n, size_of::<Value>())
    }

    fn open_dictionary(&mut self, n: usize, level: u32) -> Result<(), DecodeError> {
        if level >= MAX_NESTING {
            return Err(DecodeError::Depth);
        }
        self.open(n, 2)?;
        self.admit(n, size_of::<(Arc<str>, Value)>())?;
        if n > FEW {
            // the table of its keys
            self.admit(n, 2 * (size_of::<Arc<str>>() + 1))?;
        }
        Ok(())
    }

    /// The tag and the number of fields of a structure.
    fn open_structure(&mut self, marker: u8, level: u32) -> Result<(u8, usize), DecodeError> {
        if level > MAX_NESTING {
            return Err(DecodeError::Depth);
        }
        let n = usize::from(marker & 0x0F);
        let [tag] = self.array()?;
        self.open(n, 1)?;
        self.admit(n, size_of::<Value>())?;
        Ok((tag, n))
    }

    fn text(&mut self, n: usize) -> Result<Arc<str>, DecodeError> {
        Ok(self.open_text(n)?.into())
    }

    fn list(&mut self, n: usize, level: u32) -> Result<Value, DecodeError> {
        self.open_list(n, level)?;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            self.owed -= 1;
            out.push(self.value(level + 1)?);
        }
        Ok(Value::List(out))
    }

    fn dictionary(&mut self, n: usize, level: u32) -> Result<Value, DecodeError> {
        self.open_dictionary(n, level)?;
        let mut out: Vec<(Arc<str>, Value)> = Vec::with_capacity(n);
        let mut seen = HashSet::new();
        if n > FEW {
            seen.reserve(n);
        }
        for _ in 0..n {
            self.owed -= 2;
            let key: Arc<str> = self.open_key()?.into();
            let twice = if n > FEW {
                !seen.insert(key.clone())
            } else {
                out.iter().any(|(k, _)| *k == key)
            };
            if twice {
                return Err(DecodeError::Duplicate);
            }
            out.push((key, self.value(level + 1)?));
        }
        Ok(Value::Dictionary(out))
    }

    /// The structure of a marker already read. `level` is that of its fields.
    fn structure(&mut self, marker: u8, level: u32) -> Result<Structure, DecodeError> {
        let (tag, n) = self.open_structure(marker, level)?;
        let mut fields = Vec::with_capacity(n);
        for _ in 0..n {
            self.owed -= 1;
            fields.push(self.value(level)?);
        }
        Ok(Structure { tag, fields })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn encoded(v: &Value) -> Vec<u8> {
        let mut out = Vec::new();
        v.encode(&mut out);
        out
    }

    /// Decode one value as the only field of a message.
    fn decoded(bytes: &[u8]) -> Result<Value, DecodeError> {
        let mut message = vec![0xB1, 0x01];
        message.extend_from_slice(bytes);
        decode_message(&message, &mut |_| true).map(|mut s| s.fields.remove(0))
    }

    fn hex(s: &str) -> Vec<u8> {
        s.split_whitespace()
            .map(|b| u8::from_str_radix(b, 16).unwrap())
            .collect()
    }

    /// Nested headers that each claim every byte that is left would otherwise take memory
    /// for each level.
    #[test]
    fn nested_headers_share_the_bytes_they_claim() {
        let list = |claim: u32| [&[0xD6][..], &claim.to_be_bytes()].concat();
        let dictionary = |claim: u32| [&[0xDA][..], &claim.to_be_bytes(), &[0x80]].concat();
        let structure = |_| vec![0xBF, 0x01];
        let headers: [&dyn Fn(u32) -> Vec<u8>; 3] = [&list, &dictionary, &structure];
        for header in headers {
            let mut message = vec![0xB1, 0x01];
            for level in 0..60 {
                message.extend(header(5000 - level * 10));
            }
            message.resize(12_000, 0xC0);
            let mut asked = 0;
            let _ = decode_message(&message, &mut |n| {
                asked += n;
                true
            });
            assert!(asked <= message.len() * 64, "{asked}");
        }
        // a list that is as long as its message still decodes
        let mut message = vec![0xB1, 0x01, 0xD5, 0x01, 0x00];
        message.resize(5 + 256, 0xC0);
        assert!(decode_message(&message, &mut |_| true).is_ok());
    }

    /// The byte examples of the PackStream documentation.
    #[test]
    fn documented_encodings() {
        let text = |s: &str| Value::string(s);
        for (value, bytes) in [
            (Value::Null, "C0"),
            (Value::Boolean(true), "C3"),
            (Value::Boolean(false), "C2"),
            (Value::Integer(42), "2A"),
            (Value::Integer(-16), "F0"),
            (Value::Integer(-17), "C8 EF"),
            (Value::Integer(-128), "C8 80"),
            (Value::Integer(128), "C9 00 80"),
            (Value::Integer(1234), "C9 04 D2"),
            (Value::Integer(-32_769), "CA FF FF 7F FF"),
            (Value::Integer(i64::MIN), "CB 80 00 00 00 00 00 00 00"),
            (Value::Integer(i64::MAX), "CB 7F FF FF FF FF FF FF FF"),
            (Value::Float(1.23), "C1 3F F3 AE 14 7A E1 47 AE"),
            (Value::Bytes(vec![]), "CC 00"),
            (Value::Bytes(vec![1, 2, 3]), "CC 03 01 02 03"),
            (text(""), "80"),
            (text("A"), "81 41"),
            (
                text("Größenmaßstäbe"),
                "D0 12 47 72 C3 B6 C3 9F 65 6E 6D 61 C3 9F 73 74 C3 A4 62 65",
            ),
            (Value::List(vec![]), "90"),
            (
                Value::List(vec![1, 2, 3].into_iter().map(Value::Integer).collect()),
                "93 01 02 03",
            ),
            (
                Value::List(vec![Value::Integer(1), Value::Float(2.0), text("three")]),
                "93 01 C1 40 00 00 00 00 00 00 00 85 74 68 72 65 65",
            ),
            (Value::Dictionary(vec![]), "A0"),
            (
                Value::Dictionary(vec![("one".into(), text("eins"))]),
                "A1 83 6F 6E 65 84 65 69 6E 73",
            ),
        ] {
            assert_eq!(encoded(&value), hex(bytes), "{value:?}");
            assert_eq!(decoded(&hex(bytes)).unwrap(), value);
        }
        // forty elements need a size of their own
        let forty = Value::List((1..=40).map(Value::Integer).collect());
        assert_eq!(encoded(&forty)[..2], [0xD4, 0x28]);
        let long = encoded(&text(&"x".repeat(70_000)));
        assert_eq!(long[..5], [0xD2, 0, 1, 0x11, 0x70]);
    }

    #[test]
    fn longer_encodings_are_read() {
        for (bytes, value) in [
            ("C8 2A", Value::Integer(42)),
            ("C9 00 2A", Value::Integer(42)),
            ("CB 00 00 00 00 00 00 00 2A", Value::Integer(42)),
            ("D0 01 41", Value::string("A")),
            ("D2 00 00 00 01 41", Value::string("A")),
            ("D6 00 00 00 01 C0", Value::List(vec![Value::Null])),
            (
                "D9 00 01 81 41 C0",
                Value::Dictionary(vec![("A".into(), Value::Null)]),
            ),
        ] {
            assert_eq!(decoded(&hex(bytes)).unwrap(), value, "{bytes}");
        }
    }

    #[test]
    fn malformed_values_are_refused() {
        for (bytes, error) in [
            ("", DecodeError::Truncated),
            ("C9 00", DecodeError::Truncated),
            ("C1 00 00", DecodeError::Truncated),
            ("82 41", DecodeError::Truncated),
            ("D2 FF FF FF FF 41", DecodeError::Truncated),
            ("CE FF FF FF FF 41", DecodeError::Truncated),
            ("D6 FF FF FF FF C0", DecodeError::Truncated),
            ("DA FF FF FF FF C0", DecodeError::Truncated),
            ("92 C0", DecodeError::Truncated),
            ("B2 4E C0", DecodeError::Truncated),
            ("B0", DecodeError::Truncated),
            ("81 FF", DecodeError::Utf8),
            ("A1 01 C0", DecodeError::Key),
            ("A1 C0 C0", DecodeError::Key),
            ("A2 81 41 C0 81 41 C0", DecodeError::Duplicate),
            ("C4", DecodeError::Marker(0xC4)),
            ("CF", DecodeError::Marker(0xCF)),
            ("D3", DecodeError::Marker(0xD3)),
            ("D7", DecodeError::Marker(0xD7)),
            ("DC 01 41 C0", DecodeError::Marker(0xDC)),
            ("EF", DecodeError::Marker(0xEF)),
            ("C0 C0", DecodeError::Trailing),
        ] {
            assert_eq!(decoded(&hex(bytes)), Err(error), "{bytes}");
        }
        let none = &mut |_: usize| true;
        assert_eq!(decode_message(&[], none), Err(DecodeError::Truncated));
        assert_eq!(decode_message(&[0xC0], none), Err(DecodeError::NotAMessage));
        assert_eq!(decode_message(&[0xB0], none), Err(DecodeError::Truncated));
    }

    /// A long dictionary finds a key that occurs twice through its table.
    #[test]
    fn duplicates_are_found_in_long_dictionaries() {
        let mut entries: Vec<(Arc<str>, Value)> = (0..100)
            .map(|i| (i.to_string().into(), Value::Null))
            .collect();
        let good = Value::Dictionary(entries.clone());
        assert_eq!(decoded(&encoded(&good)).unwrap(), good);
        entries.push(("7".into(), Value::Null));
        assert_eq!(
            decoded(&encoded(&Value::Dictionary(entries))),
            Err(DecodeError::Duplicate)
        );
    }

    #[test]
    fn nesting_is_limited() {
        for open in [&[0x91][..], &[0xA1, 0x81, 0x41], &[0xB1, 0x4E]] {
            let nested = |levels: usize| {
                let mut bytes = open.repeat(levels);
                bytes.push(0xC0);
                bytes
            };
            decoded(&nested(64)).unwrap();
            assert_eq!(decoded(&nested(65)), Err(DecodeError::Depth));
            assert_eq!(decoded(&nested(1 << 20)), Err(DecodeError::Depth));
        }
    }

    #[test]
    fn protocol_limits_mixed_containers_and_reserved_markers() {
        // The outer message does not count. Every nested container shares one budget.
        let containers = [&[0x91][..], &[0xA1, 0x81, b'k'], &[0xB1, 0x4E]];
        for start in 0..containers.len() {
            let mut message = vec![0xB1, 0x01];
            for header in containers
                .iter()
                .cycle()
                .skip(start)
                .take(MAX_NESTING as usize)
            {
                message.extend_from_slice(header);
            }
            let at = message.len();
            message.push(0xC0);
            decode_message(&message, &mut |_| true).unwrap();
            measured_as_decoded(&message);
            for marker in [0xC4, 0xCF, 0xDF] {
                message[at] = marker;
                assert_eq!(
                    decode_message(&message, &mut |_| true),
                    Err(DecodeError::Marker(marker))
                );
                measured_as_decoded(&message);
            }
            message.truncate(at);
            message.extend_from_slice(containers[start]);
            message.push(0xC0);
            assert_eq!(
                decode_message(&message, &mut |_| true),
                Err(DecodeError::Depth)
            );
            measured_as_decoded(&message);
        }
    }

    /// Nothing is allocated for a length that the message cannot hold, and what it can
    /// hold is charged at its size in memory.
    #[test]
    fn memory_is_charged_before_it_is_allocated() {
        let charged = |bytes: &[u8], limit: usize| {
            let mut message = vec![0xB1, 0x01];
            message.extend_from_slice(bytes);
            let mut total = 0;
            let out = decode_message(&message, &mut |n| {
                total += n;
                total <= limit
            });
            (out.map(|_| ()), total)
        };
        let own = size_of::<Value>();
        let (out, total) = charged(&hex("D6 FF FF FF FF C0"), usize::MAX);
        assert_eq!((out, total), (Err(DecodeError::Truncated), own));
        let mut nulls = hex("D5 03 E8");
        nulls.extend([0xC0; 1000]);
        let (out, total) = charged(&nulls, usize::MAX);
        assert_eq!((out, total), (Ok(()), own + 1000 * own));
        assert_eq!(charged(&nulls, 10_000).0, Err(DecodeError::Memory));
    }

    /// Measuring a message finds the errors and the memory of decoding it.
    fn measured_as_decoded(message: &[u8]) {
        let (mut decoded, mut measured) = (0, 0);
        let out = decode_message(message, &mut |n| {
            decoded += n;
            true
        });
        let measure = measure_message(message, &mut |n| {
            measured += n;
            true
        });
        if out != Err(DecodeError::Duplicate) {
            assert_eq!((measure, measured), (out.map(|_| ()), decoded));
        }
    }

    #[test]
    fn a_long_dictionary_is_measured_as_decoded() {
        let entries = (0..100).map(|i| (Arc::from(i.to_string()), Value::Null));
        let mut message = vec![0xB1, 0x01];
        Value::Dictionary(entries.collect()).encode(&mut message);
        measured_as_decoded(&message);
    }

    fn value() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::Boolean),
            any::<i64>().prop_map(Value::Integer),
            (-200i64..200).prop_map(Value::Integer),
            any::<f64>()
                .prop_filter("equal to itself", |x| !x.is_nan())
                .prop_map(Value::Float),
            prop::collection::vec(any::<u8>(), 0..300).prop_map(Value::Bytes),
            ".{0,40}".prop_map(Value::string),
        ];
        leaf.prop_recursive(5, 200, 20, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..20).prop_map(Value::List),
                prop::collection::btree_map(".{0,6}", inner.clone(), 0..20).prop_map(|m| {
                    Value::Dictionary(m.into_iter().map(|(k, v)| (k.into(), v)).collect())
                }),
                (any::<u8>(), prop::collection::vec(inner, 0..15))
                    .prop_map(|(tag, fields)| Value::Structure(Structure { tag, fields })),
            ]
        })
    }

    proptest! {
        #[test]
        fn every_value_survives_a_round_trip(v in value()) {
            let bytes = encoded(&v);
            measured_as_decoded(&[&[0xB1, 0x01], &bytes[..]].concat());
            prop_assert_eq!(decoded(&bytes).unwrap(), v);
        }

        #[test]
        fn no_input_panics(bytes in prop::collection::vec(any::<u8>(), 0..200)) {
            measured_as_decoded(&bytes);
            measured_as_decoded(&[&[0xB1, 0x01], &bytes[..]].concat());
        }
    }
}
