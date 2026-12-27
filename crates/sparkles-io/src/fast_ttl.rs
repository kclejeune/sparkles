//! High-throughput Turtle & TriG parser with ASCII LUT lexing, pre-validated prefix
//! tables, direct statement-loop parsing, zero-allocation borrowed streaming, and exact
//! sound parallel chunking for both Turtle and TriG.
//!
//! Documents containing RDF 1.2 triple terms, reified triples, or annotations (`<<`,
//! `{|`, `~`) are detected up front via SIMD `memchr`/`memmem` and delegated directly to
//! `oxttl` for 100% W3C RDF 1.2 conformance. All W3C Turtle 1.1 / TriG 1.1 constructs
//! (plus RDF 1.2 directional language tags `@lang--ltr`/`@lang--rtl` and `@version`/
//! `VERSION`) are parsed directly on the fast path.

use crate::fast_validate::{
    BNODE_CONT_ASCII, BNODE_FIRST_ASCII, BorrowedGraphName, BorrowedLiteral, BorrowedQuad,
    BorrowedSubject, BorrowedTerm, HEX_LUT, PN_CHARS_ASCII, PN_CHARS_BASE_ASCII,
    fast_valid_strict_iri, is_safe_prefix_namespace, parse_hex4, parse_hex8, unescape_iri_uchar,
    valid_iri, valid_lang_tag,
};
use crate::{Error, FromIoError};
use oxiri::Iri;
use oxrdf::vocab::{rdf, xsd};
use oxrdf::{BaseDirection, BlankNode, GraphName, NamedNode, NamedOrBlankNode, Quad};
use oxrdfio::{RdfFormat, RdfParser};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use std::collections::BTreeMap;

/// Maximum nesting depth for blank node property lists `[ ... ]` and collections `( ... )`.
const MAX_NESTING_DEPTH: usize = 256;

/// Returns `true` if `slice` contains RDF 1.2 triple terms, reified triples, or annotation
/// syntax (`<<`, `{|`, or `~`) outside IRIs, string literals, comments, and `PN_LOCAL_ESC`
/// escapes (or begins with a UTF-8 byte order mark, which `oxttl` refuses with its line).
#[inline]
pub(crate) fn needs_oxttl_rdf12(slice: &[u8]) -> bool {
    if slice.starts_with(b"\xEF\xBB\xBF") {
        return true;
    }
    if memchr::memmem::find(slice, b"<<").is_none()
        && memchr::memmem::find(slice, b"{|").is_none()
        && memchr::memchr(b'~', slice).is_none()
    {
        return false;
    }
    has_rdf12_outside_literals(slice)
}

/// Lexically scan `slice` skipping IRIs, string literals, comments, and backslash escapes
/// to determine whether `<<`, `{|`, or `~` actually appears in RDF 1.2 token position.
fn has_rdf12_outside_literals(bytes: &[u8]) -> bool {
    const SCAN: [bool; 256] = {
        let mut t = [false; 256];
        t[b'"' as usize] = true;
        t[b'\'' as usize] = true;
        t[b'<' as usize] = true;
        t[b'#' as usize] = true;
        t[b'\\' as usize] = true;
        t[b'{' as usize] = true;
        t[b'~' as usize] = true;
        t
    };
    let len = bytes.len();
    let mut p = 0usize;
    while p < len {
        while p < len && !SCAN[bytes[p] as usize] {
            p += 1;
        }
        if p >= len {
            return false;
        }
        match bytes[p] {
            b'~' => return true,
            b'{' => {
                if bytes.get(p + 1) == Some(&b'|') {
                    return true;
                }
                p += 1;
            }
            b'<' => {
                if bytes.get(p + 1) == Some(&b'<') {
                    return true;
                }
                p += 1;
                loop {
                    let Some(off) = memchr::memchr2(b'>', b'\\', &bytes[p..]) else {
                        return false;
                    };
                    p += off;
                    if bytes[p] == b'>' {
                        p += 1;
                        break;
                    }
                    p += 2;
                    if p >= len {
                        return false;
                    }
                }
            }
            b'#' => {
                p += 1;
                if let Some(off) = memchr::memchr2(b'\n', b'\r', &bytes[p..]) {
                    p += off + 1;
                } else {
                    return false;
                }
            }
            b'"' | b'\'' => {
                let q = bytes[p];
                let is_long = bytes.get(p + 1) == Some(&q) && bytes.get(p + 2) == Some(&q);
                if is_long {
                    p += 3;
                    loop {
                        let Some(off) = memchr::memchr2(q, b'\\', &bytes[p..]) else {
                            return false;
                        };
                        p += off;
                        if bytes[p] == q {
                            if bytes.get(p + 1) == Some(&q) && bytes.get(p + 2) == Some(&q) {
                                p += 3;
                                break;
                            }
                            p += 1;
                        } else {
                            p += 2;
                            if p >= len {
                                return false;
                            }
                        }
                    }
                } else {
                    p += 1;
                    loop {
                        let Some(off) = memchr::memchr2(q, b'\\', &bytes[p..]) else {
                            return false;
                        };
                        p += off;
                        if bytes[p] == q {
                            p += 1;
                            break;
                        }
                        p += 2;
                        if p >= len {
                            return false;
                        }
                    }
                }
            }
            b'\\' => {
                p += 2;
            }
            _ => p += 1,
        }
    }
    false
}

/// The IRI of a prefix, with what a check of the names in it needs to know.
#[derive(Clone)]
pub(crate) struct Namespace {
    pub(crate) iri: String,
    /// Whether an ASCII local name without `:`, `%` and `\` always gives a valid IRI.
    pub(crate) safe: bool,
    /// Whether the IRI has no path, so that a local name can change its other parts.
    pub(crate) pathless: bool,
}

impl Namespace {
    fn new(iri: String) -> Self {
        Self {
            safe: is_safe_prefix_namespace(&iri),
            pathless: Iri::parse_unchecked(iri.as_str()).path().is_empty(),
            iri,
        }
    }
}

/// Fast prefix table: linear scan for small prefix sets (<= 16 entries, the 99% case)
/// with automatic `FxHashMap` acceleration for large ontology headers.
#[derive(Clone, Default)]
pub(crate) struct PrefixTable {
    entries: Vec<(String, Namespace)>,
    index: FxHashMap<String, usize>,
}

impl PrefixTable {
    #[inline]
    pub(crate) fn insert(&mut self, prefix: String, ns: String) {
        let ns = Namespace::new(ns);
        if self.entries.len() <= 16 && self.index.is_empty() {
            for (p, existing) in &mut self.entries {
                if p == &prefix {
                    *existing = ns;
                    return;
                }
            }
            self.entries.push((prefix, ns));
            if self.entries.len() > 16 {
                self.index.reserve(self.entries.len());
                for (i, (p, _)) in self.entries.iter().enumerate() {
                    self.index.insert(p.clone(), i);
                }
            }
            return;
        }
        if let Some(&idx) = self.index.get(&prefix) {
            self.entries[idx].1 = ns;
        } else {
            let idx = self.entries.len();
            self.index.insert(prefix.clone(), idx);
            self.entries.push((prefix, ns));
        }
    }

    #[inline]
    pub(crate) fn get(&self, prefix: &str) -> Option<&Namespace> {
        if self.index.is_empty() {
            self.entries
                .iter()
                .find(|(p, _)| p == prefix)
                .map(|(_, ns)| ns)
        } else {
            let &idx = self.index.get(prefix)?;
            Some(&self.entries[idx].1)
        }
    }

    pub(crate) fn to_btree_map(&self) -> BTreeMap<String, String> {
        self.entries
            .iter()
            .map(|(k, v)| (k.clone(), v.iri.clone()))
            .collect()
    }
}

/// Checks W3C `PN_CHARS_BASE` for non-ASCII characters (matching `oxttl`).
#[inline]
fn is_pn_chars_base_unicode(c: char) -> bool {
    matches!(
        c,
        '\u{00C0}'..='\u{00D6}'
            | '\u{00D8}'..='\u{00F6}'
            | '\u{00F8}'..='\u{02FF}'
            | '\u{0370}'..='\u{037D}'
            | '\u{037F}'..='\u{1FFF}'
            | '\u{200C}'..='\u{200D}'
            | '\u{2070}'..='\u{218F}'
            | '\u{2C00}'..='\u{2FEF}'
            | '\u{3001}'..='\u{D7FF}'
            | '\u{F900}'..='\u{FDCF}'
            | '\u{FDF0}'..='\u{FFFD}'
            | '\u{10000}'..='\u{EFFFF}'
    )
}

#[inline]
fn is_pn_chars_u_unicode(c: char) -> bool {
    is_pn_chars_base_unicode(c)
}

#[inline]
fn is_pn_chars_unicode(c: char) -> bool {
    is_pn_chars_u_unicode(c)
        || matches!(c, '\u{00B7}' | '\u{0300}'..='\u{036F}' | '\u{203F}'..='\u{2040}')
}

/// Characters allowed after `\` in `PN_LOCAL_ESC` (Turtle 1.1 [172s]).
#[inline]
fn is_pn_local_esc(b: u8) -> bool {
    matches!(
        b,
        b'_' | b'~'
            | b'.'
            | b'-'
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
            | b'/'
            | b'?'
            | b'#'
            | b'@'
            | b'%'
    )
}

/// Active subject or graph representation inside `FastTtl` (either owned `String` for
/// nested/reusable contexts or borrowed directly).
#[derive(Clone)]
enum OwnedNode {
    Named(String),
    Blank(String),
}

impl OwnedNode {
    #[inline]
    fn as_borrowed_subject(&self) -> BorrowedSubject<'_> {
        match self {
            OwnedNode::Named(s) => BorrowedSubject::NamedNode(s.as_str()),
            OwnedNode::Blank(b) => BorrowedSubject::BlankNode(b.as_str()),
        }
    }

    #[inline]
    fn as_borrowed_graph(&self) -> BorrowedGraphName<'_> {
        match self {
            OwnedNode::Named(s) => BorrowedGraphName::NamedNode(s.as_str()),
            OwnedNode::Blank(b) => BorrowedGraphName::BlankNode(b.as_str()),
        }
    }
}

