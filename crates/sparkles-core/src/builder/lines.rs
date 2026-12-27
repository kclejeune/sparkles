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

pub(super) trait LineSink: QuadSink {
    fn record(&mut self, record: Record<'_>) -> Result<()>;
}

#[derive(Debug, PartialEq)]
pub(super) struct Record<'a> {
    pub subject: &'a str,
    pub predicate: &'a str,
    pub object: Object<'a>,
    pub graph: Option<&'a str>,
}

#[derive(Debug, PartialEq)]
pub(super) enum Object<'a> {
    Iri(&'a str),
    Literal(oxrdf::LiteralRef<'a>),
}

// Borrow only unescaped records with ordinary spaces. Restrict datatypes
// to simple XSD values so a CDT or nested term always uses the RDF parser.
fn record(line: &[u8], nq: bool, lenient: bool) -> Option<Record<'_>> {
    use oxrdf::{LiteralRef, vocab::xsd};
    fn take<'a>(rest: &mut &'a str, lenient: bool) -> Option<&'a str> {
        let text = rest.strip_prefix('<')?;
        let end = memchr::memchr3(b'>', b'\\', b'<', text.as_bytes())?;
        let (iri, tail) = text.split_at(end);
        *rest = tail.strip_prefix("> ")?;
        if !lenient {
            oxrdf::NamedNodeRef::new(iri).ok()?;
        }
        Some(iri)
    }
    let mut rest = std::str::from_utf8(line).ok()?;
    let subject = take(&mut rest, lenient)?;
    let predicate = take(&mut rest, lenient)?;
    let object = if let Some(text) = rest.strip_prefix('"') {
        let end = memchr::memchr2(b'"', b'\\', text.as_bytes())?;
        let (value, tail) = text.split_at(end);
        let tail = tail.strip_prefix('"')?;
        let literal = if let Some(after) = tail.strip_prefix(' ') {
            rest = after;
            LiteralRef::new_simple_literal(value)
        } else if let Some(tag) = tail.strip_prefix('@') {
            let (language, after) = tag.split_once(' ')?;
            if language.len() != 2 || !language.bytes().all(|b| b.is_ascii_lowercase()) {
                return None;
            }
            rest = after;
            LiteralRef::new_language_tagged_literal_unchecked(value, language)
        } else {
            let kind = tail.strip_prefix("^^<http://www.w3.org/2001/XMLSchema#")?;
            let (name, after) = kind.split_once("> ")?;
            let datatype = match name {
                "integer" => xsd::INTEGER,
                "decimal" => xsd::DECIMAL,
                "double" => xsd::DOUBLE,
                "date" => xsd::DATE,
                "dateTime" => xsd::DATE_TIME,
                "boolean" => xsd::BOOLEAN,
                "string" => xsd::STRING,
                _ => return None,
            };
            rest = after;
            LiteralRef::new_typed_literal(value, datatype)
        };
        Object::Literal(literal)
    } else {
        Object::Iri(take(&mut rest, lenient)?)
    };
    let graph = if nq && rest.starts_with('<') {
        Some(take(&mut rest, lenient)?)
    } else {
        None
    };
    (rest == ".").then_some(Record {
        subject,
        predicate,
        object,
        graph,
    })
}

// The splitter already checked the decoded record budget. Stop on the
// first unsupported line, including a fragment of a multiline term. The
// parser then sees the entire remaining suffix, never a continuation.
fn lenient_prefix<S: LineSink>(
    sink: &mut SinkAdapter<S>,
    bytes: &[u8],
    cancelled: Option<&AtomicBool>,
) -> Result<usize> {
    let mut start = 0;
    for (i, end) in memchr::memchr2_iter(b'\r', b'\n', bytes)
        .chain([bytes.len()])
        .enumerate()
    {
        if i.is_multiple_of(1024) && cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Ok(bytes.len());
        }
        let line = &bytes[start..end];
        if !line.is_empty() {
            let Some(row) = record(line, false, true) else {
                // Keep a preceding separator so a BOM inside a document
                // cannot become an initial BOM in the suffix parser.
                return Ok(start.saturating_sub(1));
            };
            sink.0.record(row)?;
        }
        start = end + 1;
    }
    Ok(bytes.len())
}

