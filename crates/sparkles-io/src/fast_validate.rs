//! Sound fast-path validators, ASCII lookup tables, and zero-copy borrowed RDF term
//! representations shared across the high-throughput parsers in `sparkles-io`.
//!
//! Every fast-path validator returns `true` ONLY for a provably valid subset of the
//! corresponding W3C specification (RFC 3987 IRIs, BCP 47 language tags, RDF 1.2 base
//! directions). Whenever a fast path returns `false`, callers fall back to the full
//! reference validator (`oxiri::Iri::parse`, `oxrdf::Literal::new_language_tagged_literal`,
//! or `oxttl`), guaranteeing zero false positives and 100% W3C conformance.

use oxrdf::vocab::xsd;
use oxrdf::{
    BaseDirection, BlankNode, GraphName, Literal, LiteralRef, NamedNode, NamedNodeRef,
    NamedOrBlankNode, Quad, Term, Triple,
};

/// A zero-copy borrowed RDF subject.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BorrowedSubject<'a> {
    NamedNode(&'a str),
    BlankNode(&'a str),
}

impl<'a> BorrowedSubject<'a> {
    #[inline]
    pub fn into_owned(self) -> NamedOrBlankNode {
        match self {
            BorrowedSubject::NamedNode(s) => {
                NamedOrBlankNode::NamedNode(NamedNode::new_unchecked(s))
            }
            BorrowedSubject::BlankNode(b) => {
                NamedOrBlankNode::BlankNode(BlankNode::new_unchecked(b))
            }
        }
    }
}

/// A zero-copy borrowed RDF literal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BorrowedLiteral<'a> {
    Simple(&'a str),
    LanguageTagged {
        value: &'a str,
        language: &'a str,
        direction: Option<BaseDirection>,
    },
    Typed {
        value: &'a str,
        datatype: &'a str,
    },
}

impl<'a> BorrowedLiteral<'a> {
    #[inline]
    pub fn as_literal_ref(self) -> LiteralRef<'a> {
        match self {
            BorrowedLiteral::Simple(v) => LiteralRef::new_simple_literal(v),
            BorrowedLiteral::LanguageTagged {
                value,
                language,
                direction: None,
            } => LiteralRef::new_language_tagged_literal_unchecked(value, language),
            BorrowedLiteral::LanguageTagged {
                value,
                language,
                direction: Some(dir),
            } => {
                LiteralRef::new_directional_language_tagged_literal_unchecked(value, language, dir)
            }
            BorrowedLiteral::Typed { value, datatype } => {
                if datatype == xsd::STRING.as_str() {
                    LiteralRef::new_simple_literal(value)
                } else {
                    LiteralRef::new_typed_literal(value, NamedNodeRef::new_unchecked(datatype))
                }
            }
        }
    }

    #[inline]
    pub fn into_owned(self) -> Literal {
        match self {
            BorrowedLiteral::Simple(v) => Literal::new_simple_literal(v),
            BorrowedLiteral::LanguageTagged {
                value,
                language,
                direction: None,
            } => Literal::new_language_tagged_literal_unchecked(value, language),
            BorrowedLiteral::LanguageTagged {
                value,
                language,
                direction: Some(dir),
            } => Literal::new_directional_language_tagged_literal_unchecked(value, language, dir),
            BorrowedLiteral::Typed { value, datatype } => {
                if datatype == xsd::STRING.as_str() {
                    Literal::new_simple_literal(value)
                } else {
                    Literal::new_typed_literal(value, NamedNode::new_unchecked(datatype))
                }
            }
        }
    }
}

