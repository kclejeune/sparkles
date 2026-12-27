//! High-throughput N-Triples & N-Quads parser with SIMD `memchr` scanning, sound ASCII
//! IRI/language-tag validation, zero-allocation borrowed-quad streaming, and seamless
//! per-line fallback to `oxttl` for RDF 1.2 triple terms and exotic edge cases.

use crate::fast_validate::{
    BNODE_CONT_ASCII, BNODE_FIRST_ASCII, BorrowedGraphName, BorrowedLiteral, BorrowedQuad,
    BorrowedSubject, BorrowedTerm, parse_hex4, parse_hex8, unescape_iri_uchar, valid_iri,
    valid_lang_tag,
};
use crate::{Error, FromIoError};
use oxrdf::vocab::{rdf, xsd};
use oxrdf::{BaseDirection, GraphName, NamedNode, Quad};
use oxrdfio::{RdfFormat, RdfParser};
use rayon::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};

/// Reusable scratch buffers for unescaping IRIs, string literals, and lowercasing
/// language tags without per-line heap allocations.
#[derive(Default)]
struct LineScratch {
    s: String,
    p: String,
    o: String,
    dt: String,
    lang: String,
    g: String,
    // Small single-slot caches of the last validated IRIs (borrowed from the chunk slice
    // when escape-free) to skip validation on repeated subjects/predicates/graphs/datatypes.
}

impl LineScratch {
    const MAX_RETAINED: usize = 4096;

    #[inline]
    fn release_oversized(&mut self) {
        for buf in [
            &mut self.s,
            &mut self.p,
            &mut self.o,
            &mut self.dt,
            &mut self.lang,
            &mut self.g,
        ] {
            if buf.capacity() > Self::MAX_RETAINED {
                *buf = String::new();
            }
        }
    }
}

/// Tracks the last validated unescaped IRIs within a chunk to avoid re-validating
/// repeated subjects, predicates, datatypes, and graphs.
#[derive(Default)]
struct LastValidated<'a> {
    subject: &'a str,
    predicate: &'a str,
    datatype: &'a str,
    graph: &'a str,
}

#[inline]
fn skip_ws(rest: &mut &str) {
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    *rest = &rest[i..];
}

/// Parse `<iri>` from `rest`, returning the unescaped IRI slice (zero-copy when escape-free).
#[inline]
fn take_iri<'a, 's>(
    rest: &mut &'a str,
    lenient: bool,
    scratch: &'s mut String,
    cached: &mut &'a str,
) -> Option<&'s str>
where
    'a: 's,
{
    let text = rest.strip_prefix('<')?;
    let bytes = text.as_bytes();
    let first = memchr::memchr3(b'>', b'\\', b'<', bytes)?;
    if bytes[first] == b'>' {
        let iri = &text[..first];
        *rest = &text[first + 1..];
        if !cached.is_empty() && iri == *cached {
            return Some(iri);
        }
        if !valid_iri(iri, lenient) {
            return None;
        }
        *cached = iri;
        return Some(iri);
    }
    if bytes[first] == b'<' {
        return None;
    }
    // Escaped IRI slow path (falls back on UTF-16 surrogates in lenient mode or invalid escapes)
    scratch.clear();
    let mut pos = 0;
    let mut scan = first;
    loop {
        if scan > pos {
            scratch.push_str(&text[pos..scan]);
        }
        match bytes[scan] {
            b'>' => {
                *rest = &text[scan + 1..];
                break;
            }
            b'<' => return None,
            b'\\' => {
                let (len, ch) = unescape_iri_uchar(bytes, scan, lenient)?;
                scratch.push(ch);
                pos = scan + len;
            }
            _ => unreachable!(),
        }
        scan = pos + memchr::memchr3(b'>', b'\\', b'<', &bytes[pos..])?;
    }
    if !valid_iri(scratch, lenient) {
        return None;
    }
    Some(scratch.as_str())
}