/// Internal sink abstraction allowing one parser implementation to serve both zero-alloc
/// borrowed streaming AND fast owned `Quad` emission (with cached `Subject`/`Predicate`/
/// `GraphName` across `;` and `,` lists).
trait TtlEmit<E> {
    fn emit(&mut self, q: BorrowedQuad<'_>) -> Result<(), E>;
}

struct BorrowedEmitter<F>(F);

impl<E, F: FnMut(BorrowedQuad<'_>) -> Result<(), E>> TtlEmit<E> for BorrowedEmitter<F> {
    #[inline]
    fn emit(&mut self, q: BorrowedQuad<'_>) -> Result<(), E> {
        (self.0)(q)
    }
}

struct OwnedEmitter<F> {
    sink: F,
    last_subj: Option<NamedOrBlankNode>,
    last_pred: Option<NamedNode>,
    last_graph: GraphName,
    last_graph_is_default: bool,
}

impl<F> OwnedEmitter<F> {
    #[inline]
    fn new(sink: F) -> Self {
        Self {
            sink,
            last_subj: None,
            last_pred: None,
            last_graph: GraphName::DefaultGraph,
            last_graph_is_default: true,
        }
    }
}

impl<E, F: FnMut(Quad) -> Result<(), E>> TtlEmit<E> for OwnedEmitter<F> {
    #[inline]
    fn emit(&mut self, q: BorrowedQuad<'_>) -> Result<(), E> {
        let subject = match (&self.last_subj, q.subject) {
            (Some(NamedOrBlankNode::NamedNode(n)), BorrowedSubject::NamedNode(s))
                if n.as_str() == s =>
            {
                NamedOrBlankNode::NamedNode(n.clone())
            }
            (Some(NamedOrBlankNode::BlankNode(b)), BorrowedSubject::BlankNode(s))
                if b.as_str() == s =>
            {
                NamedOrBlankNode::BlankNode(b.clone())
            }
            _ => {
                let s = q.subject.into_owned();
                self.last_subj = Some(s.clone());
                s
            }
        };
        let predicate = match &self.last_pred {
            Some(p) if p.as_str() == q.predicate => p.clone(),
            _ => {
                let p = NamedNode::new_unchecked(q.predicate);
                self.last_pred = Some(p.clone());
                p
            }
        };
        let graph_name = match q.graph_name {
            BorrowedGraphName::DefaultGraph => {
                if !self.last_graph_is_default {
                    self.last_graph = GraphName::DefaultGraph;
                    self.last_graph_is_default = true;
                }
                GraphName::DefaultGraph
            }
            BorrowedGraphName::NamedNode(g) => {
                if let GraphName::NamedNode(existing) = &self.last_graph
                    && existing.as_str() == g
                {
                    GraphName::NamedNode(existing.clone())
                } else {
                    let gn = NamedNode::new_unchecked(g);
                    self.last_graph = GraphName::NamedNode(gn.clone());
                    self.last_graph_is_default = false;
                    GraphName::NamedNode(gn)
                }
            }
            BorrowedGraphName::BlankNode(g) => {
                if let GraphName::BlankNode(existing) = &self.last_graph
                    && existing.as_str() == g
                {
                    GraphName::BlankNode(existing.clone())
                } else {
                    let gn = BlankNode::new_unchecked(g);
                    self.last_graph = GraphName::BlankNode(gn.clone());
                    self.last_graph_is_default = false;
                    GraphName::BlankNode(gn)
                }
            }
        };
        let object = q.object.into_owned();
        (self.sink)(Quad {
            subject,
            predicate,
            object,
            graph_name,
        })
    }
}

struct ParserState<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    trig: bool,
    lenient: bool,
    name: &'a str,
    default_graph: Option<&'a str>,
    prefixes: PrefixTable,
    base: Option<Iri<String>>,
    /// Active graph name (None = default graph, mapped to `default_graph` if configured).
    cur_graph: Option<OwnedNode>,
    /// Reusable scratch buffers for top-level statement terms.
    subj_buf: String,
    pred_buf: String,
    obj_buf: String,
    dt_buf: String,
    lang_buf: String,
    temp_buf: String,
    depth: usize,
}