/// A zero-copy borrowed RDF term (excluding recursive RDF 1.2 triple terms).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BorrowedTerm<'a> {
    NamedNode(&'a str),
    BlankNode(&'a str),
    Literal(BorrowedLiteral<'a>),
}

impl<'a> BorrowedTerm<'a> {
    #[inline]
    pub fn into_owned(self) -> Term {
        match self {
            BorrowedTerm::NamedNode(s) => Term::NamedNode(NamedNode::new_unchecked(s)),
            BorrowedTerm::BlankNode(b) => Term::BlankNode(BlankNode::new_unchecked(b)),
            BorrowedTerm::Literal(l) => Term::Literal(l.into_owned()),
        }
    }
}

/// A zero-copy borrowed RDF graph name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BorrowedGraphName<'a> {
    DefaultGraph,
    NamedNode(&'a str),
    BlankNode(&'a str),
}

impl<'a> BorrowedGraphName<'a> {
    #[inline]
    pub fn into_owned(self) -> GraphName {
        match self {
            BorrowedGraphName::DefaultGraph => GraphName::DefaultGraph,
            BorrowedGraphName::NamedNode(s) => GraphName::NamedNode(NamedNode::new_unchecked(s)),
            BorrowedGraphName::BlankNode(b) => GraphName::BlankNode(BlankNode::new_unchecked(b)),
        }
    }
}

/// A zero-copy borrowed RDF quad whose slices point either directly into the input buffer
/// or into reusable per-worker scratch buffers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BorrowedQuad<'a> {
    pub subject: BorrowedSubject<'a>,
    pub predicate: &'a str,
    pub object: BorrowedTerm<'a>,
    pub graph_name: BorrowedGraphName<'a>,
}

impl<'a> BorrowedQuad<'a> {
    #[inline]
    pub fn into_owned(self) -> Quad {
        Quad {
            subject: self.subject.into_owned(),
            predicate: NamedNode::new_unchecked(self.predicate),
            object: self.object.into_owned(),
            graph_name: self.graph_name.into_owned(),
        }
    }

    #[inline]
    pub fn into_triple(self) -> Triple {
        Triple {
            subject: self.subject.into_owned(),
            predicate: NamedNode::new_unchecked(self.predicate),
            object: self.object.into_owned(),
        }
    }
}

/// Branchless hex lookup table (`0..=15` for hex digits, `0xFF` otherwise).
pub(crate) const HEX_LUT: [u8; 256] = {
    let mut t = [0xFFu8; 256];
    let mut i = b'0';
    while i <= b'9' {
        t[i as usize] = i - b'0';
        i += 1;
    }
    let mut i = b'a';
    while i <= b'f' {
        t[i as usize] = i - b'a' + 10;
        i += 1;
    }
    let mut i = b'A';
    while i <= b'F' {
        t[i as usize] = i - b'A' + 10;
        i += 1;
    }
    t
};

#[inline]
pub(crate) fn parse_hex4(bytes: &[u8]) -> Option<char> {
    if bytes.len() < 4 {
        return None;
    }
    let a = HEX_LUT[bytes[0] as usize];
    let b = HEX_LUT[bytes[1] as usize];
    let c = HEX_LUT[bytes[2] as usize];
    let d = HEX_LUT[bytes[3] as usize];
    if (a | b | c | d) & 0xF0 != 0 {
        return None;
    }
    let code = ((a as u32) << 12) | ((b as u32) << 8) | ((c as u32) << 4) | (d as u32);
    char::from_u32(code)
}

#[inline]
pub(crate) fn parse_hex8(bytes: &[u8]) -> Option<char> {
    if bytes.len() < 8 {
        return None;
    }
    let mut code = 0u32;
    let mut err = 0u8;
    for &byte in &bytes[..8] {
        let v = HEX_LUT[byte as usize];
        err |= v;
        code = (code << 4) | (v as u32);
    }
    if err & 0xF0 != 0 {
        return None;
    }
    char::from_u32(code)
}

/// RFC 3986 `reg-name` ASCII host subset: `[A-Za-z0-9.-]` (excludes `%`, `[`, `]`, `@`, etc.).
const HOST_ASCII: [bool; 256] = {
    let mut t = [false; 256];
    let mut i = 0usize;
    while i < 128 {
        let b = i as u8;
        t[i] = b.is_ascii_alphanumeric() || b == b'.' || b == b'-';
        i += 1;
    }
    t
};

/// RFC 3986 `pchar / "/"` ASCII subset (excluding `%` so invalid percent-escapes never pass).
pub(crate) const IRI_PATH_ASCII: [bool; 256] = {
    let mut t = [false; 256];
    let mut i = 0usize;
    while i < 128 {
        let b = i as u8;
        t[i] = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'/' | b'-'
                    | b'.'
                    | b'_'
                    | b'~'
                    | b':'
                    | b'@'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
            );
        i += 1;
    }
    t
};

/// RFC 3986 `query / fragment` ASCII subset (`pchar / "/" / "?"`, excluding `%` and `#`).
const IRI_QUERY_FRAG_ASCII: [bool; 256] = {
    let mut t = IRI_PATH_ASCII;
    t[b'?' as usize] = true;
    t
};

/// Lenient IRI bytes allowed in `oxttl` (non-control, no forbidden delimiters).
pub(crate) const LENIENT_IRI_OK: [bool; 256] = {
    let mut t = [false; 256];
    let mut i = 0x21usize;
    while i < 256 {
        t[i] = !matches!(
            i as u8,
            b'"' | b'<' | b'>' | b'{' | b'}' | b'|' | b'^' | b'`' | b'\\'
        );
        i += 1;
    }
    t
};

/// Sound fast-path RFC 3987 strict IRI validator for common pure-ASCII `http://`, `https://`,
/// and `urn:` IRIs. Returns `true` ONLY when `iri` is guaranteed valid under `oxiri::Iri::parse`.
#[inline]
pub(crate) fn fast_valid_strict_iri(iri: &str) -> bool {
    let bytes = iri.as_bytes();
    if bytes.len() < 5 {
        return false;
    }
    // Check `http://` or `https://`
    let after_scheme = if bytes.starts_with(b"http://") {
        &bytes[7..]
    } else if bytes.starts_with(b"https://") {
        &bytes[8..]
    } else if bytes.starts_with(b"urn:") {
        let rest = &bytes[4..];
        if rest.is_empty() || !rest[0].is_ascii_alphanumeric() {
            return false;
        }
        return rest.iter().all(|&b| IRI_PATH_ASCII[b as usize]);
    } else {
        return false;
    };

    if after_scheme.is_empty() {
        return false;
    }

    // Authority: host (non-empty `[A-Za-z0-9.-]+`) + optional `:digits`
    let mut i = 0usize;
    while i < after_scheme.len() && HOST_ASCII[after_scheme[i] as usize] {
        i += 1;
    }
    if i == 0 {
        return false;
    }
    if i < after_scheme.len() && after_scheme[i] == b':' {
        i += 1;
        while i < after_scheme.len() && after_scheme[i].is_ascii_digit() {
            i += 1;
        }
    }
    if i == after_scheme.len() {
        return true;
    }

    // Path (must start with `/`, `?`, or `#`)
    let mut b = after_scheme[i];
    if b == b'/' {
        i += 1;
        while i < after_scheme.len() {
            b = after_scheme[i];
            if !IRI_PATH_ASCII[b as usize] {
                break;
            }
            i += 1;
        }
        if i == after_scheme.len() {
            return true;
        }
    }

    // Optional query (`?...`)
    if b == b'?' {
        i += 1;
        while i < after_scheme.len() {
            b = after_scheme[i];
            if !IRI_QUERY_FRAG_ASCII[b as usize] {
                break;
            }
            i += 1;
        }
        if i == after_scheme.len() {
            return true;
        }
    }

    // Optional fragment (`#...`, no second `#`)
    if b == b'#' {
        i += 1;
        while i < after_scheme.len() {
            if !IRI_QUERY_FRAG_ASCII[after_scheme[i] as usize] {
                return false;
            }
            i += 1;
        }
        return true;
    }

    false
}

/// Validate an IRI in strict or lenient mode.
#[inline]
pub(crate) fn valid_iri(iri: &str, lenient: bool) -> bool {
    if lenient {
        iri.as_bytes().iter().all(|&b| LENIENT_IRI_OK[b as usize])
    } else {
        fast_valid_strict_iri(iri) || oxiri::Iri::parse(iri).is_ok()
    }
}

/// Sound fast-path check for whether a prefix namespace IRI is safe to concatenate with a
/// pure-ASCII `PN_CHARS` local name (without `:`, `%`, `\`) without re-running `oxiri::Iri::parse`.
///
/// Specifically: if the namespace is a valid strict `http://`, `https://`, or `urn:` IRI
/// ending in `/` or `#` — or ending in `:` ONLY when the colon is provably outside the
/// authority (`urn:` or after a `/` that already terminated the `http(s)://` authority) —
/// then appending any ASCII `PN_CHARS` sequence (`[A-Za-z0-9_.-]`) stays within RFC 3986
/// path/query/fragment `pchar` and cannot introduce an invalid port, second `#`, invalid
/// host, or bad percent escape.
#[inline]
pub(crate) fn is_safe_prefix_namespace(ns: &str) -> bool {
    if !fast_valid_strict_iri(ns) {
        return false;
    }
    let bytes = ns.as_bytes();
    match bytes.last() {
        Some(b'/' | b'#') => true,
        Some(b':') => {
            if ns.starts_with("urn:") {
                true
            } else if let Some(after_scheme) = ns
                .strip_prefix("http://")
                .or_else(|| ns.strip_prefix("https://"))
            {
                // Trailing ':' is only safe outside the authority (after the first '/').
                after_scheme.as_bytes().contains(&b'/')
            } else {
                false
            }
        }
        _ => false,
    }
}

/// Sound fast-path BCP 47 language tag validator for common lowercase ASCII tags:
/// `[a-z]{2,3}` optionally followed by `-[a-z]{2}` (region) or `-[a-z]{4}` (script).
#[inline]
pub(crate) fn fast_valid_lang_tag(tag: &str) -> bool {
    let bytes = tag.as_bytes();
    let len = bytes.len();
    if !(2..=8).contains(&len) {
        return false;
    }
    // Find first '-' if any
    if len <= 3 {
        return bytes.iter().all(u8::is_ascii_lowercase);
    }
    let dash = if bytes[2] == b'-' {
        2
    } else if bytes[3] == b'-' {
        3
    } else {
        return false;
    };
    let rest_len = len - dash - 1;
    if rest_len != 2 && rest_len != 4 {
        return false;
    }
    bytes[..dash].iter().all(u8::is_ascii_lowercase)
        && bytes[dash + 1..].iter().all(u8::is_ascii_lowercase)
}

/// Validate a lowercase language tag in strict or lenient mode.
#[inline]
pub(crate) fn valid_lang_tag(lang: &str, lenient: bool) -> bool {
    if lenient {
        lang.split('-')
            .next()
            .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase()))
    } else {
        fast_valid_lang_tag(lang) || Literal::new_language_tagged_literal("", lang).is_ok()
    }
}

