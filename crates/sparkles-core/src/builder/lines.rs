//! Bound each decoded record before the parser grows a buffer for it.

use super::memory::{BuildPlan, MIB, exceeded};
use crate::codec::Codec;
use crate::error::Result;
use crate::io::{QuadSink, RdfFormat, SinkAdapter, Source, SourceData};
use std::collections::BTreeMap;
use std::io::{self, Read};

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
        if src.parse_mode == crate::io::ParseMode::Buffered
            || src.format.rdf().is_none()
            || !match &src.data {
                SourceData::Bytes(_) => true,
                // Never open a FIFO ahead of its turn.
                SourceData::File(path) => path.is_file(),
                SourceData::Reader(_) => false,
            }
        {
            break;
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
    fn iris(&mut self, spo: [&str; 3], graph: Option<&str>) -> Result<()>;
}

// This subset deliberately requires ordinary spaces and an unescaped,
// absolute IRI in each position. All other records retain the RDF parser.
fn iris(line: &[u8], nq: bool) -> Option<([&str; 3], Option<&str>)> {
    let mut rest = std::str::from_utf8(line).ok()?;
    fn take<'a>(rest: &mut &'a str) -> Option<&'a str> {
        let (iri, tail) = rest.strip_prefix('<')?.split_once("> ")?;
        oxrdf::NamedNodeRef::new(iri).ok()?;
        *rest = tail;
        Some(iri)
    }
    let spo = [take(&mut rest)?, take(&mut rest)?, take(&mut rest)?];
    let graph = if nq && rest.starts_with('<') {
        Some(take(&mut rest)?)
    } else {
        None
    };
    (rest == ".").then_some((spo, graph))
}

pub(super) fn parse<S: LineSink>(
    src: &Source,
    plan: BuildPlan,
    documents: usize,
    make_sink: impl Fn() -> S + Sync,
) -> Result<BTreeMap<String, String>> {
    let mut input = src.as_io_ref();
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
                for end in memchr::memchr2_iter(b'\r', b'\n', bytes).chain([bytes.len()]) {
                    if end - start > limit {
                        return Err(exceeded(limit, end - start));
                    }
                    if consumed == start {
                        let line = &bytes[start..end];
                        if line.is_empty() {
                            consumed = end + 1;
                        } else if let Some((spo, graph)) = iris(line, nq) {
                            sink.0.iris(spo, graph)?;
                            consumed = end + 1;
                        }
                    }
                    start = end + 1;
                }
                Ok(consumed.min(bytes.len()))
            },
        )?;
        return Ok(BTreeMap::new());
    }
    sparkles_io::io::parse_line_stream_ref(
        &input,
        workers,
        |inner| Box::new(Lines::new(inner, limit, src.lenient)),
        || SinkAdapter(make_sink()),
    )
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
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn borrowed_iris_require_strict_unescaped_terms() {
        assert_eq!(
            iris(b"<urn:s> <urn:p> <urn:o> <urn:g> .", true),
            Some((["urn:s", "urn:p", "urn:o"], Some("urn:g")))
        );
        for line in [
            "<urn:s> <urn:p> <urn:o> <urn:g> .",
            "<relative> <urn:p> <urn:o> .",
            r"<urn:s> <urn:p> <urn:o\u0030> .",
            "<urn:s> <urn:p> <urn:o> . trailing",
            "<urn:s> <urn:p> <urn:o>",
        ] {
            assert!(iris(line.as_bytes(), false).is_none());
        }
    }

    fn fixture(path: &Path, nq: bool) {
        let mut f = BufWriter::new(File::create(path).unwrap());
        let graph = if nq { " _:b" } else { "" };
        // Split a UTF-8 scalar across the first 2 MiB read boundary and
        // exercise CR, LF, CRLF, comments, escapes and an unterminated last line.
        let first = format!("_:b <urn:p> \"first\"{graph} .\r\n#");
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
            fixture(&path, extension == "nq");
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
                assert_eq!(meta.quads, 8192 + 6);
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
        fixture(&path, true);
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
