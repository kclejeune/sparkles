//! A reader for the DER structures of certificates and CRLs. It decodes what rustls has
//! already verified, so it is small, borrows its input and refuses what it does not
//! understand.

use std::fmt;

/// A structure that is not the DER this crate expects, and where it was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Malformed(pub &'static str);

impl fmt::Display for Malformed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "malformed {}", self.0)
    }
}

impl std::error::Error for Malformed {}

pub(crate) const BOOLEAN: u8 = 0x01;
pub(crate) const INTEGER: u8 = 0x02;
pub(crate) const BIT_STRING: u8 = 0x03;
pub(crate) const OCTET_STRING: u8 = 0x04;
pub(crate) const OID: u8 = 0x06;
pub(crate) const SEQUENCE: u8 = 0x30;
pub(crate) const SET: u8 = 0x31;
const UTC_TIME: u8 = 0x17;
const GENERALIZED_TIME: u8 = 0x18;

/// A context-specific, constructed tag: `[n] EXPLICIT`.
pub(crate) const fn explicit(n: u8) -> u8 {
    0xa0 | n
}

/// One element: its tag, its contents, and the whole encoding.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Tlv<'a> {
    pub tag: u8,
    pub value: &'a [u8],
    pub raw: &'a [u8],
}

/// Reads the elements of a constructed value one after another.
#[derive(Clone, Copy)]
pub(crate) struct Reader<'a> {
    rest: &'a [u8],
    what: &'static str,
}

impl<'a> Reader<'a> {
    /// `what` names the structure in errors.
    pub fn new(rest: &'a [u8], what: &'static str) -> Reader<'a> {
        Reader { rest, what }
    }

    pub fn err(&self) -> Malformed {
        Malformed(self.what)
    }

    pub fn is_empty(&self) -> bool {
        self.rest.is_empty()
    }

    fn read(&self) -> Option<(Tlv<'a>, &'a [u8])> {
        let b = self.rest;
        let (&tag, &first) = (b.first()?, b.get(1)?);
        // multi-byte tags do not occur in the structures read here
        if tag & 0x1f == 0x1f {
            return None;
        }
        let (len, header) = if first < 0x80 {
            (usize::from(first), 2)
        } else {
            let n = usize::from(first & 0x7f);
            let bytes = b.get(2..2 + n)?;
            // no indefinite length, no padded length
            if n == 0 || n > 4 || bytes[0] == 0 {
                return None;
            }
            let len = bytes.iter().fold(0usize, |l, &x| l << 8 | usize::from(x));
            if len < 0x80 {
                return None;
            }
            (len, 2 + n)
        };
        let end = header.checked_add(len)?;
        let raw = b.get(..end)?;
        let value = &raw[header..];
        Some((Tlv { tag, value, raw }, &b[end..]))
    }

    /// The next element, of any tag.
    pub fn any(&mut self) -> Result<Tlv<'a>, Malformed> {
        let (tlv, rest) = self.read().ok_or(self.err())?;
        self.rest = rest;
        Ok(tlv)
    }

    /// The next element, which must have `tag`.
    pub fn expect(&mut self, tag: u8) -> Result<Tlv<'a>, Malformed> {
        let t = self.any()?;
        if t.tag == tag { Ok(t) } else { Err(self.err()) }
    }

    /// The next element when it has `tag`.
    pub fn optional(&mut self, tag: u8) -> Result<Option<Tlv<'a>>, Malformed> {
        if self.rest.first() == Some(&tag) {
            self.any().map(Some)
        } else {
            Ok(None)
        }
    }

    /// The elements of the next constructed element, which must have `tag`.
    pub fn enter(&mut self, tag: u8) -> Result<Reader<'a>, Malformed> {
        Ok(Reader::new(self.expect(tag)?.value, self.what))
    }
}

/// The dotted form of an object identifier's contents.
pub(crate) fn oid(value: &[u8]) -> Option<String> {
    let mut arcs = Vec::new();
    let mut arc = 0u64;
    let mut open = false;
    for &b in value {
        if !open && b == 0x80 || arc > u64::MAX >> 7 {
            return None;
        }
        arc = arc << 7 | u64::from(b & 0x7f);
        open = b & 0x80 != 0;
        if !open {
            arcs.push(arc);
            arc = 0;
        }
    }
    if open || arcs.is_empty() {
        return None;
    }
    let first = (arcs[0] / 40).min(2);
    let mut s = format!("{first}.{}", arcs[0] - 40 * first);
    for a in &arcs[1..] {
        s.push('.');
        s.push_str(&a.to_string());
    }
    Some(s)
}

