//! Bound each decoded record before the parser grows a buffer for it.

use super::memory::{BuildPlan, MIB, exceeded};
use crate::codec::Codec;
use crate::error::Result;
use crate::io::{QuadSink, RdfFormat, SinkAdapter, Source, SourceData};
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, Ordering};

fn record_limit(plan: BuildPlan) -> usize {
    (plan.key_bytes / 2).min(16 * MIB)
}

// The inline sparkles-io line splitter grows in 2 MiB chunks *before*
// calling Lines::read. Allow a trailing CR, one more chunk to find the
// boundary, and both allocations while growing or replacing a buffer.
fn line_slot(plan: BuildPlan) -> usize {
    2 * (record_limit(plan) + 1 + 2 * MIB)
}

fn line_based(src: &Source) -> bool {
    matches!(
        src.format.rdf(),
        Some(RdfFormat::NTriples | RdfFormat::NQuads)
    )
}

/// Reserve equal shares before scheduling the window. Narrow a window
/// containing line streams rather than lowering the legal record length.
pub(super) fn document_window(sources: &[Source], plan: BuildPlan) -> usize {
    let mut slots = plan.workers;
    let mut count = 0;
    for src in sources.iter().take(plan.workers) {
        if src.parse_mode == crate::io::ParseMode::Buffered || src.format.rdf().is_none() {
            break;
        }
        match &src.data {
            SourceData::Reader(_) => break,
            SourceData::Bytes(_) => {}
            SourceData::File(path) => {
                // Never open a FIFO ahead of its turn.
                let Ok(meta) = path.metadata() else { break };
                if !meta.is_file() {
                    break;
                }
                // Inside a document window each file runs inline on a Rayon
                // worker. Give a large line file the whole parser pool once
                // it has at least one 2 MiB chunk per worker even on disk.
                if line_based(src)
                    && src.parse_mode == crate::io::ParseMode::Auto
                    && meta.len() >= (plan.workers * 2 * MIB) as u64
                {
                    break;
                }
            }
        }
        if line_based(src) {
            slots = slots.min(plan.share(128) / line_slot(plan));
        }
        if count >= slots {
            break;
        }
        count += 1;
    }
    count.max(1)
}

/// Consecutive sources that several readers take at the same time.
pub(super) struct Lanes {
    pub sources: std::ops::Range<usize>,
    /// indexes into the list of sources, in the order the readers start them
    pub order: Vec<usize>,
    pub readers: usize,
}

/// The runs of compressed N-Triples and N-Quads files worth reading several at a time.
///
/// One thread decompresses a file and cuts it into chunks, which feeds about four parser
/// threads. A run of files with most of its bytes in two or more large ones therefore
/// leaves processors idle when its files are read one after another. Runs of small files
/// stay with [`document_window`], which gives each file a parser thread.
///
/// The plan covers one decompressor. The decoders of the other readers must fit in what
/// the line streams and the rest of the parse leave of the plan, each with the most
/// memory that its format can ask for. A Brotli file is read on its own, since its decoder
/// has no bound that a plan could count.
pub(super) fn lanes(sources: &[Source], plan: BuildPlan) -> Vec<Lanes> {
    // Each reader has the chunks in flight of a whole parser pool, and may instead grow
    // one buffer to the longest record.
    let chunks = (plan.workers + 2) * 2 * MIB;
    let stream = chunks.max(line_slot(plan));
    let most = (plan.workers / 3).min(plan.share(128) / stream);
    let mut out = Vec::new();
    if most < 2 {
        return out;
    }
    let input = |src: &Source| {
        if !line_based(src) || src.parse_mode != crate::io::ParseMode::Auto {
            return None;
        }
        let SourceData::File(path) = &src.data else {
            return None;
        };
        // Never open a FIFO ahead of its turn, and leave errors to the file's own turn.
        let meta = path.metadata().ok().filter(|m| m.is_file())?;
        let codec = src.codec().ok().filter(|&c| c != Codec::None)?;
        Some((meta.len(), codec.decoder_bytes()?))
    };
    let mut start = 0;
    while start < sources.len() {
        let (lens, mut decoders): (Vec<u64>, Vec<usize>) =
            sources[start..].iter().map_while(input).unzip();
        let large = |n: &&u64| **n >= (plan.workers * 2 * MIB) as u64;
        decoders.sort_unstable_by_key(|&bytes| std::cmp::Reverse(bytes));
        // Any of the files can be read together, so count the largest decoders.
        let fits = |readers: &usize| {
            let others: usize = decoders[1..*readers].iter().sum();
            readers * stream + others <= plan.share(128) + plan.parse_spare()
        };
        let readers = most.min(lens.iter().filter(large).count());
        let readers = (2..=readers).rev().find(fits).unwrap_or(1);
        let large_bytes: u64 = lens.iter().filter(large).sum();
        if readers >= 2 && large_bytes >= lens.iter().sum::<u64>() / 2 {
            // Largest first, so that no large file is left to a single reader at the end.
            let mut order: Vec<usize> = (0..lens.len()).collect();
            order.sort_by_key(|&i| std::cmp::Reverse(lens[i]));
            out.push(Lanes {
                sources: start..start + lens.len(),
                order: order.into_iter().map(|i| start + i).collect(),
                readers,
            });
        }
        start += lens.len() + 1;
    }
    out
}

pub(super) const LOOKUP_WINDOW: usize = 8;

pub(super) trait LineSink: QuadSink {
    fn records(&mut self, rows: &[Record<'_>]) -> Result<()>;

    fn record(&mut self, row: Record<'_>) -> Result<()> {
        self.records(std::slice::from_ref(&row))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Subject<'a> {
    Iri(&'a str),
    Blank(&'a str),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Object<'a> {
    Iri(&'a str),
    Blank(&'a str),
    Literal(oxrdf::LiteralRef<'a>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Graph<'a> {
    Default,
    Iri(&'a str),
    Blank(&'a str),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Record<'a> {
    pub subject: Subject<'a>,
    pub predicate: &'a str,
    pub object: Object<'a>,
    pub graph: Graph<'a>,
}

#[derive(Debug, PartialEq)]
enum LineResult<'a> {
    Skip,
    Record(Record<'a>),
    Fallback,
}

#[derive(Default)]
struct LineScratch {
    s: String,
    p: String,
    o: String,
    dt: String,
    lang: String,
    g: String,
}

impl LineScratch {
    const MAX_RETAINED: usize = 4096;

    #[inline]
    fn release_oversized(&mut self) {
        self.trim(Self::MAX_RETAINED);
    }

    fn trim(&mut self, limit: usize) {
        for buf in [
            &mut self.s,
            &mut self.p,
            &mut self.o,
            &mut self.dt,
            &mut self.lang,
            &mut self.g,
        ] {
            if buf.capacity() > limit {
                *buf = String::new();
            }
        }
    }
}

#[inline]
fn skip_ws(rest: &mut &str) {
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    *rest = &rest[i..];
}

#[inline]
fn hex_val(b: u8) -> Option<u32> {
    match b {
        b'0'..=b'9' => Some((b - b'0') as u32),
        b'a'..=b'f' => Some((b - b'a' + 10) as u32),
        b'A'..=b'F' => Some((b - b'A' + 10) as u32),
        _ => None,
    }
}

#[inline]
fn parse_hex(bytes: &[u8]) -> Option<char> {
    let mut code = 0u32;
    for &b in bytes {
        code = (code << 4) | hex_val(b)?;
    }
    char::from_u32(code)
}

const LENIENT_IRI_OK: [bool; 256] = {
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

#[inline]
fn iri_boundary(bytes: &[u8], lenient: bool) -> Option<usize> {
    if lenient {
        // Both the terminator and the escape marker stop the scan. Every
        // other disallowed byte sends the record to the general parser.
        bytes.iter().position(|&b| !LENIENT_IRI_OK[b as usize])
    } else {
        memchr::memchr3(b'>', b'\\', b'<', bytes)
    }
}

#[inline]
fn fast_valid_strict_http_iri(iri: &str) -> bool {
    let rest = if let Some(r) = iri.strip_prefix("http://") {
        r
    } else if let Some(r) = iri.strip_prefix("https://") {
        r
    } else {
        return false;
    };
    let bytes = rest.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let mut i = 0;
    while i < bytes.len() && bytes[i] != b'/' {
        let b = bytes[i];
        if !(b.is_ascii_alphanumeric() || b == b'.' || b == b'-') {
            return false;
        }
        i += 1;
    }
    if i == 0 {
        return false;
    }
    let mut seen_hash = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'#' {
            if seen_hash {
                return false;
            }
            seen_hash = true;
        } else if !(b.is_ascii_alphanumeric()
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
            ))
        {
            return false;
        }
        i += 1;
    }
    true
}

#[inline]
fn valid_strict_iri(iri: &str) -> bool {
    fast_valid_strict_http_iri(iri) || oxrdf::NamedNodeRef::new(iri).is_ok()
}

fn take_iri<'a>(rest: &mut &'a str, lenient: bool, scratch: &'a mut String) -> Option<&'a str> {
    let text = rest.strip_prefix('<')?;
    let bytes = text.as_bytes();
    let first = iri_boundary(bytes, lenient)?;
    if bytes[first] == b'>' {
        let iri = &text[..first];
        *rest = &text[first + 1..];
        if !lenient && !valid_strict_iri(iri) {
            return None;
        }
        return Some(iri);
    }
    if bytes[first] != b'\\' {
        return None;
    }
    // Slow path: IRI contains \uXXXX / \UXXXXXXXX escapes; unescape into reusable scratch.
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
            b'\\' => {
                let kind = *bytes.get(scan + 1)?;
                let (len, ch) = match kind {
                    b'u' => (6, parse_hex(bytes.get(scan + 2..scan + 6)?)?),
                    b'U' => (10, parse_hex(bytes.get(scan + 2..scan + 10)?)?),
                    _ => return None,
                };
                if (ch as u32) <= 0x20
                    || matches!(ch, '"' | '<' | '>' | '{' | '}' | '|' | '^' | '`' | '\\')
                {
                    return None;
                }
                scratch.push(ch);
                pos = scan + len;
            }
            _ => return None,
        }
        scan = pos + iri_boundary(&bytes[pos..], lenient)?;
    }
    if !lenient && !valid_strict_iri(scratch) {
        return None;
    }
    Some(scratch.as_str())
}

#[inline]
fn take_bnode<'a>(rest: &mut &'a str) -> Option<&'a str> {
    let text = rest.strip_prefix("_:")?;
    let bytes = text.as_bytes();
    let &first = bytes.first()?;
    if !(first.is_ascii_alphanumeric() || first == b'_') {
        return None;
    }
    let mut i = 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
            i += 1;
        } else if matches!(b, b' ' | b'\t' | b'<' | b'"' | b'.' | b'#') {
            break;
        } else {
            return None;
        }
    }
    let label = &text[..i];
    *rest = &text[i..];
    Some(label)
}

#[inline]
fn fast_valid_lang_tag(tag: &str) -> bool {
    let mut parts = tag.split('-');
    let Some(first) = parts.next() else {
        return false;
    };
    if !(2..=3).contains(&first.len()) || !first.bytes().all(|b| b.is_ascii_lowercase()) {
        return false;
    }
    match parts.next() {
        None => true,
        Some(second) => {
            if parts.next().is_some() {
                return false;
            }
            (second.len() == 2 || second.len() == 4)
                && second.bytes().all(|b| b.is_ascii_lowercase())
        }
    }
}

fn take_literal<'a>(
    rest: &mut &'a str,
    lenient: bool,
    val_scratch: &'a mut String,
    dt_scratch: &'a mut String,
    lang_scratch: &'a mut String,
) -> Option<oxrdf::LiteralRef<'a>> {
    use oxrdf::{LiteralRef, vocab::xsd};
    let text = rest.strip_prefix('"')?;
    let bytes = text.as_bytes();
    let first = memchr::memchr2(b'"', b'\\', bytes)?;
    let value: &'a str = if bytes[first] == b'"' {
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
                    val_scratch.push(parse_hex(bytes.get(scan + 2..scan + 6)?)?);
                    6
                }
                b'U' => {
                    val_scratch.push(parse_hex(bytes.get(scan + 2..scan + 10)?)?);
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
                // Reject `--` directional tags so RDF 1.2 direction falls back to oxttl.
                if prev_dash {
                    return None;
                }
                prev_dash = true;
                end += 1;
            } else {
                break;
            }
        }
        if end == 0 || prev_dash {
            return None;
        }
        let raw_tag = &tag_rest[..end];
        // Ensure a valid token boundary follows the language tag.
        if let Some(&next) = tb.get(end)
            && !matches!(next, b' ' | b'\t' | b'.' | b'<' | b'_' | b'#')
        {
            return None;
        }
        *rest = &tag_rest[end..];
        let lang: &'a str = if has_upper {
            lang_scratch.clear();
            lang_scratch.reserve(raw_tag.len());
            for b in raw_tag.bytes() {
                lang_scratch.push(b.to_ascii_lowercase() as char);
            }
            lang_scratch.as_str()
        } else {
            raw_tag
        };
        if lenient {
            // Lenient N-Triples still requires a leading ASCII letter subtag.
            if !lang
                .split('-')
                .next()
                .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase()))
            {
                return None;
            }
        } else if !fast_valid_lang_tag(lang)
            && oxrdf::Literal::new_language_tagged_literal("", lang).is_err()
        {
            return None;
        }
        Some(LiteralRef::new_language_tagged_literal_unchecked(
            value, lang,
        ))
    } else if let Some(after) = rest.strip_prefix("^^") {
        *rest = after;
        let dt = take_iri(rest, lenient, dt_scratch)?;
        if crate::sparql::cdt::is_cdt(dt) {
            return None;
        }
        if !lenient
            && (dt == oxrdf::vocab::rdf::LANG_STRING.as_str()
                || dt == oxrdf::vocab::rdf::DIR_LANG_STRING.as_str())
        {
            return None;
        }
        if dt == xsd::STRING.as_str() {
            Some(LiteralRef::new_simple_literal(value))
        } else {
            Some(LiteralRef::new_typed_literal(
                value,
                oxrdf::NamedNodeRef::new_unchecked(dt),
            ))
        }
    } else {
        Some(LiteralRef::new_simple_literal(value))
    }
}