#[inline]
fn take_bnode<'a>(rest: &mut &'a str) -> Option<&'a str> {
    let text = rest.strip_prefix("_:")?;
    let bytes = text.as_bytes();
    let &first = bytes.first()?;
    if !BNODE_FIRST_ASCII[first as usize] {
        return None;
    }
    let mut i = 1;
    let mut trailing_dots = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if BNODE_CONT_ASCII[b as usize] {
            trailing_dots = 0;
            i += 1;
        } else if b == b'.' {
            trailing_dots += 1;
            i += 1;
        } else if matches!(b, b' ' | b'\t' | b'<' | b'"' | b'#') {
            break;
        } else {
            return None;
        }
    }
    // A blank node label cannot end with '.', so backtrack trailing dots (e.g., `_:b1.`).
    i -= trailing_dots;
    if i == 0 {
        return None;
    }
    let label = &text[..i];
    *rest = &text[i..];
    Some(label)
}

#[inline]
fn take_literal<'a, 's>(
    rest: &mut &'a str,
    lenient: bool,
    val_scratch: &'s mut String,
    dt_scratch: &'s mut String,
    lang_scratch: &'s mut String,
    cached_dt: &mut &'a str,
) -> Option<BorrowedLiteral<'s>>
where
    'a: 's,
{
    let text = rest.strip_prefix('"')?;
    let bytes = text.as_bytes();
    let first = memchr::memchr2(b'"', b'\\', bytes)?;
    let value: &'s str = if bytes[first] == b'"' {
        *rest = &text[first + 1..];
        &text[..first]
    } else {
        val_scratch.clear();
        let mut pos = 0;
        let mut scan = first;
        loop {
            if scan > pos {
                val_scratch.push_str(&text[pos..scan]);
            }
            if bytes[scan] == b'"' {
                *rest = &text[scan + 1..];
                break;
            }
            let esc = *bytes.get(scan + 1)?;
            let len = match esc {
                b't' => {
                    val_scratch.push('\t');
                    2
                }
                b'b' => {
                    val_scratch.push('\x08');
                    2
                }
                b'n' => {
                    val_scratch.push('\n');
                    2
                }
                b'r' => {
                    val_scratch.push('\r');
                    2
                }
                b'f' => {
                    val_scratch.push('\x0C');
                    2
                }
                b'"' => {
                    val_scratch.push('"');
                    2
                }
                b'\'' => {
                    val_scratch.push('\'');
                    2
                }
                b'\\' => {
                    val_scratch.push('\\');
                    2
                }
                b'u' => {
                    val_scratch.push(parse_hex4(bytes.get(scan + 2..scan + 6)?)?);
                    6
                }
                b'U' => {
                    val_scratch.push(parse_hex8(bytes.get(scan + 2..scan + 10)?)?);
                    10
                }
                _ => return None,
            };
            pos = scan + len;
            scan = pos + memchr::memchr2(b'"', b'\\', &bytes[pos..])?;
        }
        val_scratch.as_str()
    };

    if let Some(tag_rest) = rest.strip_prefix('@') {
        let tb = tag_rest.as_bytes();
        let mut end = 0;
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
                    // RDF 1.2 base direction `--ltr` or `--rtl`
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
                return None;
            }
            let dir_slice = tb.get(d_at + 2..)?;
            let dir_len = dir_slice
                .iter()
                .take_while(|b| b.is_ascii_alphabetic())
                .count();
            let dir = match &dir_slice[..dir_len] {
                b"ltr" => BaseDirection::Ltr,
                b"rtl" => BaseDirection::Rtl,
                _ => return None,
            };
            (&tag_rest[..d_at], Some(dir), d_at + 2 + dir_len)
        } else {
            if end == 0 || prev_dash {
                return None;
            }
            (&tag_rest[..end], None, end)
        };
        if let Some(&next) = tb.get(total_end)
            && !matches!(next, b' ' | b'\t' | b'.' | b'<' | b'_' | b'#')
        {
            return None;
        }
        *rest = &tag_rest[total_end..];
        let lang: &'s str = if has_upper {
            lang_scratch.clear();
            lang_scratch.reserve(raw_tag.len());
            for b in raw_tag.bytes() {
                lang_scratch.push(b.to_ascii_lowercase() as char);
            }
            lang_scratch.as_str()
        } else {
            raw_tag
        };
        if !valid_lang_tag(lang, lenient) {
            return None;
        }
        Some(BorrowedLiteral::LanguageTagged {
            value,
            language: lang,
            direction,
        })
    } else if let Some(after) = rest.strip_prefix("^^") {
        *rest = after;
        let dt = take_iri(rest, lenient, dt_scratch, cached_dt)?;
        if !lenient && (dt == rdf::LANG_STRING.as_str() || dt == rdf::DIR_LANG_STRING.as_str()) {
            return None;
        }
        if dt == xsd::STRING.as_str() {
            Some(BorrowedLiteral::Simple(value))
        } else {
            Some(BorrowedLiteral::Typed {
                value,
                datatype: dt,
            })
        }
    } else {
        Some(BorrowedLiteral::Simple(value))
    }
}

