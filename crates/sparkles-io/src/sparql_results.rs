//! High-throughput streaming & zero-copy parsers for SPARQL Query Results formats:
//! JSON (`application/sparql-results+json`), TSV (`text/tab-separated-values`),
//! XML (`application/sparql-results+xml`), and Jena's binary RDF Thrift
//! (`application/sparql-results+thrift`).
//!
//! Each format provides both:
//! - A **zero-allocation borrowed** parser (`parse_*_borrowed`) that reuses a single
//!   row slice `&[Option<BorrowedTerm<'_>>]` and borrows unescaped slices directly from
//!   the input buffer.
//! - An **owned** parser (`parse_*_owned`) yielding `Vec<Option<Term>>` (including
//!   recursive RDF 1.2 triple terms).

use crate::fast_validate::{
    BNODE_CONT_ASCII, BNODE_FIRST_ASCII, BorrowedLiteral, BorrowedTerm, fast_valid_lang_tag,
    fast_valid_strict_iri, parse_hex4, parse_hex8, unescape_iri_uchar, valid_iri, valid_lang_tag,
};
use crate::{Error, FromIoError};
use oxrdf::vocab::{rdf, xsd};
use oxrdf::{BaseDirection, BlankNode, Literal, NamedNode, NamedOrBlankNode, Term, Triple};
use rustc_hash::FxHashMap;

/// Outcome of parsing a SPARQL query results document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResultsHeader {
    Boolean(bool),
    Solutions(Vec<String>),
}

/// Fast variable-name lookup table: linear scan for small variable lists (<= 16 columns)
/// and `FxHashMap` for wide projections.
struct VarMap {
    names: Vec<String>,
    index: FxHashMap<String, usize>,
}

impl VarMap {
    fn new(names: Vec<String>) -> Self {
        let mut index = FxHashMap::default();
        if names.len() > 16 {
            index.reserve(names.len());
            for (i, n) in names.iter().enumerate() {
                index.insert(n.clone(), i);
            }
        }
        Self { names, index }
    }

    #[inline]
    fn len(&self) -> usize {
        self.names.len()
    }

    #[inline]
    fn get(&self, name: &str) -> Option<usize> {
        if self.index.is_empty() {
            self.names.iter().position(|n| n == name)
        } else {
            self.index.get(name).copied()
        }
    }
}

/// Validate a SPARQL variable name (ASCII fast path + full check).
#[inline]
fn valid_var_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    if bytes
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return true;
    }
    oxrdf::Variable::new(name).is_ok()
}

#[inline]
fn validate_iri_err<E: FromIoError>(s: &str, context: &str) -> Result<(), E> {
    if fast_valid_strict_iri(s) || oxiri::Iri::parse(s).is_ok() {
        Ok(())
    } else {
        Err(E::from(Error::RdfParse(format!(
            "{context}: invalid IRI '{s}'"
        ))))
    }
}

#[inline]
fn parse_direction<E: FromIoError>(d: &str, context: &str) -> Result<BaseDirection, E> {
    match d {
        "ltr" => Ok(BaseDirection::Ltr),
        "rtl" => Ok(BaseDirection::Rtl),
        _ => Err(E::from(Error::RdfParse(format!(
            "{context}: invalid base direction '{d}'"
        )))),
    }
}

#[inline]
fn owned_term_from_parts<E: FromIoError>(
    kind: &str,
    value: &str,
    lang: Option<&str>,
    dir: Option<&str>,
    datatype: Option<&str>,
    context: &str,
) -> Result<Term, E> {
    match kind {
        "uri" => {
            validate_iri_err::<E>(value, context)?;
            Ok(Term::NamedNode(NamedNode::new_unchecked(value)))
        }
        "bnode" => {
            let label = value.strip_prefix("_:").unwrap_or(value);
            let b = BlankNode::new(label).map_err(|e| {
                E::from(Error::RdfParse(format!(
                    "{context}: invalid bnode '{label}': {e}"
                )))
            })?;
            Ok(Term::BlankNode(b))
        }
        "literal" | "typed-literal" => {
            if let Some(l) = lang {
                let d = match dir {
                    Some(ds) => Some(parse_direction::<E>(ds, context)?),
                    None => None,
                };
                if fast_valid_lang_tag(l) {
                    return Ok(Term::Literal(match d {
                        Some(dir) => Literal::new_directional_language_tagged_literal_unchecked(
                            value, l, dir,
                        ),
                        None => Literal::new_language_tagged_literal_unchecked(value, l),
                    }));
                }
                let lit = match d {
                    Some(dir) => Literal::new_directional_language_tagged_literal(value, l, dir),
                    None => Literal::new_language_tagged_literal(value, l),
                }
                .map_err(|e| {
                    E::from(Error::RdfParse(format!(
                        "{context}: invalid language tag '{l}': {e}"
                    )))
                })?;
                Ok(Term::Literal(lit))
            } else if let Some(dt) = datatype {
                validate_iri_err::<E>(dt, context)?;
                if dt == rdf::LANG_STRING.as_str() || dt == rdf::DIR_LANG_STRING.as_str() {
                    return Err(E::from(Error::RdfParse(format!(
                        "{context}: literal without language/direction cannot have datatype <{dt}>"
                    ))));
                }
                if dt == xsd::STRING.as_str() {
                    Ok(Term::Literal(Literal::new_simple_literal(value)))
                } else {
                    Ok(Term::Literal(Literal::new_typed_literal(
                        value,
                        NamedNode::new_unchecked(dt),
                    )))
                }
            } else {
                Ok(Term::Literal(Literal::new_simple_literal(value)))
            }
        }
        other => Err(E::from(Error::RdfParse(format!(
            "{context}: unknown term type '{other}'"
        )))),
    }
}

// ============================================================================
// 1. SPARQL Results JSON (`application/sparql-results+json`)
// ============================================================================

struct JsonScanner<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

enum JsonStr<'a> {
    Slice(&'a str),
    Buf,
}

impl<'a> JsonScanner<'a> {
    #[inline]
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    #[cold]
    fn err<E: FromIoError>(&self, msg: impl std::fmt::Display) -> E {
        E::from(Error::RdfParse(format!("SPARQL JSON results: {msg}")))
    }

    #[inline]
    fn skip_ws(&mut self) {
        let bytes = self.bytes;
        let len = bytes.len();
        let mut p = self.pos;
        while p < len && matches!(bytes[p], b' ' | b'\t' | b'\n' | b'\r') {
            p += 1;
        }
        self.pos = p;
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    #[inline]
    fn expect_byte<E: FromIoError>(&mut self, expected: u8) -> Result<(), E> {
        self.skip_ws();
        if self.peek() == Some(expected) {
            self.pos += 1;
            Ok(())
        } else {
            Err(self.err(format!("expected '{}'", expected as char)))
        }
    }

    /// Parse a JSON string; zero-copy `&'a str` when escape-free, else unescapes into `buf`.
    #[inline]
    fn parse_str_slot<E: FromIoError>(&mut self, buf: &mut String) -> Result<JsonStr<'a>, E> {
        self.skip_ws();
        if self.peek() != Some(b'"') {
            return Err(self.err("expected JSON string"));
        }
        let start = self.pos + 1;
        let rest = &self.bytes[start..];
        let Some(first) = memchr::memchr2(b'"', b'\\', rest) else {
            return Err(self.err("unterminated JSON string"));
        };
        // Fast check: reject unescaped control chars (0x00..=0x1F).
        if rest[..first].iter().any(|&b| b < 0x20) {
            return Err(self.err("unescaped control character in JSON string"));
        }
        if rest[first] == b'"' {
            self.pos = start + first + 1;
            return Ok(JsonStr::Slice(&self.src[start..start + first]));
        }
        buf.clear();
        let mut scan_pos = 0usize;
        let mut scan = first;
        loop {
            if scan > scan_pos {
                if rest[scan_pos..scan].iter().any(|&b| b < 0x20) {
                    return Err(self.err("unescaped control character in JSON string"));
                }
                buf.push_str(&self.src[start + scan_pos..start + scan]);
            }
            if rest[scan] == b'"' {
                self.pos = start + scan + 1;
                return Ok(JsonStr::Buf);
            }
            let Some(&esc) = rest.get(scan + 1) else {
                return Err(self.err("truncated JSON string escape"));
            };
            let advance = match esc {
                b'"' => {
                    buf.push('"');
                    2
                }
                b'\\' => {
                    buf.push('\\');
                    2
                }
                b'/' => {
                    buf.push('/');
                    2
                }
                b'b' => {
                    buf.push('\x08');
                    2
                }
                b'f' => {
                    buf.push('\x0C');
                    2
                }
                b'n' => {
                    buf.push('\n');
                    2
                }
                b'r' => {
                    buf.push('\r');
                    2
                }
                b't' => {
                    buf.push('\t');
                    2
                }
                b'u' => {
                    let Some(hex) = rest.get(scan + 2..scan + 6) else {
                        return Err(self.err("truncated \\u escape"));
                    };
                    let u = parse_u16_hex(hex).ok_or_else(|| self.err("invalid \\u escape"))?;
                    if (0xD800..=0xDBFF).contains(&u) {
                        if rest.get(scan + 6..scan + 8) != Some(b"\\u") {
                            return Err(self.err("unpaired UTF-16 high surrogate"));
                        }
                        let Some(hex2) = rest.get(scan + 8..scan + 12) else {
                            return Err(self.err("truncated UTF-16 surrogate pair"));
                        };
                        let lo = parse_u16_hex(hex2)
                            .ok_or_else(|| self.err("invalid \\u low surrogate"))?;
                        let ch = char::decode_utf16([u, lo])
                            .next()
                            .and_then(Result::ok)
                            .ok_or_else(|| self.err("invalid UTF-16 surrogate pair"))?;
                        buf.push(ch);
                        12
                    } else if let Some(ch) = char::from_u32(u32::from(u)) {
                        buf.push(ch);
                        6
                    } else {
                        return Err(self.err("unpaired UTF-16 low surrogate"));
                    }
                }
                _ => return Err(self.err("invalid JSON string escape")),
            };
            scan_pos = scan + advance;
            let Some(next) = memchr::memchr2(b'"', b'\\', &rest[scan_pos..]) else {
                return Err(self.err("unterminated JSON string"));
            };
            scan = scan_pos + next;
        }
    }