/// Complete line-by-line zero-allocation N-Triples / N-Quads parser.
/// Handles comments, blank lines, blank nodes, arbitrary whitespace, escapes
/// (`\u`/`\U`/`\"`/`\n`/etc.), arbitrary language tags, and arbitrary non-CDT
/// datatypes. Falls back only on RDF 1.2 triple terms, directional language tags,
/// CDT literals, BOMs, multiline lenient records, or syntax errors.
fn parse_line_into<'a>(
    mut rest: &'a str,
    nq: bool,
    lenient: bool,
    scratch: &'a mut LineScratch,
) -> LineResult<'a> {
    skip_ws(&mut rest);
    if rest.is_empty() || rest.starts_with('#') {
        return LineResult::Skip;
    }
    let subject = if rest.starts_with('<') {
        let Some(iri) = take_iri(&mut rest, lenient, &mut scratch.s) else {
            return LineResult::Fallback;
        };
        Subject::Iri(iri)
    } else if rest.starts_with("_:") {
        let Some(label) = take_bnode(&mut rest) else {
            return LineResult::Fallback;
        };
        Subject::Blank(label)
    } else {
        return LineResult::Fallback;
    };
    skip_ws(&mut rest);
    let Some(predicate) = take_iri(&mut rest, lenient, &mut scratch.p) else {
        return LineResult::Fallback;
    };
    skip_ws(&mut rest);
    let object = if rest.starts_with('"') {
        let Some(lit) = take_literal(
            &mut rest,
            lenient,
            &mut scratch.o,
            &mut scratch.dt,
            &mut scratch.lang,
        ) else {
            return LineResult::Fallback;
        };
        Object::Literal(lit)
    } else if rest.starts_with('<') {
        let Some(iri) = take_iri(&mut rest, lenient, &mut scratch.o) else {
            return LineResult::Fallback;
        };
        Object::Iri(iri)
    } else if rest.starts_with("_:") {
        let Some(label) = take_bnode(&mut rest) else {
            return LineResult::Fallback;
        };
        Object::Blank(label)
    } else {
        return LineResult::Fallback;
    };
    skip_ws(&mut rest);
    let graph = if nq && rest.starts_with('<') {
        let Some(iri) = take_iri(&mut rest, lenient, &mut scratch.g) else {
            return LineResult::Fallback;
        };
        skip_ws(&mut rest);
        Graph::Iri(iri)
    } else if nq && rest.starts_with("_:") {
        let Some(label) = take_bnode(&mut rest) else {
            return LineResult::Fallback;
        };
        skip_ws(&mut rest);
        Graph::Blank(label)
    } else {
        Graph::Default
    };
    let Some(mut tail) = rest.strip_prefix('.') else {
        return LineResult::Fallback;
    };
    skip_ws(&mut tail);
    if !tail.is_empty() && !tail.starts_with('#') {
        return LineResult::Fallback;
    }
    LineResult::Record(Record {
        subject,
        predicate,
        object,
        graph,
    })
}

// Consume complete records at the start of an admitted chunk directly.
// Stop on the first unsupported line (including a multiline lenient fragment),
// leaving the remaining suffix untouched for the general RDF parser.
fn fast_prefix<S: LineSink, const NQ: bool, const LENIENT: bool>(
    sink: &mut SinkAdapter<S>,
    bytes: &[u8],
    cancelled: Option<&AtomicBool>,
) -> Result<usize> {
    let chunk_str = std::str::from_utf8(bytes).ok();
    // Share the old retained string allowance across the window. A long
    // line ends the window so at most one large unescape is live at a time.
    const RETAIN: usize = LineScratch::MAX_RETAINED / LOOKUP_WINDOW;
    let mut scratch: [LineScratch; LOOKUP_WINDOW] = std::array::from_fn(|_| LineScratch::default());
    let mut lines = memchr::memchr2_iter(b'\r', b'\n', bytes)
        .chain([bytes.len()])
        .enumerate();
    let mut start = 0;
    loop {
        let mut window = [Record {
            subject: Subject::Iri(""),
            predicate: "",
            object: Object::Iri(""),
            graph: Graph::Default,
        }; LOOKUP_WINDOW];
        let mut used = 0;
        for slot in &mut scratch {
            let Some((i, end)) = lines.next() else {
                sink.0.records(&window[..used])?;
                return Ok(bytes.len());
            };
            if i.is_multiple_of(1024) && cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                sink.0.records(&window[..used])?;
                return Ok(bytes.len());
            }
            let line = chunk_str
                .map(|s| &s[start..end])
                .or_else(|| std::str::from_utf8(&bytes[start..end]).ok());
            match line.map(|s| parse_line_into(s, NQ, LENIENT, slot)) {
                Some(LineResult::Skip) => {}
                Some(LineResult::Record(row)) => {
                    window[used] = row;
                    used += 1;
                }
                None | Some(LineResult::Fallback) => {
                    sink.0.records(&window[..used])?;
                    // Keep a preceding separator so a BOM inside a document
                    // cannot become an initial BOM in the suffix parser.
                    return Ok(start.saturating_sub(1));
                }
            }
            let len = end - start;
            start = end + 1;
            if len > RETAIN {
                break;
            }
        }
        sink.0.records(&window[..used])?;
        for slot in &mut scratch {
            slot.trim(RETAIN);
        }
    }
}

pub(super) fn parse<S: LineSink>(
    src: &Source,
    plan: BuildPlan,
    documents: usize,
    shared: Option<&sparkles_io::io::LineWorkers>,
    on_read: Option<sparkles_io::io::OnRead<'_>>,
    make_sink: impl Fn() -> S + Sync,
) -> Result<BTreeMap<String, String>> {
    // Bytes the mapped fast path takes between two reports.
    const REPORT: usize = 4 * MIB;
    let mut input = src.as_io_ref();
    input.on_read = on_read;
    let workers = if documents == 1 { plan.workers } else { 1 };
    if documents > 1 {
        // Do not multiply the default Turtle/TriG probe by the number
        // of sources. A smaller explicit source allowance still wins.
        let share = plan.share(128) / documents;
        if line_based(src) && line_slot(plan) > share {
            return Err(exceeded(
                plan.share(128),
                line_slot(plan).saturating_mul(documents),
            ));
        }
        let default = match src.format.rdf() {
            Some(RdfFormat::Turtle | RdfFormat::TriG) => 128 * MIB,
            _ => 8 * MIB,
        };
        // The probe may own both allocations during growth, plus its read block.
        let probe = share.saturating_sub(128 << 10) / 2;
        input.auto_buffer_bytes = Some(src.auto_buffer_bytes.unwrap_or(default).min(probe));
    }
    let Some(limit) = stream_limit(src, plan)? else {
        return sparkles_io::io::parse_source_ref(&input, workers, || SinkAdapter(make_sink()));
    };
    let nq = src.format.rdf() == Some(RdfFormat::NQuads);
    // One-shot readers retain their per-read limit checks. Files and
    // byte slices can check records while splitting each decoded chunk.
    if src.lenient
        && src.parse_mode == crate::io::ParseMode::Auto
        && !matches!(src.data, SourceData::Reader(_))
    {
        let prefix = if nq {
            fast_prefix::<S, true, true>
        } else {
            fast_prefix::<S, false, true>
        };
        sparkles_io::io::parse_lenient_lines_with_prefix(
            &input,
            workers,
            limit,
            exceeded,
            Some(prefix),
            shared,
            || SinkAdapter(make_sink()),
        )?;
        return Ok(BTreeMap::new());
    }
    if workers > 1
        && !src.lenient
        && src.parse_mode == crate::io::ParseMode::Auto
        && matches!(&src.data, SourceData::File(p) if p.is_file())
        && src.codec()? == Codec::None
    {
        sparkles_io::io::parse_mapped_lines(
            &input,
            workers,
            || SinkAdapter(make_sink()),
            |sink, bytes| {
                // Validate every record, including the part handled by the general
                // parser. Never retry a row already handed to the encoder.
                let chunk_str = std::str::from_utf8(bytes).ok();
                let mut scratch = LineScratch::default();
                let mut start = 0;
                let mut consumed = 0;
                let mut reported = 0;
                for end in memchr::memchr2_iter(b'\r', b'\n', bytes).chain([bytes.len()]) {
                    if end - start > limit {
                        return Err(exceeded(limit, end - start));
                    }
                    if consumed == start {
                        if start == end {
                            consumed = end + 1;
                        } else if let Some(line_str) = chunk_str
                            .map(|s| &s[start..end])
                            .or_else(|| std::str::from_utf8(&bytes[start..end]).ok())
                        {
                            match parse_line_into(line_str, nq, false, &mut scratch) {
                                LineResult::Skip => consumed = end + 1,
                                LineResult::Record(row) => {
                                    sink.0.record(row)?;
                                    scratch.release_oversized();
                                    consumed = end + 1;
                                }
                                LineResult::Fallback => {
                                    scratch.release_oversized();
                                }
                            }
                        }
                        if consumed - reported >= REPORT
                            && let Some(on_read) = on_read
                        {
                            on_read((consumed - reported) as u64);
                            reported = consumed;
                        }
                    }
                    start = end + 1;
                }
                let consumed = consumed.min(bytes.len());
                if let Some(on_read) = on_read {
                    // The suffix that is left is reported by the general parser.
                    on_read(consumed.saturating_sub(reported) as u64);
                }
                Ok(consumed)
            },
        )?;
        return Ok(BTreeMap::new());
    }
    if workers > 1
        && !src.lenient
        && matches!(src.data, SourceData::Reader(_))
        && src.parse_mode != crate::io::ParseMode::Buffered
        && stream_workers(plan) > 1
    {
        // ReaderSource is one-shot. Use the loader's decoded-reader hook
        // so probing, compression, cancellation and byte budgets stay intact.
        // The adapter consumes the stream and leaves EOF for the outer parser.
        input.parse_mode = crate::io::ParseMode::Auto;
        let mut parsed = Ok(());
        sparkles_io::io::parse_line_stream_ref(
            &input,
            1,
            |reader| {
                parsed = parallel_reader(src, reader, stream_workers(plan), limit, &make_sink);
                Box::new(io::empty())
            },
            || SinkAdapter(make_sink()),
        )?;
        return parsed.map(|()| BTreeMap::new());
    }
    let strict_prefix = if !src.lenient && src.parse_mode == crate::io::ParseMode::Auto {
        Some(if nq {
            fast_prefix::<S, true, false>
                as fn(&mut SinkAdapter<S>, &[u8], Option<&AtomicBool>) -> Result<usize>
        } else {
            fast_prefix::<S, false, false>
        })
    } else {
        None
    };
    sparkles_io::io::parse_line_stream_with_prefix_ref(
        &input,
        workers,
        |inner| Box::new(Lines::new(inner, limit, src.lenient)),
        strict_prefix,
        shared,
        || SinkAdapter(make_sink()),
    )
}