/// Whether `s` is a dotted object identifier.
pub fn is_oid(s: &str) -> bool {
    let arcs: Vec<&str> = s.split('.').collect();
    arcs.len() >= 2
        && matches!(arcs[0], "0" | "1" | "2")
        && arcs.iter().all(|a| {
            !a.is_empty()
                && a.bytes().all(|b| b.is_ascii_digit())
                && (a.len() == 1 || !a.starts_with('0'))
                && a.parse::<u64>().is_ok()
        })
}

/// The text of an ASN.1 string type, `None` for another type or invalid contents.
pub(crate) fn text(t: Tlv<'_>) -> Option<String> {
    match t.tag {
        // UTF8String
        0x0c => std::str::from_utf8(t.value).ok().map(str::to_string),
        // NumericString, PrintableString, TeletexString, IA5String, VisibleString,
        // GeneralString: only their ASCII part is unambiguous
        0x12 | 0x13 | 0x14 | 0x16 | 0x1a | 0x1b => ascii(t.value),
        // BMPString
        0x1e if t.value.len().is_multiple_of(2) => {
            let units: Vec<u16> = t
                .value
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes(*c))
                .collect();
            String::from_utf16(&units).ok()
        }
        _ => None,
    }
}

pub(crate) fn ascii(b: &[u8]) -> Option<String> {
    b.is_ascii()
        .then(|| String::from_utf8_lossy(b).into_owned())
}

/// Unix seconds of a `Time` (UTCTime or GeneralizedTime in the forms RFC 5280 allows).
pub(crate) fn time(t: Tlv<'_>) -> Option<i64> {
    let s = std::str::from_utf8(t.value).ok()?.strip_suffix('Z')?;
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (year, rest) = match (t.tag, s.len()) {
        (UTC_TIME, 12) => {
            let y: i64 = s[..2].parse().ok()?;
            (if y < 50 { 2000 + y } else { 1900 + y }, &s[2..])
        }
        (GENERALIZED_TIME, 14) => (s[..4].parse().ok()?, &s[4..]),
        _ => return None,
    };
    let n = |i: usize| rest[i..i + 2].parse::<i64>().ok();
    let (month, day, hour, min, sec) = (n(0)?, n(2)?, n(4)?, n(6)?, n(8)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    // days from the civil date, with years that start in March
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some(days * 86_400 + hour * 3600 + min * 60 + sec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_are_strict() {
        let next = |b: &[u8]| Reader::new(b, "test").any().map(|t| t.value.len());
        assert_eq!(next(&[4, 1, 9]), Ok(1));
        assert!(next(&[4, 2, 9]).is_err());
        assert!(next(&[4, 0x80, 0, 0]).is_err());
        assert!(next(&[4, 0x81, 1, 9]).is_err());
        assert!(next(&[4, 0x84, 0xff, 0xff, 0xff, 0xff]).is_err());
        assert!(next(&[]).is_err());
    }

    #[test]
    fn object_identifiers() {
        let upn = [0x2b, 6, 1, 4, 1, 0x82, 0x37, 0x14, 2, 3];
        assert_eq!(oid(&upn).as_deref(), Some("1.3.6.1.4.1.311.20.2.3"));
        assert_eq!(
            oid(&[0x60, 0x86, 0x48, 1, 0x65, 3, 6, 6]).as_deref(),
            Some("2.16.840.1.101.3.6.6")
        );
        assert_eq!(oid(&[0x2b, 0x82]), None);
        assert_eq!(oid(&[0x2b, 0x80, 1]), None);
        assert!(is_oid("2.16.840.1.101.2.1.11.9"));
        for bad in ["", "1", "3.1", "1.02", "1.a", "1..2", "1.2."] {
            assert!(!is_oid(bad), "{bad}");
        }
    }

    #[test]
    fn times() {
        let t = |tag, s: &str| {
            time(Tlv {
                tag,
                value: s.as_bytes(),
                raw: &[],
            })
        };
        assert_eq!(t(UTC_TIME, "700101000000Z"), Some(0));
        assert_eq!(t(UTC_TIME, "000229120000Z"), Some(951_825_600));
        assert_eq!(t(GENERALIZED_TIME, "20500101000000Z"), Some(2_524_608_000));
        assert_eq!(t(UTC_TIME, "7001010000Z"), None);
        assert_eq!(t(UTC_TIME, "701301000000Z"), None);
        assert_eq!(t(UTC_TIME, "700101000000+0100"), None);
    }
}