impl<'a> ParserState<'a> {
    fn new(
        src: &'a str,
        trig: bool,
        lenient: bool,
        name: &'a str,
        default_graph: Option<&'a str>,
        prefixes: PrefixTable,
        base: Option<Iri<String>>,
    ) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            trig,
            lenient,
            name,
            default_graph,
            prefixes,
            base,
            cur_graph: None,
            subj_buf: String::with_capacity(128),
            pred_buf: String::with_capacity(128),
            obj_buf: String::with_capacity(256),
            dt_buf: String::with_capacity(96),
            lang_buf: String::with_capacity(16),
            temp_buf: String::with_capacity(128),
            depth: 0,
        }
    }

    #[cold]
    fn err<E: FromIoError>(&self, msg: impl std::fmt::Display) -> E {
        E::from(Error::RdfParse(format!("{}: {msg}", self.name)))
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    #[inline]
    fn skip_ws(&mut self) {
        let bytes = self.bytes;
        let len = bytes.len();
        let mut p = self.pos;
        loop {
            while p < len {
                let b = bytes[p];
                if b == b' ' || b == b'\t' || b == b'\n' || b == b'\r' {
                    p += 1;
                } else {
                    break;
                }
            }
            if p < len && bytes[p] == b'#' {
                p += 1;
                if let Some(off) = memchr::memchr2(b'\n', b'\r', &bytes[p..]) {
                    p += off + 1;
                } else {
                    p = len;
                }
                continue;
            }
            break;
        }
        self.pos = p;
    }

    #[inline]
    fn active_graph(&self) -> BorrowedGraphName<'_> {
        match &self.cur_graph {
            Some(g) => g.as_borrowed_graph(),
            None => match self.default_graph {
                Some(g) => BorrowedGraphName::NamedNode(g),
                None => BorrowedGraphName::DefaultGraph,
            },
        }
    }

    /// Resolve and validate an unescaped IRI string against `self.base`.
    #[inline]
    fn resolve_iri<E: FromIoError>(&self, raw: &str, out: &mut String) -> Result<(), E> {
        out.clear();
        if let Some(base) = &self.base {
            // Fast path: already-valid absolute HTTP(S)/URN IRI with no dot-segments.
            if fast_valid_strict_iri(raw) && !raw.contains("/.") {
                out.push_str(raw);
                return Ok(());
            }
            if self.lenient {
                out.push_str(&base.resolve_unchecked(raw).into_inner());
                return Ok(());
            }
            match base.resolve(raw) {
                Ok(resolved) => {
                    out.push_str(resolved.as_str());
                    Ok(())
                }
                Err(e) => Err(self.err(format!("invalid IRI '{raw}': {e}"))),
            }
        } else if self.lenient {
            out.push_str(raw);
            Ok(())
        } else {
            if !valid_iri(raw, false) {
                return Err(self.err(format!("invalid IRI '{raw}'")));
            }
            out.push_str(raw);
            Ok(())
        }
    }

    /// Parse `<...>` IRI, always writing the result into `out`.
    #[inline]
    fn parse_iri_into_buf<E: FromIoError>(&mut self, out: &mut String) -> Result<(), E> {
        out.clear();
        if self.peek() != Some(b'<') {
            return Err(self.err("expected '<' starting IRI"));
        }
        let start = self.pos + 1;
        let rest = &self.bytes[start..];
        if self.lenient && rest.first() == Some(&b'<') {
            return Err(self.err("expected an IRI, found '<<'"));
        }
        let Some(first) = memchr::memchr2(b'>', b'\\', rest) else {
            return Err(self.err("unterminated IRI"));
        };
        if rest[first] == b'>' {
            let raw = &self.src[start..start + first];
            self.pos = start + first + 1;
            return self.resolve_iri(raw, out);
        }
        let mut raw_buf = String::with_capacity(first + 32);
        let mut scan_pos = 0usize;
        let mut scan = first;
        loop {
            if scan > scan_pos {
                raw_buf.push_str(&self.src[start + scan_pos..start + scan]);
            }
            match rest[scan] {
                b'>' => {
                    self.pos = start + scan + 1;
                    break;
                }
                b'\\' => {
                    let Some((len, ch)) = unescape_iri_uchar(rest, scan, self.lenient) else {
                        return Err(self.err("invalid escape in IRI"));
                    };
                    raw_buf.push(ch);
                    scan_pos = scan + len;
                }
                _ => unreachable!(),
            }
            let Some(next) = memchr::memchr2(b'>', b'\\', &rest[scan_pos..]) else {
                return Err(self.err("unterminated IRI"));
            };
            scan = scan_pos + next;
        }
        self.resolve_iri(&raw_buf, out)
    }

    /// Parse `<...>` IRI into `out`, returning `&str` pointing either directly into
    /// `self.src` (zero copy!) or into `out`.
    fn parse_iri_into<'b, E: FromIoError>(&mut self, out: &'b mut String) -> Result<&'b str, E>
    where
        'a: 'b,
    {
        if self.peek() != Some(b'<') {
            return Err(self.err("expected '<' starting IRI"));
        }
        let start = self.pos + 1;
        let rest = &self.bytes[start..];
        if self.lenient && rest.first() == Some(&b'<') {
            return Err(self.err("expected an IRI, found '<<'"));
        }
        let Some(first) = memchr::memchr2(b'>', b'\\', rest) else {
            return Err(self.err("unterminated IRI"));
        };
        if rest[first] == b'>' {
            let raw = &self.src[start..start + first];
            self.pos = start + first + 1;
            // Fast zero-copy path when no base resolution is needed.
            if self.base.is_none() {
                if !self.lenient && !valid_iri(raw, false) {
                    return Err(self.err(format!("invalid IRI '{raw}'")));
                }
                return Ok(raw);
            }
            if fast_valid_strict_iri(raw) && !raw.contains("/.") {
                return Ok(raw);
            }
            self.resolve_iri(raw, out)?;
            return Ok(out.as_str());
        }
        // Slow path: IRI with \u / \U escapes.
        let mut raw_buf = String::with_capacity(first + 32);
        let mut scan_pos = 0usize;
        let mut scan = first;
        loop {
            if scan > scan_pos {
                raw_buf.push_str(&self.src[start + scan_pos..start + scan]);
            }
            match rest[scan] {
                b'>' => {
                    self.pos = start + scan + 1;
                    break;
                }
                b'\\' => {
                    let Some((len, ch)) = unescape_iri_uchar(rest, scan, self.lenient) else {
                        return Err(self.err("invalid escape in IRI"));
                    };
                    raw_buf.push(ch);
                    scan_pos = scan + len;
                }
                _ => unreachable!(),
            }
            let Some(next) = memchr::memchr2(b'>', b'\\', &rest[scan_pos..]) else {
                return Err(self.err("unterminated IRI"));
            };
            scan = scan_pos + next;
        }
        self.resolve_iri(&raw_buf, out)?;
        Ok(out.as_str())
    }

    /// Scan `PN_PREFIX` (without trailing `:`), returning the slice.
    #[inline]
    fn scan_pn_prefix<E: FromIoError>(&mut self) -> Result<&'a str, E> {
        let start = self.pos;
        let bytes = self.bytes;
        let len = bytes.len();
        let mut p = start;
        if p < len && bytes[p] != b':' {
            let b = bytes[p];
            if b < 0x80 {
                if !PN_CHARS_BASE_ASCII[b as usize] {
                    return Err(self.err("invalid start of prefix"));
                }
                p += 1;
            } else {
                let ch = self.src[p..].chars().next().unwrap();
                if !is_pn_chars_base_unicode(ch) {
                    return Err(self.err("invalid start of prefix"));
                }
                p += ch.len_utf8();
            }
            while p < len {
                let b = bytes[p];
                if b < 0x80 {
                    if PN_CHARS_ASCII[b as usize] || b == b'.' {
                        p += 1;
                    } else {
                        break;
                    }
                } else {
                    let ch = self.src[p..].chars().next().unwrap();
                    if is_pn_chars_unicode(ch) {
                        p += ch.len_utf8();
                    } else {
                        break;
                    }
                }
            }
        }
        let prefix = &self.src[start..p];
        if prefix.ends_with('.') {
            return Err(self.err("prefix cannot end with '.'"));
        }
        if bytes.get(p) != Some(&b':') {
            return Err(self.err("expected ':' after prefix"));
        }
        self.pos = p + 1;
        Ok(prefix)
    }

    /// Parse `prefix:local` into `out` (guaranteed to write expanded IRI into `out`).
    #[inline]
    fn parse_prefixed_name_into<'b, E: FromIoError>(
        &mut self,
        prefix: &str,
        out: &'b mut String,
    ) -> Result<&'b str, E> {
        let Some(ns) = self.prefixes.get(prefix) else {
            return Err(self.err(format!("undeclared prefix '{prefix}:'")));
        };
        out.clear();
        out.push_str(&ns.iri);

        let bytes = self.bytes;
        let len = bytes.len();
        let start = self.pos;
        let mut p = start;
        let mut needs_validate = !ns.safe;
        let mut trailing_dots = 0usize;
        let mut copied_up_to = start;

        // Fast pure-ASCII PN_LOCAL loop (handles 99.9% of all prefixed names).
        if p < len {
            let first = bytes[p];
            let valid_first = if first < 0x80 {
                BNODE_FIRST_ASCII[first as usize]
                    || first == b':'
                    || first == b'%'
                    || first == b'\\'
            } else {
                let ch = self.src[p..].chars().next().unwrap();
                is_pn_chars_u_unicode(ch)
            };
            if valid_first {
                while p < len {
                    let b = bytes[p];
                    if b < 0x80 {
                        if PN_CHARS_ASCII[b as usize] {
                            trailing_dots = 0;
                            p += 1;
                        } else if b == b'.' {
                            trailing_dots += 1;
                            p += 1;
                        } else if b == b':' {
                            needs_validate = true;
                            trailing_dots = 0;
                            p += 1;
                        } else if b == b'%' {
                            let (Some(&h1), Some(&h2)) = (bytes.get(p + 1), bytes.get(p + 2))
                            else {
                                return Err(self.err("truncated percent escape in prefixed name"));
                            };
                            if (HEX_LUT[h1 as usize] | HEX_LUT[h2 as usize]) & 0xF0 != 0 {
                                return Err(self.err("invalid percent escape in prefixed name"));
                            }
                            needs_validate = true;
                            trailing_dots = 0;
                            p += 3;
                        } else if b == b'\\' {
                            let Some(&esc) = bytes.get(p + 1) else {
                                return Err(self.err("truncated escape in prefixed name"));
                            };
                            if !esc.is_ascii() || (!self.lenient && !is_pn_local_esc(esc)) {
                                return Err(self.err("invalid escape in prefixed name"));
                            }
                            if matches!(esc, b'/' | b'?' | b'#' | b'@' | b'%') {
                                needs_validate = true;
                            }
                            if p > copied_up_to {
                                out.push_str(&self.src[copied_up_to..p]);
                            }
                            out.push(esc as char);
                            trailing_dots = 0;
                            p += 2;
                            copied_up_to = p;
                        } else {
                            break;
                        }
                    } else {
                        let ch = self.src[p..].chars().next().unwrap();
                        if is_pn_chars_unicode(ch) {
                            needs_validate = true;
                            trailing_dots = 0;
                            p += ch.len_utf8();
                        } else {
                            break;
                        }
                    }
                }
            }
        }

        // Backtrack unescaped trailing dots (e.g. `ex:foo.` -> `ex:foo` + `.`).
        let effective_end = p - trailing_dots;
        if effective_end > copied_up_to {
            out.push_str(&self.src[copied_up_to..effective_end]);
        }
        self.pos = effective_end;

        // Even in lenient mode, `oxttl` checks the names of a namespace without a path, where a
        // local name can extend the authority and an escaped `#` can be a second one.
        let checked = if self.lenient {
            ns.pathless
        } else {
            needs_validate
        };
        if checked && !valid_iri(out.as_str(), false) {
            return Err(self.err(format!("invalid IRI from prefixed name '{}'", out)));
        }
        Ok(out.as_str())
    }

    /// Parse `_:label`, returning borrowed label slice.
    fn parse_bnode<E: FromIoError>(&mut self) -> Result<&'a str, E> {
        if !self.bytes[self.pos..].starts_with(b"_:") {
            return Err(self.err("expected '_:'"));
        }
        let start = self.pos + 2;
        let bytes = self.bytes;
        let len = bytes.len();
        let mut p = start;
        if p >= len {
            return Err(self.err("empty blank node label"));
        }
        let first = bytes[p];
        if first < 0x80 {
            if !BNODE_FIRST_ASCII[first as usize] {
                return Err(self.err("invalid blank node label start"));
            }
            p += 1;
        } else {
            let ch = self.src[p..].chars().next().unwrap();
            if !is_pn_chars_u_unicode(ch) {
                return Err(self.err("invalid blank node label start"));
            }
            p += ch.len_utf8();
        }
        let mut trailing_dots = 0usize;
        while p < len {
            let b = bytes[p];
            if b < 0x80 {
                if BNODE_CONT_ASCII[b as usize] {
                    trailing_dots = 0;
                    p += 1;
                } else if b == b'.' {
                    trailing_dots += 1;
                    p += 1;
                } else {
                    break;
                }
            } else {
                let ch = self.src[p..].chars().next().unwrap();
                if is_pn_chars_unicode(ch) {
                    trailing_dots = 0;
                    p += ch.len_utf8();
                } else {
                    break;
                }
            }
        }
        p -= trailing_dots;
        if p == start {
            return Err(self.err("empty blank node label"));
        }
        self.pos = p;
        Ok(&self.src[start..p])
    }

    /// Parse a short (`"..."` / `'...'`) or long (`"""..."""` / `'''...'''`) string
    /// literal body, returning either a zero-copy slice of `self.src` or `val_buf`.
    fn parse_string_body<'b, E: FromIoError>(
        &mut self,
        val_buf: &'b mut String,
    ) -> Result<&'b str, E>
    where
        'a: 'b,
    {
        let quote = self.bytes[self.pos];
        let is_long = self.bytes.get(self.pos + 1) == Some(&quote)
            && self.bytes.get(self.pos + 2) == Some(&quote);
        if is_long {
            self.pos += 3;
            let start = self.pos;
            let rest = &self.bytes[start..];
            let mut scan_pos = 0usize;
            let mut used_buf = false;
            loop {
                let Some(off) = memchr::memchr2(quote, b'\\', &rest[scan_pos..]) else {
                    return Err(self.err("unterminated long string literal"));
                };
                let at = scan_pos + off;
                if rest[at] == quote {
                    if rest.get(at + 1) == Some(&quote) && rest.get(at + 2) == Some(&quote) {
                        self.pos = start + at + 3;
                        if !used_buf {
                            return Ok(&self.src[start..start + at]);
                        }
                        if at > scan_pos {
                            val_buf.push_str(&self.src[start + scan_pos..start + at]);
                        }
                        return Ok(val_buf.as_str());
                    }
                    if !used_buf {
                        val_buf.clear();
                        used_buf = true;
                    }
                    val_buf.push_str(&self.src[start + scan_pos..start + at + 1]);
                    scan_pos = at + 1;
                } else {
                    if !used_buf {
                        val_buf.clear();
                        used_buf = true;
                    }
                    if at > scan_pos {
                        val_buf.push_str(&self.src[start + scan_pos..start + at]);
                    }
                    let (len, ch) = self.unescape_string_char(rest, at)?;
                    val_buf.push(ch);
                    scan_pos = at + len;
                }
            }
        } else {
            self.pos += 1;
            let start = self.pos;
            let rest = &self.bytes[start..];
            let Some(first) = memchr::memchr2(quote, b'\\', rest) else {
                return Err(self.err("unterminated string literal"));
            };
            if !self.lenient && memchr::memchr2(b'\n', b'\r', &rest[..first]).is_some() {
                return Err(self.err("unescaped line break in short string literal"));
            }
            if rest[first] == quote {
                self.pos = start + first + 1;
                return Ok(&self.src[start..start + first]);
            }
            val_buf.clear();
            let mut scan_pos = 0usize;
            let mut scan = first;
            loop {
                if scan > scan_pos {
                    val_buf.push_str(&self.src[start + scan_pos..start + scan]);
                }
                if rest[scan] == quote {
                    self.pos = start + scan + 1;
                    return Ok(val_buf.as_str());
                }
                let (len, ch) = self.unescape_string_char(rest, scan)?;
                val_buf.push(ch);
                scan_pos = scan + len;
                let Some(next) = memchr::memchr2(quote, b'\\', &rest[scan_pos..]) else {
                    return Err(self.err("unterminated string literal"));
                };
                if !self.lenient
                    && memchr::memchr2(b'\n', b'\r', &rest[scan_pos..scan_pos + next]).is_some()
                {
                    return Err(self.err("unescaped line break in short string literal"));
                }
                scan = scan_pos + next;
            }
        }
    }

    #[inline]
    fn unescape_string_char<E: FromIoError>(
        &self,
        rest: &[u8],
        at: usize,
    ) -> Result<(usize, char), E> {
        let Some(&esc) = rest.get(at + 1) else {
            return Err(self.err("truncated string escape"));
        };
        match esc {
            b't' => Ok((2, '\t')),
            b'b' => Ok((2, '\x08')),
            b'n' => Ok((2, '\n')),
            b'r' => Ok((2, '\r')),
            b'f' => Ok((2, '\x0C')),
            b'"' => Ok((2, '"')),
            b'\'' => Ok((2, '\'')),
            b'\\' => Ok((2, '\\')),
            b'u' => {
                let Some(slice) = rest.get(at + 2..at + 6) else {
                    return Err(self.err("truncated \\u escape"));
                };
                if let Some(c) = parse_hex4(slice) {
                    return Ok((6, c));
                }
                // Lenient UTF-16 surrogate pair handling matching oxttl
                if self.lenient
                    && rest.get(at + 6..at + 8) == Some(b"\\u")
                    && let Some(low_slice) = rest.get(at + 8..at + 12)
                    && let (Ok(hi), Ok(lo)) = (
                        u16::from_str_radix(std::str::from_utf8(slice).unwrap_or(""), 16),
                        u16::from_str_radix(std::str::from_utf8(low_slice).unwrap_or(""), 16),
                    )
                    && let Some(Ok(c)) = char::decode_utf16([hi, lo]).next()
                {
                    return Ok((12, c));
                }
                Err(self.err("invalid \\u escape"))
            }
            b'U' => {
                let Some(slice) = rest.get(at + 2..at + 10) else {
                    return Err(self.err("truncated \\U escape"));
                };
                parse_hex8(slice)
                    .map(|c| (10, c))
                    .ok_or_else(|| self.err("invalid \\U escape"))
            }
            _ => Err(self.err(format!("invalid string escape '\\{}'", esc as char))),
        }
    }

    /// Parse a quoted literal including optional `@lang(--dir)?` or `^^datatype`.
    fn parse_quoted_literal<'b, E: FromIoError>(
        &mut self,
        val_buf: &'b mut String,
        dt_buf: &'b mut String,
        lang_buf: &'b mut String,
    ) -> Result<BorrowedLiteral<'b>, E>
    where
        'a: 'b,
    {
        let value = self.parse_string_body(val_buf)?;
        self.skip_ws();
        match self.peek() {
            Some(b'@') => {
                self.pos += 1;
                let tb = &self.bytes[self.pos..];
                let mut end = 0usize;
                let mut has_upper = false;
                let mut prev_dash = false;
                let mut dir_start: Option<usize> = None;
                while end < tb.len() {
                    let b = tb[end];
                    if b.is_ascii_lowercase() || b.is_ascii_digit() {
                        prev_dash = false;
                        end += 1;
                    } else if b.is_ascii_uppercase() {
                        has_upper = true;
                        prev_dash = false;
                        end += 1;
                    } else if b == b'-' {
                        if prev_dash {
                            dir_start = Some(end - 1);
                            break;
                        }
                        prev_dash = true;
                        end += 1;
                    } else {
                        break;
                    }
                }
                let (raw_tag, direction, total_end) = if let Some(d_at) = dir_start {
                    if d_at == 0 {
                        return Err(self.err("empty language tag"));
                    }
                    let dir_slice = &tb[d_at + 2..];
                    let dir_len = dir_slice
                        .iter()
                        .take_while(|b| b.is_ascii_alphabetic())
                        .count();
                    let dir = match &dir_slice[..dir_len] {
                        b"ltr" => BaseDirection::Ltr,
                        b"rtl" => BaseDirection::Rtl,
                        _ => return Err(self.err("invalid RDF 1.2 base direction")),
                    };
                    (
                        &self.src[self.pos..self.pos + d_at],
                        Some(dir),
                        d_at + 2 + dir_len,
                    )
                } else {
                    if end == 0 || prev_dash {
                        return Err(self.err("invalid language tag"));
                    }
                    (&self.src[self.pos..self.pos + end], None, end)
                };
                self.pos += total_end;
                let lang: &'b str = if has_upper {
                    lang_buf.clear();
                    lang_buf.reserve(raw_tag.len());
                    for b in raw_tag.bytes() {
                        lang_buf.push(b.to_ascii_lowercase() as char);
                    }
                    lang_buf.as_str()
                } else {
                    raw_tag
                };
                if !valid_lang_tag(lang, self.lenient) {
                    return Err(self.err(format!("invalid language tag '{lang}'")));
                }
                Ok(BorrowedLiteral::LanguageTagged {
                    value,
                    language: lang,
                    direction,
                })
            }
            Some(b'^') if self.bytes.get(self.pos + 1) == Some(&b'^') => {
                self.pos += 2;
                self.skip_ws();
                let dt = if self.peek() == Some(b'<') {
                    self.parse_iri_into(dt_buf)?
                } else {
                    let prefix = self.scan_pn_prefix()?;
                    self.parse_prefixed_name_into(prefix, dt_buf)?
                };
                if !self.lenient
                    && (dt == rdf::LANG_STRING.as_str() || dt == rdf::DIR_LANG_STRING.as_str())
                {
                    return Err(self.err(format!(
                        "datatype of a literal without language/direction must not be <{dt}>"
                    )));
                }
                if dt == xsd::STRING.as_str() {
                    Ok(BorrowedLiteral::Simple(value))
                } else {
                    Ok(BorrowedLiteral::Typed {
                        value,
                        datatype: dt,
                    })
                }
            }
            _ => Ok(BorrowedLiteral::Simple(value)),
        }
    }

    /// Parse a Turtle numeric literal (`INTEGER`, `DECIMAL`, `DOUBLE`).
    fn parse_number<E: FromIoError>(&mut self) -> Result<BorrowedLiteral<'a>, E> {
        let start = self.pos;
        let bytes = self.bytes;
        let len = bytes.len();
        let mut p = start;
        if p < len && matches!(bytes[p], b'+' | b'-') {
            p += 1;
        }
        let before_start = p;
        while p < len && bytes[p].is_ascii_digit() {
            p += 1;
        }
        let has_before = p > before_start;

        let mut is_decimal = false;
        let mut has_after = false;
        if p < len && bytes[p] == b'.' {
            let dot_pos = p;
            p += 1;
            let after_start = p;
            while p < len && bytes[p].is_ascii_digit() {
                p += 1;
            }
            has_after = p > after_start;
            if !has_after {
                // Only keep '.' if immediately followed by exponent `e`/`E` (e.g. `1.e2`).
                if p < len && matches!(bytes[p], b'e' | b'E') && has_before {
                    is_decimal = true;
                } else {
                    p = dot_pos;
                }
            } else {
                is_decimal = true;
            }
        }

        if p < len && matches!(bytes[p], b'e' | b'E') {
            if !has_before && !has_after {
                return Err(self.err("invalid double literal"));
            }
            p += 1;
            if p < len && matches!(bytes[p], b'+' | b'-') {
                p += 1;
            }
            let exp_start = p;
            while p < len && bytes[p].is_ascii_digit() {
                p += 1;
            }
            if p == exp_start {
                return Err(self.err("missing exponent in double literal"));
            }
            self.pos = p;
            return Ok(BorrowedLiteral::Typed {
                value: &self.src[start..p],
                datatype: xsd::DOUBLE.as_str(),
            });
        }

        if is_decimal {
            if !has_after {
                return Err(self.err("invalid decimal literal"));
            }
            self.pos = p;
            return Ok(BorrowedLiteral::Typed {
                value: &self.src[start..p],
                datatype: xsd::DECIMAL.as_str(),
            });
        }

        if !has_before {
            return Err(self.err("invalid integer literal"));
        }
        self.pos = p;
        Ok(BorrowedLiteral::Typed {
            value: &self.src[start..p],
            datatype: xsd::INTEGER.as_str(),
        })
    }

    /// Scan an ASCII bare word (keyword or prefix before `:`) without advancing past `:`.
    /// Returns `(word, followed_by_colon)`.
    #[inline]
    fn scan_word_or_prefix(&mut self) -> (&'a str, bool) {
        let start = self.pos;
        let bytes = self.bytes;
        let len = bytes.len();
        let mut p = start;
        if p < len {
            let first = bytes[p];
            if first == b':' {
                self.pos = p + 1;
                return ("", true);
            }
            if first < 0x80 && PN_CHARS_BASE_ASCII[first as usize] {
                p += 1;
                while p < len {
                    let b = bytes[p];
                    if b < 0x80 {
                        if PN_CHARS_ASCII[b as usize] || b == b'.' {
                            p += 1;
                        } else {
                            break;
                        }
                    } else {
                        let ch = self.src[p..].chars().next().unwrap();
                        if is_pn_chars_unicode(ch) {
                            p += ch.len_utf8();
                        } else {
                            break;
                        }
                    }
                }
            } else if first >= 0x80 {
                let ch = self.src[p..].chars().next().unwrap();
                if is_pn_chars_base_unicode(ch) {
                    p += ch.len_utf8();
                    while p < len {
                        let b = bytes[p];
                        if b < 0x80 {
                            if PN_CHARS_ASCII[b as usize] || b == b'.' {
                                p += 1;
                            } else {
                                break;
                            }
                        } else {
                            let ch = self.src[p..].chars().next().unwrap();
                            if is_pn_chars_unicode(ch) {
                                p += ch.len_utf8();
                            } else {
                                break;
                            }
                        }
                    }
                }
            }
        }
        if bytes.get(p) == Some(&b':') {
            self.pos = p + 1;
            (&self.src[start..p], true)
        } else {
            // Trim trailing dots from a keyword (e.g. `true.`).
            while p > start && bytes[p - 1] == b'.' {
                p -= 1;
            }
            self.pos = p;
            (&self.src[start..p], false)
        }
    }

    /// Parse a single `@prefix` / `PREFIX` directive body (after the keyword).
    fn parse_prefix_directive<E: FromIoError>(&mut self, expect_dot: bool) -> Result<(), E> {
        self.skip_ws();
        let prefix = self.scan_pn_prefix()?.to_owned();
        self.skip_ws();
        let mut ns = String::new();
        self.parse_iri_into_buf(&mut ns)?;
        if expect_dot {
            self.skip_ws();
            if self.peek() != Some(b'.') {
                return Err(self.err("expected '.' after @prefix"));
            }
            self.pos += 1;
        }
        self.prefixes.insert(prefix, ns);
        Ok(())
    }

    /// Parse a `@base` / `BASE` directive body (after the keyword).
    fn parse_base_directive<E: FromIoError>(&mut self, expect_dot: bool) -> Result<(), E> {
        self.skip_ws();
        let mut buf = String::new();
        self.parse_iri_into_buf(&mut buf)?;
        if expect_dot {
            self.skip_ws();
            if self.peek() != Some(b'.') {
                return Err(self.err("expected '.' after @base"));
            }
            self.pos += 1;
        }
        self.base = Some(Iri::parse_unchecked(buf));
        Ok(())
    }

    /// Parse a `@version` / `VERSION` directive body (after the keyword).
    fn parse_version_directive<E: FromIoError>(&mut self, expect_dot: bool) -> Result<(), E> {
        self.skip_ws();
        if !matches!(self.peek(), Some(b'"' | b'\'')) {
            return Err(self.err("expected version string"));
        }
        // Only single-quoted or double-quoted short strings are valid VersionSpecifiers.
        let q = self.bytes[self.pos];
        if self.bytes.get(self.pos + 1) == Some(&q) && self.bytes.get(self.pos + 2) == Some(&q) {
            return Err(self.err("version specifier cannot be a long string"));
        }
        let mut tmp = String::new();
        let _ = self.parse_string_body(&mut tmp)?;
        if expect_dot {
            self.skip_ws();
            if self.peek() != Some(b'.') {
                return Err(self.err("expected '.' after @version"));
            }
            self.pos += 1;
        }
        Ok(())
    }

    /// Parse the entire document into `emit`.
    fn parse_document<E: FromIoError>(&mut self, emit: &mut impl TtlEmit<E>) -> Result<(), E> {
        loop {
            self.skip_ws();
            let Some(b) = self.peek() else {
                return Ok(());
            };
            self.cur_graph = None;
            match b {
                b'@' => {
                    self.pos += 1;
                    // a prefix may follow `@prefix` with nothing between them, as in `@prefix:`
                    let start = self.pos;
                    while self
                        .peek()
                        .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'-')
                    {
                        self.pos += 1;
                    }
                    let kw = &self.src[start..self.pos];
                    match kw {
                        "prefix" => self.parse_prefix_directive(true)?,
                        "base" => self.parse_base_directive(true)?,
                        "version" => self.parse_version_directive(true)?,
                        _ => return Err(self.err(format!("unknown directive '@{kw}'"))),
                    }
                }
                b'{' if self.trig => {
                    self.pos += 1;
                    self.parse_wrapped_graph(emit)?;
                }
                b'[' => {
                    let (subj, is_empty) = self.parse_blank_node_property_list(emit)?;
                    self.skip_ws();
                    if !is_empty && self.peek() == Some(b'.') {
                        self.pos += 1;
                    } else if self.trig && is_empty && self.peek() == Some(b'{') {
                        self.cur_graph = Some(subj);
                        self.pos += 1;
                        self.parse_wrapped_graph(emit)?;
                    } else {
                        self.parse_predicate_object_list(&subj, false, emit)?;
                        self.skip_ws();
                        if self.peek() != Some(b'.') {
                            return Err(self.err("expected '.' after blank node property list"));
                        }
                        self.pos += 1;
                    }
                }
                b'(' => {
                    let subj = self.parse_collection(emit)?;
                    self.parse_predicate_object_list(&subj, false, emit)?;
                    self.skip_ws();
                    if self.peek() != Some(b'.') {
                        return Err(self.err("expected '.' after collection statement"));
                    }
                    self.pos += 1;
                }
                b'<' => {
                    if self.bytes.get(self.pos + 1) == Some(&b'<') {
                        return Err(E::from(Error::Unsupported(format!(
                            "{}: borrowed Turtle/TriG sink cannot represent RDF 1.2 triple terms or reified triples",
                            self.name
                        ))));
                    }
                    let mut buf = std::mem::take(&mut self.subj_buf);
                    if let Err(e) = self.parse_iri_into_buf(&mut buf) {
                        self.subj_buf = buf;
                        return Err(e);
                    }
                    let subj = OwnedNode::Named(buf);
                    self.finish_top_level_subject(subj, emit)?;
                }
                b'_' => {
                    let label = self.parse_bnode()?;
                    let mut buf = std::mem::take(&mut self.subj_buf);
                    buf.clear();
                    buf.push_str(label);
                    let subj = OwnedNode::Blank(buf);
                    self.finish_top_level_subject(subj, emit)?;
                }
                _ => {
                    let (word, has_colon) = self.scan_word_or_prefix();
                    if !has_colon {
                        if word.eq_ignore_ascii_case("prefix") {
                            self.parse_prefix_directive(false)?;
                            continue;
                        }
                        if word.eq_ignore_ascii_case("base") {
                            self.parse_base_directive(false)?;
                            continue;
                        }
                        if word.eq_ignore_ascii_case("version") {
                            self.parse_version_directive(false)?;
                            continue;
                        }
                        if self.trig && word.eq_ignore_ascii_case("graph") {
                            self.skip_ws();
                            let g = self.parse_graph_label()?;
                            self.skip_ws();
                            if self.peek() != Some(b'{') {
                                return Err(self.err("expected '{' after GRAPH label"));
                            }
                            self.pos += 1;
                            self.cur_graph = Some(g);
                            self.parse_wrapped_graph(emit)?;
                            continue;
                        }
                        return Err(self.err(format!("unexpected token '{word}'")));
                    }
                    if word.ends_with('.') {
                        return Err(self.err("prefix cannot end with '.'"));
                    }
                    let mut buf = std::mem::take(&mut self.subj_buf);
                    let _ = self.parse_prefixed_name_into(word, &mut buf)?;
                    let subj = OwnedNode::Named(buf);
                    self.finish_top_level_subject(subj, emit)?;
                }
            }
        }
    }

    /// Finish a top-level statement (or TriG shorthand `label { ... }` block) after parsing
    /// its initial subject/graph-label node, reclaiming its `String` into `self.subj_buf`.
    fn finish_top_level_subject<E: FromIoError>(
        &mut self,
        subj: OwnedNode,
        emit: &mut impl TtlEmit<E>,
    ) -> Result<(), E> {
        self.skip_ws();
        if self.trig && self.peek() == Some(b'{') {
            self.pos += 1;
            self.cur_graph = Some(subj);
            self.parse_wrapped_graph(emit)?;
            if let Some(OwnedNode::Named(mut s) | OwnedNode::Blank(mut s)) = self.cur_graph.take() {
                s.clear();
                self.subj_buf = s;
            }
            return Ok(());
        }
        let res = self.parse_predicate_object_list(&subj, false, emit);
        match subj {
            OwnedNode::Named(mut s) | OwnedNode::Blank(mut s) => {
                s.clear();
                self.subj_buf = s;
            }
        }
        res?;
        self.skip_ws();
        if self.peek() != Some(b'.') {
            return Err(self.err("expected '.' at end of statement"));
        }
        self.pos += 1;
        Ok(())
    }

    fn parse_graph_label<E: FromIoError>(&mut self) -> Result<OwnedNode, E> {
        match self.peek() {
            Some(b'<') => {
                let mut buf = String::new();
                self.parse_iri_into_buf(&mut buf)?;
                Ok(OwnedNode::Named(buf))
            }
            Some(b'_') => Ok(OwnedNode::Blank(self.parse_bnode()?.to_owned())),
            Some(b'[') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() != Some(b']') {
                    return Err(self.err("non-empty blank node cannot be a graph label"));
                }
                self.pos += 1;
                Ok(OwnedNode::Blank(BlankNode::default().into_string()))
            }
            Some(_) => {
                let prefix = self.scan_pn_prefix()?;
                let mut buf = String::new();
                let _ = self.parse_prefixed_name_into(prefix, &mut buf)?;
                Ok(OwnedNode::Named(buf))
            }
            None => Err(self.err("unexpected EOF expecting graph label")),
        }
    }

    /// Parse `{ triplesBlock }` in TriG (after consuming `{`).
    fn parse_wrapped_graph<E: FromIoError>(&mut self, emit: &mut impl TtlEmit<E>) -> Result<(), E> {
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(());
                }
                None => return Err(self.err("unterminated TriG graph block '{'")),
                Some(b'[') => {
                    let (subj, is_empty) = self.parse_blank_node_property_list(emit)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b'.') if !is_empty => self.pos += 1,
                        Some(b'}') if !is_empty => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => {
                            self.parse_predicate_object_list(&subj, true, emit)?;
                            self.skip_ws();
                            match self.peek() {
                                Some(b'.') => self.pos += 1,
                                Some(b'}') => {
                                    self.pos += 1;
                                    return Ok(());
                                }
                                _ => return Err(self.err("expected '.' or '}' inside graph block")),
                            }
                        }
                    }
                }
                Some(b'(') => {
                    let subj = self.parse_collection(emit)?;
                    self.parse_predicate_object_list(&subj, true, emit)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b'.') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => return Err(self.err("expected '.' or '}' inside graph block")),
                    }
                }
                Some(_) => {
                    let mut buf = std::mem::take(&mut self.temp_buf);
                    buf.clear();
                    let subj = match self.peek() {
                        Some(b'<') => {
                            if self.bytes.get(self.pos + 1) == Some(&b'<') {
                                self.temp_buf = buf;
                                return Err(E::from(Error::Unsupported(format!(
                                    "{}: borrowed Turtle/TriG sink cannot represent RDF 1.2 triple terms or reified triples",
                                    self.name
                                ))));
                            }
                            if let Err(e) = self.parse_iri_into_buf(&mut buf) {
                                self.temp_buf = buf;
                                return Err(e);
                            }
                            OwnedNode::Named(buf)
                        }
                        Some(b'_') => {
                            let label = self.parse_bnode()?;
                            buf.push_str(label);
                            OwnedNode::Blank(buf)
                        }
                        _ => {
                            let prefix = self.scan_pn_prefix()?;
                            let _ = self.parse_prefixed_name_into(prefix, &mut buf)?;
                            OwnedNode::Named(buf)
                        }
                    };
                    let res = self.parse_predicate_object_list(&subj, true, emit);
                    match subj {
                        OwnedNode::Named(mut s) | OwnedNode::Blank(mut s) => {
                            s.clear();
                            self.temp_buf = s;
                        }
                    }
                    res?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b'.') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => return Err(self.err("expected '.' or '}' inside graph block")),
                    }
                }
            }
        }
    }

    /// Parse `verb objectList (';' (verb objectList)?)*`.
    fn parse_predicate_object_list<E: FromIoError>(
        &mut self,
        subject: &OwnedNode,
        in_braces: bool,
        emit: &mut impl TtlEmit<E>,
    ) -> Result<(), E> {
        loop {
            self.skip_ws();
            // Parse verb (`a` | `<iri>` | `prefix:local`).
            let mut pred_buf = std::mem::take(&mut self.pred_buf);
            pred_buf.clear();
            let obj_res = match self.peek() {
                Some(b'<') => match self.parse_iri_into(&mut pred_buf) {
                    Ok(iri) => self.parse_object_list(subject, iri, emit),
                    Err(e) => Err(e),
                },
                Some(_) => {
                    let (word, has_colon) = self.scan_word_or_prefix();
                    if !has_colon {
                        if word == "a" {
                            self.parse_object_list(subject, rdf::TYPE.as_str(), emit)
                        } else {
                            Err(self.err(format!("unexpected predicate '{word}'")))
                        }
                    } else if word.ends_with('.') {
                        Err(self.err("prefix cannot end with '.'"))
                    } else {
                        match self.parse_prefixed_name_into(word, &mut pred_buf) {
                            Ok(iri) => self.parse_object_list(subject, iri, emit),
                            Err(e) => Err(e),
                        }
                    }
                }
                None => Err(self.err("unexpected EOF expecting predicate")),
            };
            pred_buf.clear();
            self.pred_buf = pred_buf;
            obj_res?;

            // Optional `;` continuation (including repeated/trailing `;`).
            let mut had_semi = false;
            loop {
                self.skip_ws();
                if self.peek() == Some(b';') {
                    self.pos += 1;
                    had_semi = true;
                } else {
                    break;
                }
            }
            if !had_semi {
                return Ok(());
            }
            // Check if `;` is trailing before `.` / `]` / `}`.
            match self.peek() {
                Some(b'.' | b']') => return Ok(()),
                Some(b'}') if in_braces => return Ok(()),
                _ => {}
            }
        }
    }

    fn parse_object_list<E: FromIoError>(
        &mut self,
        subject: &OwnedNode,
        predicate: &str,
        emit: &mut impl TtlEmit<E>,
    ) -> Result<(), E> {
        loop {
            self.skip_ws();
            self.parse_and_emit_object(subject, predicate, emit)?;
            self.skip_ws();
            if self.peek() == Some(b'~')
                || (self.peek() == Some(b'{') && self.bytes.get(self.pos + 1) == Some(&b'|'))
            {
                return Err(E::from(Error::Unsupported(format!(
                    "{}: borrowed Turtle/TriG sink cannot represent RDF 1.2 reifiers or annotations",
                    self.name
                ))));
            }
            if self.peek() == Some(b',') {
                self.pos += 1;
                continue;
            }
            return Ok(());
        }
    }

    fn parse_and_emit_object<E: FromIoError>(
        &mut self,
        subject: &OwnedNode,
        predicate: &str,
        emit: &mut impl TtlEmit<E>,
    ) -> Result<(), E> {
        let Some(b) = self.peek() else {
            return Err(self.err("unexpected EOF expecting object"));
        };
        match b {
            b'<' => {
                if self.bytes.get(self.pos + 1) == Some(&b'<') {
                    return Err(E::from(Error::Unsupported(format!(
                        "{}: borrowed Turtle/TriG sink cannot represent RDF 1.2 triple terms or reified triples",
                        self.name
                    ))));
                }
                let mut obj_buf = std::mem::take(&mut self.obj_buf);
                obj_buf.clear();
                let res = self.parse_iri_into(&mut obj_buf).and_then(|iri| {
                    emit.emit(BorrowedQuad {
                        subject: subject.as_borrowed_subject(),
                        predicate,
                        object: BorrowedTerm::NamedNode(iri),
                        graph_name: self.active_graph(),
                    })
                });
                obj_buf.clear();
                self.obj_buf = obj_buf;
                res
            }
            b'"' | b'\'' => {
                let mut val_buf = std::mem::take(&mut self.obj_buf);
                let mut dt_buf = std::mem::take(&mut self.dt_buf);
                let mut lang_buf = std::mem::take(&mut self.lang_buf);
                val_buf.clear();
                dt_buf.clear();
                lang_buf.clear();
                let res = self
                    .parse_quoted_literal(&mut val_buf, &mut dt_buf, &mut lang_buf)
                    .and_then(|lit| {
                        emit.emit(BorrowedQuad {
                            subject: subject.as_borrowed_subject(),
                            predicate,
                            object: BorrowedTerm::Literal(lit),
                            graph_name: self.active_graph(),
                        })
                    });
                if val_buf.capacity() <= 4096 {
                    self.obj_buf = val_buf;
                }
                if dt_buf.capacity() <= 4096 {
                    self.dt_buf = dt_buf;
                }
                self.lang_buf = lang_buf;
                res
            }
            b'_' => {
                let label = self.parse_bnode()?;
                emit.emit(BorrowedQuad {
                    subject: subject.as_borrowed_subject(),
                    predicate,
                    object: BorrowedTerm::BlankNode(label),
                    graph_name: self.active_graph(),
                })
            }
            b'0'..=b'9' | b'+' | b'-' | b'.' => {
                let lit = self.parse_number()?;
                emit.emit(BorrowedQuad {
                    subject: subject.as_borrowed_subject(),
                    predicate,
                    object: BorrowedTerm::Literal(lit),
                    graph_name: self.active_graph(),
                })
            }
            b'[' => {
                let (bnode, _) = self.parse_blank_node_property_list(emit)?;
                let obj = match &bnode {
                    OwnedNode::Blank(l) => BorrowedTerm::BlankNode(l.as_str()),
                    OwnedNode::Named(s) => BorrowedTerm::NamedNode(s.as_str()),
                };
                emit.emit(BorrowedQuad {
                    subject: subject.as_borrowed_subject(),
                    predicate,
                    object: obj,
                    graph_name: self.active_graph(),
                })
            }
            b'(' => {
                let head = self.parse_collection(emit)?;
                let obj = match &head {
                    OwnedNode::Named(s) => BorrowedTerm::NamedNode(s.as_str()),
                    OwnedNode::Blank(l) => BorrowedTerm::BlankNode(l.as_str()),
                };
                emit.emit(BorrowedQuad {
                    subject: subject.as_borrowed_subject(),
                    predicate,
                    object: obj,
                    graph_name: self.active_graph(),
                })
            }
            _ => {
                let (word, has_colon) = self.scan_word_or_prefix();
                if !has_colon {
                    if word == "true" || word == "false" {
                        return emit.emit(BorrowedQuad {
                            subject: subject.as_borrowed_subject(),
                            predicate,
                            object: BorrowedTerm::Literal(BorrowedLiteral::Typed {
                                value: word,
                                datatype: xsd::BOOLEAN.as_str(),
                            }),
                            graph_name: self.active_graph(),
                        });
                    }
                    return Err(self.err(format!("unexpected object token '{word}'")));
                }
                if word.ends_with('.') {
                    return Err(self.err("prefix cannot end with '.'"));
                }
                let mut obj_buf = std::mem::take(&mut self.obj_buf);
                obj_buf.clear();
                let res = self
                    .parse_prefixed_name_into(word, &mut obj_buf)
                    .and_then(|iri| {
                        emit.emit(BorrowedQuad {
                            subject: subject.as_borrowed_subject(),
                            predicate,
                            object: BorrowedTerm::NamedNode(iri),
                            graph_name: self.active_graph(),
                        })
                    });
                obj_buf.clear();
                self.obj_buf = obj_buf;
                res
            }
        }
    }

    fn parse_blank_node_property_list<E: FromIoError>(
        &mut self,
        emit: &mut impl TtlEmit<E>,
    ) -> Result<(OwnedNode, bool), E> {
        self.depth += 1;
        if self.depth > MAX_NESTING_DEPTH {
            self.depth -= 1;
            return Err(self.err("blank node property list nested too deeply"));
        }
        self.pos += 1; // consume '['
        let bnode = OwnedNode::Blank(BlankNode::default().into_string());
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.depth -= 1;
            return Ok((bnode, true));
        }
        let res = self.parse_predicate_object_list(&bnode, false, emit);
        self.depth -= 1;
        res?;
        self.skip_ws();
        if self.peek() != Some(b']') {
            return Err(self.err("expected ']' closing blank node property list"));
        }
        self.pos += 1;
        Ok((bnode, false))
    }

    fn parse_collection<E: FromIoError>(
        &mut self,
        emit: &mut impl TtlEmit<E>,
    ) -> Result<OwnedNode, E> {
        self.depth += 1;
        if self.depth > MAX_NESTING_DEPTH {
            self.depth -= 1;
            return Err(self.err("collection nested too deeply"));
        }
        self.pos += 1; // consume '('
        self.skip_ws();
        if self.peek() == Some(b')') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(OwnedNode::Named(rdf::NIL.as_str().to_owned()));
        }
        let head = OwnedNode::Blank(BlankNode::default().into_string());
        let mut cur = head.clone();
        loop {
            let res = self.parse_and_emit_object(&cur, rdf::FIRST.as_str(), emit);
            if let Err(e) = res {
                self.depth -= 1;
                return Err(e);
            }
            self.skip_ws();
            if self.peek() == Some(b')') {
                self.pos += 1;
                let res = emit.emit(BorrowedQuad {
                    subject: cur.as_borrowed_subject(),
                    predicate: rdf::REST.as_str(),
                    object: BorrowedTerm::NamedNode(rdf::NIL.as_str()),
                    graph_name: self.active_graph(),
                });
                self.depth -= 1;
                res?;
                return Ok(head);
            }
            let next = OwnedNode::Blank(BlankNode::default().into_string());
            let next_ref = match &next {
                OwnedNode::Blank(b) => BorrowedTerm::BlankNode(b.as_str()),
                OwnedNode::Named(s) => BorrowedTerm::NamedNode(s.as_str()),
            };
            if let Err(e) = emit.emit(BorrowedQuad {
                subject: cur.as_borrowed_subject(),
                predicate: rdf::REST.as_str(),
                object: next_ref,
                graph_name: self.active_graph(),
            }) {
                self.depth -= 1;
                return Err(e);
            }
            cur = next;
        }
    }
}