// One ordinary buffer per encoder, one read block and one long-record
// extension. The dispatcher waits for an extended buffer before reading
// another. Even the smallest two-worker plan can admit the full record.
const CHUNK: usize = 512 << 10;
const READ: usize = 128 << 10;
const SLOT: usize = CHUNK + READ + 1;

fn stream_workers(plan: BuildPlan) -> usize {
    let spare = plan
        .share(128)
        .saturating_sub(READ + CHUNK + record_limit(plan) + 2);
    plan.workers.min(spare / SLOT)
}

fn fill(
    reader: &mut impl io::BufRead,
    bytes: &mut Vec<u8>,
    limit: usize,
    failed: &AtomicBool,
) -> io::Result<()> {
    bytes.clear();
    // A read may already be in flight when a sink fails. Never start
    // another one, even for a retry or to disambiguate a trailing CR.
    while !failed.load(Ordering::Relaxed) {
        let part = match reader.fill_buf() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => other?,
        };
        if part.is_empty() {
            return Ok(());
        }
        // After the target, stop at the first terminator. Lines has already
        // checked the record length, so only one record can extend the slot.
        let start = CHUNK.saturating_sub(bytes.len()).saturating_sub(1);
        let end = part
            .get(start..)
            .and_then(|p| memchr::memchr2(b'\r', b'\n', p))
            .map(|n| start + n + 1);
        let n = end.unwrap_or(part.len());
        if bytes.len() + n + 1 > bytes.capacity() {
            bytes.reserve_exact(CHUNK + limit + 2 - bytes.len());
        }
        bytes.extend_from_slice(&part[..n]);
        reader.consume(n);
        if end.is_some() {
            if bytes.last() == Some(&b'\r') {
                while !failed.load(Ordering::Relaxed) {
                    match reader.fill_buf() {
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Ok([b'\n', ..]) => {
                            bytes.push(b'\n');
                            reader.consume(1);
                        }
                        other => {
                            other?;
                        }
                    }
                    break;
                }
            }
            break;
        }
    }
    Ok(())
}

fn parse_chunk(
    src: &Source,
    parser: &oxrdfio::RdfParser,
    skipped: u64,
    bytes: &[u8],
    sink: &mut impl QuadSink,
) -> Result<()> {
    sparkles_io::nesting::check(src.format.rdf().unwrap(), bytes, &src.name)?;
    for quad in parser.clone().for_slice(bytes) {
        sink.quad(quad.map_err(|e| {
            let mut message = e.to_string();
            if let Some(loc) = e.location() {
                // Change only the location prefix, never the offending text.
                for line in [loc.end.line, loc.start.line] {
                    let from = format!("line {} ", line + 1);
                    let to = format!("line {} ", skipped + line + 1);
                    if let Some((prefix, detail)) = message.split_once(": ") {
                        message = format!("{}: {detail}", prefix.replacen(&from, &to, 1));
                    }
                    if loc.start.line == loc.end.line {
                        break;
                    }
                }
            }
            crate::Error::RdfParse(format!("{}: {message}", src.name))
        })?)?;
    }
    Ok(())
}

/// A worker owns one document sink across many chunks. Both queues have one
/// slot and results are consumed in input order, including at EOF. Dropping
/// the dispatcher's endpoints on error unblocks every worker before joining.
fn parallel_reader<S: QuadSink>(
    src: &Source,
    reader: impl Read,
    workers: usize,
    limit: usize,
    make_sink: impl Fn() -> S + Sync,
) -> Result<()> {
    use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
    struct Worker {
        input: SyncSender<(u64, Vec<u8>)>,
        output: Receiver<Result<Vec<u8>>>,
    }
    impl Worker {
        fn receive(&self) -> Result<Vec<u8>> {
            self.output.recv().map_err(|_| super::panicked())?
        }
    }
    let mut parser = oxrdfio::RdfParser::from_format(src.format.rdf().unwrap());
    if let Some(graph) = &src.graph {
        parser = parser.with_default_graph(graph.clone());
    }
    let mut reader = io::BufReader::with_capacity(READ, Lines::new(reader, limit, false));
    let failed = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let mut pool = Vec::<Worker>::new();
        let mut handles = Vec::new();
        let mut next = 0;
        let mut skipped = 0;
        let mut pending = std::collections::VecDeque::<usize>::new();
        let mut read_error = None;
        while !failed.load(Ordering::Relaxed) {
            let mut bytes = if pending.front() == Some(&next) {
                pending.pop_front();
                pool[next].receive()?
            } else {
                Vec::with_capacity(SLOT)
            };
            if let Err(e) = fill(&mut reader, &mut bytes, limit, &failed) {
                // Earlier dispatched records take precedence over a later
                // read failure, including a decompressed byte limit.
                read_error = Some(crate::codec::io_error(e));
                break;
            }
            if bytes.is_empty() || failed.load(Ordering::Relaxed) {
                break;
            }
            if next == pool.len() {
                let (input, rx) = sync_channel::<(u64, Vec<u8>)>(1);
                let (tx, output) = sync_channel(1);
                let parser = &parser;
                let failed = &failed;
                let make_sink = &make_sink;
                handles.push(
                    std::thread::Builder::new()
                        .name(format!("rdf-lines-{next}"))
                        .spawn_scoped(scope, move || {
                            let mut sink = make_sink();
                            for (line, bytes) in rx {
                                let parsed = parse_chunk(src, parser, line, &bytes, &mut sink);
                                if let Err(e) = parsed {
                                    failed.store(true, Ordering::Relaxed);
                                    let _ = tx.send(Err(e));
                                    return None;
                                }
                                tx.send(Ok(bytes)).ok()?;
                            }
                            Some(sink)
                        })?,
                );
                pool.push(Worker { input, output });
            }
            let lines = memchr::memchr_iter(b'\n', &bytes).count()
                + memchr::memchr_iter(b'\r', &bytes)
                    .filter(|&i| bytes.get(i + 1) != Some(&b'\n'))
                    .count();
            let extended = bytes.capacity() > SLOT;
            pool[next]
                .input
                .send((skipped, bytes))
                .map_err(|_| super::panicked())?;
            pending.push_back(next);
            skipped += lines as u64;
            next = (next + 1) % workers;
            if extended {
                while let Some(i) = pending.pop_front() {
                    pool[i].receive()?;
                }
            }
        }
        while let Some(i) = pending.pop_front() {
            pool[i].receive()?;
        }
        drop(pool);
        if let Some(e) = read_error {
            return Err(e);
        }
        for handle in handles {
            handle
                .join()
                .map_err(|_| super::panicked())?
                .ok_or_else(super::panicked)?
                .finish()?;
        }
        Ok(())
    })
}

fn stream_limit(src: &Source, plan: BuildPlan) -> Result<Option<usize>> {
    if !line_based(src) {
        return Ok(None);
    }
    let limit = record_limit(plan);
    // A small plain slice cannot contain an oversized line. Keep the
    // mapped parser for these files and its up-front input budget check.
    if src.codec()? == Codec::None {
        let requested = match &src.data {
            SourceData::File(path) => std::fs::metadata(path)?.len(),
            SourceData::Bytes(b) => b.len() as u64,
            SourceData::Reader(_) => return Ok(Some(limit)),
        };
        if let Some(limit) = src.max_decompressed
            && requested > limit
        {
            return Err(sparkles_io::Error::DecompressedBytesExceeded { limit, requested }.into());
        }
        if requested <= limit.min(plan.share(64)) as u64 {
            return Ok(None);
        }
    }
    Ok(Some(limit))
}

struct Lines<R> {
    inner: R,
    carry: usize,
    limit: usize,
    lenient: Option<Lexeme>,
}

use sparkles_io::io::Lexeme;

impl<R> Lines<R> {
    fn new(inner: R, limit: usize, lenient: bool) -> Self {
        Self {
            inner,
            carry: 0,
            limit,
            lenient: lenient.then_some(Lexeme::Outside),
        }
    }
}

impl<R: Read> Read for Lines<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // Each read fits in the limit, so only a line crossing a read
        // boundary can exceed it. Usually one reverse search suffices.
        let len = buf.len().min(self.limit);
        let n = self.inner.read(&mut buf[..len])?;
        let bytes = &buf[..n];
        if let Some(state) = &mut self.lenient {
            for &byte in bytes {
                if state.ends_record(byte) {
                    self.carry = 0;
                } else {
                    self.carry += 1;
                    if self.carry > self.limit {
                        return Err(io::Error::other(exceeded(self.limit, self.carry)));
                    }
                }
            }
            return Ok(n);
        }
        if self.carry + n > self.limit {
            let first = memchr::memchr2(b'\n', b'\r', bytes).unwrap_or(n);
            if self.carry + first > self.limit {
                return Err(io::Error::other(exceeded(self.limit, self.carry + first)));
            }
        }
        self.carry =
            memchr::memrchr2(b'\n', b'\r', bytes).map_or(self.carry + n, |last| n - last - 1);
        Ok(n)
    }
}