enum LineOutcome<'a> {
    Skip,
    Quad(BorrowedQuad<'a>),
    Fallback,
}

#[inline]
fn parse_line<'a, 's>(
    mut rest: &'a str,
    nq: bool,
    default_graph: Option<&'a str>,
    lenient: bool,
    scratch: &'s mut LineScratch,
    cached: &mut LastValidated<'a>,
) -> LineOutcome<'s>
where
    'a: 's,
{
    skip_ws(&mut rest);
    let bytes = rest.as_bytes();
    if bytes.is_empty() || bytes[0] == b'#' {
        return LineOutcome::Skip;
    }

    let subject = if bytes[0] == b'<' {
        let Some(iri) = take_iri(&mut rest, lenient, &mut scratch.s, &mut cached.subject) else {
            return LineOutcome::Fallback;
        };
        BorrowedSubject::NamedNode(iri)
    } else if bytes.starts_with(b"_:") {
        let Some(label) = take_bnode(&mut rest) else {
            return LineOutcome::Fallback;
        };
        BorrowedSubject::BlankNode(label)
    } else {
        return LineOutcome::Fallback;
    };

    skip_ws(&mut rest);
    let Some(predicate) = take_iri(&mut rest, lenient, &mut scratch.p, &mut cached.predicate)
    else {
        return LineOutcome::Fallback;
    };

    skip_ws(&mut rest);
    let obytes = rest.as_bytes();
    let object = if obytes.is_empty() {
        return LineOutcome::Fallback;
    } else if obytes[0] == b'"' {
        let Some(lit) = take_literal(
            &mut rest,
            lenient,
            &mut scratch.o,
            &mut scratch.dt,
            &mut scratch.lang,
            &mut cached.datatype,
        ) else {
            return LineOutcome::Fallback;
        };
        BorrowedTerm::Literal(lit)
    } else if obytes[0] == b'<' {
        let mut dummy = "";
        let Some(iri) = take_iri(&mut rest, lenient, &mut scratch.o, &mut dummy) else {
            return LineOutcome::Fallback;
        };
        BorrowedTerm::NamedNode(iri)
    } else if obytes.starts_with(b"_:") {
        let Some(label) = take_bnode(&mut rest) else {
            return LineOutcome::Fallback;
        };
        BorrowedTerm::BlankNode(label)
    } else {
        return LineOutcome::Fallback;
    };

    skip_ws(&mut rest);
    let graph_name = if nq && rest.starts_with('<') {
        let Some(iri) = take_iri(&mut rest, lenient, &mut scratch.g, &mut cached.graph) else {
            return LineOutcome::Fallback;
        };
        skip_ws(&mut rest);
        BorrowedGraphName::NamedNode(iri)
    } else if nq && rest.starts_with("_:") {
        let Some(label) = take_bnode(&mut rest) else {
            return LineOutcome::Fallback;
        };
        skip_ws(&mut rest);
        BorrowedGraphName::BlankNode(label)
    } else {
        match default_graph {
            Some(g) => BorrowedGraphName::NamedNode(g),
            None => BorrowedGraphName::DefaultGraph,
        }
    };

    let Some(mut tail) = rest.strip_prefix('.') else {
        return LineOutcome::Fallback;
    };
    skip_ws(&mut tail);
    if !tail.is_empty() && !tail.starts_with('#') {
        return LineOutcome::Fallback;
    }

    LineOutcome::Quad(BorrowedQuad {
        subject,
        predicate,
        object,
        graph_name,
    })
}

