//! Differential and edge-case tests for zero-`Term`-allocation direct vocab-key and
//! inline-ID wire formatting on cache misses across TSV, CSV, JSON, and XML.

use super::encode::{Csv, Json, Tsv, WireFormat, Xml, text_key_as_term_ref, with_inline_term_ref};
use super::source::{CellView, RowView};
use super::writers::write_select_with_limits;
use super::{
    CursorWriteOptions, CursorWriter, DECODE_ROWS, Decoded, Format, PAR_DECODE_MIN, RowCount,
    SolutionsFormat, Source, WireDecoded, WriteStep, write_cursor_solutions, write_solutions,
    write_solutions_rows,
};
use crate::error::{BudgetKind, Error};
use crate::id::{self, Id, KEY_SEP, Tag};
use crate::io::{RdfFormat, Source as IoSource};
use crate::sparql::{
    CursorOptions, ExecutionMode, QueryCursor, QueryExecution, QueryOptions, query, query_execution,
};
use crate::store::{Store, StoreOptions};
use oxrdf::vocab::xsd;
use oxrdf::{BaseDirection, BlankNode, Literal, NamedNode, NamedOrBlankNode, Term, Triple};
use sparesults::{QueryResultsFormat, QueryResultsSerializer};
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const FORMATS: [SolutionsFormat; 4] = [
    SolutionsFormat::Json,
    SolutionsFormat::Xml,
    SolutionsFormat::Tsv,
    SolutionsFormat::Csv,
];

fn sparesults_oracle(r: &crate::sparql::QueryResult, fmt: SolutionsFormat) -> Vec<u8> {
    let vars: Vec<oxrdf::Variable> = r
        .variables()
        .iter()
        .map(oxrdf::Variable::new_unchecked)
        .collect();
    let qfmt = match fmt {
        SolutionsFormat::Json => QueryResultsFormat::Json,
        SolutionsFormat::Xml => QueryResultsFormat::Xml,
        SolutionsFormat::Tsv => QueryResultsFormat::Tsv,
        SolutionsFormat::Csv => QueryResultsFormat::Csv,
        SolutionsFormat::Sparkles => unreachable!(),
    };
    let mut out = Vec::new();
    let mut writer = QueryResultsSerializer::from_format(qfmt)
        .serialize_solutions_to_writer(&mut out, vars.clone())
        .unwrap();
    for row in r.test_application_rows() {
        writer
            .serialize(
                vars.iter()
                    .zip(row.iter())
                    .filter_map(|(v, t)| t.as_ref().map(|t| (v.as_ref(), t.as_ref()))),
            )
            .unwrap();
    }
    writer.finish().unwrap();
    out
}

fn select_cursor(store: &Store, q: &str, opts: &QueryOptions, batch_rows: usize) -> QueryCursor {
    match query_execution(
        store.snapshot(),
        q,
        opts,
        &CursorOptions {
            batch_rows,
            ..Default::default()
        },
        ExecutionMode::Streaming,
    )
    .unwrap()
    {
        QueryExecution::Select(cursor) => *cursor,
        _ => panic!("expected SELECT cursor"),
    }
}