#[cfg(test)]
pub(super) fn gzip(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut writer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    writer.write_all(data).unwrap();
    writer.finish().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builder::{
        AddSourceError, BuildOptions, Builder, FORMAT_VERSION, INTERRUPT_EVERY, LabelScope, Lent,
    };
    use crate::error::{BudgetKind, Error};
    use crate::index::Perm;
    use crate::io::ParseMode;
    use std::fs::File;
    use std::io::{BufWriter, Write};
    use std::path::Path;
    use std::sync::Arc;

    #[test]
    fn fused_lenient_iri_matches_the_byte_rule_before_and_after_escapes() {
        let mut scratch = String::new();
        let mut check = |text: &str, expected: Option<&str>| {
            let mut rest = text;
            assert_eq!(
                take_iri(&mut rest, true, &mut scratch),
                expected,
                "{text:?}"
            );
            if expected.is_some() {
                assert_eq!(rest, " tail");
            }
        };
        for code in (0..=255).chain([0x3000, 0x96ea, 0x1f4a7, 0x10ffff]) {
            let ch = char::from_u32(code).unwrap();
            let allowed = code > 0x20
                && !matches!(ch, '"' | '<' | '>' | '{' | '}' | '|' | '^' | '\x60' | '\\');
            let value = format!("a{ch}z");
            check(
                &format!("<a\\U{code:08X}z> tail"),
                allowed.then_some(&value),
            );
            if code <= 0xffff {
                check(
                    &format!("<a\\u{code:04x}z> tail"),
                    allowed.then_some(&value),
                );
            }
            if ch != '>' {
                for text in [
                    format!("<a{ch}z> tail"),
                    format!("<\\u0061{ch}z> tail"),
                    format!("<a{ch}\\U0000007a> tail"),
                ] {
                    check(&text, allowed.then_some(&value));
                }
            }
        }
        for bad in [
            r"<\",
            r"<\x41>",
            r"<\u123>",
            r"<\u12xz>",
            r"<\uD800>",
            r"<\uDFFF>",
            r"<\U00110000>",
            r"<\UFFFFFFFF>",
            r"<\u0061\>",
            "<abc",
            "abc>",
        ] {
            check(bad, None);
        }
        check("<> tail", Some(""));
        check("<雪%zz> tail", Some("雪%zz"));
        check(r"<\u96EA\U0001F4A7> tail", Some("雪💧"));
    }

    #[test]
    fn borrowed_iris_require_strict_unescaped_terms() {
        let mut scratch = LineScratch::default();
        assert_eq!(
            parse_line_into(
                "<urn:s> <urn:p> <urn:o> <urn:g> .",
                true,
                false,
                &mut scratch
            ),
            LineResult::Record(Record {
                subject: Subject::Iri("urn:s"),
                predicate: "urn:p",
                object: Object::Iri("urn:o"),
                graph: Graph::Iri("urn:g"),
            })
        );
        // Escaped IRI unescapes cleanly in the fast path.
        assert_eq!(
            parse_line_into(
                r"<urn:s> <urn:p> <urn:o\u0030> .",
                false,
                false,
                &mut scratch
            ),
            LineResult::Record(Record {
                subject: Subject::Iri("urn:s"),
                predicate: "urn:p",
                object: Object::Iri("urn:o0"),
                graph: Graph::Default,
            })
        );
        for line in [
            "<urn:s> <urn:p> <urn:o> <urn:g> .",
            "<relative> <urn:p> <urn:o> .",
            "<urn:s> <urn:p> <urn:o> . trailing",
            "<urn:s> <urn:p> <urn:o>",
        ] {
            assert_eq!(
                parse_line_into(line, false, false, &mut scratch),
                LineResult::Fallback
            );
        }
    }

    fn stdin(format: RdfFormat, bytes: Vec<u8>) -> Source {
        let mut src = Source::from_reader(io::Cursor::new(bytes), format, None);
        src.name = "<stdin>".into();
        src.base = Some("file:///stdin".into());
        src.parse_mode = ParseMode::Streaming;
        src
    }

    #[test]
    fn dispatch_stops_after_worker_failure_during_read() {
        use std::sync::{Mutex, mpsc};
        use std::time::Duration;
        const TIMEOUT: Duration = Duration::from_secs(5);
        struct Sink<'a> {
            reading: &'a Mutex<mpsc::Receiver<()>>,
            stopped: mpsc::Sender<()>,
        }
        impl QuadSink for Sink<'_> {
            fn quad(&mut self, _: oxrdf::Quad) -> Result<()> {
                self.reading.lock().unwrap().recv_timeout(TIMEOUT).unwrap();
                Err(Error::Cancelled)
            }
            fn finish(self) -> Result<()> {
                panic!("failed sink must be discarded");
            }
        }
        impl Drop for Sink<'_> {
            fn drop(&mut self) {
                self.stopped.send(()).unwrap();
            }
        }
        struct Input {
            first: io::Cursor<Vec<u8>>,
            reading: Option<mpsc::Sender<()>>,
            stopped: mpsc::Receiver<()>,
            extra: bool,
            reply: Option<u8>,
        }
        impl Read for Input {
            fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
                let n = self.first.read(dst)?;
                if n != 0 {
                    return Ok(n);
                }
                let Some(reading) = self.reading.take() else {
                    self.extra = true;
                    return Err(io::Error::other("read after worker shutdown"));
                };
                reading.send(()).unwrap();
                self.stopped.recv_timeout(TIMEOUT).unwrap();
                dst[0] = self.reply.ok_or(io::ErrorKind::Interrupted)?;
                Ok(1)
            }
        }
        // Exercise another normal read, a retry and CRLF lookahead.
        for reply in [Some(b'#'), None, Some(b'\r')] {
            let (start, reading) = mpsc::channel();
            let reading = Mutex::new(reading);
            let (stopped, done) = mpsc::channel();
            let mut first = b"<urn:s> <urn:p> <urn:o> .\n#".to_vec();
            first.resize(CHUNK - 1, b'x');
            first.push(b'\n');
            if reply == Some(b'\r') {
                first.resize(2 * CHUNK - 1, b'x');
            }
            let mut input = Input {
                first: io::Cursor::new(first),
                reading: Some(start),
                stopped: done,
                extra: false,
                reply,
            };
            let src = stdin(RdfFormat::NTriples, vec![]);
            let result = parallel_reader(&src, &mut input, 2, 2 * CHUNK, || Sink {
                reading: &reading,
                stopped: stopped.clone(),
            });
            assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
            assert!(input.reading.is_none());
            assert!(!input.extra, "dispatcher read again after worker shutdown");
        }
    }

    #[test]
    fn streaming_reader_reuses_bounded_workers_even_inside_rayon() {
        use std::sync::atomic::AtomicUsize;
        struct Sink<'a>(&'a AtomicUsize);
        impl QuadSink for Sink<'_> {
            fn quad(&mut self, _: oxrdf::Quad) -> Result<()> {
                assert!(
                    std::thread::current()
                        .name()
                        .unwrap()
                        .starts_with("rdf-lines-")
                );
                self.0.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            fn finish(self) -> Result<()> {
                Ok(())
            }
        }
        impl LineSink for Sink<'_> {
            fn records(&mut self, _: &[Record<'_>]) -> Result<()> {
                unreachable!()
            }
        }
        let mut opts = BuildOptions::new().with_threads(12);
        let plan = BuildPlan::for_bytes(&mut opts, 470 * MIB).unwrap();
        assert_eq!(stream_workers(plan), 2);
        let row = "_:x <urn:p> _:x .\n#";
        let chunk = format!("{row}{}\r\n", "a".repeat(CHUNK - row.len() - 1));
        let src = stdin(RdfFormat::NTriples, chunk.repeat(5).into_bytes());
        let rows = AtomicUsize::new(0);
        let sinks = AtomicUsize::new(0);
        rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap()
            .install(|| {
                parse(&src, plan, 1, None, None, || {
                    sinks.fetch_add(1, Ordering::Relaxed);
                    Sink(&rows)
                })
                .unwrap();
            });
        assert_eq!(rows.load(Ordering::Relaxed), 5);
        assert_eq!(sinks.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn stdin_blank_nodes_span_chunks_and_stay_local_to_one_source() {
        for format in [RdfFormat::NTriples, RdfFormat::NQuads] {
            let g = if format == RdfFormat::NQuads {
                " _:x"
            } else {
                ""
            };
            let text = format!(
                "_:x <urn:p> _:x{g} .\r\n#{}\r_:x <urn:q> \"雪\"{g} .\n#{}\n_:x <urn:p> _:x{g} .",
                "a".repeat(CHUNK),
                "b".repeat(2 * MIB)
            );
            let out = tempfile::tempdir().unwrap();
            let mut opts = BuildOptions::new()
                .with_threads(2)
                .with_memory_budget(512 << 20);
            // Force several spills, including identical rows in distinct chunks.
            opts.batch_quads = Some(1);
            opts.sort_mem_quads = Some(2);
            let builder = Builder::new(out.path(), opts).unwrap();
            for data in [text.as_bytes().to_vec(), gzip(text.as_bytes())] {
                builder.add_source(&stdin(format, data)).unwrap();
            }
            let meta = builder.finish_format6(uuid::Uuid::new_v4(), 1).unwrap();
            assert_eq!((meta.quads, meta.next_bnode), (4, 2));
            for perm in Perm::ALL {
                let index = crate::index::PermIndex::open(out.path(), perm).unwrap();
                assert_eq!(index.rows, 4);
                assert!(!out.path().join(format!("{}.dat", perm.name())).exists());
            }
        }
    }

    #[test]
    fn stdin_preserves_worker_errors_and_record_admission() {
        let out = tempfile::tempdir().unwrap();
        let opts = BuildOptions::new()
            .with_threads(2)
            .with_memory_budget(512 << 20);
        let builder = Builder::new(out.path(), opts.clone())
            .unwrap()
            .with_interrupt(Arc::new(|| Err(Error::Cancelled)));
        let data = "<urn:s> <urn:p> <urn:o> .\n".repeat(2 * CHUNK / 24);
        let src = stdin(RdfFormat::NTriples, data.into_bytes());
        assert!(matches!(
            builder.add_source_classified(&src),
            Err(AddSourceError::Sink(Error::Cancelled))
        ));
        assert!(builder.finish().is_err());
        let out = tempfile::tempdir().unwrap();
        let builder = Builder::new(out.path(), opts).unwrap();
        let mut src = Source::from_decoded_reader(
            io::repeat(b'#').take((16 * MIB + 1) as u64),
            RdfFormat::NQuads,
            None,
        );
        src.parse_mode = ParseMode::Streaming;
        assert!(
            matches!(builder.add_source_classified(&src), Err(AddSourceError::Source(Error::BudgetExceeded(b))) if b.kind == BudgetKind::Memory && b.limit == 16 << 20)
        );
        assert!(builder.finish().is_err());
    }

    #[test]
    fn stdin_reports_document_lines_and_refuses_over_budget_streams() {
        let text = format!(
            "#{}\r\n\r#雪\n_:x <urn:p> _:x .\ninvalid .\n",
            "a".repeat(CHUNK - 2)
        );
        let parse = |threads, max| {
            let out = tempfile::tempdir().unwrap();
            let mut src = stdin(RdfFormat::NTriples, gzip(text.as_bytes()));
            src.max_decompressed = max;
            let builder = Builder::new(
                out.path(),
                BuildOptions::new()
                    .with_threads(threads)
                    .with_memory_budget(512 << 20),
            )
            .unwrap();
            let err = builder.add_source(&src).unwrap_err();
            assert!(builder.finish().is_err());
            assert!(!out.path().join("meta.json").exists());
            err
        };
        let parallel = parse(2, None).to_string();
        assert_eq!(parallel, parse(1, None).to_string());
        assert!(
            parallel.contains("<stdin>") && parallel.contains("line 5 "),
            "{parallel}"
        );
        assert!(
            matches!(parse(2, Some(123)), Error::BudgetExceeded(e) if e.kind == BudgetKind::DecompressedBytes)
        );
    }

    fn fixture(path: &Path, nq: bool, prefix: &str) {
        let mut f = BufWriter::new(File::create(path).unwrap());
        let graph = if nq { " _:b" } else { "" };
        // Split a UTF-8 scalar across the first 2 MiB read boundary and
        // exercise CR, LF, CRLF, comments, escapes and an unterminated last line.
        let first = format!("{prefix}_:b <urn:p> \"first\"{graph} .\r\n#");
        f.write_all(first.as_bytes()).unwrap();
        f.write_all(&vec![b'x'; 2 * MIB - first.len() - 1]).unwrap();
        write!(f, "雪\r_:b <urn:p> \"\\u2603\\n雪\"{graph} . # comment\r\n").unwrap();
        let comment = format!("#{}\n", "c".repeat(64 * 1024 - 2));
        for _ in 0..1024 {
            f.write_all(comment.as_bytes()).unwrap();
        }
        write!(f, "_:b <urn:q> _:b{graph} .").unwrap();
        f.flush().unwrap();
    }

    #[test]
    fn large_auto_files_produce_the_same_v5_index_as_the_slice_parser() {
        for extension in ["nt", "nq"] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(format!("source.{extension}"));
            let prefix = concat!(
                "<urn:a> <urn:p> \"first\"@en .\n",
                "<urn:a> <urn:p> \"12.25\"^^<http://www.w3.org/2001/XMLSchema#decimal> .\r\n",
            );
            fixture(&path, extension == "nq", prefix);
            let mut f = BufWriter::new(
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap(),
            );
            writeln!(f).unwrap();
            for i in 0..8192 {
                writeln!(f, "<urn:s{i}> <urn:p> \"{}\" .", i % 57).unwrap();
            }
            f.flush().unwrap();
            let graph = oxrdf::NamedNode::new("urn:override").unwrap();
            for mode in [ParseMode::Auto, ParseMode::Buffered] {
                let mut src = Source::from_path(&path, Some(graph.clone())).unwrap();
                src.parse_mode = mode;
                let mut opts = BuildOptions {
                    threads: 4,
                    batch_quads: Some(512),
                    sort_mem_quads: Some(4096),
                    ..Default::default()
                };
                let plan = BuildPlan::for_capacity(&mut opts, None).unwrap();
                assert!(stream_limit(&src, plan).unwrap().is_some());
                let out = dir.path().join(format!("{mode:?}"));
                let builder = Builder::with_plan(&out, opts, plan).unwrap();
                builder.add_source(&src).unwrap();
                builder.add_source(&src).unwrap();
                let meta = builder.finish().unwrap();
                assert_eq!(meta.format_version, FORMAT_VERSION);
                assert_eq!(meta.next_bnode, 2);
                assert_eq!(meta.quads, 8192 + 6 + 2);
            }
            let compare = |name: &str| {
                let read = |mode: &str| std::fs::read(dir.path().join(mode).join(name)).unwrap();
                assert_eq!(read("Auto"), read("Buffered"), "{extension} {name}");
            };
            for perm in Perm::ALL {
                for suffix in ["dat", "meta", "seg"] {
                    compare(&format!("{}.{suffix}", perm.name()));
                }
            }
            for name in [
                "stats.json",
                "stats.bin",
                "patterns.bin",
                "vocab.idx",
                "vocab.dat",
                "vocab.off",
            ] {
                compare(name);
            }
        }
    }

    #[test]
    fn auto_checks_byte_limit_and_reports_late_errors_without_mapping_input() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("malformed.nt");
        let mut f = BufWriter::new(File::create(&path).unwrap());
        for _ in 0..INTERRUPT_EVERY + 1 {
            writeln!(f, "<urn:s> <urn:p> <urn:o> .").unwrap();
        }
        let comment = format!("#{}\n", "x".repeat(65534));
        for _ in 0..1024 {
            f.write_all(comment.as_bytes()).unwrap();
        }
        writeln!(f, "<urn:s> <urn:p> \"bad\\z\" .").unwrap();
        f.flush().unwrap();
        let mut src = Source::from_path(&path, None).unwrap();
        let mut opts = BuildOptions {
            threads: 1,
            ..Default::default()
        };
        let plan = BuildPlan::for_capacity(&mut opts, None).unwrap();
        for mode in [ParseMode::Streaming, ParseMode::Buffered] {
            src.parse_mode = mode;
            assert!(stream_limit(&src, plan).unwrap().is_some());
        }
        src.parse_mode = ParseMode::Auto;
        src.lenient = true;
        assert!(stream_limit(&src, plan).unwrap().is_some());
        src.lenient = false;
        src.max_decompressed = Some(123);
        let seen = Arc::new(AtomicBool::new(false));
        let checked = seen.clone();
        let out = dir.path().join("index");
        let b = Builder::with_plan(&out, opts, plan)
            .unwrap()
            .with_interrupt(Arc::new(move || {
                if let Ok(maps) = std::fs::read_to_string("/proc/self/maps") {
                    assert!(!maps.contains(&*path.to_string_lossy()));
                }
                checked.store(true, Ordering::Relaxed);
                Ok(())
            }));
        assert!(
            matches!(b.add_source_classified(&src),Err(AddSourceError::Source(Error::BudgetExceeded(b))) if b.kind==BudgetKind::DecompressedBytes && b.requested>64<<20)
        );
        assert!(!seen.load(Ordering::Relaxed));
        src.max_decompressed = None;
        assert!(
            matches!(b.add_source_classified(&src),Err(AddSourceError::Source(Error::RdfParse(s))) if s.contains("malformed.nt") && s.contains("offset"))
        );
        assert!(seen.load(Ordering::Relaxed));
        assert!(!out.join("meta.json").exists());
    }

    #[test]
    fn oversized_decoded_comment_is_rejected_for_files_bytes_and_readers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("long.nt.gz");
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        writeln!(gzip, "#{}", "x".repeat(5 * MIB)).unwrap();
        let bytes = gzip.finish().unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let mut opts = BuildOptions::default();
        let plan = BuildPlan::for_capacity(&mut opts, Some(256 << 20)).unwrap();
        assert!(bytes.len() < plan.share(64));
        for mode in [ParseMode::Auto, ParseMode::Streaming, ParseMode::Buffered] {
            for mut src in [
                Source::from_path(&path, None).unwrap(),
                Source::from_bytes(bytes.clone(), RdfFormat::NQuads, None),
                Source::from_reader(io::Cursor::new(bytes.clone()), RdfFormat::NTriples, None),
                Source::from_decoded_reader(
                    io::repeat(b'#').take(5 * MIB as u64),
                    RdfFormat::NQuads,
                    None,
                ),
            ] {
                src.parse_mode = mode;
                let out = tempfile::tempdir().unwrap();
                let b = Builder::with_plan(out.path(), opts.clone(), plan).unwrap();
                assert!(
                    matches!(b.add_source_classified(&src),
                    Err(AddSourceError::Source(Error::BudgetExceeded(e)))
                    if e.kind == BudgetKind::Memory && e.limit == 4 << 20 && e.requested > e.limit),
                    "{mode:?} {}",
                    src.name
                );
            }
        }
    }

    #[test]
    fn borrowed_literal_prefix_matches_buffered_terms_and_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mixed.nt.gz");
        let mut data = String::new();
        let mut scratch = LineScratch::default();
        for object in [
            "<urn:o>",
            r#""雪"@en"#,
            r#""plain""#,
            r#""02"^^<http://www.w3.org/2001/XMLSchema#integer>"#,
            r#""-1"^^<http://www.w3.org/2001/XMLSchema#integer>"#,
            r#""12.25"^^<http://www.w3.org/2001/XMLSchema#decimal>"#,
            r#""2003-08-22"^^<http://www.w3.org/2001/XMLSchema#date>"#,
        ] {
            let line = format!("<urn:s> <urn:p> {object} .");
            assert!(matches!(
                parse_line_into(&line, false, false, &mut scratch),
                LineResult::Record(_)
            ));
            data.push_str(&line);
            data.push_str("\r\n");
        }
        // Force more than one decoded chunk and a fallback in the last one.
        let prefix = data.clone();
        while data.len() < 2 * MIB + 1024 {
            data.push_str(&prefix);
        }
        let repeats = data.len() / prefix.len();
        for (object, expect_fallback) in [
            (r#""a\nquote\"""#, false),
            ("\"first\n<urn:a> <urn:b> <urn:c> .\nlast\"", true),
            (r#""text"@en-US"#, false),
            (r#""text"^^<urn:custom>"#, false),
            ("_:b", false),
        ] {
            let line = format!("<urn:s> <urn:p> {object} .");
            let first_line = line.lines().next().unwrap();
            assert_eq!(
                matches!(
                    parse_line_into(first_line, false, true, &mut scratch),
                    LineResult::Fallback
                ),
                expect_fallback
            );
            data.push_str(&line);
            data.push('\n');
        }
        std::fs::write(&path, gzip(data.as_bytes())).unwrap();
        for mode in [ParseMode::Auto, ParseMode::Buffered] {
            let mut src =
                Source::from_path(&path, Some(oxrdf::NamedNode::new("urn:g").unwrap())).unwrap();
            src.lenient = true;
            src.parse_mode = mode;
            let out = dir.path().join(format!("{mode:?}"));
            let b = Builder::new(&out, BuildOptions::new().with_threads(2)).unwrap();
            b.add_source(&src).unwrap();
            assert_eq!(b.input_quads(), (7 * repeats + 5) as u64);
            assert_eq!(b.finish().unwrap().quads, 12);
        }
        for name in ["vocab.dat", "vocab.off", "spo.dat", "gspo.dat", "stats.bin"] {
            let read = |mode: &str| std::fs::read(dir.path().join(mode).join(name)).unwrap();
            assert!(read("Auto") == read("Buffered"), "{name} differs");
        }
    }

    #[test]
    fn lenient_prefix_preserves_late_parse_errors() {
        let dir = tempfile::tempdir().unwrap();
        let b = Builder::new(dir.path(), BuildOptions::default()).unwrap();
        let mut src = Source::from_bytes(
            gzip(b"<urn:s> <urn:p> \"ok\" .\n<urn:s> broken\n"),
            RdfFormat::NTriples,
            None,
        );
        src.lenient = true;
        assert!(matches!(b.add_source(&src), Err(Error::RdfParse(_))));
        assert!(b.finish().is_err());
    }

    #[test]
    fn maximum_buffer_allowance_preserves_bulk_replacement_and_parse_errors() {
        use crate::store::{ReplaceTarget, Store, StoreOptions};
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("db");
        let store = Store::open(
            &db,
            StoreOptions {
                bulk_threshold: 0,
                ..Default::default()
            },
        )
        .unwrap();
        let source = |data: &[u8]| {
            let mut src = Source::from_bytes(gzip(data), RdfFormat::NTriples, None);
            src.parse_mode = ParseMode::Buffered;
            src.auto_buffer_bytes = Some(usize::MAX);
            src
        };
        store
            .load(&[Source::from_bytes(
                b"<urn:old> <urn:p> <urn:o> .\n".to_vec(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let before = store.head_commit().seq;
        assert!(matches!(
            store.replace(ReplaceTarget::All, &[source(b"<urn:bad> broken\n")]),
            Err(Error::RdfParse(_))
        ));
        assert_eq!(store.head_commit().seq, before);
        assert_eq!(store.snapshot().len(), 1);
        let replacement = source(b"<urn:new> <urn:p> <urn:o> .\n");
        assert_eq!(
            store.replace(ReplaceTarget::All, &[replacement]).unwrap(),
            1
        );
        assert!(store.head_commit().bulk);
        drop(store);
        let reopened = Store::open(&db, StoreOptions::default()).unwrap();
        let mut out = Vec::new();
        assert_eq!(reopened.dump_nquads(&mut out).unwrap(), 1);
        assert!(out.starts_with(b"<urn:new> "));
    }

    #[test]
    fn lenient_record_limit_counts_embedded_line_breaks_after_decoding() {
        let mut opts = BuildOptions::default();
        let plan = BuildPlan::for_capacity(&mut opts, Some(256 << 20)).unwrap();
        let part = "x".repeat(5 * MIB / 2);
        for format in [RdfFormat::NTriples, RdfFormat::NQuads] {
            let graph = if format == RdfFormat::NQuads {
                " <urn:g>"
            } else {
                ""
            };
            let data =
                gzip(format!("<urn:s#x> <urn:p> \"{part}\\\"\r\n{part}\"{graph} .\n").as_bytes());
            for mode in [ParseMode::Auto, ParseMode::Streaming, ParseMode::Buffered] {
                let mut src = Source::from_bytes(data.clone(), format, None);
                src.parse_mode = mode;
                src.lenient = true;
                src.auto_buffer_bytes = Some(128);
                let dir = tempfile::tempdir().unwrap();
                let b = Builder::with_plan(dir.path(), opts.clone(), plan).unwrap();
                assert!(
                    matches!(b.add_source_classified(&src),
                    Err(AddSourceError::Source(Error::BudgetExceeded(e)))
                    if e.kind == BudgetKind::Memory && e.limit == 4 << 20 && e.requested > e.limit),
                    "{format:?} {mode:?}"
                );
            }
        }
    }

    #[test]
    fn lenient_record_boundaries_survive_one_byte_reads() {
        let row = b"<urn:s#x> <urn:p> <<( <urn:s> <urn:p> \"a\\\"\nb\r#c\" )>> .";
        let mut input = b"# \"ignored\r\n".to_vec();
        input.extend_from_slice(row);
        input.extend_from_slice(b"\r\n<urn:s> <urn:p> \"a\\\\\" . # \"\n");
        input.extend_from_slice(row);
        for limit in [row.len(), row.len() - 1] {
            let mut reader = Lines::new(input.as_slice(), limit, true);
            let mut byte = [0];
            let mut count = 0;
            loop {
                match reader.read(&mut byte) {
                    Ok(0) => {
                        assert_eq!(limit, row.len());
                        assert_eq!(count, input.len());
                        break;
                    }
                    Ok(n) => count += n,
                    Err(e) => {
                        assert_eq!(limit, row.len() - 1);
                        assert!(matches!(
                            crate::codec::io_error(e),
                            Error::BudgetExceeded(_)
                        ));
                        break;
                    }
                }
            }
        }
    }

    #[test]
    fn single_record_limit_spans_reads_and_resets_at_each_eol() {
        for (input, ok) in [
            ("1234\r5678\r\n1234", true),
            ("x\n12345\n", false),
            ("12345", false),
        ] {
            let mut reader = Lines::new(input.as_bytes(), 4, false);
            let mut got = Vec::new();
            let result = reader.read_to_end(&mut got);
            if ok {
                result.unwrap();
                assert_eq!(got, input.as_bytes());
            } else {
                assert!(
                    matches!(crate::codec::io_error(result.unwrap_err()), Error::BudgetExceeded(b) if b.kind == BudgetKind::Memory)
                );
            }
        }
    }

    #[test]
    fn persistent_store_retries_a_failed_load_and_reopens() {
        use crate::store::{Store, StoreOptions};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.nq");
        fixture(&path, true, "");
        let db = dir.path().join("db");
        let src = Source::from_path(&path, None).unwrap();
        let file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        let size = file.metadata().unwrap().len();
        writeln!(&file, "\nbroken").unwrap();
        let store = Store::open(&db, StoreOptions::default()).unwrap();
        let before = store.head_commit().seq;
        assert!(matches!(
            store.load(std::slice::from_ref(&src)),
            Err(Error::RdfParse(_))
        ));
        assert_eq!(store.head_commit().seq, before);
        assert_eq!(store.snapshot().len(), 0);
        file.set_len(size).unwrap();
        assert_eq!(store.load(&[src]).unwrap(), 3);
        drop(store);
        let reopened = Store::open(&db, StoreOptions::default()).unwrap();
        let mut dump = Vec::new();
        assert_eq!(reopened.dump_nquads(&mut dump).unwrap(), 3);
        let text = String::from_utf8(dump).unwrap();
        let subject = text.split_whitespace().next().unwrap();
        assert!(subject.starts_with("_:"));
        for line in text.lines() {
            assert!(line.starts_with(subject));
            assert!(line.ends_with(&format!(" {subject} .")));
        }
    }

    #[test]
    fn valid_literal_longer_than_a_parser_block_survives_a_tight_plan() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("long.nt");
        let mut f = File::create(&path).unwrap();
        let literal = "é".repeat(MIB + 1);
        writeln!(f, "<urn:s> <urn:p> \"{literal}\" .").unwrap();
        write!(f, "#{}\r\n<urn:s> <urn:q> \"{literal}\" .", "x".repeat(256)).unwrap();
        let src = Source::from_path(&path, None).unwrap();
        let mut opts = BuildOptions {
            threads: 20,
            ..Default::default()
        };
        let plan = BuildPlan::for_capacity(&mut opts, Some(256 << 20)).unwrap();
        assert!(stream_limit(&src, plan).unwrap().is_some());
        let builder = Builder::with_plan(&dir.path().join("index"), opts, plan).unwrap();
        builder.add_source(&src).unwrap();
        assert_eq!(builder.finish().unwrap().quads, 2);
    }

    #[test]
    fn ordered_documents_keep_blank_nodes_local_and_last_prefix_wins() {
        let dir = tempfile::tempdir().unwrap();
        let sources = (0..49)
            .map(|i| {
                let path = dir.path().join(format!("{i}.ttl.gz"));
                let doc = format!(
                    "@prefix local: <urn:doc{i}:> .\r\n_:a <urn:same> _:a .\n_:a local:p {i} ."
                );
                std::fs::write(&path, gzip(doc.as_bytes())).unwrap();
                Source::from_path(&path, None).unwrap()
            })
            .collect::<Vec<_>>();
        let store = crate::store::Store::in_memory(crate::store::StoreOptions {
            build: BuildOptions {
                threads: 4,
                ..Default::default()
            },
            ..Default::default()
        });
        assert_eq!(store.load(&sources).unwrap(), 98);
        assert_eq!(store.prefixes()["local"], "urn:doc48:");
        let snap = store.snapshot();
        let mut subjects = std::collections::HashMap::new();
        snap.for_each_quad(|q| {
            let seen = subjects.entry(q[0]).or_insert((0, false));
            seen.0 += 1;
            seen.1 |= q[0] == q[2];
            Ok(())
        })
        .unwrap();
        assert_eq!(subjects.len(), 49);
        assert!(subjects.values().all(|&pair| pair == (2, true)));
    }

    #[test]
    fn concurrent_documents_report_the_first_error_and_publish_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut inputs = Vec::new();
        for i in 0..8 {
            let path = dir.path().join(format!("part-{i}.nt.gz"));
            let data = match i {
                4 => format!("{}broken\n", "<urn:s> <urn:p> <urn:o> .\n".repeat(10000)),
                5 => "broken right away\n".to_string(),
                _ => format!("<urn:s{i}> <urn:p> <urn:o> .\n"),
            };
            std::fs::write(&path, gzip(data.as_bytes())).unwrap();
            inputs.push(Source::from_path(&path, None).unwrap());
        }
        let store = crate::store::Store::in_memory(crate::store::StoreOptions {
            build: BuildOptions {
                threads: 4,
                batch_quads: Some(128),
                ..Default::default()
            },
            ..Default::default()
        });
        let err = store.load(&inputs).unwrap_err();
        assert!(
            matches!(&err, Error::RdfParse(s) if s.contains("part-4.nt.gz")),
            "{err}"
        );
        assert_eq!(store.head_commit().seq, 0);
        let mut damaged = gzip(&b"<urn:s> <urn:p> <urn:o> .\r\n".repeat(10000));
        damaged.truncate(damaged.len() - 5);
        std::fs::write(dir.path().join("part-4.nt.gz"), damaged).unwrap();
        assert!(store.load(&inputs[..5]).is_err());
        assert!(store.snapshot().is_empty());
        assert_eq!(store.load(&inputs[..4]).unwrap(), 4);
    }

    /// Compressed documents, two of them with several chunks, that share terms and use
    /// one blank node label. Each has `rows(i)` quads and a blank node of its own.
    fn lane_sources(dir: &Path, lenient: bool) -> Vec<Source> {
        (0..5)
            .map(|i| {
                let mut doc = format!("_:x <urn:in> <urn:doc{i}> .\n_:x <urn:self> _:x .\n");
                for row in 0..lane_rows(i) - 2 {
                    let line = format!(
                        "<urn:s{}> <urn:p{}> \"{i} {row} {}\" .\n",
                        row % 997,
                        row % 7,
                        "text ".repeat(20)
                    );
                    doc.push_str(&line);
                }
                let path = dir.join(format!("{i}.nt.gz"));
                std::fs::write(&path, gzip(doc.as_bytes())).unwrap();
                let mut src = Source::from_path(&path, None).unwrap();
                src.lenient = lenient;
                src
            })
            .collect()
    }

    fn lane_rows(i: usize) -> usize {
        [40, 40_000, 3, 40_000, 700][i]
    }

    fn lane_run(sources: std::ops::Range<usize>, readers: usize) -> Lanes {
        Lanes {
            order: sources.clone().rev().collect(),
            sources,
            readers,
        }
    }

    #[test]
    fn lanes_build_the_index_of_a_serial_load() {
        let dir = tempfile::tempdir().unwrap();
        for lenient in [false, true] {
            let sources = lane_sources(dir.path(), lenient);
            let input: usize = (0..5).map(lane_rows).sum();
            let build = |name: &str, readers: usize| {
                let out = dir.path().join(format!("{name}-{lenient}"));
                let opts = BuildOptions {
                    threads: 4,
                    batch_quads: Some(3000),
                    ..Default::default()
                };
                let observed = Arc::new(parking_lot::Mutex::new(Vec::new()));
                let log = observed.clone();
                let observer = crate::task::LoadObserver::new(move |p| log.lock().push(p.clone()));
                let load = observer.start(|| crate::task::LoadInput::of(&sources));
                let builder = Builder::new(&out, opts)
                    .unwrap()
                    .with_load_tracker(load.map(|l| l.1));
                if readers == 0 {
                    for src in &sources {
                        builder.add_source(src).unwrap();
                    }
                } else {
                    let run = lane_run(0..5, readers);
                    builder.add_lanes(&sources, &run).map_err(|e| e.0).unwrap();
                    // Documents share batches, so only the last batch of each worker is
                    // not full, whatever the number of documents.
                    let batches = builder.batches.lock();
                    let full = batches.iter().filter(|b| b.quads == 3000).count();
                    assert!(batches.len() - full <= 4, "{full} of {}", batches.len());
                }
                assert_eq!(builder.input_quads(), input as u64);
                let meta = builder.finish().unwrap();
                assert_eq!(meta.quads, input as u64);
                assert_eq!(meta.next_bnode, 5);
                let observed = observed.lock();
                let files = &observed.last().unwrap().files;
                for (i, file) in files.iter().enumerate() {
                    assert_eq!(file.quads, lane_rows(i) as u64, "{name} {i}");
                }
                out
            };
            let serial = build("serial", 0);
            for readers in [2, 3] {
                let lanes = build(&format!("lanes{readers}"), readers);
                // Blank nodes are numbered in the order of their first use, which differs
                // between any two parallel loads. Everything else is the same.
                for name in ["vocab.dat", "vocab.off", "vocab.idx"] {
                    let read = |dir: &Path| std::fs::read(dir.join(name)).unwrap();
                    assert!(read(&serial) == read(&lanes), "{name}");
                }
                let quads = |dir: &Path| {
                    let cache = crate::index::BlockCache::new(1 << 20);
                    let index = crate::index::PermIndex::open(dir, Perm::Spo).unwrap();
                    let (mut named, mut nodes) = (Vec::new(), Vec::new());
                    index
                        .for_each_range(&cache, &[], |b, start, end| {
                            for k in (start..end).map(|i| b.key(i)) {
                                if crate::id::Id(k[0]).tag() == crate::id::Tag::BNode {
                                    nodes.push((k[0], k[0] == k[2]));
                                } else {
                                    named.push(k);
                                }
                            }
                            Ok(())
                        })
                        .unwrap();
                    nodes.sort_unstable();
                    (named, nodes)
                };
                let (serial, lanes) = (quads(&serial), quads(&lanes));
                assert!(serial.0 == lanes.0);
                // The label is another node in each document, with both of its quads.
                assert_eq!(serial.1, lanes.1);
                assert_eq!(lanes.1.iter().filter(|node| node.1).count(), 5);
            }
        }
    }

    #[test]
    fn lanes_report_the_first_error_in_input_order() {
        let dir = tempfile::tempdir().unwrap();
        let sources = lane_sources(dir.path(), false);
        let write = |i: usize, doc: String| {
            std::fs::write(dir.path().join(format!("{i}.nt.gz")), gzip(doc.as_bytes())).unwrap();
        };
        let line = "<urn:s> <urn:p> <urn:o> .\n";
        write(1, format!("{}broken\n", line.repeat(100_000)));
        write(3, "broken\n".into());
        write(4, "broken\n".into());
        for readers in [1, 2, 3] {
            for order in [
                vec![4, 3, 2, 1, 0],
                vec![3, 0, 4, 2, 1],
                vec![1, 3, 4, 0, 2],
                vec![0, 1, 2, 3, 4],
            ] {
                let started = Arc::new(parking_lot::Mutex::new(Vec::new()));
                let log = started.clone();
                let opts = BuildOptions {
                    threads: 4,
                    ..Default::default()
                };
                let out = tempfile::tempdir().unwrap();
                let builder = Builder::new(&out.path().join("out"), opts)
                    .unwrap()
                    .with_progress(Arc::new(move |s| log.lock().push(s.to_owned())));
                let run = Lanes {
                    sources: 0..5,
                    order: order.clone(),
                    readers,
                };
                let Err((i, e)) = builder.add_lanes(&sources, &run) else {
                    panic!("damaged documents were loaded")
                };
                assert_eq!(i, 1, "{readers} {order:?}");
                assert!(matches!(&e, AddSourceError::Source(_)));
                assert!(e.into_inner().to_string().contains("1.nt.gz"));
                let started = started.lock();
                let read = |i: usize| started.iter().any(|s| s.contains(&format!("{i}.nt.gz")));
                assert!(read(0) && read(1));
                if readers == 1 {
                    // One reader skips what follows a failed document.
                    let expected = match order[0] {
                        4 => [true, true, true, true, true],
                        3 => [true, true, true, true, false],
                        1 => [true, true, false, false, false],
                        _ => [true, true, false, false, false],
                    };
                    assert_eq!(std::array::from_fn(read), expected, "{order:?}");
                }
            }
        }
    }

    #[test]
    fn lanes_name_the_document_of_a_panic_and_stop_on_an_interrupt() {
        let dir = tempfile::tempdir().unwrap();
        let sources = lane_sources(dir.path(), false);
        let opts = || BuildOptions {
            threads: 4,
            ..Default::default()
        };
        let run = Lanes {
            sources: 0..5,
            order: vec![3, 1, 4, 2, 0],
            readers: 2,
        };
        // A damaged document after the panic does not hide it, and one before it does.
        for (damaged, first) in [(4, 2), (0, 0)] {
            let path = dir.path().join(format!("{damaged}.nt.gz"));
            let whole = std::fs::read(&path).unwrap();
            std::fs::write(&path, gzip(b"broken\n")).unwrap();
            let builder = Builder::new(&dir.path().join(format!("panic{damaged}")), opts())
                .unwrap()
                .with_progress(Arc::new(|s| assert!(!s.contains("2.nt.gz"), "test panic")));
            let (i, e) = builder.add_lanes(&sources, &run).err().unwrap();
            assert_eq!(i, first);
            assert_eq!(matches!(e, AddSourceError::Sink(_)), first == 2);
            std::fs::write(&path, whole).unwrap();
        }
        // An interrupt starts no document.
        let started = Arc::new(parking_lot::Mutex::new(0));
        let log = started.clone();
        let builder = Builder::new(&dir.path().join("interrupted"), opts())
            .unwrap()
            .with_interrupt(Arc::new(|| Err(Error::Cancelled)))
            .with_progress(Arc::new(move |_| *log.lock() += 1));
        let (_, e) = builder.add_lanes(&sources, &run).err().unwrap();
        assert!(matches!(e, AddSourceError::Sink(Error::Cancelled)));
        assert_eq!(*started.lock(), 0);
    }

    #[test]
    fn lanes_name_the_document_of_a_panicking_interrupt() {
        let dir = tempfile::tempdir().unwrap();
        let sources = lane_sources(dir.path(), false);
        let build =
            |name: &str, interrupt: crate::builder::InterruptFn, order: Vec<usize>, readers| {
                let opts = BuildOptions {
                    threads: 4,
                    ..Default::default()
                };
                let run = Lanes {
                    sources: 0..5,
                    order,
                    readers,
                };
                let builder = Builder::new(&dir.path().join(name), opts)
                    .unwrap()
                    .with_interrupt(interrupt);
                let (i, e) = builder.add_lanes(&sources, &run).err().unwrap();
                assert!(matches!(e, AddSourceError::Sink(Error::Corrupt(_))));
                i
            };
        // Before a document, every earlier one is still tried.
        let always: crate::builder::InterruptFn = Arc::new(|| panic!("test panic"));
        assert_eq!(build("before", always, vec![3, 1, 4, 2, 0], 2), 0);
        // After the failure of document 2, which one reader takes first.
        std::fs::write(dir.path().join("2.nt.gz"), gzip(b"broken\n")).unwrap();
        let failed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = failed.clone();
        let after: crate::builder::InterruptFn = Arc::new(move || {
            let call = calls.fetch_add(1, Ordering::Relaxed);
            assert!(call != 1, "test panic");
            Ok(())
        });
        assert_eq!(build("after", after, vec![2, 3, 4, 0, 1], 1), 2);
        assert!(failed.load(Ordering::Relaxed) >= 2);
    }

    #[test]
    fn idle_encoders_release_the_labels_of_finished_documents() {
        let dir = tempfile::tempdir().unwrap();
        let opts = BuildOptions {
            threads: 4,
            ..Default::default()
        };
        let builder = Builder::new(&dir.path().join("out"), opts).unwrap();
        let shared = builder.shared_parsers(2);
        // Without memory of its own the scope spills its first label.
        let scope = Arc::new(LabelScope::new(dir.path(), 0, Default::default()));
        let released = Arc::downgrade(&scope);
        let mut encoder = builder.encoder(shared.no_scope.clone());
        encoder.start_document(scope, None);
        let mut lent = Lent {
            encoder,
            shared: Some(&shared),
        };
        let node = oxrdf::BlankNode::new("x").unwrap();
        let p = oxrdf::NamedNode::new("urn:p").unwrap();
        let quad = oxrdf::Quad::new(node.clone(), p, node, oxrdf::GraphName::DefaultGraph);
        lent.quad(quad).unwrap();
        assert!(released.upgrade().is_some());
        lent.finish().unwrap();
        assert!(released.upgrade().is_none());
        for src in lane_sources(dir.path(), false) {
            assert!(builder.parse_document(&src, 1, Some(&shared)).is_ok());
            let idle = shared.idle.lock();
            assert!((1..=4).contains(&idle.len()));
            for encoder in idle.iter() {
                assert!(Arc::ptr_eq(&encoder.scope, &shared.no_scope));
            }
        }
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn lanes_count_the_decoders_of_their_readers() {
        let dir = tempfile::tempdir().unwrap();
        let plan = |bytes: usize| {
            BuildPlan::for_bytes(&mut BuildOptions::default().with_threads(12), bytes).unwrap()
        };
        let sources = |name: &str, magic: &[u8]| -> Vec<Source> {
            (0..6)
                .map(|i| {
                    let path = dir.path().join(format!("{i}.nt.{name}"));
                    std::fs::write(&path, magic).unwrap();
                    let file = std::fs::OpenOptions::new().write(true).open(&path);
                    file.unwrap().set_len(24 * MIB as u64).unwrap();
                    Source::from_path(&path, None).unwrap()
                })
                .collect()
        };
        let gzip = sources("gz", &[0x1f, 0x8b, 8]);
        let zstd = sources("zst", &[0x28, 0xb5, 0x2f, 0xfd]);
        let xz = sources("xz", &[0xfd, b'7', b'z', b'X', b'Z', 0]);
        let readers =
            |sources: &[Source], plan| lanes(sources, plan).first().map_or(1, |l| l.readers);
        // Two decoders of 256 MiB do not fit in 2 GiB beside the rest of the parse.
        assert_eq!(readers(&gzip, plan(2048 * MIB)), 2);
        assert_eq!(readers(&zstd, plan(2048 * MIB)), 1);
        assert_eq!(readers(&xz, plan(2048 * MIB)), 1);
        // An unavailable codec ends a run before its decoder is budgeted.
        assert_eq!(
            readers(&zstd, plan(7700 * MIB)),
            if Codec::Zstd.supported() { 4 } else { 1 }
        );
        assert_eq!(readers(&xz, plan(7700 * MIB)), 3);
        for mib in (512..16 << 10).step_by(256) {
            let plan = plan(mib * MIB);
            let stream = line_slot(plan).max((plan.workers + 2) * 2 * MIB);
            for (sources, codec) in [(&gzip, Codec::Gzip), (&zstd, Codec::Zstd), (&xz, Codec::Xz)] {
                let n = readers(sources, plan);
                if n > 1 {
                    let held = n * stream + (n - 1) * codec.decoder_bytes().unwrap();
                    assert!(
                        held <= plan.share(128) + plan.parse_spare(),
                        "{mib} {codec:?}"
                    );
                }
            }
        }
        // A mixed run counts its largest decoders.
        let mut mixed = sources("gz", &[0x1f, 0x8b, 8]);
        mixed.extend(xz.into_iter().take(2));
        assert_eq!(readers(&mixed, plan(2048 * MIB)), 1);
        // Brotli has no bound to count, so its files are read one at a time on any plan.
        // Builds without the feature cannot read them and leave the error to their turn.
        assert_eq!(Codec::Brotli.decoder_bytes(), None);
        let brotli = sources("br", b"");
        #[cfg(feature = "brotli")]
        assert_eq!(brotli[0].codec().unwrap(), Codec::Brotli);
        for mib in (512..64 << 10).step_by(1024) {
            assert!(lanes(&brotli, plan(mib * MIB)).is_empty(), "{mib}");
        }
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn lanes_take_runs_of_large_compressed_line_files() {
        let dir = tempfile::tempdir().unwrap();
        let plan = |threads, bytes: u64| {
            let mut opts = BuildOptions::default().with_threads(threads);
            BuildPlan::for_capacity(&mut opts, Some(bytes)).unwrap()
        };
        let twelve = plan(12, 32 << 30);
        assert_eq!(twelve.workers, 12);
        let large = (twelve.workers * 2 * MIB) as u64;
        let mut made = 0;
        let mut sources = |files: &[(&str, u64)]| -> Vec<Source> {
            files
                .iter()
                .map(|&(extension, len)| {
                    made += 1;
                    let path = dir.path().join(format!("{made}.{extension}"));
                    let magic: &[u8] = match extension.rsplit_once('.') {
                        Some((_, "zst")) => &[0x28, 0xb5, 0x2f, 0xfd],
                        Some(_) => &[0x1f, 0x8b, 8],
                        None => b"#",
                    };
                    std::fs::write(&path, magic).unwrap();
                    let file = std::fs::OpenOptions::new().write(true).open(&path);
                    file.unwrap().set_len(len).unwrap();
                    Source::from_path(&path, None).unwrap()
                })
                .collect()
        };
        let shape = |sources: &[Source], plan| -> Vec<_> {
            lanes(sources, plan)
                .into_iter()
                .map(|l| (l.sources, l.order, l.readers))
                .collect()
        };
        let nt = if Codec::Zstd.supported() {
            "nt.zst"
        } else {
            "nt.gz"
        };
        let many = sources(&[(nt, 10), (nt, large), ("nq.gz", 3 * large), (nt, 2 * large)]);
        assert_eq!(shape(&many, twelve), [(0..4, vec![2, 3, 1, 0], 3)]);
        // A single large file has the whole pool, and small files have a thread each.
        assert!(shape(&many[..2], twelve).is_empty());
        assert!(shape(&sources(&[(nt, large - 1); 5]), twelve).is_empty());
        let mut small = sources(&[(nt, large - 1); 5]);
        small.extend(sources(&[(nt, large); 2]));
        assert!(shape(&small, twelve).is_empty());
        // Other formats, plain files and buffered parsing end a run.
        for (extension, buffered) in [("ttl.gz", false), ("nt", false), (nt, true)] {
            let mut split = sources(&[
                (nt, large),
                (nt, large),
                (extension, large),
                (nt, large),
                (nt, large),
                (nt, large),
            ]);
            if buffered {
                split[2].parse_mode = ParseMode::Buffered;
            }
            let runs = shape(&split, twelve);
            assert_eq!(runs, [(0..2, vec![0, 1], 2), (3..6, vec![3, 4, 5], 3)]);
        }
        // A plan with few workers or little memory reads one file at a time.
        assert!(shape(&many, plan(5, 32 << 30)).is_empty());
        assert!(shape(&many, plan(12, 3 << 30)).is_empty());
        for bytes in 1..32u64 {
            for run in lanes(&many, plan(12, bytes << 30)) {
                let plan = plan(12, bytes << 30);
                let chunks = (plan.workers + 2) * 2 * MIB;
                assert!(run.readers * chunks.max(line_slot(plan)) <= plan.share(128));
            }
        }
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn large_auto_line_files_get_the_parser_pool_under_a_14_gib_cap() {
        let dir = tempfile::tempdir().unwrap();
        let mut opts = BuildOptions::default().with_threads(11);
        let plan = BuildPlan::for_capacity(&mut opts, Some(14 << 30)).unwrap();
        let sources = (0..6)
            .map(|i| {
                let path = dir.path().join(format!("{i}.nt.zst"));
                let file = File::create(&path).unwrap();
                if i == 2 {
                    file.set_len((plan.workers * 2 * MIB) as u64).unwrap();
                }
                let mut src = Source::from_path(&path, None).unwrap();
                src.lenient = true;
                src
            })
            .collect::<Vec<_>>();
        assert_eq!(document_window(&sources, plan), 2);
        assert_eq!(document_window(&sources[2..], plan), 1);
        assert_eq!(document_window(&sources[3..], plan), 3);
        assert!(line_slot(plan) * 3 <= plan.share(128));
    }

    #[test]
    fn concurrent_line_records_require_admission_before_parsing() {
        let dir = tempfile::tempdir().unwrap();
        let mut opts = BuildOptions {
            threads: 12,
            ..Default::default()
        };
        let plan = BuildPlan::for_capacity(&mut opts, None).unwrap();
        let builder = Builder::with_plan(dir.path(), opts, plan).unwrap();
        let data = gzip(format!("#{}\r\n", "x".repeat(15 * MIB)).as_bytes());
        let sources: Vec<_> = [RdfFormat::NTriples, RdfFormat::NQuads]
            .into_iter()
            .cycle()
            .take(12)
            .map(|format| Source::from_bytes(data.clone(), format, None))
            .collect();
        let window = document_window(&sources, plan);
        assert!(window > 1 && window * line_slot(plan) <= plan.share(128));
        assert!((window + 1) * line_slot(plan) > plan.share(128));
        builder
            .add_sources_classified(&sources)
            .map_err(|(_, e)| e.into_inner())
            .unwrap();
        for src in &sources[..2] {
            assert!(matches!(
                builder.parse_document(src, 12, None),
                Err(AddSourceError::Source(Error::BudgetExceeded(_)))
            ));
        }
    }

    #[test]
    fn giant_record_split_before_lf_preserves_the_following_record() {
        // Put CR exactly at the end of a decoded chunk. Force the second
        // document through a different number of decompressor reads.
        let dir = tempfile::tempdir().unwrap();
        let head = "_:x <urn:p> \"";
        let tail = "\" .\r";
        let mut sources = Vec::new();
        for n in [2, 6] {
            let literal = "x".repeat(n * MIB - head.len() - tail.len());
            let text = format!("{head}{literal}{tail}\n_:x <urn:q> _:x .\r");
            sources.push(Source::from_bytes(
                gzip(text.as_bytes()),
                RdfFormat::NTriples,
                None,
            ));
        }
        let builder = Builder::new(
            dir.path(),
            BuildOptions {
                threads: 2,
                ..Default::default()
            },
        )
        .unwrap();
        builder
            .add_sources_classified(&sources)
            .map_err(|(_, e)| e.into_inner())
            .unwrap();
        let meta = builder.finish().unwrap();
        assert_eq!((meta.quads, meta.next_bnode), (4, 2));
    }

    #[test]
    fn zero_alloc_nt_nq_lexer_matches_oxttl_across_escapes_comments_langs_and_datatypes() {
        let corpus = concat!(
            "# leading comment\n",
            "   \t  \r\n",
            "<http://ex.org/s1> <http://ex.org/p1> \"plain literal\" . # trailing comment\n",
            "<http://ex.org/s1> <http://ex.org/p2> \"line1\\n\\t\\r\\b\\f\\\"'\\\\end\"@EN-US .\r\n",
            "<http://ex.org/s1> <http://ex.org/p3> \"unicode \\u00E9 \\U0001F600\"@zh-Hans-CN .\n",
            "<http://ex.org/s1> <http://ex.org/p4> \"42\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n",
            "<http://ex.org/s1> <http://ex.org/p5> \"-0\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n",
            "<http://ex.org/s1> <http://ex.org/p6> \"3.14\"^^<http://www.w3.org/2001/XMLSchema#float> .\n",
            "<http://ex.org/s1> <http://ex.org/p7> \"2024-06-15\"^^<http://www.w3.org/2001/XMLSchema#date> .\n",
            "<http://ex.org/s1> <http://ex.org/p8> \"12.5\"^^<http://dbpedia.org/datatype/metre> .\n",
            "<http://ex.org/s1> <http://ex.org/p9> \"true\"^^<http://www.w3.org/2001/XMLSchema#boolean> .\n",
            "<http://ex.org/s1> <http://ex.org/p10> \"hash#inside\" <http://ex.org/g1> .\n",
            "_:b1 <http://ex.org/p11> _:b2 _:g2 .\n",
            "_:b2 <http://ex.org/p12> <http://ex.org/o#frag> <http://ex.org/g1> .#nospace\n",
            "<http://ex.org/s2> <http://ex.org/p13> \"with \\u0020 escape\" .\n",
            "<http://ex.org/s2> <http://ex.org/p14> \"[1, 2]\"^^<http://w3id.org/awslabs/neptune/SPARQL-CDTs/List> .\n",
        );

        let load_bulk = |mode: crate::io::ParseMode, lenient: bool| -> Vec<String> {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("sample.nq.gz");
            std::fs::write(&path, gzip(corpus.as_bytes())).unwrap();
            let mut src = Source::from_path(&path, None).unwrap();
            src.parse_mode = mode;
            src.lenient = lenient;
            let store = crate::store::Store::in_memory(crate::store::StoreOptions {
                bulk_threshold: 0,
                build: BuildOptions {
                    threads: 2,
                    ..Default::default()
                },
                ..Default::default()
            });
            store.load(&[src]).unwrap();
            let snap = store.snapshot();
            // Verify blank-node identity relationships directly:
            // _:b1 <p11> _:b2 _:g2 and _:b2 <p12> <o#frag> <g1>.
            let mut p11 = None;
            let mut p12_subj = None;
            let mut ground = Vec::new();
            snap.for_each_quad(|q| {
                let s = snap.term(q[0]).unwrap();
                let p = snap.term(q[1]).unwrap();
                let o = snap.term(q[2]).unwrap();
                let g = if q[3] == crate::id::Id::DEFAULT_GRAPH {
                    None
                } else {
                    Some(snap.term(q[3]).unwrap())
                };
                if p.to_string() == "<http://ex.org/p11>" {
                    p11 = Some((q[0], q[2], q[3]));
                    assert!(matches!(s, oxrdf::Term::BlankNode(_)));
                    assert!(matches!(o, oxrdf::Term::BlankNode(_)));
                    assert!(matches!(g, Some(oxrdf::Term::BlankNode(_))));
                } else if p.to_string() == "<http://ex.org/p12>" {
                    p12_subj = Some(q[0]);
                    assert!(matches!(s, oxrdf::Term::BlankNode(_)));
                    assert_eq!(o.to_string(), "<http://ex.org/o#frag>");
                    assert_eq!(g.as_ref().unwrap().to_string(), "<http://ex.org/g1>");
                } else {
                    ground.push(format!(
                        "{s} {p} {o} {}",
                        g.map_or_else(|| "DEFAULT".to_string(), |t| t.to_string())
                    ));
                }
                Ok(())
            })
            .unwrap();
            let (b1, b2, g2) = p11.expect("p11 blank-node quad present");
            assert_ne!(
                b1, b2,
                "subject and object blank nodes must remain distinct"
            );
            assert_ne!(b1, g2, "subject and graph blank nodes must remain distinct");
            assert_ne!(b2, g2, "object and graph blank nodes must remain distinct");
            assert_eq!(
                p12_subj,
                Some(b2),
                "p12 subject must preserve identity with p11 object"
            );
            ground.sort();
            ground
        };

        let expected = load_bulk(crate::io::ParseMode::Buffered, false);
        assert_eq!(expected.len(), 12);
        assert_eq!(load_bulk(crate::io::ParseMode::Auto, false), expected);
        assert_eq!(load_bulk(crate::io::ParseMode::Auto, true), expected);

        // Strict bulk load rejects unescaped spaces inside IRIs; lenient accepts them.
        let bad_iri = "<http://ex.org/has space> <http://ex.org/p> \"ok\" .\n";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lenient.nt");
        std::fs::write(&path, bad_iri).unwrap();
        let mut strict_src = Source::from_path(&path, None).unwrap();
        strict_src.lenient = false;
        let strict_store = crate::store::Store::in_memory(crate::store::StoreOptions {
            bulk_threshold: 0,
            ..Default::default()
        });
        assert!(strict_store.load(&[strict_src]).is_err());
        let mut lenient_src = Source::from_path(&path, None).unwrap();
        lenient_src.lenient = true;
        let lenient_store = crate::store::Store::in_memory(crate::store::StoreOptions {
            bulk_threshold: 0,
            ..Default::default()
        });
        assert_eq!(lenient_store.load(&[lenient_src]).unwrap(), 1);
    }

    #[test]
    fn explicit_rdf_lang_datatypes_rejected_in_strict_and_accepted_in_lenient_bulk_load() {
        let dir = tempfile::tempdir().unwrap();
        for (name, dt) in [
            ("langString", oxrdf::vocab::rdf::LANG_STRING.as_str()),
            ("dirLangString", oxrdf::vocab::rdf::DIR_LANG_STRING.as_str()),
        ] {
            let line = format!("<http://ex.org/s> <http://ex.org/p> \"hello\"^^<{dt}> .\n");
            let nt_path = dir.path().join(format!("{name}.nt"));
            let gz_path = dir.path().join(format!("{name}.nt.gz"));
            std::fs::write(&nt_path, line.as_bytes()).unwrap();
            std::fs::write(&gz_path, gzip(line.as_bytes())).unwrap();

            for path in [&nt_path, &gz_path] {
                for mode in [crate::io::ParseMode::Auto, crate::io::ParseMode::Buffered] {
                    let mut strict_src = Source::from_path(path, None).unwrap();
                    strict_src.lenient = false;
                    strict_src.parse_mode = mode;
                    let strict_store = crate::store::Store::in_memory(crate::store::StoreOptions {
                        bulk_threshold: 0,
                        build: BuildOptions {
                            threads: 2,
                            ..Default::default()
                        },
                        ..Default::default()
                    });
                    let err = strict_store.load(&[strict_src]).unwrap_err();
                    assert!(
                        matches!(err, Error::RdfParse(_)),
                        "expected strict RdfParse for {name} ({mode:?}): {err}"
                    );
                }

                let load_lenient = |mode: crate::io::ParseMode| -> Vec<String> {
                    let mut src = Source::from_path(path, None).unwrap();
                    src.lenient = true;
                    src.parse_mode = mode;
                    let store = crate::store::Store::in_memory(crate::store::StoreOptions {
                        bulk_threshold: 0,
                        build: BuildOptions {
                            threads: 2,
                            ..Default::default()
                        },
                        ..Default::default()
                    });
                    assert_eq!(store.load(&[src]).unwrap(), 1);
                    let snap = store.snapshot();
                    let mut out = Vec::new();
                    snap.for_each_quad(|q| {
                        out.push(format!(
                            "{} {} {}",
                            snap.term(q[0]).unwrap(),
                            snap.term(q[1]).unwrap(),
                            snap.term(q[2]).unwrap(),
                        ));
                        Ok(())
                    })
                    .unwrap();
                    out
                };
                assert_eq!(
                    load_lenient(crate::io::ParseMode::Auto),
                    load_lenient(crate::io::ParseMode::Buffered),
                    "lenient parity mismatch for {name}"
                );
            }
        }
    }

    #[test]
    fn line_scratch_releases_oversized_buffers_between_records() {
        let mut scratch = LineScratch::default();
        let big_iri = format!("http://ex.org/{}\\u0030", "a".repeat(16 * 1024));
        let big_lit = format!("{}\\nend", "b".repeat(16 * 1024));
        let line = format!("<{big_iri}> <http://ex.org/p> \"{big_lit}\" .");
        assert!(matches!(
            parse_line_into(&line, false, false, &mut scratch),
            LineResult::Record(_)
        ));
        assert!(scratch.s.capacity() > LineScratch::MAX_RETAINED);
        assert!(scratch.o.capacity() > LineScratch::MAX_RETAINED);
        scratch.release_oversized();
        assert!(scratch.s.capacity() <= LineScratch::MAX_RETAINED);
        assert!(scratch.p.capacity() <= LineScratch::MAX_RETAINED);
        assert!(scratch.o.capacity() <= LineScratch::MAX_RETAINED);
        assert!(scratch.dt.capacity() <= LineScratch::MAX_RETAINED);
        assert!(scratch.lang.capacity() <= LineScratch::MAX_RETAINED);
        assert!(scratch.g.capacity() <= LineScratch::MAX_RETAINED);
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn multi_file_compressed_window_matches_serial_under_bulk_load() {
        let dir = tempfile::tempdir().unwrap();
        // Functional parity under bulk load (`bulk_threshold: 0`): 6 compressed files
        // loaded concurrently via `document_window` vs serially, verifying per-file
        // blank-node scoping and exact structural isomorphism.
        let real_sources: Vec<_> = (0..6)
            .map(|i| {
                let path = dir.path().join(format!("part-{i}.nt.gz"));
                let mut doc = format!(
                    "# file {i}\n_:local <http://ex.org/self> _:local .\n_:local <http://ex.org/file> <http://ex.org/f{i}> .\n"
                );
                for j in 0..200 {
                    doc.push_str(&format!(
                        "<http://ex.org/s{i}_{j}> <http://ex.org/p> \"val\\n{j}\"@en .\n"
                    ));
                }
                std::fs::write(&path, gzip(doc.as_bytes())).unwrap();
                let mut src = Source::from_path(&path, None).unwrap();
                src.lenient = true;
                src
            })
            .collect();

        let par_store = crate::store::Store::in_memory(crate::store::StoreOptions {
            bulk_threshold: 0,
            build: BuildOptions {
                threads: 4,
                ..Default::default()
            },
            ..Default::default()
        });
        assert_eq!(par_store.load(&real_sources).unwrap(), 6 * 202);

        let ser_store = crate::store::Store::in_memory(crate::store::StoreOptions {
            bulk_threshold: 0,
            build: BuildOptions {
                threads: 1,
                ..Default::default()
            },
            ..Default::default()
        });
        assert_eq!(ser_store.load(&real_sources).unwrap(), 6 * 202);

        // Verify exact ground triples and exact per-file blank-node scoping/identity:
        // 6 distinct blank nodes, each with a self-loop and a unique <http://ex.org/f{i}> tag.
        let check_graph = |store: &crate::store::Store| -> (Vec<String>, BTreeMap<String, bool>) {
            let snap = store.snapshot();
            let mut ground = Vec::new();
            let mut self_loops = std::collections::HashSet::new();
            let mut bnode_to_file = std::collections::HashMap::new();
            snap.for_each_quad(|q| {
                let s = snap.term(q[0]).unwrap();
                let p = snap.term(q[1]).unwrap();
                let o = snap.term(q[2]).unwrap();
                match p.to_string().as_str() {
                    "<http://ex.org/self>" => {
                        assert!(matches!(s, oxrdf::Term::BlankNode(_)));
                        assert_eq!(q[0], q[2], "blank-node self-loop must match its own id");
                        assert!(self_loops.insert(q[0]));
                    }
                    "<http://ex.org/file>" => {
                        assert!(matches!(s, oxrdf::Term::BlankNode(_)));
                        assert!(bnode_to_file.insert(q[0], o.to_string()).is_none());
                    }
                    _ => ground.push(format!("{s} {p} {o}")),
                }
                Ok(())
            })
            .unwrap();
            assert_eq!(
                self_loops.len(),
                6,
                "each file must have its own blank node"
            );
            assert_eq!(bnode_to_file.len(), 6);
            let mut files = BTreeMap::new();
            for (bn, file_iri) in bnode_to_file {
                assert!(files.insert(file_iri, self_loops.contains(&bn)).is_none());
            }
            ground.sort();
            (ground, files)
        };
        let (par_ground, par_files) = check_graph(&par_store);
        let (ser_ground, ser_files) = check_graph(&ser_store);
        assert_eq!(par_ground, ser_ground);
        assert_eq!(par_files, ser_files);
        assert!(par_files.values().all(|&has_loop| has_loop));
    }
}