/// Split `data` into at most `n` newline-aligned chunks for parallel N-Triples / N-Quads
/// parsing. Every chunk boundary lies immediately after `\n` or `\r` (keeping `\r\n` together).
pub(crate) fn split_line_chunks(data: &[u8], n: usize) -> Vec<(usize, &[u8])> {
    if n <= 1 || data.is_empty() {
        return vec![(0, data)];
    }
    let mut chunks = Vec::with_capacity(n);
    let mut start = 0usize;
    for i in 1..n {
        let at = (data.len() / n) * i;
        if at <= start {
            continue;
        }
        let Some(off) = memchr::memchr2(b'\n', b'\r', &data[at..]) else {
            break;
        };
        let mut end = at + off + 1;
        if data[end - 1] == b'\r' && data.get(end) == Some(&b'\n') {
            end += 1;
        }
        chunks.push((start, &data[start..end]));
        start = end;
    }
    if start < data.len() {
        chunks.push((start, &data[start..]));
    }
    chunks
}

fn emit_owned_as_borrowed<E: FromIoError>(
    q: Quad,
    name: &str,
    sink: &mut impl FnMut(BorrowedQuad<'_>) -> Result<(), E>,
) -> Result<(), E> {
    let subject = match &q.subject {
        oxrdf::NamedOrBlankNode::NamedNode(n) => BorrowedSubject::NamedNode(n.as_str()),
        oxrdf::NamedOrBlankNode::BlankNode(b) => BorrowedSubject::BlankNode(b.as_str()),
    };
    let predicate = q.predicate.as_str();
    let object = match &q.object {
        oxrdf::Term::NamedNode(n) => BorrowedTerm::NamedNode(n.as_str()),
        oxrdf::Term::BlankNode(b) => BorrowedTerm::BlankNode(b.as_str()),
        oxrdf::Term::Literal(l) => {
            if let Some(lang) = l.language() {
                BorrowedTerm::Literal(BorrowedLiteral::LanguageTagged {
                    value: l.value(),
                    language: lang,
                    direction: l.direction(),
                })
            } else if l.datatype() == xsd::STRING {
                BorrowedTerm::Literal(BorrowedLiteral::Simple(l.value()))
            } else {
                BorrowedTerm::Literal(BorrowedLiteral::Typed {
                    value: l.value(),
                    datatype: l.datatype().as_str(),
                })
            }
        }
        oxrdf::Term::Triple(_) => {
            return Err(E::from(Error::Unsupported(format!(
                "{name}: borrowed N-Triples/N-Quads sink cannot represent RDF 1.2 triple terms"
            ))));
        }
    };
    let graph_name = match &q.graph_name {
        GraphName::DefaultGraph => BorrowedGraphName::DefaultGraph,
        GraphName::NamedNode(n) => BorrowedGraphName::NamedNode(n.as_str()),
        GraphName::BlankNode(b) => BorrowedGraphName::BlankNode(b.as_str()),
    };
    sink(BorrowedQuad {
        subject,
        predicate,
        object,
        graph_name,
    })
}

/// Zero-allocation `std::io::Read` adapter that prepends `line_no - 1` newline bytes before
/// a fallback slice so `oxttl` reports exact document-relative line numbers in both its
/// error message and `TextPosition`.
struct LeadingNewlines<'a> {
    newlines: usize,
    line: &'a [u8],
    offset: usize,
}

impl<'a> LeadingNewlines<'a> {
    #[cold]
    fn new(line_no: u64, line: &'a [u8]) -> Self {
        Self {
            newlines: usize::try_from(line_no.saturating_sub(1)).unwrap_or(usize::MAX),
            line,
            offset: 0,
        }
    }
}