#[test]
fn direct_text_key_and_inline_match_term_decoder_byte_for_byte() {
    // 1. Vocabulary keys covering IRIs, plain/typed/language/directional literals,
    //    special escape characters, whitespace boundaries, and edge-case key forms.
    let mut raw_keys: Vec<Vec<u8>> = Vec::new();
    let terms = vec![
        Term::NamedNode(NamedNode::new_unchecked("http://example.org/plain")),
        Term::NamedNode(NamedNode::new_unchecked(
            "http://example.org/unicode/café?a=1&b=2#frag",
        )),
        Term::Literal(Literal::new_simple_literal("")),
        Term::Literal(Literal::new_simple_literal(
            "quote\"slash\\tab\tnewline\ncr\rctrl\x00\x07\x08\x0c\x1f",
        )),
        Term::Literal(Literal::new_simple_literal(
            "  \t\n<a&b>'\"lead-and-trail\r\n ",
        )),
        Term::Literal(Literal::new_simple_literal("   \t\r\n")),
        Term::Literal(Literal::new_simple_literal("a,b\"c\r\nd")),
        Term::Literal(Literal::new_simple_literal("日本語🎉مرحبا")),
        Term::Literal(Literal::new_language_tagged_literal_unchecked(
            "hello", "en",
        )),
        Term::Literal(Literal::new_language_tagged_literal_unchecked(
            "bonjour", "fr-CA",
        )),
        Term::Literal(Literal::new_directional_language_tagged_literal_unchecked(
            "hello",
            "en",
            BaseDirection::Ltr,
        )),
        Term::Literal(Literal::new_directional_language_tagged_literal_unchecked(
            "مرحبا",
            "ar",
            BaseDirection::Rtl,
        )),
        Term::Literal(Literal::new_language_tagged_literal_unchecked(
            "non-dir",
            "en--other",
        )),
        Term::Literal(Literal::new_typed_literal("true", xsd::BOOLEAN)),
        Term::Literal(Literal::new_typed_literal("false", xsd::BOOLEAN)),
        Term::Literal(Literal::new_typed_literal("1", xsd::BOOLEAN)),
        Term::Literal(Literal::new_typed_literal("42", xsd::INTEGER)),
        Term::Literal(Literal::new_typed_literal("+01", xsd::INTEGER)),
        Term::Literal(Literal::new_typed_literal("not-int", xsd::INTEGER)),
        Term::Literal(Literal::new_typed_literal("1.5", xsd::DECIMAL)),
        Term::Literal(Literal::new_typed_literal(".5", xsd::DECIMAL)),
        Term::Literal(Literal::new_typed_literal("1.", xsd::DECIMAL)),
        Term::Literal(Literal::new_typed_literal("1.5e2", xsd::DOUBLE)),
        Term::Literal(Literal::new_typed_literal("1E-3", xsd::DOUBLE)),
        Term::Literal(Literal::new_typed_literal("NaN", xsd::DOUBLE)),
        Term::Literal(Literal::new_typed_literal("INF", xsd::DOUBLE)),
        Term::Literal(Literal::new_typed_literal(
            "2026-05-01T12:30:00Z",
            xsd::DATE_TIME,
        )),
        Term::Literal(Literal::new_typed_literal("2026-05-01", xsd::DATE)),
        Term::Literal(Literal::new_typed_literal(
            "custom<>&\"'\t\n",
            NamedNode::new_unchecked("http://example.org/dt?x=1&y=2"),
        )),
    ];
    for t in &terms {
        raw_keys.push(id::term_key(t));
    }
    // Explicit xsd:string datatype suffix in a raw key (must still omit datatype in JSON/XML/TSV).
    let mut explicit_xsd_string = Vec::new();
    explicit_xsd_string.push(b'"');
    explicit_xsd_string.extend_from_slice(b"explicit-str");
    explicit_xsd_string.push(KEY_SEP);
    explicit_xsd_string.push(b'^');
    explicit_xsd_string.extend_from_slice(xsd::STRING.as_str().as_bytes());
    raw_keys.push(explicit_xsd_string);
    // Missing KEY_SEP raw literal key.
    raw_keys.push(b"\"no-sep".to_vec());

    for key in &raw_keys {
        let direct = text_key_as_term_ref(key).expect("eligible TextKey must parse");
        let owned = id::key_to_term(key);
        for fmt in FORMATS {
            let wf = WireFormat::from_solutions(fmt).unwrap();
            let mut direct_bytes = Vec::new();
            let mut owned_bytes = Vec::new();
            wf.write_term(&mut direct_bytes, direct).unwrap();
            wf.write_term(&mut owned_bytes, owned.as_ref()).unwrap();
            assert_eq!(
                direct_bytes, owned_bytes,
                "{fmt:?}: mismatch for raw key {key:?}"
            );
        }
    }

    // Non-TextKey inputs must return None so callers fall back cleanly to owned Term decode.
    let bnode_key = id::term_key(&Term::BlankNode(BlankNode::new_unchecked("b42")));
    assert!(text_key_as_term_ref(&bnode_key).is_none());
    let triple_key = id::term_key(&Term::Triple(Box::new(Triple::new(
        NamedOrBlankNode::NamedNode(NamedNode::new_unchecked("http://example.org/s")),
        NamedNode::new_unchecked("http://example.org/p"),
        Term::Literal(Literal::new_simple_literal("o")),
    ))));
    assert!(text_key_as_term_ref(&triple_key).is_none());
    assert!(text_key_as_term_ref(b"<http://example.org/\x80invalid").is_none());
    assert!(text_key_as_term_ref(b"\"bad\x80utf8\xff").is_none());

    // 2. Inline literal & blank-node IDs must match inline_to_literal / bnode_label byte-for-byte.
    let mut inline_ids: Vec<Id> = vec![
        Id::from_bool(true),
        Id::from_bool(false),
        Id::from_i64(0).unwrap(),
        Id::from_i64(1).unwrap(),
        Id::from_i64(-1).unwrap(),
        Id::from_i64(42).unwrap(),
        Id::from_i64(-(1 << 59)).unwrap(),
        Id::from_i64((1 << 59) - 1).unwrap(),
        Id::new(Tag::BNode, 0),
        Id::new(Tag::BNode, 0x1a2b3c),
        Id::new(Tag::BNode, Id::LOCAL_BNODE_BIT),
        Id::new(Tag::BNode, Id::LOCAL_BNODE_BIT | 0xdead_beef),
    ];
    for f in [
        0.0,
        -0.0,
        1.5,
        -1.25e100,
        2.0_f64.powi(400),
        -2.0_f64.powi(400),
        f64::MIN_POSITIVE,
        5e-324,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
    ] {
        if let Some(id) = Id::from_f64(f) {
            inline_ids.push(id);
        }
    }
    for lex in [
        "0",
        "1.5",
        "-199999.02",
        "12345678.123456789",
        "0.000000000000001",
    ] {
        inline_ids.push(id::inline_literal(lex, xsd::DECIMAL.as_str()).unwrap());
    }
    for lex in [
        "2020-03-04T10:00:00Z",
        "2006-08-23T09:00:00+01:00",
        "1999-12-31T23:59:59.5",
        "1999-12-31T23:59:59.05",
        "1999-12-31T23:59:59.123",
        "-0044-03-15T12:00:00-05:30",
    ] {
        inline_ids.push(id::inline_literal(lex, xsd::DATE_TIME.as_str()).unwrap());
    }
    for lex in ["2001-01-01", "2006-08-23Z", "2006-08-23+00:00"] {
        if let Some(id) = id::inline_literal(lex, xsd::DATE.as_str()) {
            inline_ids.push(id);
        }
    }

    for id in inline_ids {
        let owned = match id.tag() {
            Tag::BNode => Term::BlankNode(BlankNode::new_unchecked(id::bnode_label(id.payload()))),
            _ => Term::Literal(id::inline_to_literal(id).unwrap()),
        };
        for fmt in FORMATS {
            let wf = WireFormat::from_solutions(fmt).unwrap();
            let mut direct_bytes = Vec::new();
            let mut owned_bytes = Vec::new();
            with_inline_term_ref(id, |t| wf.write_term(&mut direct_bytes, t))
                .expect("inline id must format directly")
                .unwrap();
            wf.write_term(&mut owned_bytes, owned.as_ref()).unwrap();
            assert_eq!(
                direct_bytes, owned_bytes,
                "{fmt:?}: inline mismatch for id {id:?}"
            );
        }
    }

    // Verify P1 regression: long inline doubles whose decimal spelling exceeds 96 bytes
    // (`2^400` = 121 bytes, `5e-324` = ~326 bytes) format identically to `inline_to_literal`
    // and report exact `row_fits` boundaries across TSV, CSV, JSON, and XML.
    let long_doubles: Vec<Id> = [
        2.0_f64.powi(400),
        -2.0_f64.powi(400),
        f64::MIN_POSITIVE,
        5e-324,
    ]
    .into_iter()
    .filter_map(Id::from_f64)
    .collect();
    assert!(
        long_doubles
            .iter()
            .any(|&id| id::inline_to_literal(id).unwrap().value().len() > 96),
        "expected at least one inline double with >96-byte decimal spelling"
    );
    let vars = vec!["d".to_string()];
    for id in long_doubles {
        let cell = [(0usize, CellView::Inline(id))];
        let row = RowView::Cells(&cell);
        let owned = Term::Literal(id::inline_to_literal(id).unwrap());
        for fmt in FORMATS {
            let wf = WireFormat::from_solutions(fmt).unwrap();
            let mut direct_bytes = Vec::new();
            let mut owned_bytes = Vec::new();
            with_inline_term_ref(id, |t| wf.write_term(&mut direct_bytes, t))
                .expect("long inline double must format directly")
                .unwrap();
            wf.write_term(&mut owned_bytes, owned.as_ref()).unwrap();
            assert_eq!(direct_bytes, owned_bytes, "{fmt:?}: long double mismatch");
            assert!(!direct_bytes.is_empty());

            let exact_row_len = match fmt {
                SolutionsFormat::Tsv => direct_bytes.len() + 1,
                SolutionsFormat::Csv => direct_bytes.len() + 2,
                SolutionsFormat::Json => 1 + "\"d\":".len() + direct_bytes.len() + 1,
                SolutionsFormat::Xml => {
                    "<result><binding name=\"d\">".len()
                        + direct_bytes.len()
                        + "</binding></result>".len()
                }
                SolutionsFormat::Sparkles => unreachable!(),
            } as u64;
            match fmt {
                SolutionsFormat::Tsv => {
                    let enc = Tsv::new(None);
                    assert!(enc.row_fits(&row, 1, exact_row_len));
                    assert!(!enc.row_fits(&row, 1, exact_row_len - 1));
                }
                SolutionsFormat::Csv => {
                    let enc = Csv::new(None);
                    assert!(enc.row_fits(&row, 1, exact_row_len));
                    assert!(!enc.row_fits(&row, 1, exact_row_len - 1));
                }
                SolutionsFormat::Json => {
                    let enc = Json::new(None, &vars).unwrap();
                    assert!(enc.row_fits(&row, exact_row_len));
                    assert!(!enc.row_fits(&row, exact_row_len - 1));
                }
                SolutionsFormat::Xml => {
                    let enc = Xml::new(None, &vars).unwrap();
                    assert!(enc.row_fits(&row, exact_row_len));
                    assert!(!enc.row_fits(&row, exact_row_len - 1));
                }
                SolutionsFormat::Sparkles => unreachable!(),
            }
        }
    }
}