    /// Skip any JSON value (object, array, string, number, bool, null) with depth bound.
    fn skip_value<E: FromIoError>(&mut self, depth: usize) -> Result<(), E> {
        if depth > crate::nesting::MAX_ELEMENTS {
            return Err(self.err("JSON value nested too deeply"));
        }
        self.skip_ws();
        match self.peek() {
            Some(b'"') => {
                let mut dummy = String::new();
                let _ = self.parse_str_slot(&mut dummy)?;
                Ok(())
            }
            Some(b'{') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(());
                }
                let mut key_buf = String::new();
                loop {
                    let _ = self.parse_str_slot(&mut key_buf)?;
                    self.expect_byte(b':')?;
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => return Err(self.err("expected ',' or '}' in JSON object")),
                    }
                }
            }
            Some(b'[') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => return Err(self.err("expected ',' or ']' in JSON array")),
                    }
                }
            }
            Some(b't') if self.bytes[self.pos..].starts_with(b"true") => {
                self.pos += 4;
                Ok(())
            }
            Some(b'f') if self.bytes[self.pos..].starts_with(b"false") => {
                self.pos += 5;
                Ok(())
            }
            Some(b'n') if self.bytes[self.pos..].starts_with(b"null") => {
                self.pos += 4;
                Ok(())
            }
            Some(b'-' | b'0'..=b'9') => {
                let mut p = self.pos;
                if self.bytes[p] == b'-' {
                    p += 1;
                }
                let dstart = p;
                while p < self.bytes.len() && self.bytes[p].is_ascii_digit() {
                    p += 1;
                }
                if p == dstart {
                    return Err(self.err("invalid JSON number"));
                }
                if p < self.bytes.len() && self.bytes[p] == b'.' {
                    p += 1;
                    let fstart = p;
                    while p < self.bytes.len() && self.bytes[p].is_ascii_digit() {
                        p += 1;
                    }
                    if p == fstart {
                        return Err(self.err("invalid JSON number fraction"));
                    }
                }
                if p < self.bytes.len() && matches!(self.bytes[p], b'e' | b'E') {
                    p += 1;
                    if p < self.bytes.len() && matches!(self.bytes[p], b'+' | b'-') {
                        p += 1;
                    }
                    let estart = p;
                    while p < self.bytes.len() && self.bytes[p].is_ascii_digit() {
                        p += 1;
                    }
                    if p == estart {
                        return Err(self.err("invalid JSON number exponent"));
                    }
                }
                self.pos = p;
                Ok(())
            }
            _ => Err(self.err("unexpected token in JSON")),
        }
    }

    fn parse_head<E: FromIoError>(&mut self) -> Result<Vec<String>, E> {
        self.expect_byte(b'{')?;
        self.skip_ws();
        let mut vars = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(vars);
        }
        let mut key_buf = String::new();
        let mut val_buf = String::new();
        loop {
            let key_slot = self.parse_str_slot(&mut key_buf)?;
            let key = match key_slot {
                JsonStr::Slice(s) => s,
                JsonStr::Buf => key_buf.as_str(),
            };
            self.expect_byte(b':')?;
            if key == "vars" {
                self.expect_byte(b'[')?;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                } else {
                    loop {
                        let v_slot = self.parse_str_slot(&mut val_buf)?;
                        let v = match v_slot {
                            JsonStr::Slice(s) => s,
                            JsonStr::Buf => val_buf.as_str(),
                        };
                        if !valid_var_name(v) {
                            return Err(self.err(format!("invalid variable name '{v}'")));
                        }
                        if vars.iter().any(|existing: &String| existing == v) {
                            return Err(self.err(format!("duplicate variable '{v}'")));
                        }
                        vars.push(v.to_owned());
                        self.skip_ws();
                        match self.peek() {
                            Some(b',') => self.pos += 1,
                            Some(b']') => {
                                self.pos += 1;
                                break;
                            }
                            _ => return Err(self.err("expected ',' or ']' in vars array")),
                        }
                    }
                }
            } else {
                self.skip_value(1)?;
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(vars);
                }
                _ => return Err(self.err("expected ',' or '}' in head object")),
            }
        }
    }

    /// Parse a single RDF term JSON object into reusable per-column buffers (`val_buf`,
    /// `dt_buf`, `lang_buf`), returning a compact slot descriptor.
    fn parse_borrowed_term_slot<E: FromIoError>(
        &mut self,
        key_buf: &mut String,
        val_buf: &mut String,
        dt_buf: &mut String,
        lang_buf: &mut String,
    ) -> Result<JsonTermSlot<'a>, E> {
        self.expect_byte(b'{')?;
        self.skip_ws();
        let mut kind: Option<u8> = None; // 1=uri, 2=bnode, 3=literal
        let mut val: Option<JsonStr<'a>> = None;
        let mut lang: Option<JsonStr<'a>> = None;
        let mut dir: Option<BaseDirection> = None;
        let mut dt: Option<JsonStr<'a>> = None;
        let mut tmp = String::new();

        if self.peek() != Some(b'}') {
            loop {
                let k_slot = self.parse_str_slot(key_buf)?;
                let k = match k_slot {
                    JsonStr::Slice(s) => s,
                    JsonStr::Buf => key_buf.as_str(),
                };
                self.expect_byte(b':')?;
                match k {
                    "type" => {
                        let t_slot = self.parse_str_slot(&mut tmp)?;
                        let ts = match t_slot {
                            JsonStr::Slice(s) => s,
                            JsonStr::Buf => tmp.as_str(),
                        };
                        kind = Some(match ts {
                            "uri" => 1,
                            "bnode" => 2,
                            "literal" | "typed-literal" => 3,
                            "triple" => {
                                return Err(E::from(Error::Unsupported(
                                    "SPARQL JSON borrowed parser does not support triple terms"
                                        .into(),
                                )));
                            }
                            other => return Err(self.err(format!("unknown term type '{other}'"))),
                        });
                    }
                    "value" => {
                        val = Some(self.parse_str_slot(val_buf)?);
                    }
                    "xml:lang" => {
                        lang = Some(self.parse_str_slot(lang_buf)?);
                    }
                    "its:dir" => {
                        let d_slot = self.parse_str_slot(&mut tmp)?;
                        let ds = match d_slot {
                            JsonStr::Slice(s) => s,
                            JsonStr::Buf => tmp.as_str(),
                        };
                        dir = Some(parse_direction(ds, "SPARQL JSON results")?);
                    }
                    "datatype" => {
                        dt = Some(self.parse_str_slot(dt_buf)?);
                    }
                    _ => self.skip_value(1)?,
                }
                self.skip_ws();
                match self.peek() {
                    Some(b',') => self.pos += 1,
                    Some(b'}') => {
                        self.pos += 1;
                        break;
                    }
                    _ => return Err(self.err("expected ',' or '}' in term object")),
                }
            }
        } else {
            self.pos += 1;
        }

        let Some(kind) = kind else {
            return Err(self.err("term object missing 'type'"));
        };
        let Some(val) = val else {
            return Err(self.err("term object missing 'value'"));
        };
        let val_str = match val {
            JsonStr::Slice(s) => s,
            JsonStr::Buf => val_buf.as_str(),
        };
        match kind {
            1 => {
                validate_iri_err::<E>(val_str, "SPARQL JSON results")?;
                Ok(JsonTermSlot::Uri(val))
            }
            2 => {
                let label = val_str.strip_prefix("_:").unwrap_or(val_str);
                if label.is_empty()
                    || (!label
                        .as_bytes()
                        .iter()
                        .all(|&b| BNODE_CONT_ASCII[b as usize] || b == b'.')
                        && BlankNode::new(label).is_err())
                {
                    return Err(self.err(format!("invalid blank node '{label}'")));
                }
                Ok(JsonTermSlot::BNode(val))
            }
            3 => {
                if let Some(l_slot) = lang {
                    let l_raw = match l_slot {
                        JsonStr::Slice(s) => s,
                        JsonStr::Buf => lang_buf.as_str(),
                    };
                    if fast_valid_lang_tag(l_raw) {
                        Ok(JsonTermSlot::LitLang(val, l_slot, dir))
                    } else {
                        let checked =
                            Literal::new_language_tagged_literal("", l_raw).map_err(|e| {
                                self.err(format!("invalid language tag '{l_raw}': {e}"))
                            })?;
                        let normalized = checked.language().unwrap_or(l_raw).to_owned();
                        lang_buf.clear();
                        lang_buf.push_str(&normalized);
                        Ok(JsonTermSlot::LitLang(val, JsonStr::Buf, dir))
                    }
                } else if dir.is_some() {
                    Err(self.err("'its:dir' without 'xml:lang'"))
                } else if let Some(dt_slot) = dt {
                    let dt_str = match dt_slot {
                        JsonStr::Slice(s) => s,
                        JsonStr::Buf => dt_buf.as_str(),
                    };
                    validate_iri_err::<E>(dt_str, "SPARQL JSON results")?;
                    if dt_str == rdf::LANG_STRING.as_str()
                        || dt_str == rdf::DIR_LANG_STRING.as_str()
                    {
                        return Err(self.err(format!(
                            "literal without language/direction cannot have datatype <{dt_str}>"
                        )));
                    }
                    if dt_str == xsd::STRING.as_str() {
                        Ok(JsonTermSlot::LitSimple(val))
                    } else {
                        Ok(JsonTermSlot::LitTyped(val, dt_slot))
                    }
                } else {
                    Ok(JsonTermSlot::LitSimple(val))
                }
            }
            _ => unreachable!(),
        }
    }

    /// Parse a single owned `Term` (including recursive RDF 1.2 triple terms).
    fn parse_owned_term<E: FromIoError>(&mut self, depth: usize) -> Result<Term, E> {
        if depth > crate::nesting::MAX_TRIPLE_TERMS {
            return Err(self.err("triple term nested too deeply"));
        }
        self.expect_byte(b'{')?;
        self.skip_ws();
        let mut kind = String::new();
        let mut has_kind = false;
        let mut val_str = String::new();
        let mut has_val = false;
        let mut triple_val: Option<Triple> = None;
        let mut lang: Option<String> = None;
        let mut dir: Option<String> = None;
        let mut datatype: Option<String> = None;
        let mut key_buf = String::new();
        let mut tmp = String::new();

        if self.peek() != Some(b'}') {
            loop {
                let k_slot = self.parse_str_slot(&mut key_buf)?;
                let k = match k_slot {
                    JsonStr::Slice(s) => s,
                    JsonStr::Buf => key_buf.as_str(),
                };
                self.expect_byte(b':')?;
                match k {
                    "type" => {
                        let s = self.parse_str_slot(&mut tmp)?;
                        kind.clear();
                        kind.push_str(match s {
                            JsonStr::Slice(x) => x,
                            JsonStr::Buf => tmp.as_str(),
                        });
                        has_kind = true;
                    }
                    "value" => {
                        self.skip_ws();
                        if self.peek() == Some(b'{') {
                            triple_val = Some(self.parse_owned_triple(depth + 1)?);
                        } else {
                            let s = self.parse_str_slot(&mut tmp)?;
                            val_str.clear();
                            val_str.push_str(match s {
                                JsonStr::Slice(x) => x,
                                JsonStr::Buf => tmp.as_str(),
                            });
                            has_val = true;
                        }
                    }
                    "xml:lang" => {
                        let s = self.parse_str_slot(&mut tmp)?;
                        lang = Some(match s {
                            JsonStr::Slice(x) => x.to_owned(),
                            JsonStr::Buf => tmp.clone(),
                        });
                    }
                    "its:dir" => {
                        let s = self.parse_str_slot(&mut tmp)?;
                        dir = Some(match s {
                            JsonStr::Slice(x) => x.to_owned(),
                            JsonStr::Buf => tmp.clone(),
                        });
                    }
                    "datatype" => {
                        let s = self.parse_str_slot(&mut tmp)?;
                        datatype = Some(match s {
                            JsonStr::Slice(x) => x.to_owned(),
                            JsonStr::Buf => tmp.clone(),
                        });
                    }
                    _ => self.skip_value(depth + 1)?,
                }
                self.skip_ws();
                match self.peek() {
                    Some(b',') => self.pos += 1,
                    Some(b'}') => {
                        self.pos += 1;
                        break;
                    }
                    _ => return Err(self.err("expected ',' or '}' in term object")),
                }
            }
        } else {
            self.pos += 1;
        }
        if !has_kind {
            return Err(self.err("term object missing 'type'"));
        }
        if kind == "triple" {
            let Some(t) = triple_val else {
                return Err(self.err("triple term missing object 'value'"));
            };
            return Ok(Term::Triple(Box::new(t)));
        }
        if !has_val {
            return Err(self.err("term object missing 'value'"));
        }
        if dir.is_some() && lang.is_none() {
            return Err(self.err("'its:dir' without 'xml:lang'"));
        }
        owned_term_from_parts(
            &kind,
            &val_str,
            lang.as_deref(),
            dir.as_deref(),
            datatype.as_deref(),
            "SPARQL JSON results",
        )
    }

    fn parse_owned_triple<E: FromIoError>(&mut self, depth: usize) -> Result<Triple, E> {
        self.expect_byte(b'{')?;
        self.skip_ws();
        let (mut s, mut p, mut o) = (None, None, None);
        let mut key_buf = String::new();
        if self.peek() != Some(b'}') {
            loop {
                let k_slot = self.parse_str_slot(&mut key_buf)?;
                let k = match k_slot {
                    JsonStr::Slice(x) => x,
                    JsonStr::Buf => key_buf.as_str(),
                };
                self.expect_byte(b':')?;
                match k {
                    "subject" => s = Some(self.parse_owned_term(depth)?),
                    "predicate" => p = Some(self.parse_owned_term(depth)?),
                    "object" => o = Some(self.parse_owned_term(depth)?),
                    _ => self.skip_value(depth + 1)?,
                }
                self.skip_ws();
                match self.peek() {
                    Some(b',') => self.pos += 1,
                    Some(b'}') => {
                        self.pos += 1;
                        break;
                    }
                    _ => return Err(self.err("expected ',' or '}' in triple value")),
                }
            }
        } else {
            self.pos += 1;
        }
        let subject = match s.ok_or_else(|| self.err("triple missing 'subject'"))? {
            Term::NamedNode(n) => NamedOrBlankNode::NamedNode(n),
            Term::BlankNode(b) => NamedOrBlankNode::BlankNode(b),
            _ => return Err(self.err("triple subject must be URI or bnode")),
        };
        let predicate = match p.ok_or_else(|| self.err("triple missing 'predicate'"))? {
            Term::NamedNode(n) => n,
            _ => return Err(self.err("triple predicate must be URI")),
        };
        let object = o.ok_or_else(|| self.err("triple missing 'object'"))?;
        Ok(Triple::new(subject, predicate, object))
    }
}