/// ASCII lookup table for blank node first character (`[A-Za-z0-9_]`).
pub(crate) const BNODE_FIRST_ASCII: [bool; 256] = {
    let mut t = [false; 256];
    let mut i = 0usize;
    while i < 128 {
        let b = i as u8;
        t[i] = b.is_ascii_alphanumeric() || b == b'_';
        i += 1;
    }
    t
};

/// ASCII lookup table for blank node continuation character (`[A-Za-z0-9_-]`).
pub(crate) const BNODE_CONT_ASCII: [bool; 256] = {
    let mut t = BNODE_FIRST_ASCII;
    t[b'-' as usize] = true;
    t
};

/// ASCII lookup table for `PN_CHARS_BASE` (`[A-Za-z]`).
pub(crate) const PN_CHARS_BASE_ASCII: [bool; 256] = {
    let mut t = [false; 256];
    let mut i = 0usize;
    while i < 128 {
        t[i] = (i as u8).is_ascii_alphabetic();
        i += 1;
    }
    t
};

/// ASCII lookup table for `PN_CHARS` (`[A-Za-z0-9_-]`).
pub(crate) const PN_CHARS_ASCII: [bool; 256] = BNODE_CONT_ASCII;

/// Unescape a `\uXXXX` / `\UXXXXXXXX` sequence at `bytes[scan..]` inside an IRI.
/// Returns `(consumed_bytes, decoded_char)` or `None` on invalid escape / forbidden IRI char.
#[inline]
pub(crate) fn unescape_iri_uchar(
    bytes: &[u8],
    scan: usize,
    lenient: bool,
) -> Option<(usize, char)> {
    let kind = *bytes.get(scan + 1)?;
    let (len, ch) = match kind {
        b'u' => (6, parse_hex4(bytes.get(scan + 2..scan + 6)?)?),
        b'U' => (10, parse_hex8(bytes.get(scan + 2..scan + 10)?)?),
        _ => return None,
    };
    if !lenient
        && ((ch as u32) <= 0x20
            || matches!(ch, '"' | '<' | '>' | '{' | '}' | '|' | '^' | '`' | '\\'))
    {
        return None;
    }
    Some((len, ch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_strict_iri_matches_oxiri() {
        let valid = [
            "http://example.org/",
            "http://example.org/a/b/c#frag",
            "https://example.org:8443/path?x=1&y=2#top",
            "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
            "http://www.w3.org/2001/XMLSchema#integer",
            "urn:isbn:0451450523",
            "urn:uuid:f81d4fae-7dec-11d0-a765-00a0c91e6bf6",
            "http://a.b-c.org:80",
        ];
        for iri in valid {
            assert!(fast_valid_strict_iri(iri), "expected fast-valid: {iri}");
            assert!(oxiri::Iri::parse(iri).is_ok(), "oxiri rejected: {iri}");
        }

        let rejected_by_fast = [
            "",
            "relative/path",
            "http://",
            "http://:80/a",
            "http://example.org/a#b#c",
            "http://example.org/has space",
            "http://example.org/bad%ZZ",
            "http://example.org/a\"b",
            "http://example.org/a<b>",
            "urn:",
            "urn:/bad",
            "urn:a#b",
        ];
        for iri in rejected_by_fast {
            assert!(!fast_valid_strict_iri(iri), "fast accepted: {iri}");
        }
    }

    #[test]
    fn fast_lang_tag_matches_oxrdf() {
        for tag in [
            "en", "fr", "de", "zho", "en-us", "zh-cn", "zh-hans", "sr-latn",
        ] {
            assert!(fast_valid_lang_tag(tag), "expected fast-valid: {tag}");
            assert!(
                Literal::new_language_tagged_literal("", tag).is_ok(),
                "oxrdf rejected: {tag}"
            );
        }
        for tag in [
            "",
            "x",
            "x-private",
            "123",
            "en-",
            "en-123",
            "en-US",
            "en-a-b",
        ] {
            assert!(!fast_valid_lang_tag(tag), "fast accepted: {tag}");
        }
    }
}