/// Parse leading directives (`@prefix`, `PREFIX`, `@base`, `BASE`, `@version`, `VERSION`)
/// to obtain `(body_offset, prefixes, base)` for parallel chunking.
fn parse_preamble(
    src: &str,
    lenient: bool,
    initial_base: Option<Iri<String>>,
) -> Option<(usize, PrefixTable, Option<Iri<String>>)> {
    let mut st = ParserState::new(
        src,
        true,
        lenient,
        "<preamble>",
        None,
        PrefixTable::default(),
        initial_base,
    );
    loop {
        st.skip_ws();
        let saved = st.pos;
        let Some(b) = st.peek() else {
            return Some((st.pos, st.prefixes, st.base));
        };
        match b {
            b'@' => {
                st.pos += 1;
                let (kw, has_colon) = st.scan_word_or_prefix();
                if has_colon {
                    return None;
                }
                match kw {
                    "prefix" => st.parse_prefix_directive::<Error>(true).ok()?,
                    "base" => st.parse_base_directive::<Error>(true).ok()?,
                    "version" => st.parse_version_directive::<Error>(true).ok()?,
                    _ => return None,
                }
            }
            b'p' | b'P' | b'b' | b'B' | b'v' | b'V' => {
                let (word, has_colon) = st.scan_word_or_prefix();
                if has_colon {
                    return Some((saved, st.prefixes, st.base));
                }
                if word.eq_ignore_ascii_case("prefix") {
                    st.parse_prefix_directive::<Error>(false).ok()?;
                } else if word.eq_ignore_ascii_case("base") {
                    st.parse_base_directive::<Error>(false).ok()?;
                } else if word.eq_ignore_ascii_case("version") {
                    st.parse_version_directive::<Error>(false).ok()?;
                } else {
                    return Some((saved, st.prefixes, st.base));
                }
            }
            _ => return Some((saved, st.prefixes, st.base)),
        }
    }
}