pub(super) fn parse<S: LineSink>(
    src: &Source,
    plan: BuildPlan,
    documents: usize,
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
    // One-shot readers retain their per-read limit checks. Files and
    // byte slices can check records while splitting each decoded chunk.
    if src.lenient
        && src.parse_mode == crate::io::ParseMode::Auto
        && !matches!(src.data, SourceData::Reader(_))
    {
        // File sources carry a base URL, which the N-Triples parser ignores.
        let borrow = src.format.rdf() == Some(RdfFormat::NTriples);
        sparkles_io::io::parse_lenient_lines_with_prefix(
            &input,
            workers,
            limit,
            exceeded,
            if borrow {
                Some(lenient_prefix::<S>)
            } else {
                None
            },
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
        let nq = src.format.rdf() == Some(RdfFormat::NQuads);
        sparkles_io::io::parse_mapped_lines(
            &input,
            workers,
            || SinkAdapter(make_sink()),
            |sink, bytes| {
                // Validate every record, including the part handled by the general
                // parser. Never retry a row already handed to the encoder.
                let mut start = 0;
                let mut consumed = 0;
                let mut reported = 0;
                for end in memchr::memchr2_iter(b'\r', b'\n', bytes).chain([bytes.len()]) {
                    if end - start > limit {
                        return Err(exceeded(limit, end - start));
                    }
                    if consumed == start {
                        let line = &bytes[start..end];
                        if line.is_empty() {
                            consumed = end + 1;
                        } else if let Some(row) = record(line, nq, false) {
                            sink.0.record(row)?;
                            consumed = end + 1;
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
    sparkles_io::io::parse_line_stream_ref(
        &input,
        workers,
        |inner| Box::new(Lines::new(inner, limit, src.lenient)),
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
mod tests {
    use super::*;
    use crate::builder::{AddSourceError, BuildOptions, Builder, FORMAT_VERSION, INTERRUPT_EVERY};
    use crate::error::{BudgetKind, Error};
    use crate::index::Perm;
    use crate::io::ParseMode;
    use std::fs::File;
    use std::io::{BufWriter, Write};
    use std::path::Path;
    use std::sync::Arc;

    #[test]
    fn borrowed_iris_require_strict_unescaped_terms() {
        assert_eq!(
            record(b"<urn:s> <urn:p> <urn:o> <urn:g> .", true, false),
            Some(Record {
                subject: "urn:s",
                predicate: "urn:p",
                object: Object::Iri("urn:o"),
                graph: Some("urn:g")
            })
        );
        for line in [
            "<urn:s> <urn:p> <urn:o> <urn:g> .",
            "<relative> <urn:p> <urn:o> .",
            r"<urn:s> <urn:p> <urn:o\u0030> .",
            "<urn:s> <urn:p> <urn:o> . trailing",
            "<urn:s> <urn:p> <urn:o>",
        ] {
            assert!(record(line.as_bytes(), false, false).is_none());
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
            fn record(&mut self, _: Record<'_>) -> Result<()> {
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
                parse(&src, plan, 1, None, || {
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

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut writer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        writer.write_all(data).unwrap();
        writer.finish().unwrap()
    }

    #[test]
    fn borrowed_literal_prefix_matches_buffered_terms_and_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mixed.nt.gz");
        let mut data = String::new();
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
            assert!(record(line.as_bytes(), false, false).is_some());
            data.push_str(&line);
            data.push_str("\r\n");
        }
        // Force more than one decoded chunk and a fallback in the last one.
        let prefix = data.clone();
        while data.len() < 2 * MIB + 1024 {
            data.push_str(&prefix);
        }
        let repeats = data.len() / prefix.len();
        for object in [
            r#""a\nquote\"""#,
            "\"first\n<urn:a> <urn:b> <urn:c> .\nlast\"",
            r#""text"@en-US"#,
            r#""text"^^<urn:custom>"#,
            "_:b",
        ] {
            let line = format!("<urn:s> <urn:p> {object} .");
            let first_line = line.lines().next().unwrap();
            assert!(record(first_line.as_bytes(), false, true).is_none());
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
                builder.parse_document(src, 12),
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
}