#[inline]
fn parse_u16_hex(b: &[u8]) -> Option<u16> {
    if b.len() < 4 {
        return None;
    }
    let a = crate::fast_validate::HEX_LUT[b[0] as usize];
    let c = crate::fast_validate::HEX_LUT[b[1] as usize];
    let d = crate::fast_validate::HEX_LUT[b[2] as usize];
    let e = crate::fast_validate::HEX_LUT[b[3] as usize];
    if (a | c | d | e) & 0xF0 != 0 {
        return None;
    }
    Some(((a as u16) << 12) | ((c as u16) << 8) | ((d as u16) << 4) | (e as u16))
}

enum JsonTermSlot<'a> {
    Uri(JsonStr<'a>),
    BNode(JsonStr<'a>),
    LitSimple(JsonStr<'a>),
    LitLang(JsonStr<'a>, JsonStr<'a>, Option<BaseDirection>),
    LitTyped(JsonStr<'a>, JsonStr<'a>),
}

impl<'a> JsonTermSlot<'a> {
    #[inline]
    fn as_term<'s>(&self, val_buf: &'s str, dt_buf: &'s str, lang_buf: &'s str) -> BorrowedTerm<'s>
    where
        'a: 's,
    {
        let resolve = |s: &JsonStr<'a>, buf: &'s str| -> &'s str {
            match *s {
                JsonStr::Slice(x) => x,
                JsonStr::Buf => buf,
            }
        };
        match self {
            JsonTermSlot::Uri(v) => BorrowedTerm::NamedNode(resolve(v, val_buf)),
            JsonTermSlot::BNode(v) => {
                let s = resolve(v, val_buf);
                BorrowedTerm::BlankNode(s.strip_prefix("_:").unwrap_or(s))
            }
            JsonTermSlot::LitSimple(v) => {
                BorrowedTerm::Literal(BorrowedLiteral::Simple(resolve(v, val_buf)))
            }
            JsonTermSlot::LitLang(v, l, d) => {
                BorrowedTerm::Literal(BorrowedLiteral::LanguageTagged {
                    value: resolve(v, val_buf),
                    language: resolve(l, lang_buf),
                    direction: *d,
                })
            }
            JsonTermSlot::LitTyped(v, dt) => BorrowedTerm::Literal(BorrowedLiteral::Typed {
                value: resolve(v, val_buf),
                datatype: resolve(dt, dt_buf),
            }),
        }
    }
}