/// Sound parallel chunk splitter for Turtle and TriG slices.
///
/// Scans structural delimiters using `memchr` to jump over string literals, IRIs, and
/// comments, tracking `{}`/`[]`/`()` depth. Returns `None` if any mid-document directive
/// (`@prefix`, `@base`, `PREFIX`, `BASE`) is encountered after the preamble or if fewer
/// than 2 safe top-level boundaries exist.
pub(crate) struct TtlSplit<'a> {
    pub(crate) preamble_len: usize,
    pub(crate) prefixes: PrefixTable,
    pub(crate) base: Option<Iri<String>>,
    pub(crate) chunks: Vec<&'a str>,
}

pub(crate) fn split_ttl_trig<'a>(
    slice: &'a [u8],
    trig: bool,
    lenient: bool,
    initial_base: Option<&str>,
    n: usize,
) -> Option<TtlSplit<'a>> {
    if n <= 1 || lenient || slice.starts_with(b"\xEF\xBB\xBF") {
        return None;
    }
    let text = std::str::from_utf8(slice).ok()?;
    let base = match initial_base {
        Some(b) => Some(Iri::parse(b.to_owned()).ok()?),
        None => None,
    };
    let (preamble_end, prefixes, base) = parse_preamble(text, lenient, base)?;
    let rest = &text[preamble_end..];
    if rest.is_empty() {
        return None;
    }
    let bytes = rest.as_bytes();
    let len = bytes.len();
    let target_step = len / n;
    if target_step == 0 {
        return None;
    }

    // Structural delimiter lookup table for fast skipping outside strings/IRIs/comments.
    const STRUCT: [bool; 256] = {
        let mut t = [false; 256];
        t[b'"' as usize] = true;
        t[b'\'' as usize] = true;
        t[b'<' as usize] = true;
        t[b'#' as usize] = true;
        t[b'{' as usize] = true;
        t[b'}' as usize] = true;
        t[b'[' as usize] = true;
        t[b']' as usize] = true;
        t[b'(' as usize] = true;
        t[b')' as usize] = true;
        t[b'.' as usize] = true;
        t[b'@' as usize] = true;
        t[b'\\' as usize] = true;
        t[b'~' as usize] = true;
        t
    };

    let is_directive_delim = |c: Option<&u8>| {
        c.is_none_or(|&b| {
            b < 0x80 && !b.is_ascii_alphanumeric() && !matches!(b, b'_' | b'-' | b'.')
        })
    };
    let starts_with_directive = |bytes: &[u8], mut q: usize| -> bool {
        let n = bytes.len();
        loop {
            while q < n && matches!(bytes[q], b' ' | b'\t' | b'\n' | b'\r') {
                q += 1;
            }
            if q < n && bytes[q] == b'#' {
                q += 1;
                if let Some(off) = memchr::memchr2(b'\n', b'\r', &bytes[q..]) {
                    q += off + 1;
                } else {
                    q = n;
                }
                continue;
            }
            break;
        }
        if q >= n {
            return false;
        }
        let b = bytes[q];
        if b == b'@' {
            return true;
        }
        matches!(b, b'p' | b'P' | b'b' | b'B' | b'v' | b'V')
            && ((q + 6 <= n
                && bytes[q..q + 6].eq_ignore_ascii_case(b"prefix")
                && is_directive_delim(bytes.get(q + 6)))
                || (q + 4 <= n
                    && bytes[q..q + 4].eq_ignore_ascii_case(b"base")
                    && is_directive_delim(bytes.get(q + 4)))
                || (q + 7 <= n
                    && bytes[q..q + 7].eq_ignore_ascii_case(b"version")
                    && is_directive_delim(bytes.get(q + 7))))
    };

    let mut chunks: Vec<&'a str> = Vec::with_capacity(n);
    let mut chunk_start = 0usize;
    let mut next_target = target_step;
    let mut brace_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut at_stmt_start = true;
    // End offset of the most recent `\`-escaped pair inside a prefixed name, so an escaped
    // delimiter like `\)` in `ex:a\).b` is never mistaken for a completed token boundary.
    let mut last_escaped_end = usize::MAX;
    let mut p = 0usize;

    while p < len {
        // Check for mid-document @prefix / @base / @version / PREFIX / BASE / VERSION directive
        // at statement start (skipping both whitespace and '#' comments).
        if at_stmt_start && brace_depth == 0 && bracket_depth == 0 && paren_depth == 0 {
            if starts_with_directive(bytes, p) {
                return None;
            }
            at_stmt_start = false;
        }

        while p < len && !STRUCT[bytes[p] as usize] {
            p += 1;
        }
        if p >= len {
            break;
        }
        match bytes[p] {
            b'~' => {
                // RDF 1.2 reifier outside strings/IRIs/comments -> decline splitting.
                return None;
            }
            b'#' => {
                p += 1;
                if let Some(off) = memchr::memchr2(b'\n', b'\r', &bytes[p..]) {
                    p += off + 1;
                } else {
                    p = len;
                }
            }
            b'<' => {
                if bytes.get(p + 1) == Some(&b'<') {
                    // RDF 1.2 triple term or reified triple -> decline splitting.
                    return None;
                }
                p += 1;
                loop {
                    let off = memchr::memchr2(b'>', b'\\', &bytes[p..])?;
                    p += off;
                    if bytes[p] == b'>' {
                        p += 1;
                        break;
                    }
                    p += 2;
                    if p > len {
                        return None;
                    }
                }
            }
            b'"' | b'\'' => {
                let q = bytes[p];
                let is_long = bytes.get(p + 1) == Some(&q) && bytes.get(p + 2) == Some(&q);
                if is_long {
                    p += 3;
                    loop {
                        let off = memchr::memchr2(q, b'\\', &bytes[p..])?;
                        p += off;
                        if bytes[p] == q {
                            if bytes.get(p + 1) == Some(&q) && bytes.get(p + 2) == Some(&q) {
                                p += 3;
                                break;
                            }
                            p += 1;
                        } else {
                            p += 2;
                            if p > len {
                                return None;
                            }
                        }
                    }
                } else {
                    p += 1;
                    loop {
                        let off = memchr::memchr2(q, b'\\', &bytes[p..])?;
                        p += off;
                        if bytes[p] == q {
                            p += 1;
                            break;
                        }
                        p += 2;
                        if p > len {
                            return None;
                        }
                    }
                }
            }
            b'\\' => {
                // Local name escape (e.g. `\.`, `\)`, `\{`) — skip escaped byte and remember
                // its end offset so it cannot look like a closing delimiter before `.`.
                p += 2;
                last_escaped_end = p;
            }
            b'@' => {
                // Conservatively decline splitting if @prefix/@base/@version appears anywhere
                // outside strings/IRIs/comments at depth 0.
                if brace_depth == 0
                    && bracket_depth == 0
                    && paren_depth == 0
                    && ((p + 7 <= len
                        && bytes[p + 1..p + 7].eq_ignore_ascii_case(b"prefix")
                        && is_directive_delim(bytes.get(p + 7)))
                        || (p + 5 <= len
                            && bytes[p + 1..p + 5].eq_ignore_ascii_case(b"base")
                            && is_directive_delim(bytes.get(p + 5)))
                        || (p + 8 <= len
                            && bytes[p + 1..p + 8].eq_ignore_ascii_case(b"version")
                            && is_directive_delim(bytes.get(p + 8))))
                {
                    return None;
                }
                p += 1;
            }
            b'{' => {
                if bytes.get(p + 1) == Some(&b'|') {
                    // RDF 1.2 annotation block -> decline splitting.
                    return None;
                }
                brace_depth += 1;
                p += 1;
            }
            b'}' => {
                if brace_depth == 0 {
                    return None;
                }
                brace_depth -= 1;
                p += 1;
                if trig && brace_depth == 0 && bracket_depth == 0 && paren_depth == 0 {
                    at_stmt_start = true;
                    if p >= next_target && chunks.len() + 1 < n {
                        chunks.push(&rest[chunk_start..p]);
                        chunk_start = p;
                        next_target = p + target_step;
                    }
                }
            }
            b'[' => {
                bracket_depth += 1;
                p += 1;
            }
            b']' => {
                if bracket_depth == 0 {
                    return None;
                }
                bracket_depth -= 1;
                p += 1;
            }
            b'(' => {
                paren_depth += 1;
                p += 1;
            }
            b')' => {
                if paren_depth == 0 {
                    return None;
                }
                paren_depth -= 1;
                p += 1;
            }
            b'.' => {
                let dot_pos = p;
                p += 1;
                if brace_depth == 0 && bracket_depth == 0 && paren_depth == 0 {
                    // Unconditionally decline splitting if ANY directive appears after a depth-0
                    // `.` (covering `"hello"@en.PREFIX ...`, `true.PREFIX ...`, `42.BASE ...`,
                    // `.@prefix ...`, etc. regardless of the preceding token).
                    if starts_with_directive(bytes, p) {
                        return None;
                    }
                    let next = bytes.get(p).copied();
                    let prev = dot_pos.checked_sub(1).map(|i| bytes[i]);
                    let next_is_sep = next.is_none_or(|c| {
                        matches!(
                            c,
                            b' ' | b'\t'
                                | b'\n'
                                | b'\r'
                                | b'#'
                                | b'@'
                                | b'<'
                                | b'['
                                | b'('
                                | b'{'
                                | b'}'
                        )
                    });
                    // Do not treat an escaped PN_LOCAL character (such as `\)` in `ex:a\).b`)
                    // as a completed closing delimiter before `.`.
                    let prev_ended_token = dot_pos != last_escaped_end
                        && prev.is_some_and(|c| {
                            matches!(
                                c,
                                b'>' | b'"'
                                    | b'\''
                                    | b']'
                                    | b')'
                                    | b'}'
                                    | b' '
                                    | b'\t'
                                    | b'\n'
                                    | b'\r'
                            )
                        });
                    if next_is_sep || prev_ended_token {
                        at_stmt_start = true;
                        if p >= next_target
                            && chunks.len() + 1 < n
                            && (next_is_sep
                                || (prev_ended_token && next.is_some_and(|c| !c.is_ascii_digit())))
                        {
                            chunks.push(&rest[chunk_start..p]);
                            chunk_start = p;
                            next_target = p + target_step;
                        }
                    }
                }
            }
            _ => {
                p += 1;
            }
        }
    }

    if brace_depth != 0 || bracket_depth != 0 || paren_depth != 0 {
        return None;
    }
    if chunk_start < len {
        chunks.push(&rest[chunk_start..]);
    }
    if chunks.len() < 2 {
        return None;
    }
    Some(TtlSplit {
        preamble_len: preamble_end,
        prefixes,
        base,
        chunks,
    })
}