/// High-cardinality dataset (> FormatCache default 4,096 entry cap) testing pure
/// cache-miss direct key-to-formatter paths on small eager (`ScratchRow`), streaming
/// cursor (`CursorRows` with and without `DecodedBatch`), and resumable `CursorWriter`.
#[test]
fn high_cardinality_cache_misses_match_sparesults_across_all_paths() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), StoreOptions::default()).unwrap();

    // 4,600 distinct rows (> 4,096 FormatCache cap) mixing IRIs, plain/typed/lang/dir
    // literals, special escapes, inline literals, blank nodes, and nested triple terms.
    let mut ttl = String::from(
        "@prefix ex: <http://example.org/> .\n@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    for i in 0..4_600usize {
        match i % 9 {
            0 => ttl.push_str(&format!(
                "ex:s{i} ex:ord {i} ; ex:v <http://example.org/iri/{i}?a=1&b=2> .\n"
            )),
            1 => ttl.push_str(&format!(
                "ex:s{i} ex:ord {i} ; ex:v \"  <val&{i}>\\\"\\\\\\t\\n \" .\n"
            )),
            2 => ttl.push_str(&format!(
                "ex:s{i} ex:ord {i} ; ex:v \"comma,{i}\\\"quote\\r\\n\" .\n"
            )),
            3 => ttl.push_str(&format!(
                "ex:s{i} ex:ord {i} ; ex:v \"dir-ltr-{i}\"@en--ltr .\n"
            )),
            4 => ttl.push_str(&format!(
                "ex:s{i} ex:ord {i} ; ex:v \"مرحبا-{i}\"@ar--rtl .\n"
            )),
            5 => ttl.push_str(&format!(
                "ex:s{i} ex:ord {i} ; ex:v \"custom-{i}\"^^ex:CustomType .\n"
            )),
            6 => ttl.push_str(&format!("ex:s{i} ex:ord {i} ; ex:v {i} .\n")),
            7 => ttl.push_str(&format!("ex:s{i} ex:ord {i} ; ex:v _:b{i} .\n")),
            _ => ttl.push_str(&format!(
                "ex:s{i} ex:ord {i} ; ex:v <<( ex:s{i} ex:p \"nested-{i}\"@en--ltr )>> .\n"
            )),
        }
    }
    store
        .load(&[IoSource::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();

    let q = "PREFIX ex: <http://example.org/> \
             SELECT ?s ?o ?v ?mint WHERE { \
                 ?s ex:ord ?o ; ex:v ?v . \
                 BIND(IF(?o = 0, BNODE(), IF(?o = 1, CONCAT(\"local-\", STR(?o)), ?o)) AS ?mint) \
             } ORDER BY ?o";
    let opts = QueryOptions {
        no_cache: true,
        ..Default::default()
    };
    let r = query(store.snapshot(), q, &opts).unwrap();
    assert_eq!(r.len(), 4_600);

    for fmt in FORMATS {
        let oracle = sparesults_oracle(&r, fmt);

        // 1. Default eager path (FormatCache fills at 4,096 and spills to direct misses).
        let mut eager_default = Vec::new();
        let sent = RowCount::new();
        write_solutions_rows(&r, fmt, &mut eager_default, None, &sent).unwrap();
        assert_eq!(sent.get(), 4_600);
        assert_eq!(
            eager_default, oracle,
            "{fmt:?}: eager default mismatch against sparesults"
        );

        // 2. Disabled cache eager path (100% cache misses on ScratchRow direct path).
        let mut eager_uncached = Vec::new();
        let (stats, _) =
            write_select_with_limits(Source::Result(&r), fmt, None, &[], &mut eager_uncached)
                .unwrap();
        assert_eq!(stats.entries, 0);
        assert_eq!(
            eager_uncached, oracle,
            "{fmt:?}: eager uncached direct mismatch against sparesults"
        );

        // 3. Streaming cursor with tiny batch (exercises DecodedBatch::None direct RawKey/Inline).
        let mut cur_small = select_cursor(&store, q, &opts, 8);
        let mut streamed_small = Vec::new();
        write_cursor_solutions(&mut cur_small, fmt, &mut streamed_small, None).unwrap();
        assert_eq!(
            streamed_small, oracle,
            "{fmt:?}: streaming small-batch mismatch against sparesults"
        );

        // 4. Resumable CursorWriter with tight max_bytes and short-write sink
        //    (exercises select_row_fits on RawKey/Inline and checks rows_written).
        struct ShortBuf {
            out: Vec<u8>,
            step: usize,
        }
        impl Write for ShortBuf {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                let n = buf.len().min(self.step);
                self.out.extend_from_slice(&buf[..n]);
                Ok(n)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut cw = CursorWriter::select(
            select_cursor(&store, q, &opts, 32),
            CursorWriteOptions {
                format: Format::Solutions(fmt),
                send: None,
                prefixes: Vec::new(),
                metadata: None,
                ledger: None,
            },
        );
        let mut resumed = Some(ShortBuf {
            out: Vec::new(),
            step: 19,
        });
        match cw.write_until(&mut resumed, 2048).unwrap() {
            WriteStep::Paused => {
                assert!(cw.rows_written() > 0 && cw.rows_written() < 4_600);
                cw.finish(&mut resumed).unwrap();
            }
            WriteStep::Done(_) => {}
        }
        assert_eq!(cw.rows_written(), 4_600);
        assert_eq!(
            resumed.unwrap().out,
            oracle,
            "{fmt:?}: resumable CursorWriter mismatch against sparesults"
        );
    }

    // Verify mid-run cancellation during small eager ScratchRows serialization.
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_opts = QueryOptions {
        no_cache: true,
        cancel: Some(cancel.clone()),
        ..Default::default()
    };
    let r_cancel = query(store.snapshot(), q, &cancel_opts).unwrap();
    struct CancelAfterFirstWrite {
        writes: usize,
        cancel: Arc<AtomicBool>,
    }
    impl Write for CancelAfterFirstWrite {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.writes += 1;
            if self.writes == 1 {
                self.cancel.store(true, Ordering::SeqCst);
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let err = write_solutions(
        &r_cancel,
        SolutionsFormat::Tsv,
        CancelAfterFirstWrite {
            writes: 0,
            cancel: cancel.clone(),
        },
        None,
    )
    .expect_err("mid-run cancellation in ScratchRows must fail");
    assert!(
        matches!(err, Error::Cancelled),
        "expected Error::Cancelled on mid-run ScratchRows cancel, got {err:?}"
    );
}

/// High-cardinality large chunked eager export (`> DECODE_ROWS` rows and `> PAR_DECODE_MIN`
/// distinct base-vocabulary IDs) exercising parallel rayon `WireDecoded::decode_part`
/// with mixed IRIs, escaped/typed/directional literals, inline literals, blank nodes,
/// nested triple terms, and short-write sinks.
#[test]
fn large_chunked_parallel_wire_arena_matches_sparesults_and_short_writes() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), StoreOptions::default()).unwrap();

    // 11,000 entities where 5/6 (~9,167 > PAR_DECODE_MIN = 8,192) are distinct base-vocab
    // IRIs/literals/triple-terms, cross-joined with 7 tags = 77,000 rows (> DECODE_ROWS = 65,536)
    // so WireDecoded genuinely runs parallel rayon workers and parallel fallback merge!
    let mut ttl = String::from(
        "@prefix ex: <http://example.org/> .\n@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    for i in 0..11_000usize {
        match i % 6 {
            0 => ttl.push_str(&format!(
                "ex:a{i} ex:k {i} ; ex:v <http://example.org/u/{i}> .\n"
            )),
            1 => ttl.push_str(&format!(
                "ex:a{i} ex:k {i} ; ex:v \"  <x&{i}>\\\"\\t\\n \" .\n"
            )),
            2 => ttl.push_str(&format!("ex:a{i} ex:k {i} ; ex:v \"hi-{i}\"@en--ltr .\n")),
            3 => ttl.push_str(&format!("ex:a{i} ex:k {i} ; ex:v \"سلام-{i}\"@ar--rtl .\n")),
            4 => ttl.push_str(&format!("ex:a{i} ex:k {i} ; ex:v _:bn{i} .\n")),
            _ => ttl.push_str(&format!(
                "ex:a{i} ex:k {i} ; ex:v <<( ex:a{i} ex:p \"t-{i}\" )>> .\n"
            )),
        }
    }
    for j in 0..7usize {
        ttl.push_str(&format!("ex:b{j} ex:tag {j} .\n"));
    }
    store
        .load_base(&[IoSource::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();

    let q = "PREFIX ex: <http://example.org/> \
             SELECT ?k ?v ?t WHERE { ?a ex:k ?k ; ex:v ?v . ?b ex:tag ?t }";
    let opts = QueryOptions {
        no_cache: true,
        ..Default::default()
    };
    let r = query(store.snapshot(), q, &opts).unwrap();
    assert!(r.len() > DECODE_ROWS);
    assert_eq!(r.len(), 11_000 * 7);
    // Confirm chunk 0 genuinely exceeds PAR_DECODE_MIN distinct Tag::Vocab IDs.
    let mut distinct_vocab: Vec<u64> = r
        .inner
        .table
        .cols
        .iter()
        .flat_map(|col| col[..DECODE_ROWS].iter())
        .filter(|id| id.tag() == Tag::Vocab)
        .map(|id| id.payload())
        .collect();
    distinct_vocab.sort_unstable();
    distinct_vocab.dedup();
    assert!(
        distinct_vocab.len() >= 9_000 && distinct_vocab.len() > PAR_DECODE_MIN,
        "expected >= 9,000 distinct vocab IDs in chunk 0, got {}",
        distinct_vocab.len()
    );

    // Short-write sink accepting at most 17 bytes per write() call.
    struct ShortSink {
        out: Vec<u8>,
        max_step: usize,
    }
    impl Write for ShortSink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let n = buf.len().min(self.max_step);
            self.out.extend_from_slice(&buf[..n]);
            Ok(n)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    for fmt in FORMATS {
        let oracle = sparesults_oracle(&r, fmt);

        let mut direct_cached = Vec::new();
        let sent = RowCount::new();
        write_solutions_rows(&r, fmt, &mut direct_cached, None, &sent).unwrap();
        assert_eq!(sent.get(), r.len() as u64);
        assert_eq!(
            direct_cached, oracle,
            "{fmt:?}: large parallel WireDecoded mismatch against sparesults"
        );

        let mut direct_uncached = Vec::new();
        write_select_with_limits(Source::Result(&r), fmt, None, &[], &mut direct_uncached).unwrap();
        assert_eq!(
            direct_uncached, oracle,
            "{fmt:?}: large parallel WireDecoded uncached mismatch against sparesults"
        );

        // Verify short writes + completed-row accounting on TSV and JSON.
        if matches!(fmt, SolutionsFormat::Tsv | SolutionsFormat::Json) {
            let mut short = ShortSink {
                out: Vec::new(),
                max_step: 17,
            };
            let short_sent = RowCount::new();
            write_solutions_rows(&r, fmt, &mut short, None, &short_sent).unwrap();
            assert_eq!(short_sent.get(), r.len() as u64);
            assert_eq!(
                short.out, oracle,
                "{fmt:?}: short-write WireDecoded mismatch"
            );
        }
    }
}

/// Invalid vocab IDs, cancellation, and tight memory budgets in `WireDecoded` must
/// return the exact expected errors and leak zero memory credit.
#[test]
fn wire_decoded_invalid_key_cancellation_and_tight_memory() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
    let mut ttl = String::from("@prefix ex: <http://example.org/> .\n");
    for i in 0..64usize {
        ttl.push_str(&format!(
            "ex:s{i} ex:v \"payload-{i}-{}\" .\n",
            "x".repeat(256)
        ));
    }
    store
        .load_base(&[IoSource::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();

    let cancel = Arc::new(AtomicBool::new(false));
    let opts = QueryOptions {
        no_cache: true,
        cancel: Some(cancel.clone()),
        max_memory_bytes: Some(4 << 20),
        ..Default::default()
    };
    let r = query(
        store.snapshot(),
        "PREFIX ex: <http://example.org/> SELECT ?v WHERE { ?s ex:v ?v }",
        &opts,
    )
    .unwrap();
    assert_eq!(r.len(), 64);

    let baseline = r.inner.ctx.live_bytes();

    // 1. Missing vocabulary ID returns Error::Corrupt and leaks zero credit.
    let valid_id = r.inner.table.get(0, 0);
    assert_eq!(valid_id.tag(), Tag::Vocab);
    let container = r
        .inner
        .ctx
        .charge(super::chunk_bytes::<super::WireEntry>(&r.inner.ctx, 2).unwrap())
        .unwrap()
        .into_output(&r.inner.ctx);
    let err = WireDecoded::decode_part(
        &r,
        &[valid_id.payload(), (1 << 56) - 1],
        WireFormat::Json,
        &container,
        false,
    )
    .err()
    .expect("missing vocab id must fail");
    assert!(
        matches!(err, Error::Corrupt(_)),
        "expected Error::Corrupt for missing vocab id, got {err:?}"
    );
    drop(container);
    assert_eq!(r.inner.ctx.live_bytes(), baseline);

    // 2. Tight memory budget during WireDecoded::try_new fails cleanly with BudgetExceeded(Memory)
    //    and leaks zero credit.
    let cells = Decoded::try_cells(&r, 0..r.len(), false).unwrap();
    let remaining = r.inner.ctx.memory_remaining();
    // Leave only 1 KiB — not enough for WireDecoded's wire arenas!
    let blocker = r.inner.ctx.charge(remaining.saturating_sub(1024)).unwrap();
    let budget_err = WireDecoded::try_new(&r, cells, WireFormat::Json)
        .err()
        .expect("tight memory budget must fail WireDecoded::try_new");
    assert!(
        matches!(
            budget_err,
            Error::BudgetExceeded(crate::error::Budget {
                kind: BudgetKind::Memory,
                ..
            })
        ),
        "expected BudgetExceeded(Memory), got {budget_err:?}"
    );
    drop(blocker);
    assert_eq!(r.inner.ctx.live_bytes(), baseline);

    // 3. Cancellation returns Error::Cancelled and leaks zero credit.
    let cells = Decoded::try_cells(&r, 0..r.len(), false).unwrap();
    cancel.store(true, Ordering::SeqCst);
    let cancel_err = WireDecoded::try_new(&r, cells, WireFormat::Tsv)
        .err()
        .expect("cancelled query must fail WireDecoded::try_new");
    assert!(
        matches!(cancel_err, Error::Cancelled),
        "expected Error::Cancelled, got {cancel_err:?}"
    );
    assert_eq!(r.inner.ctx.live_bytes(), baseline);

    // Also verify write_solutions fails with Error::Cancelled when cancelled.
    let write_err = write_solutions(&r, SolutionsFormat::Json, Vec::new(), None)
        .expect_err("cancelled write_solutions must fail");
    assert!(
        matches!(write_err, Error::Cancelled),
        "expected Error::Cancelled from write_solutions, got {write_err:?}"
    );
    assert_eq!(r.inner.ctx.live_bytes(), baseline);
}

/// Large cursor batches (>= `CURSOR_PAR_WIRE_MIN` distinct vocab IDs) exercise the
/// parallel sorted-ID `WireBatchCache` path across both `write_cursor_solutions` and
/// resumable `CursorWriter` (pausing mid-batch + `finish`), matching `sparesults` byte
/// for byte across TSV, CSV, JSON, and XML. Also verifies clean fallback under a tight
/// memory budget and clean cancellation propagation.
#[test]
fn cursor_parallel_wire_batch_cache_parity_and_fallbacks() {
    let mut ttl = String::from(
        "@prefix ex: <http://example.org/> .\n@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    // 1,600 distinct subjects and 1,200 distinct vocab objects (> CURSOR_PAR_WIRE_MIN = 1024),
    // plus inline integers, blank nodes, and optional missing bindings.
    for i in 0..1_600usize {
        ttl.push_str(&format!("ex:s{i} ex:k ex:k{} .\n", i % 1_200));
        if i % 10 == 0 {
            ttl.push_str(&format!("ex:s{i} ex:v _:b{i} .\n"));
        } else if i % 3 != 0 {
            ttl.push_str(&format!("ex:s{i} ex:v {i} .\n"));
        }
    }
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[IoSource::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    store.compact().unwrap();

    let q = "PREFIX ex: <http://example.org/> \
             SELECT ?s ?k ?v WHERE { ?s ex:k ?k . OPTIONAL { ?s ex:v ?v } }";
    let opts = QueryOptions {
        no_cache: true,
        max_memory_bytes: Some(32 << 20),
        ..Default::default()
    };
    let cursor_opts = CursorOptions {
        batch_rows: 4_096,
        ..Default::default()
    };

    let eager = query(store.snapshot(), q, &opts).unwrap();
    assert_eq!(eager.len(), 1_600);

    for fmt in FORMATS {
        let oracle = sparesults_oracle(&eager, fmt);

        let mut cursor =
            crate::sparql::select_cursor(store.snapshot(), q, &opts, &cursor_opts).unwrap();
        let mut cursor_out = Vec::new();
        write_cursor_solutions(&mut cursor, fmt, &mut cursor_out, None).unwrap();
        assert_eq!(
            cursor_out, oracle,
            "write_cursor_solutions mismatch for {fmt:?}"
        );

        let cursor2 =
            crate::sparql::select_cursor(store.snapshot(), q, &opts, &cursor_opts).unwrap();
        let mut writer = CursorWriter::select(
            cursor2,
            CursorWriteOptions {
                format: Format::Solutions(fmt),
                send: None,
                prefixes: Vec::new(),
                metadata: None,
                ledger: None,
            },
        );
        let mut cw_out = Some(Vec::new());
        // Pause mid-batch (after 4 KiB) and resume via `finish` to exercise
        // `PendingSelectBatch.wire` retention across yield points.
        if let WriteStep::Paused = writer.write_until(&mut cw_out, 4_096).unwrap() {
            writer.finish(&mut cw_out).unwrap();
        }
        assert_eq!(
            cw_out.unwrap(),
            oracle,
            "CursorWriter paused+finish mismatch for {fmt:?}"
        );
    }

    // Tight memory budget: WireBatchCache optional admission declines cleanly without
    // poisoning `ctx.memory_failure` and falls back to per-row direct formatting.
    let tight_opts = QueryOptions {
        no_cache: true,
        max_memory_bytes: Some(256 << 10),
        ..Default::default()
    };
    let tight_q = "PREFIX ex: <http://example.org/> SELECT ?s ?k WHERE { ?s ex:k ?k }";
    let eager_tight = query(store.snapshot(), tight_q, &opts).unwrap();
    let oracle_tsv = sparesults_oracle(&eager_tight, SolutionsFormat::Tsv);
    let mut tight_cursor =
        crate::sparql::select_cursor(store.snapshot(), tight_q, &tight_opts, &cursor_opts).unwrap();
    let mut tight_out = Vec::new();
    let stats = write_cursor_solutions(
        &mut tight_cursor,
        SolutionsFormat::Tsv,
        &mut tight_out,
        None,
    )
    .unwrap();
    assert_eq!(tight_out, oracle_tsv);
    assert!(
        stats.mem_peak_bytes <= 256 << 10,
        "cursor peak {} exceeded 256 KiB budget",
        stats.mem_peak_bytes
    );

    // Pre-cancelled query returns Error::Cancelled cleanly.
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_opts = QueryOptions {
        no_cache: true,
        cancel: Some(cancel.clone()),
        max_memory_bytes: Some(32 << 20),
        ..Default::default()
    };
    let mut cancel_cursor =
        crate::sparql::select_cursor(store.snapshot(), tight_q, &cancel_opts, &cursor_opts)
            .unwrap();
    cancel.store(true, Ordering::SeqCst);
    let err = write_cursor_solutions(&mut cancel_cursor, SolutionsFormat::Json, Vec::new(), None)
        .expect_err("cancelled cursor serialization must fail");
    assert!(
        matches!(err, Error::Cancelled),
        "expected Error::Cancelled, got {err:?}"
    );
}

/// An eager answer of fewer rows than a chunk but at least `WIRE_CHUNK_MIN_ROWS` is decoded
/// a chunk at a time, and its rows reuse one row's cell slots. Every format matches
/// `sparesults` byte for byte, the terms of the delta vocabulary that a row owns release
/// their reservation row by row, and the query's memory returns to where it was.
#[test]
fn eager_mid_size_answers_decode_one_chunk_with_reused_rows() {
    let mut ttl = String::from("@prefix ex: <http://example.org/> .\n");
    for i in 0..5_000usize {
        ttl.push_str(&format!("ex:s{i} ex:k \"value {}\" .\n", i % 1_700));
        if i % 11 == 0 {
            ttl.push_str(&format!("ex:s{i} ex:v _:b{i} .\n"));
        } else if i % 2 == 0 {
            ttl.push_str(&format!("ex:s{i} ex:v {i} .\n"));
        }
    }
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[IoSource::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    store.compact().unwrap();
    // terms that only the uncompacted delta vocabulary holds
    let mut insert = String::from("PREFIX ex: <http://example.org/> INSERT DATA { ");
    for i in 0..400usize {
        insert.push_str(&format!("ex:d{i} ex:k \"delta {i}\" . "));
    }
    insert.push('}');
    crate::sparql::update::update(&store, &insert, &QueryOptions::default()).unwrap();

    let q = "PREFIX ex: <http://example.org/> \
             SELECT ?s ?k ?v WHERE { ?s ex:k ?k OPTIONAL { ?s ex:v ?v } }";
    let opts = QueryOptions {
        no_cache: true,
        max_memory_bytes: Some(64 << 20),
        ..Default::default()
    };
    let r = query(store.snapshot(), q, &opts).unwrap();
    assert_eq!(r.len(), 5_400);
    assert!(r.len() >= super::WIRE_CHUNK_MIN_ROWS && r.len() < DECODE_ROWS);
    assert!(
        (0..r.len()).any(|i| r.inner.table.get(i, 1).tag() == Tag::Delta),
        "the answer holds terms of the delta vocabulary"
    );
    let baseline = r.inner.ctx.live_bytes();
    for fmt in FORMATS {
        let oracle = sparesults_oracle(&r, fmt);
        let mut out = Vec::new();
        write_solutions(&r, fmt, &mut out, None).unwrap();
        assert_eq!(out, oracle, "{fmt:?}");
        assert_eq!(r.inner.ctx.live_bytes(), baseline, "{fmt:?}");
        // and a part of it
        let mut part = Vec::new();
        write_solutions(&r, fmt, &mut part, Some(4_500)).unwrap();
        let mut sent = Vec::new();
        let vars: Vec<oxrdf::Variable> = r
            .variables()
            .iter()
            .map(oxrdf::Variable::new_unchecked)
            .collect();
        let qfmt = match fmt {
            SolutionsFormat::Json => QueryResultsFormat::Json,
            SolutionsFormat::Xml => QueryResultsFormat::Xml,
            SolutionsFormat::Tsv => QueryResultsFormat::Tsv,
            SolutionsFormat::Csv => QueryResultsFormat::Csv,
            SolutionsFormat::Sparkles => unreachable!(),
        };
        let mut writer = QueryResultsSerializer::from_format(qfmt)
            .serialize_solutions_to_writer(&mut sent, vars.clone())
            .unwrap();
        for row in r.test_application_rows().iter().take(4_500) {
            writer
                .serialize(
                    vars.iter()
                        .zip(row.iter())
                        .filter_map(|(v, t)| t.as_ref().map(|t| (v.as_ref(), t.as_ref()))),
                )
                .unwrap();
        }
        writer.finish().unwrap();
        assert_eq!(part, sent, "{fmt:?} send");
    }
    // a cancelled query stops within a few rows of the chunk
    let cancel = Arc::new(AtomicBool::new(false));
    let cancelled = query(
        store.snapshot(),
        q,
        &QueryOptions {
            cancel: Some(cancel.clone()),
            ..opts.clone()
        },
    )
    .unwrap();
    cancel.store(true, Ordering::SeqCst);
    let err = write_solutions(&cancelled, SolutionsFormat::Tsv, Vec::new(), None)
        .expect_err("a cancelled answer is not written");
    assert!(matches!(err, Error::Cancelled), "{err:?}");
}

/// An answer of one chunk whose chunk tables the memory budget refuses before a row is
/// written is written row by row, as answers of its size were before they took chunks,
/// in every format and byte for byte.
#[test]
fn eager_one_chunk_answer_is_written_row_by_row_when_its_chunk_is_refused() {
    // every row repeats one object, which the row-by-row writer formats once
    let mut ttl = String::from("@prefix ex: <http://example.org/> .\n");
    for i in 0..6_000usize {
        ttl.push_str(&format!("ex:s{i} ex:p ex:o .\n"));
    }
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[IoSource::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    store.compact().unwrap();
    let q = "PREFIX ex: <http://example.org/> SELECT ?s ?p ?o WHERE { ?s ?p ?o }";
    let opts = QueryOptions {
        no_cache: true,
        max_memory_bytes: Some(64 << 20),
        ..Default::default()
    };
    let r = query(store.snapshot(), q, &opts).unwrap();
    assert_eq!(r.len(), 6_000);
    assert!(r.len() >= super::WIRE_CHUNK_MIN_ROWS && r.len() <= DECODE_ROWS);
    let ctx = &r.inner.ctx;
    // the chunk's (id, cell) pairs alone take 16 bytes for each of its 18,000 cells,
    // 288,000 bytes, and the row-by-row writer fits in less than this
    let room = 256 << 10;
    for fmt in FORMATS {
        let oracle = sparesults_oracle(&r, fmt);
        let pressure = ctx.charge(ctx.memory_remaining() - room).unwrap();
        let refused = super::Cells::try_new(&r, 0..r.len(), true).err();
        assert!(
            matches!(&refused, Some(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
            "{refused:?}"
        );
        let mut out = Vec::new();
        write_solutions(&r, fmt, &mut out, None).unwrap();
        assert_eq!(out, oracle, "{fmt:?}");
        drop(pressure);
    }
}