/// Zero-allocation borrowed SPARQL Results JSON parser over an in-memory UTF-8 slice.
///
/// Calls `on_row` with a reused `&[Option<BorrowedTerm<'_>>]` aligned to the declared
/// `head.vars` order (supports both normal `head`-first and late-`head` documents).
pub fn parse_sparql_json_borrowed<E: FromIoError>(
    bytes: &[u8],
    mut on_row: impl FnMut(&[Option<BorrowedTerm<'_>>]) -> Result<(), E>,
) -> Result<ResultsHeader, E> {
    let body = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let text = std::str::from_utf8(body).map_err(|e| {
        E::from(Error::RdfParse(format!(
            "SPARQL JSON results: invalid UTF-8: {e}"
        )))
    })?;
    let mut sc = JsonScanner::new(text);
    sc.expect_byte(b'{')?;
    sc.skip_ws();
    if sc.peek() == Some(b'}') {
        return Err(sc.err("empty SPARQL JSON results object"));
    }

    let mut vars: Option<Vec<String>> = None;
    let mut boolean: Option<bool> = None;
    let mut bindings_pos: Option<usize> = None;
    let mut results_parsed = false;
    let mut key_buf = String::new();

    loop {
        let k_slot = sc.parse_str_slot(&mut key_buf)?;
        let k = match k_slot {
            JsonStr::Slice(s) => s,
            JsonStr::Buf => key_buf.as_str(),
        };
        sc.expect_byte(b':')?;
        match k {
            "head" => {
                vars = Some(sc.parse_head()?);
            }
            "boolean" => {
                sc.skip_ws();
                if sc.bytes[sc.pos..].starts_with(b"true") {
                    sc.pos += 4;
                    boolean = Some(true);
                } else if sc.bytes[sc.pos..].starts_with(b"false") {
                    sc.pos += 5;
                    boolean = Some(false);
                } else {
                    return Err(sc.err("invalid boolean value"));
                }
            }
            "results" => {
                if let Some(ref v) = vars {
                    parse_json_results_borrowed(&mut sc, v, &mut on_row)?;
                    results_parsed = true;
                } else {
                    // Late-head document: remember offset and skip `results`, then replay once `head` is read.
                    sc.skip_ws();
                    bindings_pos = Some(sc.pos);
                    sc.skip_value(1)?;
                }
            }
            _ => sc.skip_value(1)?,
        }
        sc.skip_ws();
        match sc.peek() {
            Some(b',') => sc.pos += 1,
            Some(b'}') => {
                sc.pos += 1;
                break;
            }
            _ => return Err(sc.err("expected ',' or '}' in root object")),
        }
    }
    sc.skip_ws();
    if sc.pos != sc.bytes.len() {
        return Err(sc.err("trailing characters after SPARQL JSON results"));
    }
    if let Some(b) = boolean {
        return Ok(ResultsHeader::Boolean(b));
    }
    let vars = vars.ok_or_else(|| sc.err("missing 'head' in SPARQL JSON results"))?;
    if !results_parsed {
        let Some(pos) = bindings_pos else {
            return Err(sc.err("missing 'results' or 'boolean' in SPARQL JSON results"));
        };
        let mut replay = JsonScanner::new(text);
        replay.pos = pos;
        parse_json_results_borrowed(&mut replay, &vars, &mut on_row)?;
    }
    Ok(ResultsHeader::Solutions(vars))
}

/// Invoke `on_row` with a stack-allocated row slice (for `ncols <= 16`) or a local `Vec`
/// without carrying borrowed lifetimes across loop iterations.
#[inline]
fn emit_borrowed_row<'t, E>(
    ncols: usize,
    mut build_cell: impl FnMut(usize) -> Option<BorrowedTerm<'t>>,
    on_row: &mut impl FnMut(&[Option<BorrowedTerm<'_>>]) -> Result<(), E>,
) -> Result<(), E> {
    if ncols <= 16 {
        let mut stack_row: [Option<BorrowedTerm<'t>>; 16] = [None; 16];
        for (col, slot) in stack_row.iter_mut().take(ncols).enumerate() {
            *slot = build_cell(col);
        }
        on_row(&stack_row[..ncols])
    } else {
        let mut heap_row = Vec::with_capacity(ncols);
        for col in 0..ncols {
            heap_row.push(build_cell(col));
        }
        on_row(&heap_row)
    }
}

fn parse_json_results_borrowed<'a, E: FromIoError>(
    sc: &mut JsonScanner<'a>,
    vars: &[String],
    on_row: &mut impl FnMut(&[Option<BorrowedTerm<'_>>]) -> Result<(), E>,
) -> Result<(), E> {
    sc.expect_byte(b'{')?;
    sc.skip_ws();
    let var_map = VarMap::new(vars.to_vec());
    let ncols = var_map.len();
    let mut key_buf = String::with_capacity(32);
    let mut val_bufs: Vec<String> = (0..ncols).map(|_| String::new()).collect();
    let mut dt_bufs: Vec<String> = (0..ncols).map(|_| String::new()).collect();
    let mut lang_bufs: Vec<String> = (0..ncols).map(|_| String::new()).collect();
    let mut slots: Vec<Option<JsonTermSlot<'a>>> = (0..ncols).map(|_| None).collect();
    let mut saw_bindings = false;

    if sc.peek() != Some(b'}') {
        loop {
            let k_slot = sc.parse_str_slot(&mut key_buf)?;
            let k = match k_slot {
                JsonStr::Slice(s) => s,
                JsonStr::Buf => key_buf.as_str(),
            };
            sc.expect_byte(b':')?;
            if k == "bindings" {
                saw_bindings = true;
                sc.expect_byte(b'[')?;
                sc.skip_ws();
                if sc.peek() == Some(b']') {
                    sc.pos += 1;
                } else {
                    loop {
                        sc.expect_byte(b'{')?;
                        sc.skip_ws();
                        for s in &mut slots {
                            *s = None;
                        }
                        if sc.peek() != Some(b'}') {
                            loop {
                                let vk_slot = sc.parse_str_slot(&mut key_buf)?;
                                let vk = match vk_slot {
                                    JsonStr::Slice(s) => s,
                                    JsonStr::Buf => key_buf.as_str(),
                                };
                                sc.expect_byte(b':')?;
                                if let Some(col) = var_map.get(vk) {
                                    let slot = sc.parse_borrowed_term_slot(
                                        &mut key_buf,
                                        &mut val_bufs[col],
                                        &mut dt_bufs[col],
                                        &mut lang_bufs[col],
                                    )?;
                                    slots[col] = Some(slot);
                                } else {
                                    return Err(sc.err(format!(
                                        "variable '{vk}' not declared in head.vars"
                                    )));
                                }
                                sc.skip_ws();
                                match sc.peek() {
                                    Some(b',') => sc.pos += 1,
                                    Some(b'}') => {
                                        sc.pos += 1;
                                        break;
                                    }
                                    _ => {
                                        return Err(sc.err("expected ',' or '}' in binding object"));
                                    }
                                }
                            }
                        } else {
                            sc.pos += 1;
                        }
                        emit_borrowed_row(
                            ncols,
                            |col| {
                                slots[col].as_ref().map(|slot| {
                                    slot.as_term(
                                        val_bufs[col].as_str(),
                                        dt_bufs[col].as_str(),
                                        lang_bufs[col].as_str(),
                                    )
                                })
                            },
                            on_row,
                        )?;
                        sc.skip_ws();
                        match sc.peek() {
                            Some(b',') => sc.pos += 1,
                            Some(b']') => {
                                sc.pos += 1;
                                break;
                            }
                            _ => return Err(sc.err("expected ',' or ']' in bindings array")),
                        }
                    }
                }
            } else {
                sc.skip_value(1)?;
            }
            sc.skip_ws();
            match sc.peek() {
                Some(b',') => sc.pos += 1,
                Some(b'}') => {
                    sc.pos += 1;
                    break;
                }
                _ => return Err(sc.err("expected ',' or '}' in results object")),
            }
        }
    } else {
        sc.pos += 1;
    }
    if !saw_bindings {
        return Err(sc.err("results object missing 'bindings'"));
    }
    Ok(())
}

/// Owned SPARQL Results JSON parser over an in-memory UTF-8 slice (supports full RDF 1.2
/// including recursive triple terms).
pub fn parse_sparql_json_owned<E: FromIoError>(
    bytes: &[u8],
    mut on_row: impl FnMut(Vec<Option<Term>>) -> Result<(), E>,
) -> Result<ResultsHeader, E> {
    let body = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let text = std::str::from_utf8(body).map_err(|e| {
        E::from(Error::RdfParse(format!(
            "SPARQL JSON results: invalid UTF-8: {e}"
        )))
    })?;
    let mut sc = JsonScanner::new(text);
    sc.expect_byte(b'{')?;
    sc.skip_ws();
    if sc.peek() == Some(b'}') {
        return Err(sc.err("empty SPARQL JSON results object"));
    }
    let mut vars: Option<Vec<String>> = None;
    let mut boolean: Option<bool> = None;
    let mut bindings_pos: Option<usize> = None;
    let mut results_parsed = false;
    let mut key_buf = String::new();
    loop {
        let k_slot = sc.parse_str_slot(&mut key_buf)?;
        let k = match k_slot {
            JsonStr::Slice(s) => s,
            JsonStr::Buf => key_buf.as_str(),
        };
        sc.expect_byte(b':')?;
        match k {
            "head" => vars = Some(sc.parse_head()?),
            "boolean" => {
                sc.skip_ws();
                if sc.bytes[sc.pos..].starts_with(b"true") {
                    sc.pos += 4;
                    boolean = Some(true);
                } else if sc.bytes[sc.pos..].starts_with(b"false") {
                    sc.pos += 5;
                    boolean = Some(false);
                } else {
                    return Err(sc.err("invalid boolean value"));
                }
            }
            "results" => {
                if let Some(ref v) = vars {
                    parse_json_results_owned(&mut sc, v, &mut on_row)?;
                    results_parsed = true;
                } else {
                    sc.skip_ws();
                    bindings_pos = Some(sc.pos);
                    sc.skip_value(1)?;
                }
            }
            _ => sc.skip_value(1)?,
        }
        sc.skip_ws();
        match sc.peek() {
            Some(b',') => sc.pos += 1,
            Some(b'}') => {
                sc.pos += 1;
                break;
            }
            _ => return Err(sc.err("expected ',' or '}' in root object")),
        }
    }
    sc.skip_ws();
    if sc.pos != sc.bytes.len() {
        return Err(sc.err("trailing characters after SPARQL JSON results"));
    }
    if let Some(b) = boolean {
        return Ok(ResultsHeader::Boolean(b));
    }
    let vars = vars.ok_or_else(|| sc.err("missing 'head' in SPARQL JSON results"))?;
    if !results_parsed {
        let Some(pos) = bindings_pos else {
            return Err(sc.err("missing 'results' or 'boolean' in SPARQL JSON results"));
        };
        let mut replay = JsonScanner::new(text);
        replay.pos = pos;
        parse_json_results_owned(&mut replay, &vars, &mut on_row)?;
    }
    Ok(ResultsHeader::Solutions(vars))
}

fn parse_json_results_owned<E: FromIoError>(
    sc: &mut JsonScanner<'_>,
    vars: &[String],
    on_row: &mut impl FnMut(Vec<Option<Term>>) -> Result<(), E>,
) -> Result<(), E> {
    sc.expect_byte(b'{')?;
    sc.skip_ws();
    let var_map = VarMap::new(vars.to_vec());
    let ncols = var_map.len();
    let mut key_buf = String::with_capacity(32);
    let mut saw_bindings = false;
    if sc.peek() != Some(b'}') {
        loop {
            let k_slot = sc.parse_str_slot(&mut key_buf)?;
            let k = match k_slot {
                JsonStr::Slice(s) => s,
                JsonStr::Buf => key_buf.as_str(),
            };
            sc.expect_byte(b':')?;
            if k == "bindings" {
                saw_bindings = true;
                sc.expect_byte(b'[')?;
                sc.skip_ws();
                if sc.peek() == Some(b']') {
                    sc.pos += 1;
                } else {
                    loop {
                        sc.expect_byte(b'{')?;
                        sc.skip_ws();
                        let mut row = vec![None; ncols];
                        if sc.peek() != Some(b'}') {
                            loop {
                                let vk_slot = sc.parse_str_slot(&mut key_buf)?;
                                let vk = match vk_slot {
                                    JsonStr::Slice(s) => s,
                                    JsonStr::Buf => key_buf.as_str(),
                                };
                                sc.expect_byte(b':')?;
                                let Some(col) = var_map.get(vk) else {
                                    return Err(sc.err(format!(
                                        "variable '{vk}' not declared in head.vars"
                                    )));
                                };
                                row[col] = Some(sc.parse_owned_term(0)?);
                                sc.skip_ws();
                                match sc.peek() {
                                    Some(b',') => sc.pos += 1,
                                    Some(b'}') => {
                                        sc.pos += 1;
                                        break;
                                    }
                                    _ => {
                                        return Err(sc.err("expected ',' or '}' in binding object"));
                                    }
                                }
                            }
                        } else {
                            sc.pos += 1;
                        }
                        on_row(row)?;
                        sc.skip_ws();
                        match sc.peek() {
                            Some(b',') => sc.pos += 1,
                            Some(b']') => {
                                sc.pos += 1;
                                break;
                            }
                            _ => return Err(sc.err("expected ',' or ']' in bindings array")),
                        }
                    }
                }
            } else {
                sc.skip_value(1)?;
            }
            sc.skip_ws();
            match sc.peek() {
                Some(b',') => sc.pos += 1,
                Some(b'}') => {
                    sc.pos += 1;
                    break;
                }
                _ => return Err(sc.err("expected ',' or '}' in results object")),
            }
        }
    } else {
        sc.pos += 1;
    }
    if !saw_bindings {
        return Err(sc.err("results object missing 'bindings'"));
    }
    Ok(())
}

// ============================================================================
// 2. SPARQL Results TSV (`text/tab-separated-values`)
// ============================================================================

enum TsvCellSlot<'a> {
    IriSlice(&'a str),
    IriBuf,
    BNode(&'a str),
    LitSimpleSlice(&'a str),
    LitSimpleBuf,
    LitLangSlice(&'a str, &'a str, Option<BaseDirection>),
    LitLangBuf(&'a str, bool, Option<BaseDirection>),
    LitTypedSlice(&'a str, &'a str),
    LitTypedBuf(bool, bool), // (val_in_buf, dt_in_buf)
}

impl<'a> TsvCellSlot<'a> {
    #[inline]
    fn as_term<'s>(
        &self,
        raw_val: &'a str,
        raw_dt: &'a str,
        val_buf: &'s str,
        dt_buf: &'s str,
        lang_buf: &'s str,
    ) -> BorrowedTerm<'s>
    where
        'a: 's,
    {
        match *self {
            TsvCellSlot::IriSlice(s) => BorrowedTerm::NamedNode(s),
            TsvCellSlot::IriBuf => BorrowedTerm::NamedNode(val_buf),
            TsvCellSlot::BNode(b) => BorrowedTerm::BlankNode(b),
            TsvCellSlot::LitSimpleSlice(v) => BorrowedTerm::Literal(BorrowedLiteral::Simple(v)),
            TsvCellSlot::LitSimpleBuf => BorrowedTerm::Literal(BorrowedLiteral::Simple(val_buf)),
            TsvCellSlot::LitLangSlice(v, l, d) => {
                BorrowedTerm::Literal(BorrowedLiteral::LanguageTagged {
                    value: v,
                    language: l,
                    direction: d,
                })
            }
            TsvCellSlot::LitLangBuf(v_slice, val_in_buf, d) => {
                BorrowedTerm::Literal(BorrowedLiteral::LanguageTagged {
                    value: if val_in_buf { val_buf } else { v_slice },
                    language: lang_buf,
                    direction: d,
                })
            }
            TsvCellSlot::LitTypedSlice(v, dt) => BorrowedTerm::Literal(BorrowedLiteral::Typed {
                value: v,
                datatype: dt,
            }),
            TsvCellSlot::LitTypedBuf(val_in_buf, dt_in_buf) => {
                BorrowedTerm::Literal(BorrowedLiteral::Typed {
                    value: if val_in_buf { val_buf } else { raw_val },
                    datatype: if dt_in_buf { dt_buf } else { raw_dt },
                })
            }
        }
    }
}

/// Fast zero-copy parser for a single SPARQL TSV cell (IRI, BNode, quoted literal with
/// `@lang(--dir)?` or `^^<dt>`, bare integer/decimal/double/boolean).
fn parse_tsv_cell<'a, E: FromIoError>(
    cell: &'a str,
    val_buf: &mut String,
    dt_buf: &mut String,
    lang_buf: &mut String,
) -> Result<(TsvCellSlot<'a>, &'a str, &'a str), E> {
    let err = |msg: &str| E::from(Error::RdfParse(format!("SPARQL TSV results: {msg}")));
    let bytes = cell.as_bytes();
    match bytes[0] {
        b'<' => {
            if bytes.starts_with(b"<<(") {
                return Err(E::from(Error::Unsupported(
                    "SPARQL TSV borrowed parser does not support triple terms".into(),
                )));
            }
            if !cell.ends_with('>') || bytes.len() < 2 {
                return Err(err("unterminated IRI"));
            }
            let inner = &cell[1..cell.len() - 1];
            let ib = inner.as_bytes();
            if memchr::memchr2(b'\\', b'<', ib).is_none() {
                if !valid_iri(inner, false) {
                    return Err(err("invalid IRI"));
                }
                return Ok((TsvCellSlot::IriSlice(inner), "", ""));
            }
            val_buf.clear();
            let mut pos = 0usize;
            while pos < ib.len() {
                if let Some(off) = memchr::memchr2(b'\\', b'<', &ib[pos..]) {
                    if ib[pos + off] == b'<' {
                        return Err(err("unexpected '<' in IRI"));
                    }
                    val_buf.push_str(&inner[pos..pos + off]);
                    let (adv, ch) = unescape_iri_uchar(ib, pos + off, false)
                        .ok_or_else(|| err("invalid IRI escape"))?;
                    val_buf.push(ch);
                    pos += off + adv;
                } else {
                    val_buf.push_str(&inner[pos..]);
                    break;
                }
            }
            if !valid_iri(val_buf.as_str(), false) {
                return Err(err("invalid IRI"));
            }
            Ok((TsvCellSlot::IriBuf, "", ""))
        }
        b'_' if bytes.starts_with(b"_:") => {
            let label = &cell[2..];
            let lb = label.as_bytes();
            if lb.is_empty()
                || (!BNODE_FIRST_ASCII[lb[0] as usize]
                    || !lb[1..]
                        .iter()
                        .all(|&b| BNODE_CONT_ASCII[b as usize] || b == b'.')
                    || label.ends_with('.'))
                    && BlankNode::new(label).is_err()
            {
                return Err(err("invalid blank node label"));
            }
            Ok((TsvCellSlot::BNode(label), "", ""))
        }
        b'"' | b'\'' => {
            let q = bytes[0];
            let rest = &bytes[1..];
            let Some(first) = memchr::memchr2(q, b'\\', rest) else {
                return Err(err("unterminated string literal"));
            };
            let (val_in_buf, raw_val, tail) = if rest[first] == q {
                (false, &cell[1..1 + first], &cell[2 + first..])
            } else {
                val_buf.clear();
                let mut scan_pos = 0usize;
                let mut scan = first;
                loop {
                    if scan > scan_pos {
                        val_buf.push_str(&cell[1 + scan_pos..1 + scan]);
                    }
                    if rest[scan] == q {
                        break (true, "", &cell[2 + scan..]);
                    }
                    let &esc = rest.get(scan + 1).ok_or_else(|| err("truncated escape"))?;
                    let adv = match esc {
                        b't' => {
                            val_buf.push('\t');
                            2
                        }
                        b'b' => {
                            val_buf.push('\x08');
                            2
                        }
                        b'n' => {
                            val_buf.push('\n');
                            2
                        }
                        b'r' => {
                            val_buf.push('\r');
                            2
                        }
                        b'f' => {
                            val_buf.push('\x0C');
                            2
                        }
                        b'"' => {
                            val_buf.push('"');
                            2
                        }
                        b'\'' => {
                            val_buf.push('\'');
                            2
                        }
                        b'\\' => {
                            val_buf.push('\\');
                            2
                        }
                        b'u' => {
                            let ch = parse_hex4(
                                rest.get(scan + 2..scan + 6)
                                    .ok_or_else(|| err("truncated \\u"))?,
                            )
                            .ok_or_else(|| err("invalid \\u"))?;
                            val_buf.push(ch);
                            6
                        }
                        b'U' => {
                            let ch = parse_hex8(
                                rest.get(scan + 2..scan + 10)
                                    .ok_or_else(|| err("truncated \\U"))?,
                            )
                            .ok_or_else(|| err("invalid \\U"))?;
                            val_buf.push(ch);
                            10
                        }
                        _ => return Err(err("invalid string escape")),
                    };
                    scan_pos = scan + adv;
                    let next = memchr::memchr2(q, b'\\', &rest[scan_pos..])
                        .ok_or_else(|| err("unterminated string literal"))?;
                    scan = scan_pos + next;
                }
            };

            if tail.is_empty() {
                if val_in_buf {
                    return Ok((TsvCellSlot::LitSimpleBuf, "", ""));
                }
                return Ok((TsvCellSlot::LitSimpleSlice(raw_val), "", ""));
            }
            if let Some(tag_raw) = tail.strip_prefix('@') {
                let (tag_part, dir) = match tag_raw.split_once("--") {
                    Some((t, d)) => (t, Some(parse_direction(d, "SPARQL TSV results")?)),
                    None => (tag_raw, None),
                };
                if fast_valid_lang_tag(tag_part) {
                    if val_in_buf {
                        lang_buf.clear();
                        lang_buf.push_str(tag_part);
                        return Ok((TsvCellSlot::LitLangBuf("", true, dir), "", ""));
                    }
                    return Ok((TsvCellSlot::LitLangSlice(raw_val, tag_part, dir), "", ""));
                }
                let lower = tag_part.to_ascii_lowercase();
                if !valid_lang_tag(&lower, false) {
                    return Err(err("invalid language tag"));
                }
                lang_buf.clear();
                lang_buf.push_str(&lower);
                return Ok((TsvCellSlot::LitLangBuf(raw_val, val_in_buf, dir), "", ""));
            }
            if let Some(dt_part) = tail.strip_prefix("^^<").and_then(|s| s.strip_suffix('>')) {
                let db = dt_part.as_bytes();
                let (dt_in_buf, dt_str) = if memchr::memchr2(b'\\', b'<', db).is_none() {
                    if !valid_iri(dt_part, false) {
                        return Err(err("invalid datatype IRI"));
                    }
                    (false, dt_part)
                } else {
                    dt_buf.clear();
                    let mut pos = 0usize;
                    while pos < db.len() {
                        if let Some(off) = memchr::memchr2(b'\\', b'<', &db[pos..]) {
                            if db[pos + off] == b'<' {
                                return Err(err("unexpected '<' in datatype IRI"));
                            }
                            dt_buf.push_str(&dt_part[pos..pos + off]);
                            let (adv, ch) = unescape_iri_uchar(db, pos + off, false)
                                .ok_or_else(|| err("invalid datatype IRI escape"))?;
                            dt_buf.push(ch);
                            pos += off + adv;
                        } else {
                            dt_buf.push_str(&dt_part[pos..]);
                            break;
                        }
                    }
                    if !valid_iri(dt_buf.as_str(), false) {
                        return Err(err("invalid datatype IRI"));
                    }
                    (true, dt_buf.as_str())
                };
                if dt_str == rdf::LANG_STRING.as_str() || dt_str == rdf::DIR_LANG_STRING.as_str() {
                    return Err(err(
                        "rdf:langString / rdf:dirLangString without language tag",
                    ));
                }
                if dt_str == xsd::STRING.as_str() {
                    if val_in_buf {
                        return Ok((TsvCellSlot::LitSimpleBuf, "", ""));
                    }
                    return Ok((TsvCellSlot::LitSimpleSlice(raw_val), "", ""));
                }
                if !val_in_buf && !dt_in_buf {
                    return Ok((TsvCellSlot::LitTypedSlice(raw_val, dt_part), "", ""));
                }
                return Ok((
                    TsvCellSlot::LitTypedBuf(val_in_buf, dt_in_buf),
                    raw_val,
                    if dt_in_buf { "" } else { dt_part },
                ));
            }
            Err(err("invalid trailing characters after literal"))
        }
        b'0'..=b'9' | b'+' | b'-' | b'.' => {
            // Bare numeric literal: integer, decimal, or double
            let mut p = 0usize;
            if matches!(bytes[0], b'+' | b'-') {
                p += 1;
            }
            let b_start = p;
            while p < bytes.len() && bytes[p].is_ascii_digit() {
                p += 1;
            }
            let has_before = p > b_start;
            let mut has_dot = false;
            let mut has_after = false;
            if p < bytes.len() && bytes[p] == b'.' {
                has_dot = true;
                p += 1;
                let a_start = p;
                while p < bytes.len() && bytes[p].is_ascii_digit() {
                    p += 1;
                }
                has_after = p > a_start;
            }
            if p < bytes.len() && matches!(bytes[p], b'e' | b'E') {
                if !has_before && !has_after {
                    return Err(err("invalid double literal"));
                }
                p += 1;
                if p < bytes.len() && matches!(bytes[p], b'+' | b'-') {
                    p += 1;
                }
                let e_start = p;
                while p < bytes.len() && bytes[p].is_ascii_digit() {
                    p += 1;
                }
                if p == e_start || p != bytes.len() {
                    return Err(err("invalid double literal"));
                }
                return Ok((
                    TsvCellSlot::LitTypedSlice(cell, xsd::DOUBLE.as_str()),
                    "",
                    "",
                ));
            }
            if p != bytes.len() {
                return Err(err("invalid numeric literal"));
            }
            if has_dot {
                if !has_after {
                    return Err(err("invalid decimal literal"));
                }
                Ok((
                    TsvCellSlot::LitTypedSlice(cell, xsd::DECIMAL.as_str()),
                    "",
                    "",
                ))
            } else if has_before {
                Ok((
                    TsvCellSlot::LitTypedSlice(cell, xsd::INTEGER.as_str()),
                    "",
                    "",
                ))
            } else {
                Err(err("invalid numeric literal"))
            }
        }
        _ => {
            if cell == "true" || cell == "false" {
                Ok((
                    TsvCellSlot::LitTypedSlice(cell, xsd::BOOLEAN.as_str()),
                    "",
                    "",
                ))
            } else {
                Err(err("unrecognized TSV term"))
            }
        }
    }
}

/// Zero-allocation borrowed SPARQL Results TSV parser over an in-memory UTF-8 slice.
pub fn parse_sparql_tsv_borrowed<E: FromIoError>(
    bytes: &[u8],
    mut on_row: impl FnMut(&[Option<BorrowedTerm<'_>>]) -> Result<(), E>,
) -> Result<ResultsHeader, E> {
    let body = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let text = std::str::from_utf8(body).map_err(|e| {
        E::from(Error::RdfParse(format!(
            "SPARQL TSV results: invalid UTF-8: {e}"
        )))
    })?;
    let tb = text.as_bytes();
    let header_end = memchr::memchr(b'\n', tb).unwrap_or(tb.len());
    let header_line = text[..header_end].trim_matches(|c| matches!(c, ' ' | '\r' | '\n'));
    if header_line.eq_ignore_ascii_case("true") {
        return Ok(ResultsHeader::Boolean(true));
    }
    if header_line.eq_ignore_ascii_case("false") {
        return Ok(ResultsHeader::Boolean(false));
    }
    let mut vars = Vec::new();
    if !header_line.is_empty() {
        for col in header_line.split('\t') {
            let col = col.trim();
            let Some(name) = col.strip_prefix('?').or_else(|| col.strip_prefix('$')) else {
                return Err(E::from(Error::RdfParse(format!(
                    "SPARQL TSV results: invalid variable header '{col}'"
                ))));
            };
            if !valid_var_name(name) {
                return Err(E::from(Error::RdfParse(format!(
                    "SPARQL TSV results: invalid variable name '{name}'"
                ))));
            }
            if vars.iter().any(|v: &String| v == name) {
                return Err(E::from(Error::RdfParse(format!(
                    "SPARQL TSV results: duplicate variable '{name}'"
                ))));
            }
            vars.push(name.to_owned());
        }
    }

    let ncols = vars.len();
    let mut val_bufs: Vec<String> = (0..ncols).map(|_| String::new()).collect();
    let mut dt_bufs: Vec<String> = (0..ncols).map(|_| String::new()).collect();
    let mut lang_bufs: Vec<String> = (0..ncols).map(|_| String::new()).collect();
    let mut slots: Vec<Option<(TsvCellSlot<'_>, &str, &str)>> = (0..ncols).map(|_| None).collect();

    if header_end >= tb.len() {
        return Ok(ResultsHeader::Solutions(vars));
    }
    let body_start = header_end + 1;
    let mut start = body_start;
    for end in memchr::memchr_iter(b'\n', &tb[body_start..])
        .map(|i| body_start + i)
        .chain([tb.len()])
    {
        let mut line_end = end;
        if line_end > start && tb[line_end - 1] == b'\r' {
            line_end -= 1;
        }
        if start == line_end {
            if end == tb.len() {
                break;
            }
            // Empty line with 0 columns is a valid empty solution; otherwise skip EOF blank line.
            if ncols == 0 {
                on_row(&[])?;
            }
            start = end + 1;
            continue;
        }
        let line = &text[start..line_end];
        let lb = line.as_bytes();
        let mut col = 0usize;
        let mut cstart = 0usize;
        for cend in memchr::memchr_iter(b'\t', lb).chain([lb.len()]) {
            if col >= ncols {
                return Err(E::from(Error::RdfParse(
                    "SPARQL TSV results: row has more columns than header".into(),
                )));
            }
            let cell = line[cstart..cend].trim();
            if cell.is_empty() {
                slots[col] = None;
            } else {
                let parsed = parse_tsv_cell(
                    cell,
                    &mut val_bufs[col],
                    &mut dt_bufs[col],
                    &mut lang_bufs[col],
                )?;
                slots[col] = Some(parsed);
            }
            col += 1;
            cstart = cend + 1;
        }
        if col != ncols {
            return Err(E::from(Error::RdfParse(
                "SPARQL TSV results: row has fewer columns than header".into(),
            )));
        }
        emit_borrowed_row(
            ncols,
            |c| {
                slots[c].as_ref().map(|(slot, rv, rdt)| {
                    slot.as_term(
                        rv,
                        rdt,
                        val_bufs[c].as_str(),
                        dt_bufs[c].as_str(),
                        lang_bufs[c].as_str(),
                    )
                })
            },
            &mut on_row,
        )?;
        start = end + 1;
    }

    Ok(ResultsHeader::Solutions(vars))
}

/// Owned SPARQL Results TSV parser over an in-memory UTF-8 slice (supports RDF 1.2 triple
/// terms via `Term::from_str` fallback on triple-term cells).
pub fn parse_sparql_tsv_owned<E: FromIoError>(
    bytes: &[u8],
    mut on_row: impl FnMut(Vec<Option<Term>>) -> Result<(), E>,
) -> Result<ResultsHeader, E> {
    if memchr::memmem::find(bytes, b"<<(").is_none() {
        return parse_sparql_tsv_borrowed(bytes, |row| {
            let owned: Vec<Option<Term>> = row
                .iter()
                .map(|c| c.map(BorrowedTerm::into_owned))
                .collect();
            on_row(owned)
        });
    }
    let body = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let text = std::str::from_utf8(body).map_err(|e| {
        E::from(Error::RdfParse(format!(
            "SPARQL TSV results: invalid UTF-8: {e}"
        )))
    })?;
    let tb = text.as_bytes();
    let header_end = memchr::memchr(b'\n', tb).unwrap_or(tb.len());
    let header_line = text[..header_end].trim_matches(|c| matches!(c, ' ' | '\r' | '\n'));
    if header_line.eq_ignore_ascii_case("true") {
        return Ok(ResultsHeader::Boolean(true));
    }
    if header_line.eq_ignore_ascii_case("false") {
        return Ok(ResultsHeader::Boolean(false));
    }
    let mut vars = Vec::new();
    if !header_line.is_empty() {
        for col in header_line.split('\t') {
            let col = col.trim();
            let Some(name) = col.strip_prefix('?').or_else(|| col.strip_prefix('$')) else {
                return Err(E::from(Error::RdfParse(format!(
                    "SPARQL TSV results: invalid variable header '{col}'"
                ))));
            };
            if !valid_var_name(name) {
                return Err(E::from(Error::RdfParse(format!(
                    "SPARQL TSV results: invalid variable name '{name}'"
                ))));
            }
            vars.push(name.to_owned());
        }
    }
    let ncols = vars.len();
    let mut val_buf = String::new();
    let mut dt_buf = String::new();
    let mut lang_buf = String::new();
    if header_end >= tb.len() {
        return Ok(ResultsHeader::Solutions(vars));
    }
    let body_start = header_end + 1;
    let mut start = body_start;
    for end in memchr::memchr_iter(b'\n', &tb[body_start..])
        .map(|i| body_start + i)
        .chain([tb.len()])
    {
        let mut line_end = end;
        if line_end > start && tb[line_end - 1] == b'\r' {
            line_end -= 1;
        }
        if start == line_end {
            if end == tb.len() {
                break;
            }
            if ncols == 0 {
                on_row(Vec::new())?;
            }
            start = end + 1;
            continue;
        }
        let line = &text[start..line_end];
        let mut row = Vec::with_capacity(ncols);
        for cell in line.split('\t') {
            let cell = cell.trim();
            if cell.is_empty() {
                row.push(None);
            } else if cell.starts_with("<<(") {
                let t: Term = cell.parse().map_err(|e| {
                    E::from(Error::RdfParse(format!(
                        "SPARQL TSV results: invalid triple term: {e}"
                    )))
                })?;
                row.push(Some(t));
            } else {
                let (slot, rv, rdt) =
                    parse_tsv_cell(cell, &mut val_buf, &mut dt_buf, &mut lang_buf)?;
                row.push(Some(
                    slot.as_term(rv, rdt, &val_buf, &dt_buf, &lang_buf)
                        .into_owned(),
                ));
            }
        }
        if row.len() != ncols {
            return Err(E::from(Error::RdfParse(
                "SPARQL TSV results: column count mismatch".into(),
            )));
        }
        on_row(row)?;
        start = end + 1;
    }
    Ok(ResultsHeader::Solutions(vars))
}

// ============================================================================
// 3. SPARQL Results XML (`application/sparql-results+xml`)
// ============================================================================

/// Fast zero-copy byte-slice scanner for SPARQL Results XML.
struct XmlResultsScanner<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> XmlResultsScanner<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    #[cold]
    fn err<E: FromIoError>(&self, msg: impl std::fmt::Display) -> E {
        E::from(Error::RdfParse(format!("SPARQL XML results: {msg}")))
    }

    /// Skip whitespace, XML declarations (`<?...?>`), comments (`<!--...-->`), and DOCTYPE.
    fn skip_prolog_and_ws<E: FromIoError>(&mut self) -> Result<(), E> {
        let bytes = self.bytes;
        let len = bytes.len();
        loop {
            while self.pos < len && matches!(bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            }
            if self.pos >= len || bytes[self.pos] != b'<' {
                return Ok(());
            }
            if bytes[self.pos..].starts_with(b"<!--") {
                let Some(off) = memchr::memmem::find(&bytes[self.pos + 4..], b"-->") else {
                    return Err(self.err("unterminated XML comment"));
                };
                self.pos += 4 + off + 3;
            } else if bytes[self.pos..].starts_with(b"<?") {
                let Some(off) = memchr::memmem::find(&bytes[self.pos + 2..], b"?>") else {
                    return Err(self.err("unterminated XML processing instruction"));
                };
                self.pos += 2 + off + 2;
            } else {
                return Ok(());
            }
        }
    }

    /// Read tag header `<tag attrs>` or `</tag>` or `<tag attrs/>`.
    /// Returns `(local_name, raw_attrs, is_end, is_empty)`.
    fn next_tag<E: FromIoError>(&mut self) -> Result<Option<(&'a str, &'a str, bool, bool)>, E> {
        self.skip_prolog_and_ws()?;
        if self.pos >= self.bytes.len() {
            return Ok(None);
        }
        if self.bytes[self.pos] != b'<' {
            return Err(self.err("expected '<'"));
        }
        let start = self.pos + 1;
        let Some(gt_off) = memchr::memchr(b'>', &self.bytes[start..]) else {
            return Err(self.err("unterminated XML tag"));
        };
        let end = start + gt_off;
        self.pos = end + 1;
        let inner = &self.src[start..end];
        if let Some(rest) = inner.strip_prefix('/') {
            let name = rest.trim();
            let local = name.rsplit_once(':').map_or(name, |(_, l)| l);
            return Ok(Some((local, "", true, false)));
        }
        let (inner, is_empty) = match inner.strip_suffix('/') {
            Some(trimmed) => (trimmed, true),
            None => (inner, false),
        };
        let name_end = inner
            .bytes()
            .position(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
            .unwrap_or(inner.len());
        let name = &inner[..name_end];
        let local = name.rsplit_once(':').map_or(name, |(_, l)| l);
        let attrs = &inner[name_end..];
        Ok(Some((local, attrs, false, is_empty)))
    }

    /// Read text content up to the next `</expected_local>` tag. Zero-copy when `&` is absent!
    fn read_text_until_end<E: FromIoError>(
        &mut self,
        expected_local: &str,
        buf: &mut String,
    ) -> Result<JsonStr<'a>, E> {
        let start = self.pos;
        let Some(lt_off) = memchr::memchr(b'<', &self.bytes[start..]) else {
            return Err(self.err(format!("unterminated <{expected_local}>")));
        };
        let text_slice = &self.src[start..start + lt_off];
        self.pos = start + lt_off;
        let res = if memchr::memchr(b'&', text_slice.as_bytes()).is_none() {
            JsonStr::Slice(text_slice)
        } else {
            let unescaped = quick_xml::escape::unescape(text_slice)
                .map_err(|e| self.err(format!("XML entity error: {e}")))?;
            buf.clear();
            buf.push_str(&unescaped);
            JsonStr::Buf
        };
        let Some((end_name, _, true, false)) = self.next_tag()? else {
            return Err(self.err(format!("expected </{expected_local}>")));
        };
        if end_name != expected_local {
            return Err(self.err(format!("expected </{expected_local}>, found </{end_name}>")));
        }
        Ok(res)
    }
}

/// Extract a named attribute value from a raw XML attribute slice (zero-copy when escape-free).
fn find_xml_attr<'a, E: FromIoError>(
    attrs: &'a str,
    want: &str,
    buf: &mut String,
) -> Result<Option<JsonStr<'a>>, E> {
    let bytes = attrs.as_bytes();
    let len = bytes.len();
    let mut p = 0usize;
    while p < len {
        while p < len && matches!(bytes[p], b' ' | b'\t' | b'\n' | b'\r') {
            p += 1;
        }
        if p >= len {
            break;
        }
        let k_start = p;
        while p < len && !matches!(bytes[p], b'=' | b' ' | b'\t' | b'\n' | b'\r') {
            p += 1;
        }
        let key = &attrs[k_start..p];
        while p < len && matches!(bytes[p], b' ' | b'\t' | b'\n' | b'\r') {
            p += 1;
        }
        if p >= len || bytes[p] != b'=' {
            return Err(E::from(Error::RdfParse(
                "SPARQL XML results: expected '=' in attribute".into(),
            )));
        }
        p += 1;
        while p < len && matches!(bytes[p], b' ' | b'\t' | b'\n' | b'\r') {
            p += 1;
        }
        if p >= len || !matches!(bytes[p], b'"' | b'\'') {
            return Err(E::from(Error::RdfParse(
                "SPARQL XML results: expected quoted attribute value".into(),
            )));
        }
        let q = bytes[p];
        p += 1;
        let v_start = p;
        let Some(q_off) = memchr::memchr(q, &bytes[v_start..]) else {
            return Err(E::from(Error::RdfParse(
                "SPARQL XML results: unterminated attribute value".into(),
            )));
        };
        let raw_val = &attrs[v_start..v_start + q_off];
        p = v_start + q_off + 1;
        if key == want {
            if memchr::memchr(b'&', raw_val.as_bytes()).is_none() {
                return Ok(Some(JsonStr::Slice(raw_val)));
            }
            let unescaped = quick_xml::escape::unescape(raw_val).map_err(|e| {
                E::from(Error::RdfParse(format!(
                    "SPARQL XML results: invalid entity in attribute: {e}"
                )))
            })?;
            buf.clear();
            buf.push_str(&unescaped);
            return Ok(Some(JsonStr::Buf));
        }
    }
    Ok(None)
}

/// Zero-allocation borrowed SPARQL Results XML parser over an in-memory UTF-8 slice.
pub fn parse_sparql_xml_borrowed<E: FromIoError>(
    bytes: &[u8],
    mut on_row: impl FnMut(&[Option<BorrowedTerm<'_>>]) -> Result<(), E>,
) -> Result<ResultsHeader, E> {
    let body = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let text = std::str::from_utf8(body).map_err(|e| {
        E::from(Error::RdfParse(format!(
            "SPARQL XML results: invalid UTF-8: {e}"
        )))
    })?;
    let mut sc = XmlResultsScanner::new(text);

    let Some(("sparql", _, false, false)) = sc.next_tag()? else {
        return Err(sc.err("expected <sparql> root element"));
    };

    let mut vars = Vec::new();
    let mut tmp = String::new();
    // Parse <head>
    let Some(("head", _, false, head_empty)) = sc.next_tag()? else {
        return Err(sc.err("expected <head> element"));
    };
    if !head_empty {
        while let Some((tag, attrs, is_end, is_empty)) = sc.next_tag()? {
            if is_end && tag == "head" {
                break;
            }
            if !is_end && tag == "variable" {
                let Some(name_slot) = find_xml_attr(attrs, "name", &mut tmp)? else {
                    return Err(sc.err("<variable> missing 'name' attribute"));
                };
                let name = match name_slot {
                    JsonStr::Slice(s) => s,
                    JsonStr::Buf => tmp.as_str(),
                };
                if !valid_var_name(name) {
                    return Err(sc.err(format!("invalid variable name '{name}'")));
                }
                vars.push(name.to_owned());
                if !is_empty {
                    let _ = sc.read_text_until_end("variable", &mut tmp)?;
                }
            } else if !is_end && !is_empty && tag == "link" {
                let _ = sc.read_text_until_end("link", &mut tmp)?;
            }
        }
    }

    // Next element: <boolean> or <results>
    let Some((next_tag, _, false, results_empty)) = sc.next_tag()? else {
        return Err(sc.err("expected <results> or <boolean>"));
    };
    if next_tag == "boolean" {
        let slot = sc.read_text_until_end("boolean", &mut tmp)?;
        let val = match slot {
            JsonStr::Slice(s) => s,
            JsonStr::Buf => tmp.as_str(),
        }
        .trim();
        return match val {
            "true" => Ok(ResultsHeader::Boolean(true)),
            "false" => Ok(ResultsHeader::Boolean(false)),
            _ => Err(sc.err(format!("invalid boolean '{val}'"))),
        };
    }
    if next_tag != "results" {
        return Err(sc.err(format!("expected <results>, found <{next_tag}>")));
    }
    if results_empty {
        return Ok(ResultsHeader::Solutions(vars));
    }

    let var_map = VarMap::new(vars.clone());
    let ncols = var_map.len();
    let mut val_bufs: Vec<String> = (0..ncols).map(|_| String::new()).collect();
    let mut dt_bufs: Vec<String> = (0..ncols).map(|_| String::new()).collect();
    let mut lang_bufs: Vec<String> = (0..ncols).map(|_| String::new()).collect();
    let mut slots: Vec<Option<JsonTermSlot<'_>>> = (0..ncols).map(|_| None).collect();
    let mut name_buf = String::new();
    let mut dir_buf = String::new();

    while let Some((tag, _, is_end, res_empty)) = sc.next_tag()? {
        if is_end && tag == "results" {
            break;
        }
        if is_end || tag != "result" {
            return Err(sc.err(format!("expected <result>, found <{tag}>")));
        }
        for s in &mut slots {
            *s = None;
        }
        if !res_empty {
            while let Some((btag, battrs, bend, bempty)) = sc.next_tag()? {
                if bend && btag == "result" {
                    break;
                }
                if bend || btag != "binding" {
                    return Err(sc.err(format!("expected <binding>, found <{btag}>")));
                }
                let Some(n_slot) = find_xml_attr(battrs, "name", &mut name_buf)? else {
                    return Err(sc.err("<binding> missing 'name' attribute"));
                };
                let vname = match n_slot {
                    JsonStr::Slice(s) => s,
                    JsonStr::Buf => name_buf.as_str(),
                };
                let Some(col) = var_map.get(vname) else {
                    return Err(sc.err(format!("undeclared variable '{vname}'")));
                };
                if bempty {
                    continue;
                }
                let Some((ttag, tattrs, false, tempty)) = sc.next_tag()? else {
                    return Err(sc.err("expected term element inside <binding>"));
                };
                let slot = match ttag {
                    "uri" => {
                        let s = if tempty {
                            JsonStr::Slice("")
                        } else {
                            sc.read_text_until_end("uri", &mut val_bufs[col])?
                        };
                        let iri = match s {
                            JsonStr::Slice(x) => x,
                            JsonStr::Buf => val_bufs[col].as_str(),
                        };
                        validate_iri_err::<E>(iri, "SPARQL XML results")?;
                        JsonTermSlot::Uri(s)
                    }
                    "bnode" => {
                        let s = if tempty {
                            JsonStr::Slice("")
                        } else {
                            sc.read_text_until_end("bnode", &mut val_bufs[col])?
                        };
                        let label = match s {
                            JsonStr::Slice(x) => x,
                            JsonStr::Buf => val_bufs[col].as_str(),
                        };
                        if label.is_empty() {
                            return Err(sc.err("empty blank node label"));
                        }
                        JsonTermSlot::BNode(s)
                    }
                    "literal" => {
                        let lang = find_xml_attr(tattrs, "xml:lang", &mut lang_bufs[col])?;
                        let dir_attr = find_xml_attr(tattrs, "its:dir", &mut dir_buf)?;
                        let dt = find_xml_attr(tattrs, "datatype", &mut dt_bufs[col])?;
                        let val = if tempty {
                            JsonStr::Slice("")
                        } else {
                            sc.read_text_until_end("literal", &mut val_bufs[col])?
                        };
                        let dir = match dir_attr {
                            None => None,
                            Some(JsonStr::Slice(d)) => {
                                Some(parse_direction(d, "SPARQL XML results")?)
                            }
                            Some(JsonStr::Buf) => {
                                Some(parse_direction(&dir_buf, "SPARQL XML results")?)
                            }
                        };
                        if let Some(l_slot) = lang {
                            let l_raw = match l_slot {
                                JsonStr::Slice(x) => x,
                                JsonStr::Buf => lang_bufs[col].as_str(),
                            };
                            if fast_valid_lang_tag(l_raw) {
                                JsonTermSlot::LitLang(val, l_slot, dir)
                            } else {
                                let checked = Literal::new_language_tagged_literal("", l_raw)
                                    .map_err(|e| {
                                        sc.err(format!("invalid language tag '{l_raw}': {e}"))
                                    })?;
                                let norm = checked.language().unwrap_or(l_raw).to_owned();
                                lang_bufs[col].clear();
                                lang_bufs[col].push_str(&norm);
                                JsonTermSlot::LitLang(val, JsonStr::Buf, dir)
                            }
                        } else if dir.is_some() {
                            return Err(sc.err("its:dir without xml:lang"));
                        } else if let Some(dt_slot) = dt {
                            let dt_str = match dt_slot {
                                JsonStr::Slice(x) => x,
                                JsonStr::Buf => dt_bufs[col].as_str(),
                            };
                            validate_iri_err::<E>(dt_str, "SPARQL XML results")?;
                            if dt_str == rdf::LANG_STRING.as_str()
                                || dt_str == rdf::DIR_LANG_STRING.as_str()
                            {
                                return Err(
                                    sc.err("rdf:langString / rdf:dirLangString without xml:lang")
                                );
                            }
                            if dt_str == xsd::STRING.as_str() {
                                JsonTermSlot::LitSimple(val)
                            } else {
                                JsonTermSlot::LitTyped(val, dt_slot)
                            }
                        } else {
                            JsonTermSlot::LitSimple(val)
                        }
                    }
                    "triple" => {
                        return Err(E::from(Error::Unsupported(
                            "SPARQL XML borrowed parser does not support triple terms".into(),
                        )));
                    }
                    other => return Err(sc.err(format!("unexpected element <{other}>"))),
                };
                slots[col] = Some(slot);
                let Some(("binding", _, true, false)) = sc.next_tag()? else {
                    return Err(sc.err("expected </binding>"));
                };
            }
        }
        emit_borrowed_row(
            ncols,
            |col| {
                slots[col].as_ref().map(|slot| {
                    slot.as_term(
                        val_bufs[col].as_str(),
                        dt_bufs[col].as_str(),
                        lang_bufs[col].as_str(),
                    )
                })
            },
            &mut on_row,
        )?;
    }

    Ok(ResultsHeader::Solutions(vars))
}

/// Owned SPARQL Results XML parser over an in-memory UTF-8 slice.
pub fn parse_sparql_xml_owned<E: FromIoError>(
    bytes: &[u8],
    mut on_row: impl FnMut(Vec<Option<Term>>) -> Result<(), E>,
) -> Result<ResultsHeader, E> {
    parse_sparql_xml_borrowed(bytes, |row| {
        let owned: Vec<Option<Term>> = row
            .iter()
            .map(|c| c.map(BorrowedTerm::into_owned))
            .collect();
        on_row(owned)
    })
}

// ============================================================================
// 4. SPARQL Results Thrift (`application/sparql-results+thrift`)
// ============================================================================

/// Zero-copy borrowed SPARQL Results Thrift decoder matching [`crate::jena_formats::ThriftResults`].
///
/// Decodes the leading `RDF_VarTuple` header followed by a stream of `RDF_DataTuple` rows,
/// borrowing IRIs, blank nodes, and literals directly from `bytes` with zero per-row heap
/// allocations.
pub fn parse_sparql_thrift_borrowed<E: FromIoError>(
    bytes: &[u8],
    mut on_row: impl FnMut(&[Option<BorrowedTerm<'_>>]) -> Result<(), E>,
) -> Result<Vec<String>, E> {
    let mut r = ThriftResultsSlice { b: bytes, pos: 0 };
    // Decode leading RDF_VarTuple (struct with field 1 = list<RDF_VAR>)
    let mut vars = Vec::new();
    let mut last = 0i16;
    while let Some((id, ty)) = r.field(&mut last)? {
        if id == 1 && ty == 9 {
            let (n, _et) = r.list_header()?;
            vars.reserve((n as usize).min(1024));
            for _ in 0..n {
                let mut vname = "";
                let mut vl = 0i16;
                while let Some((vid, vty)) = r.field(&mut vl)? {
                    if vid == 1 && vty == 8 {
                        vname = r.str_slice()?;
                    } else {
                        r.skip(vty, 0)?;
                    }
                }
                vars.push(vname.to_owned());
            }
        } else {
            r.skip(ty, 0)?;
        }
    }

    let ncols = vars.len();
    let mut val_bufs: Vec<String> = (0..ncols).map(|_| String::new()).collect();
    let mut lang_bufs: Vec<String> = (0..ncols).map(|_| String::new()).collect();
    let mut row_slots: Vec<Option<ThriftCellSlot<'_>>> = (0..ncols).map(|_| None).collect();

    while r.pos < r.b.len() {
        for s in &mut row_slots {
            *s = None;
        }
        let mut rlast = 0i16;
        let mut got_row = false;
        while let Some((id, ty)) = r.field(&mut rlast)? {
            if id == 1 && ty == 9 {
                got_row = true;
                let (n, _et) = r.list_header()?;
                if n as usize != ncols {
                    return Err(r.err("SPARQL Thrift row width does not match variable header"));
                }
                for col in 0..ncols {
                    row_slots[col] = r.read_cell_slot(&mut val_bufs[col], &mut lang_bufs[col])?;
                }
            } else {
                r.skip(ty, 0)?;
            }
        }
        if got_row {
            emit_borrowed_row(
                ncols,
                |col| {
                    row_slots[col]
                        .as_ref()
                        .map(|slot| slot.as_term(val_bufs[col].as_str(), lang_bufs[col].as_str()))
                },
                &mut on_row,
            )?;
        }
    }
    Ok(vars)
}

/// Owned SPARQL Results Thrift decoder over an in-memory slice.
pub fn parse_sparql_thrift_owned<E: FromIoError>(
    bytes: &[u8],
    mut on_row: impl FnMut(Vec<Option<Term>>) -> Result<(), E>,
) -> Result<Vec<String>, E> {
    parse_sparql_thrift_borrowed(bytes, |row| {
        let owned: Vec<Option<Term>> = row
            .iter()
            .map(|c| c.map(BorrowedTerm::into_owned))
            .collect();
        on_row(owned)
    })
}

enum ThriftCellSlot<'a> {
    Iri(&'a str),
    BNode(&'a str),
    LitSimple(&'a str),
    LitLangSlice(&'a str, &'a str, Option<BaseDirection>),
    LitLangBuf(&'a str, Option<BaseDirection>),
    LitTyped(&'a str, &'a str),
    LitValBuf(&'static str),
}

impl<'a> ThriftCellSlot<'a> {
    #[inline]
    fn as_term<'s>(&self, val_buf: &'s str, lang_buf: &'s str) -> BorrowedTerm<'s>
    where
        'a: 's,
    {
        match *self {
            ThriftCellSlot::Iri(s) => BorrowedTerm::NamedNode(s),
            ThriftCellSlot::BNode(b) => BorrowedTerm::BlankNode(b),
            ThriftCellSlot::LitSimple(v) => BorrowedTerm::Literal(BorrowedLiteral::Simple(v)),
            ThriftCellSlot::LitLangSlice(v, l, d) => {
                BorrowedTerm::Literal(BorrowedLiteral::LanguageTagged {
                    value: v,
                    language: l,
                    direction: d,
                })
            }
            ThriftCellSlot::LitLangBuf(v, d) => {
                BorrowedTerm::Literal(BorrowedLiteral::LanguageTagged {
                    value: v,
                    language: lang_buf,
                    direction: d,
                })
            }
            ThriftCellSlot::LitTyped(v, dt) => BorrowedTerm::Literal(BorrowedLiteral::Typed {
                value: v,
                datatype: dt,
            }),
            ThriftCellSlot::LitValBuf(dt) => BorrowedTerm::Literal(BorrowedLiteral::Typed {
                value: val_buf,
                datatype: dt,
            }),
        }
    }
}

struct ThriftResultsSlice<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> ThriftResultsSlice<'a> {
    #[cold]
    fn err<E: FromIoError>(&self, msg: &str) -> E {
        E::from(Error::RdfParse(format!("SPARQL Thrift results: {msg}")))
    }

    #[inline]
    fn byte<E: FromIoError>(&mut self) -> Result<u8, E> {
        if self.pos < self.b.len() {
            let v = self.b[self.pos];
            self.pos += 1;
            Ok(v)
        } else {
            Err(self.err("truncated body"))
        }
    }

    #[inline]
    fn varint<E: FromIoError>(&mut self) -> Result<u64, E> {
        let first = self.byte()?;
        if first < 0x80 {
            return Ok(u64::from(first));
        }
        let mut v = u64::from(first & 0x7f);
        for shift in (7..64).step_by(7) {
            let b = self.byte()?;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(self.err("malformed varint"))
    }

    #[inline]
    fn zigzag<E: FromIoError>(&mut self) -> Result<i64, E> {
        let v = self.varint()?;
        Ok(((v >> 1) as i64) ^ -((v & 1) as i64))
    }

    #[inline]
    fn str_slice<E: FromIoError>(&mut self) -> Result<&'a str, E> {
        let n = self.varint()? as usize;
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.b.len())
            .ok_or_else(|| self.err("truncated string"))?;
        let s =
            std::str::from_utf8(&self.b[self.pos..end]).map_err(|_| self.err("invalid UTF-8"))?;
        self.pos = end;
        Ok(s)
    }

    #[inline]
    fn field<E: FromIoError>(&mut self, last: &mut i16) -> Result<Option<(i16, u8)>, E> {
        let b = self.byte()?;
        if b == 0 {
            return Ok(None);
        }
        let ty = b & 0x0f;
        let delta = (b >> 4) as i16;
        let id = if delta == 0 {
            i16::try_from(self.zigzag()?).ok()
        } else {
            last.checked_add(delta)
        };
        let Some(id) = id else {
            return Err(self.err("field id out of range"));
        };
        *last = id;
        Ok(Some((id, ty)))
    }

    #[inline]
    fn list_header<E: FromIoError>(&mut self) -> Result<(u64, u8), E> {
        let b = self.byte()?;
        let n = (b >> 4) as u64;
        let n = if n == 15 { self.varint()? } else { n };
        Ok((n, b & 0x0f))
    }

    #[inline]
    fn read_single_str<E: FromIoError>(&mut self) -> Result<&'a str, E> {
        let mut s = "";
        let mut last = 0i16;
        while let Some((id, ty)) = self.field(&mut last)? {
            if id == 1 && ty == 8 {
                s = self.str_slice()?;
            } else {
                self.skip(ty, 1)?;
            }
        }
        Ok(s)
    }

    fn read_cell_slot<E: FromIoError>(
        &mut self,
        val_buf: &mut String,
        lang_buf: &mut String,
    ) -> Result<Option<ThriftCellSlot<'a>>, E> {
        let mut last = 0i16;
        let mut out: Option<Option<ThriftCellSlot<'a>>> = None;
        while let Some((id, ty)) = self.field(&mut last)? {
            let cell = match (id, ty) {
                (1, 12) => {
                    let iri = self.read_single_str()?;
                    validate_iri_err::<E>(iri, "SPARQL Thrift results")?;
                    Some(ThriftCellSlot::Iri(iri))
                }
                (2, 12) => {
                    let label = self.read_single_str()?;
                    Some(ThriftCellSlot::BNode(label))
                }
                (3, 12) => {
                    let (mut lex, mut lang, mut dir, mut dt) = ("", None, None, None);
                    let mut ll = 0i16;
                    while let Some((lid, lty)) = self.field(&mut ll)? {
                        match (lid, lty) {
                            (1, 8) => lex = self.str_slice()?,
                            (2, 8) => lang = Some(self.str_slice()?),
                            (3, 8) => dt = Some(self.str_slice()?),
                            (5, 8) => dir = Some(self.str_slice()?),
                            _ => self.skip(lty, 1)?,
                        }
                    }
                    if let Some(l) = lang.filter(|x| !x.is_empty()) {
                        let d = match dir.filter(|x| !x.is_empty()) {
                            None => None,
                            Some(ds) => Some(parse_direction(ds, "SPARQL Thrift results")?),
                        };
                        if fast_valid_lang_tag(l) {
                            Some(ThriftCellSlot::LitLangSlice(lex, l, d))
                        } else {
                            let checked = Literal::new_language_tagged_literal("", l)
                                .map_err(|_| self.err("invalid language tag"))?;
                            lang_buf.clear();
                            lang_buf.push_str(checked.language().unwrap_or(l));
                            Some(ThriftCellSlot::LitLangBuf(lex, d))
                        }
                    } else if let Some(d) = dt.filter(|x| !x.is_empty()) {
                        validate_iri_err::<E>(d, "SPARQL Thrift results")?;
                        if d == xsd::STRING.as_str() {
                            Some(ThriftCellSlot::LitSimple(lex))
                        } else {
                            Some(ThriftCellSlot::LitTyped(lex, d))
                        }
                    } else {
                        Some(ThriftCellSlot::LitSimple(lex))
                    }
                }
                (7, 12) => {
                    self.skip(ty, 0)?;
                    None // RDF_UNDEF (unbound cell)
                }
                (10, 6) => {
                    use std::fmt::Write as _;
                    let i = self.zigzag()?;
                    val_buf.clear();
                    let _ = write!(val_buf, "{i}");
                    Some(ThriftCellSlot::LitValBuf(xsd::INTEGER.as_str()))
                }
                (11, 7) => {
                    let end = self
                        .pos
                        .checked_add(8)
                        .filter(|&e| e <= self.b.len())
                        .ok_or_else(|| self.err("truncated double"))?;
                    let d = f64::from_le_bytes(self.b[self.pos..end].try_into().unwrap());
                    self.pos = end;
                    val_buf.clear();
                    val_buf.push_str(&format!("{d:E}"));
                    Some(ThriftCellSlot::LitValBuf(xsd::DOUBLE.as_str()))
                }
                _ => {
                    self.skip(ty, 0)?;
                    continue;
                }
            };
            out = Some(cell);
        }
        out.ok_or_else(|| self.err("empty RDF_Term in SPARQL Thrift row"))
    }

    fn skip<E: FromIoError>(&mut self, ty: u8, depth: usize) -> Result<(), E> {
        if depth > 64 {
            return Err(self.err("body nested too deeply"));
        }
        match ty {
            1 | 2 => {}
            3 => {
                let _ = self.byte()?;
            }
            4..=6 => {
                let _ = self.varint()?;
            }
            7 => {
                if self.pos + 8 > self.b.len() {
                    return Err(self.err("truncated double"));
                }
                self.pos += 8;
            }
            8 => {
                let n = self.varint()? as usize;
                if self.pos.checked_add(n).is_none_or(|e| e > self.b.len()) {
                    return Err(self.err("truncated binary"));
                }
                self.pos += n;
            }
            9 | 10 => {
                let (n, et) = self.list_header()?;
                for _ in 0..n {
                    if et == 1 || et == 2 {
                        let _ = self.byte()?;
                    } else {
                        self.skip(et, depth + 1)?;
                    }
                }
            }
            11 => {
                let n = self.varint()?;
                if n > 0 {
                    let kv = self.byte()?;
                    let kt = kv >> 4;
                    let vt = kv & 0x0f;
                    for _ in 0..n {
                        if kt == 1 || kt == 2 {
                            let _ = self.byte()?;
                        } else {
                            self.skip(kt, depth + 1)?;
                        }
                        if vt == 1 || vt == 2 {
                            let _ = self.byte()?;
                        } else {
                            self.skip(vt, depth + 1)?;
                        }
                    }
                }
            }
            12 => {
                let mut last = 0i16;
                while let Some((_, t)) = self.field(&mut last)? {
                    self.skip(t, depth + 1)?;
                }
            }
            _ => return Err(self.err("unknown Thrift field type")),
        }
        Ok(())
    }
}