impl std::io::Read for LeadingNewlines<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.newlines > 0 {
            let n = self.newlines.min(buf.len());
            buf[..n].fill(b'\n');
            self.newlines -= n;
            return Ok(n);
        }
        let rem = &self.line[self.offset..];
        if rem.is_empty() {
            return Ok(0);
        }
        let n = rem.len().min(buf.len());
        buf[..n].copy_from_slice(&rem[..n]);
        self.offset += n;
        Ok(n)
    }
}

/// Count line terminators (`\n`, `\r\n`, or standalone `\r`) in `prefix` on the cold error
/// path so parallel N-Triples / N-Quads workers report exact document-relative line numbers
/// with zero overhead on the happy path.
#[cold]
fn count_lines_in(prefix: &[u8]) -> u64 {
    let mut lines = 0u64;
    for pos in memchr::memchr2_iter(b'\n', b'\r', prefix) {
        if prefix[pos] == b'\n' || prefix.get(pos + 1) != Some(&b'\n') {
            lines += 1;
        }
    }
    lines
}

/// Re-run a failing fallback slice with `line_no - 1` leading newlines so `oxttl` produces
/// exact document-relative line numbers in its diagnostic message and location.
#[cold]
fn parse_error_with_line(
    parser: &RdfParser,
    slice: &[u8],
    line_no: u64,
    fallback_err: oxrdfio::RdfSyntaxError,
) -> oxrdfio::RdfParseError {
    if line_no <= 1 {
        return oxrdfio::RdfParseError::Syntax(fallback_err);
    }
    for res in parser
        .clone()
        .for_reader(LeadingNewlines::new(line_no, slice))
    {
        if let Err(e) = res {
            return e;
        }
    }
    oxrdfio::RdfParseError::Syntax(fallback_err)
}

