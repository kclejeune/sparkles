//! Reader and slice loading agree across syntaxes, codecs and source boundaries.
use sparkles_core::codec::{Codec, Level};
use sparkles_core::io::{ParseMode, RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_core::{Error, Result};
use std::io::Write;

fn documents() -> Vec<(RdfFormat, &'static str)> {
    vec![
        (
            RdfFormat::NTriples,
            "<urn:s> <urn:p> \"one\" .\n_:b <urn:p> <urn:s> .\n_:b <urn:q> <urn:o> .\n",
        ),
        (
            RdfFormat::NQuads,
            "<urn:s> <urn:p> \"one\" <urn:g> .\n_:b <urn:p> <urn:s> .\n_:b <urn:q> <urn:o> .\n",
        ),
        (
            RdfFormat::Turtle,
            "@prefix ex: <urn:> . ex:s ex:p \"one\" . _:b ex:p ex:s ; ex:q ex:o .",
        ),
        (
            RdfFormat::TriG,
            "@prefix ex: <urn:> . ex:g { ex:s ex:p \"one\" . } _:b ex:p ex:s ; ex:q ex:o .",
        ),
        (
            RdfFormat::N3,
            "@prefix ex: <urn:> . ex:s ex:p \"one\" . _:b ex:p ex:s ; ex:q ex:o .",
        ),
        (
            RdfFormat::RdfXml,
            r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:ex="urn:"><rdf:Description rdf:about="urn:s"><ex:p>one</ex:p></rdf:Description><rdf:Description rdf:nodeID="b"><ex:p rdf:resource="urn:s"/><ex:q rdf:resource="urn:o"/></rdf:Description></rdf:RDF>"#,
        ),
        (
            RdfFormat::JsonLd {
                profile: oxrdfio::JsonLdProfileSet::empty(),
            },
            r#"[{"@id":"urn:s","p":"one","@context":{"p":"urn:p"}},{"@id":"_:b","urn:p":{"@id":"urn:s"},"urn:q":{"@id":"urn:o"}}]"#,
        ),
    ]
}

fn compressed(codec: Codec, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut writer = codec.writer(&mut out, Some(Level(1)), 1).unwrap();
    writer.write_all(data).unwrap();
    writer.finish().unwrap();
    out
}

fn load(src: Source) -> Result<(Vec<String>, std::collections::BTreeMap<String, String>)> {
    let store = Store::in_memory(StoreOptions::default());
    store.load(&[src])?;
    let mut dump = Vec::new();
    store.dump_nquads(&mut dump)?;
    let mut lines: Vec<String> = String::from_utf8(dump)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    lines.sort();
    Ok((lines, store.prefixes()))
}

#[test]
fn every_syntax_and_codec_agree_in_all_parse_modes() {
    for (format, document) in documents() {
        let mut baseline = Source::from_bytes(document.as_bytes().to_vec(), format, None);
        baseline.parse_mode = ParseMode::Buffered;
        let expected = load(baseline).unwrap();
        assert_eq!(expected.0.len(), 3, "{format}");
        for codec in Codec::ALL.into_iter().filter(|c| c.supported()) {
            for mode in [ParseMode::Auto, ParseMode::Streaming, ParseMode::Buffered] {
                let cutoffs: &[Option<usize>] = if mode == ParseMode::Auto {
                    &[None, Some(13)]
                } else {
                    &[None]
                };
                for &cutoff in cutoffs {
                    let mut src =
                        Source::from_bytes(compressed(codec, document.as_bytes()), format, None);
                    // Brotli has no identifying magic; byte inputs need an explicit codec.
                    src.compression = Some(codec);
                    src.parse_mode = mode;
                    src.auto_buffer_bytes = cutoff;
                    assert_eq!(
                        load(src).unwrap(),
                        expected,
                        "{format} {codec} {mode:?} cutoff={cutoff:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn streamed_load_preserves_base_named_graphs_and_blank_node_scope() {
    for mode in [ParseMode::Auto, ParseMode::Streaming, ParseMode::Buffered] {
        let store = Store::in_memory(StoreOptions::default());
        let mut sources = Vec::new();
        for name in ["a", "b"] {
            let mut src = Source::from_bytes(
                b"@prefix ex: <http://e/> . _:same ex:p <relative> ; ex:q \"x\" .".to_vec(),
                RdfFormat::Turtle,
                Some(oxrdf::NamedNode::new(format!("urn:{name}")).unwrap()),
            );
            src.base = Some(format!("http://e/{name}/"));
            src.parse_mode = mode;
            sources.push(src);
        }
        assert_eq!(store.load(&sources).unwrap(), 4);
        let mut dump = Vec::new();
        store.dump_nquads(&mut dump).unwrap();
        let text = String::from_utf8(dump).unwrap();
        assert!(text.contains("<http://e/a/relative>"), "{text}");
        assert!(text.contains("<http://e/b/relative>"), "{text}");
        let nodes: std::collections::HashSet<_> = text
            .lines()
            .map(|l| l.split_whitespace().next().unwrap())
            .collect();
        assert_eq!(nodes.len(), 2, "{text}");
    }
}

/// A plain RDF/XML file large enough for the bulk loader to parse it in pieces.
#[test]
fn a_large_rdf_xml_file_loads_in_pieces_with_one_blank_node_scope() {
    let n = 30_000;
    let mut doc = String::from(
        r#"<!DOCTYPE rdf:RDF [<!ENTITY e "http://e/">]>
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:e="&e;" xml:base="http://b/" xml:lang="en">
"#,
    );
    for i in 0..n {
        let comment = "c".repeat(300);
        doc.push_str(&format!(
            "<rdf:Description rdf:about=\"s{i}\"><!--{comment}--><e:p rdf:nodeID=\"shared\"/>\
             <e:q>v{i}</e:q></rdf:Description>\n"
        ));
    }
    doc.push_str("</rdf:RDF>\n");
    assert!(doc.len() > 9 << 20);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("large.rdf");
    std::fs::write(&path, &doc).unwrap();
    let mut loaded = Vec::new();
    for mode in [ParseMode::Streaming, ParseMode::Auto, ParseMode::Buffered] {
        let store = Store::open(
            &dir.path().join(format!("{mode:?}")),
            StoreOptions {
                bulk_threshold: 0,
                ..Default::default()
            },
        )
        .unwrap();
        let mut src = Source::from_path(&path, None).unwrap();
        src.parse_mode = mode;
        assert_eq!(store.load(&[src]).unwrap(), 2 * n, "{mode:?}");
        let mut dump = Vec::new();
        store.dump_nquads(&mut dump).unwrap();
        let text = String::from_utf8(dump).unwrap();
        let nodes: std::collections::HashSet<&str> = text
            .lines()
            .filter_map(|l| l.split_whitespace().nth(2).filter(|o| o.starts_with("_:")))
            .collect();
        assert_eq!(nodes.len(), 1, "{mode:?}");
        let node = *nodes.iter().next().unwrap();
        let mut lines: Vec<String> = text.lines().map(|l| l.replace(node, "_:shared")).collect();
        lines.sort();
        assert!(lines.contains(&"<http://b/s7> <http://e/q> \"v7\"@en .".to_owned()));
        loaded.push(lines);
    }
    assert!(loaded.iter().all(|l| *l == loaded[0]));
}

#[test]
fn small_first_post_and_file_load_survive_reopen() {
    use sparkles_core::commit::CommitKind;
    for kind in [CommitKind::GspPost, CommitKind::Load] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("db");
        let data = b"@prefix ex: <urn:> . ex:a ex:p 1, 1, 2 . ex:b ex:p 1 .";
        let src = if kind == CommitKind::Load {
            let path = dir.path().join("first.ttl");
            std::fs::write(&path, data).unwrap();
            Source::from_path(&path, None).unwrap()
        } else {
            Source::from_bytes(data.to_vec(), RdfFormat::Turtle, None)
        };
        let s = Store::open(&db, StoreOptions::default()).unwrap();
        let start = s.snapshot();
        let (parsed, r) = s
            .load_counted_with(&[src], kind, &Default::default())
            .unwrap();
        assert!(r.committed && !r.commit.bulk);
        assert_eq!((parsed, r.commit.inserted, r.commit.kind), (4, 3, kind));
        assert!(start.is_empty());
        assert_eq!(s.snapshot().generation.name, start.generation.name);
        drop(start);
        drop(s);
        let s = Store::open(&db, StoreOptions::default()).unwrap();
        assert_eq!(s.prefixes()["ex"], "urn:");
        let snap = s.snapshot();
        assert_eq!(snap.commit, r.commit.seq);
        assert_eq!(snap.delta.inserts(), 3);
        let predicate = snap.lookup_iri("urn:p").unwrap().0;
        assert_eq!(
            snap.predicate_count(sparkles_core::index::Perm::Pso, &[predicate]),
            Some(3)
        );
        let stats = snap.predicate_stat(predicate).unwrap();
        assert_eq!(
            (stats.count, stats.distinct_subjects, stats.distinct_objects),
            (3, 2, 2)
        );
    }
}

#[test]
fn late_parse_failure_rolls_back_streamed_transaction() {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"<urn:old> <urn:p> <urn:o> .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let head = store.snapshot().commit;
    let vocab_before = store.snapshot().generation.dvocab.len();
    let mut source = Source::from_bytes(
        compressed(
            Codec::Xz,
            b"<urn:new> <urn:p> <urn:o> .\n<urn:broken> <urn:p> .",
        ),
        RdfFormat::Turtle,
        None,
    );
    source.parse_mode = ParseMode::Streaming;
    assert!(matches!(store.load(&[source]), Err(Error::RdfParse(_))));
    assert_eq!(store.snapshot().len(), 1);
    assert_eq!(store.snapshot().commit, head);
    assert_eq!(store.snapshot().generation.dvocab.len(), vocab_before);
}

#[test]
fn failed_multi_source_load_truncates_persistent_vocabulary_and_remains_writable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let store = Store::open(&path, StoreOptions::default()).unwrap();
    store
        .load(&[Source::from_bytes(
            b"<urn:old> <urn:p> <urn:o> .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let before = store.snapshot().generation.dvocab.len();
    let head = store.snapshot().commit;
    // Force the append buffer to spill, then fail in a subsequent source.
    let mut valid = Source::from_bytes(
        format!("_:b <urn:new> \"{}\" .", "z".repeat(100_000)).into_bytes(),
        RdfFormat::Turtle,
        None,
    );
    valid.parse_mode = ParseMode::Streaming;
    let mut invalid =
        Source::from_bytes(b"<urn:bad> <urn:new> .".to_vec(), RdfFormat::Turtle, None);
    invalid.parse_mode = ParseMode::Streaming;
    assert!(matches!(
        store.load(&[valid, invalid]),
        Err(Error::RdfParse(_))
    ));
    assert_eq!(store.snapshot().generation.dvocab.len(), before);
    assert_eq!(store.snapshot().commit, head);
    assert_eq!(
        store
            .load(&[Source::from_bytes(
                b"<urn:after> <urn:p> <urn:o> .".to_vec(),
                RdfFormat::Turtle,
                None
            )])
            .unwrap(),
        1
    );
    drop(store);
    let reopened = Store::open(&path, StoreOptions::default()).unwrap();
    assert_eq!(reopened.snapshot().len(), 2);
}

#[test]
fn plain_mapped_input_obeys_byte_limit() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("data.ttl");
    std::fs::write(&file, "<urn:s> <urn:p> <urn:o> .").unwrap();
    for mode in [ParseMode::Auto, ParseMode::Streaming, ParseMode::Buffered] {
        let mut src = Source::from_path(&file, None).unwrap();
        src.parse_mode = mode;
        src.max_decompressed = Some(10);
        assert!(
            matches!(load(src), Err(Error::BudgetExceeded(_))),
            "{mode:?}"
        );
    }
}

#[test]
fn streaming_emits_before_the_whole_document_is_decompressed() {
    use sparkles_core::io::{QuadSink, parse_source};
    struct Stop;
    impl QuadSink for Stop {
        fn quad(&mut self, _: oxrdf::Quad) -> Result<()> {
            Err(Error::Cancelled)
        }
        fn finish(self) -> Result<()> {
            panic!("sink must stop at the first quad")
        }
    }
    let triples = "<urn:s> <urn:p> <urn:o> .\n".repeat(50_000);
    let xml_nodes =
        "<rdf:Description rdf:about=\"urn:s\"><ex:p rdf:resource=\"urn:o\"/></rdf:Description>"
            .repeat(20_000);
    let json_nodes = "{\"@id\":\"urn:s\",\"urn:p\":{\"@id\":\"urn:o\"}},".repeat(20_000);
    let formats = [
        (RdfFormat::NTriples, triples.clone()),
        (RdfFormat::NQuads, triples.clone()),
        (RdfFormat::Turtle, triples.clone()),
        (RdfFormat::TriG, format!("<urn:g> {{ {triples} }}")),
        (RdfFormat::N3, triples),
        (
            RdfFormat::RdfXml,
            format!(
                "<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns:ex=\"urn:\">{xml_nodes}</rdf:RDF>"
            ),
        ),
        (
            RdfFormat::JsonLd {
                profile: oxrdfio::JsonLdProfileSet::empty(),
            },
            format!("[{}]", json_nodes.trim_end_matches(',')),
        ),
    ];
    for (format, document) in formats {
        for codec in [Codec::None, Codec::Gzip, Codec::Xz, Codec::Bzip2] {
            let mut source =
                Source::from_bytes(compressed(codec, document.as_bytes()), format, None);
            source.parse_mode = ParseMode::Streaming;
            source.max_decompressed = Some(64 << 10);
            // Whole-file decompression fails its byte budget before the sink can run.
            // A reader parser emits the first quad and honours downstream cancellation.
            assert!(
                matches!(parse_source(&source, 2, || Stop), Err(Error::Cancelled)),
                "{format} {codec}"
            );
        }
    }
}

#[test]
fn jsonld_profile_keeps_general_key_order_and_explicit_streaming_validation() {
    let general = RdfFormat::JsonLd {
        profile: oxrdfio::JsonLdProfileSet::empty(),
    };
    let streaming = sparkles_core::io::format_for_media_type(
        "application/ld+json; charset=utf-8; profile=\"http://www.w3.org/ns/json-ld#streaming\"",
    )
    .unwrap();
    let late = br#"{"@id":"urn:s","p":"value","@context":{"p":"urn:p"}}"#;
    let ordered = br#"{"@context":{"p":"urn:p"},"@id":"urn:s","p":"value"}"#;
    for mode in [ParseMode::Auto, ParseMode::Streaming, ParseMode::Buffered] {
        let mut src = Source::from_bytes(late.to_vec(), general, None);
        src.parse_mode = mode;
        assert_eq!(load(src).unwrap().0.len(), 1);
        let mut src = Source::from_bytes(late.to_vec(), streaming, None);
        src.parse_mode = mode;
        assert!(matches!(load(src), Err(Error::RdfParse(_))));
        let mut src = Source::from_bytes(ordered.to_vec(), streaming, None);
        src.parse_mode = mode;
        assert_eq!(load(src).unwrap().0.len(), 1);
    }
}

#[test]
fn auto_switches_large_compressed_documents_without_reading_their_tail() {
    use sparkles_core::io::{QuadSink, parse_source};
    struct Stop;
    impl QuadSink for Stop {
        fn quad(&mut self, _: oxrdf::Quad) -> Result<()> {
            Err(Error::Cancelled)
        }
        fn finish(self) -> Result<()> {
            panic!("sink must stop at the first quad")
        }
    }
    let triples = "<urn:s> <urn:p> <urn:o> .\n".repeat(500_000);
    let xml_nodes =
        "<rdf:Description rdf:about=\"urn:s\"><ex:p rdf:resource=\"urn:o\"/></rdf:Description>"
            .repeat(150_000);
    let json_nodes = "{\"@id\":\"urn:s\",\"urn:p\":{\"@id\":\"urn:o\"}},".repeat(300_000);
    for (format, document) in [
        (RdfFormat::Turtle, triples.clone()),
        (RdfFormat::TriG, format!("<urn:g> {{ {triples} }}")),
        (RdfFormat::N3, triples),
        (
            RdfFormat::RdfXml,
            format!(
                "<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns:ex=\"urn:\">{xml_nodes}</rdf:RDF>"
            ),
        ),
        (
            RdfFormat::JsonLd {
                profile: oxrdfio::JsonLdProfileSet::empty(),
            },
            format!("[{}]", json_nodes.trim_end_matches(',')),
        ),
    ] {
        assert!(document.len() > 9 << 20);
        let mut source =
            Source::from_bytes(compressed(Codec::Gzip, document.as_bytes()), format, None);
        source.max_decompressed = Some(9 << 20);
        source.auto_buffer_bytes = Some(8 << 20);
        assert!(
            matches!(parse_source(&source, 2, || Stop), Err(Error::Cancelled)),
            "{format}"
        );
    }
}

#[test]
fn configurable_auto_cutoff_replays_prefix_and_honours_cancellation() {
    use sparkles_core::io::{QuadSink, parse_source};
    struct Stop;
    impl QuadSink for Stop {
        fn quad(&mut self, _: oxrdf::Quad) -> Result<()> {
            Err(Error::Cancelled)
        }
        fn finish(self) -> Result<()> {
            panic!("cancelled sink must not finish")
        }
    }
    let triples = "<urn:s> <urn:p> <urn:o> .\n".repeat(20_000);
    for format in [RdfFormat::Turtle, RdfFormat::TriG] {
        for cutoff in [0, 1000, 4096, 128 << 10] {
            let mut source =
                Source::from_bytes(compressed(Codec::Gzip, triples.as_bytes()), format, None);
            source.auto_buffer_bytes = Some(cutoff);
            source.max_decompressed = Some((cutoff + 4096) as u64);
            assert!(
                matches!(parse_source(&source, 2, || Stop), Err(Error::Cancelled)),
                "{format} cutoff={cutoff}"
            );
            // Explicit buffering must still reject the complete over-budget input.
            source.parse_mode = ParseMode::Buffered;
            assert!(matches!(
                parse_source(&source, 2, || Stop),
                Err(Error::BudgetExceeded(_))
            ));
        }
    }
}

#[test]
fn auto_turtle_trig_default_buffers_beyond_eight_mib() {
    use sparkles_core::io::{QuadSink, parse_source};
    struct Stop;
    impl QuadSink for Stop {
        fn quad(&mut self, _: oxrdf::Quad) -> Result<()> {
            Err(Error::Cancelled)
        }
        fn finish(self) -> Result<()> {
            panic!("cancelled sink must not finish")
        }
    }
    let document = "<urn:s> <urn:p> <urn:o> .\n".repeat(500_000);
    for format in [RdfFormat::Turtle, RdfFormat::TriG, RdfFormat::N3] {
        let mut source =
            Source::from_bytes(compressed(Codec::Gzip, document.as_bytes()), format, None);
        source.max_decompressed = Some(9 << 20);
        let result = parse_source(&source, 2, || Stop);
        // Turtle/TriG keep probing towards 128 MiB; N3 switches at 8 MiB.
        if format == RdfFormat::N3 {
            assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        } else {
            assert!(
                matches!(result, Err(Error::BudgetExceeded(_))),
                "{result:?}"
            );
        }
    }
}

#[test]
fn streaming_preserves_upstream_incomplete_token_limit() {
    use sparkles_core::io::parse_source_into;
    for format in [RdfFormat::Turtle, RdfFormat::TriG] {
        let mut source = Source::from_bytes(
            format!("<urn:s> <urn:p> \"{}\" .", "x".repeat(17 << 20)).into_bytes(),
            format,
            None,
        );
        source.parse_mode = ParseMode::Streaming;
        let mut emitted = 0;
        let error = parse_source_into(&source, |_| {
            emitted += 1;
            Ok(())
        })
        .unwrap_err();
        assert!(
            matches!(error, Error::Io(ref e) if e.kind() == std::io::ErrorKind::OutOfMemory),
            "{format}: {error}"
        );
        assert_eq!(emitted, 0);
    }
}

#[test]
fn streaming_cancels_after_several_reads_before_its_byte_budget() {
    use sparkles_core::io::parse_source_into;
    let document = "<urn:s> <urn:p> <urn:o> .\n".repeat(50_000);
    for codec in [Codec::None, Codec::Gzip, Codec::Xz, Codec::Bzip2] {
        let mut source = Source::from_bytes(
            compressed(codec, document.as_bytes()),
            RdfFormat::Turtle,
            None,
        );
        source.parse_mode = ParseMode::Streaming;
        source.max_decompressed = Some(200 << 10);
        let mut emitted = 0;
        let result = parse_source_into(&source, |_| {
            emitted += 1;
            if emitted == 6000 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        });
        assert!(
            matches!(result, Err(Error::Cancelled)),
            "{codec}: {result:?}"
        );
        assert_eq!(emitted, 6000);
    }
}

#[test]
fn large_compressed_line_streams_preserve_cross_chunk_bnodes_and_match_serial() {
    let dir = tempfile::tempdir().unwrap();
    // > 5 MiB decompressed so the default 2 MiB streaming chunk path runs across multiple
    // chunks and workers in parallel.
    let mut nt = String::with_capacity(6 << 20);
    let mut nq = String::with_capacity(6 << 20);
    nt.push_str("# header comment\r\n\r\n");
    nq.push_str("# header comment\r\n\n");
    nt.push_str("_:cross_chunk <urn:pos> \"start\" .\r\n");
    nq.push_str("_:cross_chunk <urn:pos> \"start\" _:cross_graph .\r\n");
    for i in 0..95_000 {
        let eol = if i % 3 == 0 { "\r\n" } else { "\n" };
        if i % 5000 == 0 {
            nt.push_str(&format!("# chunk-area comment {i}{eol}{eol}"));
            nq.push_str(&format!("# chunk-area comment {i}{eol}  {eol}"));
        }
        let b = format!("_:b{}", i % 16);
        nt.push_str(&format!(
            "{b} <urn:p> \"payload-{i:06}-padding-to-cross-chunks\" .{eol}"
        ));
        nq.push_str(&format!(
            "{b} <urn:p> \"payload-{i:06}-padding-to-cross-chunks\" <urn:g{}> .{eol}",
            i % 4
        ));
    }
    nt.push_str("_:cross_chunk <urn:pos> \"end\" .\n");
    nq.push_str("_:cross_chunk <urn:pos> \"end\" _:cross_graph .\n");
    assert!(nt.len() > 5 << 20, "nt.len() = {}", nt.len());
    assert!(nq.len() > 5 << 20, "nq.len() = {}", nq.len());

    let codecs: Vec<Codec> = [Codec::Gzip, Codec::Zstd]
        .into_iter()
        .filter(|c| c.supported())
        .collect();
    assert!(codecs.contains(&Codec::Gzip));

    for (format, ext, body) in [
        (RdfFormat::NTriples, "nt", &nt),
        (RdfFormat::NQuads, "nq", &nq),
    ] {
        // Serial baseline via ParseMode::Streaming.
        let mut serial_src =
            Source::from_bytes(compressed(Codec::Gzip, body.as_bytes()), format, None);
        serial_src.parse_mode = ParseMode::Streaming;
        let serial_store = Store::in_memory(StoreOptions::default());
        let expected_quads = serial_store.load(&[serial_src]).unwrap();
        assert_eq!(expected_quads, 95_002);

        for &codec in &codecs {
            let path = dir.path().join(format!("bulk.{ext}{}", codec.extension()));
            std::fs::write(&path, compressed(codec, body.as_bytes())).unwrap();
            let src = Source::from_path(&path, None).unwrap();
            let store = Store::in_memory(StoreOptions::default());
            let loaded = store.load(&[src]).unwrap();
            assert_eq!(loaded, expected_quads, "{format} {codec}");

            // Cross-chunk blank node `_:cross_chunk` appeared at byte 0 and past 5 MiB;
            // both quads must share the exact same blank node in the loaded store.
            let mut dump = Vec::new();
            store.dump_nquads(&mut dump).unwrap();
            let text = String::from_utf8(dump).unwrap();
            let mut start_bnode = None;
            let mut end_bnode = None;
            let mut start_graph = None;
            let mut end_graph = None;
            for line in text.lines() {
                if line.contains("<urn:pos> \"start\"") {
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    start_bnode = Some(parts[0].to_owned());
                    if format == RdfFormat::NQuads {
                        start_graph = Some(parts[3].to_owned());
                    }
                } else if line.contains("<urn:pos> \"end\"") {
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    end_bnode = Some(parts[0].to_owned());
                    if format == RdfFormat::NQuads {
                        end_graph = Some(parts[3].to_owned());
                    }
                }
            }
            assert!(start_bnode.is_some(), "{format} {codec}");
            assert_eq!(
                start_bnode, end_bnode,
                "cross-chunk blank node split across chunks for {format} {codec}"
            );
            if format == RdfFormat::NQuads {
                assert!(start_graph.is_some(), "{format} {codec}");
                assert_eq!(
                    start_graph, end_graph,
                    "cross-chunk blank-node graph split across chunks for {format} {codec}"
                );
            }
            // All 16 recurring blank nodes + 1 cross_chunk = 17 distinct subject blank nodes.
            let subjects: std::collections::HashSet<&str> = text
                .lines()
                .map(|l| l.split_whitespace().next().unwrap())
                .collect();
            assert_eq!(
                subjects.len(),
                17,
                "blank node labels must stay document-scoped across chunks for {format} {codec}"
            );
        }
    }

    // Two separate compressed sources using the same `_:cross_chunk` label must stay
    // distinct across document boundaries.
    let small_a = compressed(Codec::Gzip, b"_:same <urn:src> \"a\" .\n");
    let small_b = compressed(Codec::Gzip, b"_:same <urn:src> \"b\" .\n");
    let store = Store::in_memory(StoreOptions::default());
    assert_eq!(
        store
            .load(&[
                Source::from_bytes(small_a, RdfFormat::NTriples, None),
                Source::from_bytes(small_b, RdfFormat::NTriples, None),
            ])
            .unwrap(),
        2
    );
    let mut dump = Vec::new();
    store.dump_nquads(&mut dump).unwrap();
    let subjects: std::collections::HashSet<String> = String::from_utf8(dump)
        .unwrap()
        .lines()
        .map(|l| l.split_whitespace().next().unwrap().to_owned())
        .collect();
    assert_eq!(subjects.len(), 2);

    // Malformed line mid-stream in a large compressed file rolls back cleanly.
    let mut broken = nt.clone();
    let mid = broken[broken.len() / 2..]
        .find('\n')
        .map(|i| broken.len() / 2 + i + 1)
        .unwrap();
    broken.insert_str(mid, "<urn:malformed> <urn:missing_obj> .\n");
    let store = Store::in_memory(StoreOptions::default());
    let src = Source::from_bytes(
        compressed(Codec::Gzip, broken.as_bytes()),
        RdfFormat::NTriples,
        None,
    );
    assert!(matches!(store.load(&[src]), Err(Error::RdfParse(_))));
    assert_eq!(store.snapshot().len(), 0);
}

#[test]
fn compressed_trig_and_rdfxml_remain_on_context_preserving_parsers() {
    // TriG with multiline string literals, graph contexts, and changing @prefix/@base.
    let trig = concat!(
        "@base <http://example.org/a/> .\n",
        "@prefix ex: <http://example.org/ns1/> .\n",
        "ex:g1 {\n",
        "  <s1> ex:note \"\"\"line 1\n",
        "line 2 with . and } inside\n",
        "line 3\"\"\" .\n",
        "}\n",
        "@base <http://example.org/b/> .\n",
        "@prefix ex: <http://example.org/ns2/> .\n",
        "ex:g2 {\n",
        "  <s2> ex:note \"second\" .\n",
        "}\n",
    );
    let mut trig_src = Source::from_bytes(
        compressed(Codec::Gzip, trig.as_bytes()),
        RdfFormat::TriG,
        None,
    );
    trig_src.auto_buffer_bytes = Some(16);
    let (trig_lines, _) = load(trig_src).unwrap();
    assert_eq!(trig_lines.len(), 2);
    assert!(
        trig_lines
            .iter()
            .any(|l| l.contains("<http://example.org/a/s1>")
                && l.contains("<http://example.org/ns1/g1>")),
        "{trig_lines:?}"
    );
    assert!(
        trig_lines
            .iter()
            .any(|l| l.contains("<http://example.org/b/s2>")
                && l.contains("<http://example.org/ns2/g2>")),
        "{trig_lines:?}"
    );

    // RDF/XML with inherited xml:base, xml:lang, namespace, and rdf:nodeID.
    let rdfxml = r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
        xmlns:ex="http://example.org/xml/"
        xml:base="http://example.org/base/"
        xml:lang="en">
        <rdf:Description rdf:nodeID="shared">
            <ex:label>hello</ex:label>
        </rdf:Description>
        <rdf:Description rdf:about="item">
            <ex:ref rdf:nodeID="shared"/>
        </rdf:Description>
    </rdf:RDF>"#;
    let mut xml_src = Source::from_bytes(
        compressed(Codec::Gzip, rdfxml.as_bytes()),
        RdfFormat::RdfXml,
        None,
    );
    xml_src.auto_buffer_bytes = Some(16);
    let (xml_lines, _) = load(xml_src).unwrap();
    assert_eq!(xml_lines.len(), 2);
    assert!(
        xml_lines.iter().any(|l| l.contains("\"hello\"@en")),
        "{xml_lines:?}"
    );
    assert!(
        xml_lines
            .iter()
            .any(|l| l.contains("<http://example.org/base/item>")),
        "{xml_lines:?}"
    );
}