/// Parse a Turtle or TriG chunk (pre-split by [`split_ttl_trig`]) into owned `Quad`s.
pub(crate) fn parse_ttl_chunk_owned<E: FromIoError>(
    chunk: &str,
    trig: bool,
    default_graph: Option<&NamedNode>,
    name: &str,
    prefixes: PrefixTable,
    base: Option<Iri<String>>,
    sink: impl FnMut(Quad) -> Result<(), E>,
) -> Result<(), E> {
    let mut state = ParserState::new(
        chunk,
        trig,
        false,
        name,
        default_graph.map(NamedNode::as_str),
        prefixes,
        base,
    );
    let mut emitter = OwnedEmitter::new(sink);
    state.parse_document(&mut emitter)
}

/// Parse a whole Turtle or TriG slice into owned `Quad`s, delegating RDF 1.2 triple terms/
/// annotations or invalid UTF-8 cleanly to `oxttl`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn parse_ttl_slice_owned<E: FromIoError>(
    slice: &[u8],
    format: RdfFormat,
    parser: &RdfParser,
    default_graph: Option<&NamedNode>,
    base: Option<&str>,
    lenient: bool,
    name: &str,
    mut sink: impl FnMut(Quad) -> Result<(), E>,
) -> Result<BTreeMap<String, String>, E> {
    if needs_oxttl_rdf12(slice) {
        let mut parsed = parser.clone().for_slice(slice);
        for q in parsed.by_ref() {
            sink(q.map_err(|e| E::from(Error::RdfParse(format!("{name}: {e}"))))?)?;
        }
        return Ok(parsed
            .prefixes()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect());
    }
    let Ok(text) = std::str::from_utf8(slice) else {
        let mut parsed = parser.clone().for_slice(slice);
        for q in parsed.by_ref() {
            sink(q.map_err(|e| E::from(Error::RdfParse(format!("{name}: {e}"))))?)?;
        }
        return Ok(parsed
            .prefixes()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect());
    };
    let initial_base = match base {
        Some(b) => {
            Some(Iri::parse(b.to_owned()).map_err(|e| E::from(Error::invalid(e.to_string())))?)
        }
        None => None,
    };
    let trig = format == RdfFormat::TriG;
    let mut state = ParserState::new(
        text,
        trig,
        lenient,
        name,
        default_graph.map(NamedNode::as_str),
        PrefixTable::default(),
        initial_base,
    );
    let mut emitter = OwnedEmitter::new(sink);
    state.parse_document(&mut emitter)?;
    Ok(state.prefixes.to_btree_map())
}