/// Zero-allocation borrowed N-Triples / N-Quads parser over an in-memory slice.
///
/// Calls `sink` with each [`BorrowedQuad`] whose slices point directly into `bytes`
/// (zero heap allocations for escape-free lines) or into reusable per-worker scratch
/// buffers. Falls back to `oxttl` for any line containing RDF 1.2 triple terms, exotic
/// Unicode blank nodes, lenient multiline literals, or syntax errors (reporting `oxttl`'s
/// exact error message).
pub fn parse_lines_borrowed<E: FromIoError>(
    bytes: &[u8],
    format: RdfFormat,
    default_graph: Option<&NamedNode>,
    lenient: bool,
    name: &str,
    sink: impl FnMut(BorrowedQuad<'_>) -> Result<(), E>,
) -> Result<(), E> {
    parse_lines_borrowed_with_prefix(bytes, &[], format, default_graph, lenient, name, sink)
}

fn parse_lines_borrowed_with_prefix<E: FromIoError>(
    bytes: &[u8],
    line_prefix: &[u8],
    format: RdfFormat,
    default_graph: Option<&NamedNode>,
    lenient: bool,
    name: &str,
    mut sink: impl FnMut(BorrowedQuad<'_>) -> Result<(), E>,
) -> Result<(), E> {
    let nq = format == RdfFormat::NQuads;
    let default_graph_str = default_graph.map(NamedNode::as_str);
    let make_parser = || {
        let mut p = RdfParser::from_format(format);
        if let Some(g) = default_graph {
            p = p.with_default_graph(GraphName::NamedNode(g.clone()));
        }
        if lenient {
            p = p.lenient();
        }
        p
    };

    let chunk_str = std::str::from_utf8(bytes).ok();
    let mut scratch = LineScratch::default();
    let mut cached = LastValidated::default();
    let mut start = 0usize;
    let mut line_no = 1u64;

    for end in memchr::memchr2_iter(b'\n', b'\r', bytes).chain([bytes.len()]) {
        if start < end {
            let line_str = match chunk_str {
                Some(s) => &s[start..end],
                None => match std::str::from_utf8(&bytes[start..end]) {
                    Ok(s) => s,
                    Err(_) => {
                        let parser = make_parser();
                        for q in parser.clone().for_slice(&bytes[start..]) {
                            let q = q.map_err(|e| {
                                let doc_line = count_lines_in(line_prefix) + line_no;
                                let err =
                                    parse_error_with_line(&parser, &bytes[start..], doc_line, e);
                                E::from(Error::RdfParse(format!("{name}: {err}")))
                            })?;
                            emit_owned_as_borrowed(q, name, &mut sink)?;
                        }
                        return Ok(());
                    }
                },
            };
            match parse_line(
                line_str,
                nq,
                default_graph_str,
                lenient,
                &mut scratch,
                &mut cached,
            ) {
                LineOutcome::Skip => {}
                LineOutcome::Quad(q) => {
                    sink(q)?;
                    scratch.release_oversized();
                }
                LineOutcome::Fallback => {
                    scratch.release_oversized();
                    if lenient {
                        let parser = make_parser();
                        for q in parser.clone().for_slice(&bytes[start..]) {
                            let q = q.map_err(|e| {
                                let doc_line = count_lines_in(line_prefix) + line_no;
                                let err =
                                    parse_error_with_line(&parser, &bytes[start..], doc_line, e);
                                E::from(Error::RdfParse(format!("{name}: {err}")))
                            })?;
                            emit_owned_as_borrowed(q, name, &mut sink)?;
                        }
                        return Ok(());
                    }
                    // Strict mode: parse just this single line via oxttl, then resume fast path!
                    let parser = make_parser();
                    let line_slice = &bytes[start..end];
                    let parse_slice = if start > 0 && line_slice.starts_with(b"\xEF\xBB\xBF") {
                        &bytes[start - 1..end]
                    } else {
                        line_slice
                    };
                    for q in parser.clone().for_slice(parse_slice) {
                        let q = q.map_err(|e| {
                            let doc_line = count_lines_in(line_prefix) + line_no;
                            let err = parse_error_with_line(&parser, line_slice, doc_line, e);
                            E::from(Error::RdfParse(format!("{name}: {err}")))
                        })?;
                        emit_owned_as_borrowed(q, name, &mut sink)?;
                    }
                }
            }
        }
        if end < bytes.len() && (bytes[end] == b'\n' || bytes.get(end + 1) != Some(&b'\n')) {
            line_no += 1;
        }
        start = end + 1;
    }
    Ok(())
}

/// Parallel zero-allocation borrowed N-Triples / N-Quads parser over an in-memory slice
/// (strict mode only). Calls `make_worker()` once per parallel chunk and passes every
/// [`BorrowedQuad`] to that worker.
pub fn parse_lines_parallel_borrowed<E, W, M, F>(
    bytes: &[u8],
    format: RdfFormat,
    default_graph: Option<&NamedNode>,
    name: &str,
    parallelism: usize,
    make_worker: M,
    on_quad: F,
) -> Result<Vec<W>, E>
where
    E: FromIoError + Send,
    W: Send,
    M: Fn() -> W + Sync,
    F: Fn(&mut W, BorrowedQuad<'_>) -> Result<(), E> + Sync,
{
    parse_lines_parallel_borrowed_cut(
        bytes,
        format,
        default_graph,
        name,
        parallelism,
        256 << 10,
        make_worker,
        on_quad,
    )
}

/// [`parse_lines_parallel_borrowed`] with chunks of at least `min_chunk` bytes, for
/// tests that need a small document to be cut.
#[cfg(feature = "failpoints")]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn parse_lines_parallel_borrowed_in_chunks<E, W, M, F>(
    bytes: &[u8],
    format: RdfFormat,
    default_graph: Option<&NamedNode>,
    name: &str,
    parallelism: usize,
    min_chunk: usize,
    make_worker: M,
    on_quad: F,
) -> Result<Vec<W>, E>
where
    E: FromIoError + Send,
    W: Send,
    M: Fn() -> W + Sync,
    F: Fn(&mut W, BorrowedQuad<'_>) -> Result<(), E> + Sync,
{
    parse_lines_parallel_borrowed_cut(
        bytes,
        format,
        default_graph,
        name,
        parallelism,
        min_chunk,
        make_worker,
        on_quad,
    )
}

/// [`parse_lines_parallel_borrowed`] with chunks of at least `min_chunk` bytes.
#[allow(clippy::too_many_arguments)]
fn parse_lines_parallel_borrowed_cut<E, W, M, F>(
    bytes: &[u8],
    format: RdfFormat,
    default_graph: Option<&NamedNode>,
    name: &str,
    parallelism: usize,
    min_chunk: usize,
    make_worker: M,
    on_quad: F,
) -> Result<Vec<W>, E>
where
    E: FromIoError + Send,
    W: Send,
    M: Fn() -> W + Sync,
    F: Fn(&mut W, BorrowedQuad<'_>) -> Result<(), E> + Sync,
{
    let n = (bytes.len() / min_chunk.max(1)).clamp(1, parallelism.max(1));
    if n == 1 {
        let mut w = make_worker();
        parse_lines_borrowed(bytes, format, default_graph, false, name, |q| {
            on_quad(&mut w, q)
        })?;
        return Ok(vec![w]);
    }
    let chunks = split_line_chunks(bytes, n);
    let on_quad_ref = &on_quad;
    chunks
        .into_par_iter()
        .map(|(chunk_start, slice)| {
            let mut w = make_worker();
            parse_lines_borrowed_with_prefix(
                slice,
                &bytes[..chunk_start],
                format,
                default_graph,
                false,
                name,
                |q| on_quad_ref(&mut w, q),
            )?;
            Ok(w)
        })
        .collect()
}

/// Fast owned-`Quad` N-Triples / N-Quads parser over a slice, wired directly into `io.rs`.
///
/// Supports strict & lenient modes, optional cancellation checks, `allow_bom` (only true
/// for offset 0 of a document), and per-line fallback to `oxttl` (preserving exact RDF 1.2
/// triple terms and error semantics). When parsing a parallel chunk, pass `&doc[..chunk_start]`
/// in `line_prefix` so fallback diagnostics report exact document-relative line numbers with
/// zero happy-path overhead.
#[allow(clippy::too_many_arguments)]
pub(crate) fn parse_lines_owned<E: FromIoError>(
    bytes: &[u8],
    line_prefix: &[u8],
    format: RdfFormat,
    parser: &RdfParser,
    default_graph: Option<&NamedNode>,
    lenient: bool,
    allow_bom: bool,
    cancelled: Option<&AtomicBool>,
    mut on_err: impl FnMut(&dyn std::fmt::Display) -> E,
    mut sink: impl FnMut(Quad) -> Result<(), E>,
) -> Result<(), E> {
    let nq = format == RdfFormat::NQuads;
    let default_graph_str = default_graph.map(NamedNode::as_str);
    let _ = allow_bom;
    let body = bytes;
    let chunk_str = std::str::from_utf8(body).ok();
    let mut scratch = LineScratch::default();
    let mut cached = LastValidated::default();
    let mut start = 0usize;
    let mut line_no = 1u64;

    for (line_idx, end) in memchr::memchr2_iter(b'\n', b'\r', body)
        .chain([body.len()])
        .enumerate()
    {
        if let Some(cancel) = cancelled
            && (line_idx & 1023) == 0
            && cancel.load(Ordering::Relaxed)
        {
            return Ok(());
        }
        if start < end {
            let line_str = match chunk_str {
                Some(s) => &s[start..end],
                None => match std::str::from_utf8(&body[start..end]) {
                    Ok(s) => s,
                    Err(_) => {
                        for (seen, q) in parser.clone().for_slice(&body[start..]).enumerate() {
                            if let Some(cancel) = cancelled
                                && (seen & 1023) == 0
                                && cancel.load(Ordering::Relaxed)
                            {
                                return Ok(());
                            }
                            sink(q.map_err(|e| {
                                let doc_line = count_lines_in(line_prefix) + line_no;
                                let err =
                                    parse_error_with_line(parser, &body[start..], doc_line, e);
                                on_err(&err)
                            })?)?;
                        }
                        return Ok(());
                    }
                },
            };
            match parse_line(
                line_str,
                nq,
                default_graph_str,
                lenient,
                &mut scratch,
                &mut cached,
            ) {
                LineOutcome::Skip => {}
                LineOutcome::Quad(q) => {
                    sink(q.into_owned())?;
                    scratch.release_oversized();
                }
                LineOutcome::Fallback => {
                    scratch.release_oversized();
                    if lenient {
                        // Lenient mode may have raw newlines inside literals/IRIs.
                        for (seen, q) in parser.clone().for_slice(&body[start..]).enumerate() {
                            if let Some(cancel) = cancelled
                                && (seen & 1023) == 0
                                && cancel.load(Ordering::Relaxed)
                            {
                                return Ok(());
                            }
                            sink(q.map_err(|e| {
                                let doc_line = count_lines_in(line_prefix) + line_no;
                                let err =
                                    parse_error_with_line(parser, &body[start..], doc_line, e);
                                on_err(&err)
                            })?)?;
                        }
                        return Ok(());
                    }
                    // Strict mode: parse just this single line via oxttl, then resume fast path!
                    // Note: avoid stripping a BOM that occurs mid-document by passing a leading
                    // space if start > 0 and this line begins with UTF-8 BOM.
                    let line_slice = &body[start..end];
                    let parse_slice = if start > 0 && line_slice.starts_with(b"\xEF\xBB\xBF") {
                        &body[start - 1..end]
                    } else {
                        line_slice
                    };
                    for q in parser.clone().for_slice(parse_slice) {
                        sink(q.map_err(|e| {
                            let doc_line = count_lines_in(line_prefix) + line_no;
                            let err = parse_error_with_line(parser, line_slice, doc_line, e);
                            on_err(&err)
                        })?)?;
                    }
                }
            }
        }
        if end < body.len() && (body[end] == b'\n' || body.get(end + 1) != Some(&b'\n')) {
            line_no += 1;
        }
        start = end + 1;
    }
    Ok(())
}

/// Fast syntax validation for N-Triples / N-Quads (zero quad allocations on valid lines).
/// Returns `None` if valid, or `Some(DataIssue)` on the first syntax error.
pub(crate) fn check_lines_fast(format: RdfFormat, text: &str) -> Option<crate::io::DataIssue> {
    let nq = format == RdfFormat::NQuads;
    let body = text;
    let bytes = body.as_bytes();
    let mut scratch = LineScratch::default();
    let mut cached = LastValidated::default();
    let mut start = 0usize;
    let mut line_no = 1u64;

    for end in memchr::memchr2_iter(b'\n', b'\r', bytes).chain([bytes.len()]) {
        if start < end {
            let line_str = &body[start..end];
            match parse_line(line_str, nq, None, false, &mut scratch, &mut cached) {
                LineOutcome::Skip | LineOutcome::Quad(_) => {
                    scratch.release_oversized();
                }
                LineOutcome::Fallback => {
                    scratch.release_oversized();
                    let parser = RdfParser::from_format(format);
                    let line_slice = &bytes[start..end];
                    let parse_slice = if start > 0 && line_slice.starts_with(b"\xEF\xBB\xBF") {
                        &bytes[start - 1..end]
                    } else {
                        line_slice
                    };
                    for q in parser.clone().for_slice(parse_slice) {
                        if let Err(e) = q {
                            let err = parse_error_with_line(&parser, line_slice, line_no, e);
                            let col = match &err {
                                oxrdfio::RdfParseError::Syntax(s) => {
                                    s.location().map(|l| l.start.column + 1)
                                }
                                oxrdfio::RdfParseError::Io(_) => None,
                            };
                            return Some(crate::io::DataIssue {
                                message: err.to_string(),
                                line: Some(line_no),
                                column: col,
                            });
                        }
                    }
                }
            }
        }
        // Only increment line_no on '\n' or standalone '\r' (not '\r' of "\r\n").
        if end < bytes.len() && (bytes[end] == b'\n' || bytes.get(end + 1) != Some(&b'\n')) {
            line_no += 1;
        }
        start = end + 1;
    }
    None
}