/// Zero-allocation borrowed Turtle / TriG parser over an in-memory slice.
///
/// Calls `sink` with each [`BorrowedQuad`] whose slices borrow directly from `slice` or
/// reusable scratch buffers. Returns the declared prefix map.
pub fn parse_ttl_borrowed<E: FromIoError>(
    slice: &[u8],
    format: RdfFormat,
    default_graph: Option<&NamedNode>,
    base: Option<&str>,
    lenient: bool,
    name: &str,
    mut sink: impl FnMut(BorrowedQuad<'_>) -> Result<(), E>,
) -> Result<BTreeMap<String, String>, E> {
    let text = std::str::from_utf8(slice)
        .map_err(|e| E::from(Error::RdfParse(format!("{name}: invalid UTF-8: {e}"))))?;
    let initial_base = match base {
        Some(b) => {
            Some(Iri::parse(b.to_owned()).map_err(|e| E::from(Error::invalid(e.to_string())))?)
        }
        None => None,
    };
    let trig = format == RdfFormat::TriG;
    let mut state = ParserState::new(
        text,
        trig,
        lenient,
        name,
        default_graph.map(NamedNode::as_str),
        PrefixTable::default(),
        initial_base,
    );
    let mut emitter = BorrowedEmitter(&mut sink);
    state.parse_document(&mut emitter)?;
    Ok(state.prefixes.to_btree_map())
}

/// Parallel zero-allocation borrowed Turtle / TriG parser over an in-memory slice.
#[allow(clippy::too_many_arguments)]
pub fn parse_ttl_parallel_borrowed<E, W, M, F>(
    slice: &[u8],
    format: RdfFormat,
    default_graph: Option<&NamedNode>,
    base: Option<&str>,
    name: &str,
    parallelism: usize,
    make_worker: M,
    on_quad: F,
) -> Result<(Vec<W>, BTreeMap<String, String>), E>
where
    E: FromIoError + Send,
    W: Send,
    M: Fn() -> W + Sync,
    F: Fn(&mut W, BorrowedQuad<'_>) -> Result<(), E> + Sync,
{
    parse_ttl_parallel_borrowed_cut(
        slice,
        format,
        default_graph,
        base,
        name,
        parallelism,
        256 << 10,
        make_worker,
        on_quad,
    )
}

/// [`parse_ttl_parallel_borrowed`] with chunks of at least `min_chunk` bytes, for
/// tests that need a small document to be cut.
#[cfg(feature = "failpoints")]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn parse_ttl_parallel_borrowed_in_chunks<E, W, M, F>(
    slice: &[u8],
    format: RdfFormat,
    default_graph: Option<&NamedNode>,
    base: Option<&str>,
    name: &str,
    parallelism: usize,
    min_chunk: usize,
    make_worker: M,
    on_quad: F,
) -> Result<(Vec<W>, BTreeMap<String, String>), E>
where
    E: FromIoError + Send,
    W: Send,
    M: Fn() -> W + Sync,
    F: Fn(&mut W, BorrowedQuad<'_>) -> Result<(), E> + Sync,
{
    parse_ttl_parallel_borrowed_cut(
        slice,
        format,
        default_graph,
        base,
        name,
        parallelism,
        min_chunk,
        make_worker,
        on_quad,
    )
}

/// [`parse_ttl_parallel_borrowed`] with chunks of at least `min_chunk` bytes.
#[allow(clippy::too_many_arguments)]
fn parse_ttl_parallel_borrowed_cut<E, W, M, F>(
    slice: &[u8],
    format: RdfFormat,
    default_graph: Option<&NamedNode>,
    base: Option<&str>,
    name: &str,
    parallelism: usize,
    min_chunk: usize,
    make_worker: M,
    on_quad: F,
) -> Result<(Vec<W>, BTreeMap<String, String>), E>
where
    E: FromIoError + Send,
    W: Send,
    M: Fn() -> W + Sync,
    F: Fn(&mut W, BorrowedQuad<'_>) -> Result<(), E> + Sync,
{
    let trig = format == RdfFormat::TriG;
    let n = (slice.len() / min_chunk.max(1)).clamp(1, parallelism.max(1));
    if let Some(split) = split_ttl_trig(slice, trig, false, base, n) {
        let on_quad_ref = &on_quad;
        let prefixes_ref = &split.prefixes;
        let base_ref = &split.base;
        let workers: Vec<W> = split
            .chunks
            .into_par_iter()
            .map(|chunk| {
                let mut w = make_worker();
                let mut state = ParserState::new(
                    chunk,
                    trig,
                    false,
                    name,
                    default_graph.map(NamedNode::as_str),
                    prefixes_ref.clone(),
                    base_ref.clone(),
                );
                let mut emitter = BorrowedEmitter(|q: BorrowedQuad<'_>| on_quad_ref(&mut w, q));
                state.parse_document(&mut emitter)?;
                Ok(w)
            })
            .collect::<Result<_, E>>()?;
        return Ok((workers, split.prefixes.to_btree_map()));
    }
    let mut w = make_worker();
    let prefixes = parse_ttl_borrowed(slice, format, default_graph, base, false, name, |q| {
        on_quad(&mut w, q)
    })?;
    Ok((vec![w], prefixes))
}
