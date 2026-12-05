//! Differential and edge-case tests for the bounded per-format escaped representation
//! cache (`FormatCache`) across JSON, XML, TSV, and CSV on eager `Table` (small and
//! chunked), streaming `QueryCursor`, and resumable `SelectWriter` paths.

use super::cache::{CacheLimits, FormatCache, TermFormatter, is_cacheable_id, term_contains_bnode};
use super::writers::write_select_with_limits;
use super::{
    CursorWriteOptions, CursorWriter, DECODE_ROWS, Format, RowCount, SolutionsFormat, Source,
    WriteOptions, WriteStep, write, write_cursor_solutions, write_solutions,
};
use crate::error::Error;
use crate::id::{Id, Tag};
use crate::io::{RdfFormat, Source as IoSource};
use crate::sparql::{
    CursorOptions, ExecutionMode, QueryCursor, QueryExecution, QueryOptions, query, query_execution,
};
use crate::store::{Store, StoreOptions};
use oxrdf::{BaseDirection, BlankNode, Literal, NamedNode, NamedOrBlankNode, Term, Triple};
use sparesults::{QueryResultsFormat, QueryResultsSerializer};
use std::io::Write;
use std::sync::atomic::Ordering;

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
        other => panic!(
            "expected SELECT cursor, got {}",
            match other {
                QueryExecution::Select(_) => "Select",
                QueryExecution::Graph(_) => "Graph",
                QueryExecution::Eager(_) => "Eager",
                QueryExecution::Ask(_) => "Ask",
            }
        ),
    }
}

fn cursor_write_options(fmt: SolutionsFormat) -> CursorWriteOptions {
    CursorWriteOptions {
        format: Format::Solutions(fmt),
        send: None,
        prefixes: Vec::new(),
        metadata: None,
        ledger: None,
    }
}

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
        .map(|v| oxrdf::Variable::new_unchecked(v))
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

/// Build a disk-backed store containing base-vocabulary (`Tag::Vocab`) terms,
/// post-load delta-vocabulary (`Tag::Delta`) terms, stored blank nodes (`Tag::BNode`),
/// inline literals, escaped strings, RDF 1.2 directional language tags, and nested
/// triple terms (both blank-free and blank-containing).
fn rich_store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), StoreOptions::default()).unwrap();

    // Base vocabulary (Tag::Vocab) + stored blank node + inline literals + RDF 1.2 terms.
    let base_ttl = r#"
@prefix ex: <http://example.org/> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .

ex:item1 ex:kind ex:VocabIri ;
    ex:val "quote\"slash\\tab\tnewline\ncr\rctrl\u0007\u0008\u000c\u001f" ;
    ex:xml "  <a&b>'\"lead-and-trail\t\n " ;
    ex:csv "a,b\"c\r\nd" ;
    ex:lang "hello"@en--ltr ;
    ex:langRtl "مرحبا"@ar--rtl ;
    ex:langPlain "bonjour"@fr ;
    ex:typed "01"^^xsd:integer ;
    ex:custom "payload"^^ex:CustomType ;
    ex:int 42 ;
    ex:flag true ;
    ex:dbl "1.5"^^xsd:double ;
    ex:dec "12.34"^^xsd:decimal ;
    ex:dt "2026-05-01T12:30:00Z"^^xsd:dateTime ;
    ex:date "2026-05-01"^^xsd:date ;
    ex:bnode _:stored1 ;
    ex:triple <<( ex:s ex:p <<( ex:a ex:b "nested\"<>&\t"@en--ltr )>> )>> ;
    ex:btriple <<( _:stored1 ex:p "with-bnode-subj" )>> ;
    ex:btripleObj <<( ex:s ex:p _:stored1 )>> .

ex:item2 ex:kind ex:VocabIri ;
    ex:val "   " ;
    ex:xml "plain" ;
    ex:csv "simple" ;
    ex:lang "world"@en--ltr ;
    ex:langRtl "שלום"@he--rtl ;
    ex:langPlain "salut"@fr ;
    ex:typed "99"^^xsd:integer ;
    ex:custom "other"^^ex:CustomType ;
    ex:int -7 ;
    ex:flag false ;
    ex:dbl "0.5"^^xsd:double ;
    ex:dec "-0.25"^^xsd:decimal ;
    ex:dt "2026-05-02T00:00:00Z"^^xsd:dateTime ;
    ex:date "2026-05-02"^^xsd:date ;
    ex:bnode _:stored2 ;
    ex:triple <<( ex:s ex:p <<( ex:a ex:b "nested\"<>&\t"@en--ltr )>> )>> ;
    ex:btriple <<( _:stored2 ex:p "with-bnode-subj" )>> ;
    ex:btripleObj <<( ex:s ex:p _:stored2 )>> .
"#;
    store
        .load(&[IoSource::from_bytes(
            base_ttl.as_bytes().to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();

    // Post-load update inserts into the delta vocabulary (Tag::Delta).
    let delta_update = r#"
PREFIX ex: <http://example.org/>
INSERT DATA {
    ex:item1 ex:delta "delta\"<tag>&\tvalue"@en--ltr .
    ex:item2 ex:delta "delta\"<tag>&\tvalue"@en--ltr .
}
"#;
    crate::sparql::update::update(&store, delta_update, &Default::default()).unwrap();

    (dir, store)
}

#[test]
fn cached_vs_uncached_byte_for_byte_all_formats_eager_and_cursor() {
    let (_dir, store) = rich_store();
    let q = r#"
PREFIX ex: <http://example.org/>
SELECT ?rep ?kind ?kindDup ?val ?xml ?csv ?lang ?langRtl ?langPlain
       ?typed ?custom ?int ?flag ?dbl ?dec ?dt ?date ?delta
       ?triple ?btriple ?btripleObj ?bnode ?localBnode ?localStr ?maybeUndef
WHERE {
    VALUES ?rep { 1 2 3 4 }
    ?item ex:kind ?kind ;
          ex:val ?val ;
          ex:xml ?xml ;
          ex:csv ?csv ;
          ex:lang ?lang ;
          ex:langRtl ?langRtl ;
          ex:langPlain ?langPlain ;
          ex:typed ?typed ;
          ex:custom ?custom ;
          ex:int ?int ;
          ex:flag ?flag ;
          ex:dbl ?dbl ;
          ex:dec ?dec ;
          ex:dt ?dt ;
          ex:date ?date ;
          ex:delta ?delta ;
          ex:triple ?triple ;
          ex:btriple ?btriple ;
          ex:btripleObj ?btripleObj ;
          ex:bnode ?bnode .
    BIND(?kind AS ?kindDup)
    BIND(BNODE() AS ?localBnode)
    BIND(CONCAT("local-", STR(?rep), "-", ?xml) AS ?localStr)
    OPTIONAL {
        FILTER(?rep = 1 || ?rep = 3)
        BIND(?kind AS ?maybeUndef)
    }
}
ORDER BY ?rep ?item
"#;
    let opts = QueryOptions {
        no_cache: true,
        ..Default::default()
    };
    let r = query(store.snapshot(), q, &opts).unwrap();
    assert_eq!(r.len(), 8);

    // Collect representative IDs from the table to verify exact cache eligibility.
    let col_idx = |name: &str| {
        r.variables()
            .iter()
            .position(|v| v == name)
            .unwrap_or_else(|| panic!("missing var {name}"))
    };
    let vocab_id = r.test_table().get(0, col_idx("kind"));
    let delta_id = r.test_table().get(0, col_idx("delta"));
    let int_id = r.test_table().get(0, col_idx("int"));
    let triple_id = r.test_table().get(0, col_idx("triple"));
    let btriple_id = r.test_table().get(0, col_idx("btriple"));
    let btriple_obj_id = r.test_table().get(0, col_idx("btripleObj"));
    let bnode_id = r.test_table().get(0, col_idx("bnode"));
    let local_bnode_id = r.test_table().get(0, col_idx("localBnode"));
    let local_str_id = r.test_table().get(0, col_idx("localStr"));
    let undef_id = r.test_table().get(2, col_idx("maybeUndef"));

    assert_eq!(vocab_id.tag(), Tag::Vocab);
    assert_eq!(delta_id.tag(), Tag::Delta);
    assert_eq!(int_id.tag(), Tag::Int);
    assert_eq!(bnode_id.tag(), Tag::BNode);
    assert_eq!(local_bnode_id.tag(), Tag::BNode);
    assert_ne!(local_bnode_id.payload() & Id::LOCAL_BNODE_BIT, 0);
    assert_eq!(local_str_id.tag(), Tag::Local);
    assert!(undef_id.is_undef());

    let probe_ids = [
        vocab_id,
        delta_id,
        int_id,
        triple_id,
        btriple_id,
        btriple_obj_id,
        bnode_id,
        local_bnode_id,
        local_str_id,
        undef_id,
    ];

    for fmt in FORMATS {
        let oracle = sparesults_oracle(&r, fmt);

        // 1. Uncached eager output (FormatCache::disabled).
        let mut uncached = Vec::new();
        let (uncached_stats, uncached_present) =
            write_select_with_limits(Source::Result(&r), fmt, None, &probe_ids, &mut uncached)
                .unwrap();
        assert_eq!(uncached, oracle, "{fmt:?}: uncached must match sparesults");
        assert_eq!(uncached_stats.entries, 0);
        assert_eq!(uncached_stats.hits, 0);
        assert!(uncached_present.iter().all(|&p| !p));

        // 2. Default cached eager output via public write_solutions.
        let mut public_cached = Vec::new();
        write_solutions(&r, fmt, &mut public_cached, None).unwrap();
        assert_eq!(
            public_cached, uncached,
            "{fmt:?}: public write_solutions must match uncached byte-for-byte"
        );

        // 3. Default cached eager output with cache inspection.
        let mut cached = Vec::new();
        let (stats, present) = write_select_with_limits(
            Source::Result(&r),
            fmt,
            Some(CacheLimits::default()),
            &probe_ids,
            &mut cached,
        )
        .unwrap();
        assert_eq!(cached, uncached, "{fmt:?}: cached must match uncached");
        assert!(stats.entries > 0, "{fmt:?}: expected cached entries");
        assert!(stats.hits > 0, "{fmt:?}: expected cache hits");
        // Vocab, Delta, Inline Int, and blank-free Triple MUST be cached.
        assert!(present[0], "{fmt:?}: Tag::Vocab should be cached");
        assert!(present[1], "{fmt:?}: Tag::Delta should be cached");
        assert!(present[2], "{fmt:?}: Tag::Int should be cached");
        assert!(present[3], "{fmt:?}: blank-free triple should be cached");
        // Blank-containing triples, stored BNode, local BNode, Tag::Local, and UNDEF MUST NOT be cached.
        assert!(
            !present[4],
            "{fmt:?}: triple with bnode subject must NOT be cached"
        );
        assert!(
            !present[5],
            "{fmt:?}: triple with bnode object must NOT be cached"
        );
        assert!(!present[6], "{fmt:?}: stored BNode must NOT be cached");
        assert!(!present[7], "{fmt:?}: local BNode must NOT be cached");
        assert!(!present[8], "{fmt:?}: Tag::Local must NOT be cached");
        assert!(!present[9], "{fmt:?}: UNDEF must NOT be cached");

        // 4. Tight-cap cache (hits entry & arena limits, exercises clean fallback).
        let tight = CacheLimits {
            max_arena_bytes: 160,
            max_entries: 4,
            max_total_bytes: 512,
            max_entry_bytes: 64,
        };
        let mut tight_out = Vec::new();
        let (tight_stats, _) = write_select_with_limits(
            Source::Result(&r),
            fmt,
            Some(tight),
            &probe_ids,
            &mut tight_out,
        )
        .unwrap();
        assert_eq!(
            tight_out, uncached,
            "{fmt:?}: tight-cap cache must match uncached byte-for-byte"
        );
        assert!(tight_stats.entries <= tight.max_entries);
        assert!(tight_stats.arena_bytes <= tight.max_arena_bytes);
        assert!(tight_stats.charged_bytes <= tight.max_total_bytes as u64);

        // 5. Streaming cursor path (without BNODE() so eager & cursor produce identical labels).
        let q_det = q.replace(
            "BIND(BNODE() AS ?localBnode)",
            "BIND(?bnode AS ?localBnode)",
        );
        let r_det = query(store.snapshot(), &q_det, &opts).unwrap();
        let mut eager_det = Vec::new();
        write_solutions(&r_det, fmt, &mut eager_det, None).unwrap();

        let mut cur_cached = select_cursor(&store, &q_det, &opts, 3);
        let mut cursor_out = Vec::new();
        write_cursor_solutions(&mut cur_cached, fmt, &mut cursor_out, None).unwrap();
        assert_eq!(
            cursor_out, eager_det,
            "{fmt:?}: cursor cached output must match eager byte-for-byte"
        );

        let mut cur_uncached = select_cursor(&store, &q_det, &opts, 3);
        let mut cursor_uncached_out = Vec::new();
        let (cur_u_stats, _) = write_select_with_limits(
            Source::Select(&mut cur_uncached),
            fmt,
            None,
            &[],
            &mut cursor_uncached_out,
        )
        .unwrap();
        assert_eq!(cur_u_stats.entries, 0);
        assert_eq!(
            cursor_out, cursor_uncached_out,
            "{fmt:?}: cursor cached must match cursor uncached byte-for-byte"
        );

        let mut cur_inspected = select_cursor(&store, &q_det, &opts, 3);
        let mut cur_inspected_out = Vec::new();
        let (cur_c_stats, _) = write_select_with_limits(
            Source::Select(&mut cur_inspected),
            fmt,
            Some(CacheLimits::default()),
            &[],
            &mut cur_inspected_out,
        )
        .unwrap();
        assert_eq!(cur_inspected_out, eager_det);
        assert!(
            cur_c_stats.hits > 0,
            "{fmt:?}: cursor path should hit cache"
        );

        // 6. Resumable streaming SelectWriter with backpressure pauses and handoff.
        let cur_resumable = select_cursor(&store, &q_det, &opts, 3);
        let mut writer = CursorWriter::<Vec<u8>>::select(cur_resumable, cursor_write_options(fmt));
        let mut resumable_out = Some(Vec::new());
        let mut limit = 256u64;
        let mut pauses = 0usize;
        loop {
            match writer.write_until(&mut resumable_out, limit).unwrap() {
                WriteStep::Paused => {
                    pauses += 1;
                    assert!(
                        pauses < 10_000,
                        "{fmt:?}: SelectWriter failed to make progress"
                    );
                    limit = limit.saturating_add(256);
                }
                WriteStep::Done(_) => break,
            }
        }
        assert!(
            pauses > 0,
            "{fmt:?}: expected streaming backpressure pauses"
        );
        assert_eq!(
            resumable_out.unwrap(),
            eager_det,
            "{fmt:?}: resumable SelectWriter must match eager byte-for-byte"
        );

        // Also test single pause + finish() handoff (production streaming handoff path).
        let cur_handoff = select_cursor(&store, &q_det, &opts, 3);
        let mut writer = CursorWriter::<Vec<u8>>::select(cur_handoff, cursor_write_options(fmt));
        let mut handoff_out = Some(Vec::new());
        let step = writer.write_until(&mut handoff_out, 512).unwrap();
        assert!(matches!(step, WriteStep::Paused));
        writer.finish(&mut handoff_out).unwrap();
        assert_eq!(
            handoff_out.unwrap(),
            eager_det,
            "{fmt:?}: SelectWriter pause+finish must match eager byte-for-byte"
        );
    }
}

#[test]
fn blank_node_scoping_and_distinct_labels_never_conflated() {
    let (_dir, store) = rich_store();
    let q = r#"
PREFIX ex: <http://example.org/>
SELECT ?b1 ?b2 ?b2same ?stored
WHERE {
    VALUES ?n { 1 2 3 4 5 6 7 8 9 10 }
    ex:item1 ex:bnode ?stored .
    BIND(BNODE() AS ?b1)
    BIND(BNODE("same") AS ?b2)
    BIND(BNODE("same") AS ?b2same)
}
"#;
    let opts = QueryOptions {
        no_cache: true,
        ..Default::default()
    };
    let r = query(store.snapshot(), q, &opts).unwrap();
    assert_eq!(r.len(), 10);

    // Every row has distinct BNODE() labels; within a row BNODE("same") matches.
    let rows = r.test_application_rows();
    let mut seen_b1 = std::collections::HashSet::new();
    let mut seen_b2 = std::collections::HashSet::new();
    for row in &rows {
        let Some(Term::BlankNode(b1)) = &row[0] else {
            panic!("expected blank node in ?b1");
        };
        let Some(Term::BlankNode(b2)) = &row[1] else {
            panic!("expected blank node in ?b2");
        };
        let Some(Term::BlankNode(b2same)) = &row[2] else {
            panic!("expected blank node in ?b2same");
        };
        assert!(seen_b1.insert(b1.as_str().to_string()));
        assert!(seen_b2.insert(b2.as_str().to_string()));
        assert_eq!(b2, b2same);
    }

    for fmt in FORMATS {
        let mut uncached = Vec::new();
        write_select_with_limits(Source::Result(&r), fmt, None, &[], &mut uncached).unwrap();

        let mut cached = Vec::new();
        let (stats, _) = write_select_with_limits(
            Source::Result(&r),
            fmt,
            Some(CacheLimits::default()),
            &[],
            &mut cached,
        )
        .unwrap();
        assert_eq!(
            cached, uncached,
            "{fmt:?}: blank-node output must match uncached byte-for-byte"
        );
        // Zero entries cached when every column is a blank node!
        assert_eq!(
            stats.entries, 0,
            "{fmt:?}: blank nodes must never populate FormatCache"
        );
        assert_eq!(stats.charged_bytes, 0);
    }
}

#[test]
fn large_chunked_eager_table_cached_matches_uncached_byte_for_byte() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
    let mut ttl = String::from("@prefix ex: <http://example.org/> .\n");
    // 257 * 256 = 65,792 > DECODE_ROWS (65,536) rows via cross-join of two tiny sets,
    // exercising the ChunkRows / ChunkCachedRow path with high repetition.
    for i in 0..257 {
        ttl.push_str(&format!(
            "ex:s{i} ex:p \"val\\\"<>&\\t{i}\"@en--ltr ; ex:tag ex:Common .\n"
        ));
    }
    for j in 0..256 {
        ttl.push_str(&format!("ex:g{j} ex:q {j} .\n"));
    }
    ttl.push_str("ex:s0 ex:b _:bn0 .\n");
    store
        .load(&[IoSource::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    crate::sparql::update::update(
        &store,
        "PREFIX ex: <http://example.org/> INSERT DATA { ex:Common ex:d \"delta-v\"@ar--rtl . }",
        &Default::default(),
    )
    .unwrap();

    let q = r#"
PREFIX ex: <http://example.org/>
SELECT ?tag ?v ?d ?n ?bn ?opt
WHERE {
    ?s ex:p ?v ; ex:tag ?tag .
    ?tag ex:d ?d .
    ?g ex:q ?n .
    OPTIONAL { ?s ex:b ?bn }
    OPTIONAL { FILTER(?n = 0) BIND("hit" AS ?opt) }
}
"#;
    let r = query(
        store.snapshot(),
        q,
        &QueryOptions {
            no_cache: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        r.len() > DECODE_ROWS,
        "expected > DECODE_ROWS rows to exercise chunked path, got {}",
        r.len()
    );
    let baseline_live = r.test_context().live_bytes();

    for fmt in FORMATS {
        let mut uncached = Vec::new();
        let (u_stats, _) =
            write_select_with_limits(Source::Result(&r), fmt, None, &[], &mut uncached).unwrap();
        assert_eq!(u_stats.entries, 0);

        let mut cached = Vec::new();
        let (c_stats, _) = write_select_with_limits(
            Source::Result(&r),
            fmt,
            Some(CacheLimits::default()),
            &[],
            &mut cached,
        )
        .unwrap();
        assert_eq!(
            cached, uncached,
            "{fmt:?}: chunked cached output must match uncached byte-for-byte"
        );
        assert!(
            c_stats.hits > DECODE_ROWS as u64,
            "{fmt:?}: expected heavy cache hits"
        );
        assert!(c_stats.entries > 0);
        assert_eq!(
            r.test_context().live_bytes(),
            baseline_live,
            "{fmt:?}: chunked serialization leaked memory charge"
        );
    }
}

#[test]
fn tight_memory_budget_falls_back_cleanly_without_failing_query() {
    let (_dir, store) = rich_store();
    let q = r#"
PREFIX ex: <http://example.org/>
SELECT ?rep ?kind ?val ?lang ?delta ?triple
WHERE {
    VALUES ?rep { 1 2 3 4 }
    ex:item1 ex:kind ?kind ;
             ex:val ?val ;
             ex:lang ?lang ;
             ex:delta ?delta ;
             ex:triple ?triple .
}
ORDER BY ?rep
"#;
    let opts = QueryOptions {
        no_cache: true,
        max_memory_bytes: Some(1 << 20),
        ..Default::default()
    };
    let r = query(store.snapshot(), q, &opts).unwrap();
    assert_eq!(r.len(), 4);

    // Leave just enough memory for RowOut (~9.2 KiB) + Json/Xml keys + ScratchRow,
    // far below the cache headroom threshold so optional cache admission refuses.
    let headroom = 16 << 10;
    let remaining = r.test_context().memory_remaining();
    let blocker = r.test_context().charge(remaining - headroom).unwrap();
    let blocked = r.test_context().live_bytes();

    for fmt in FORMATS {
        let mut uncached = Vec::new();
        write_select_with_limits(Source::Result(&r), fmt, None, &[], &mut uncached).unwrap();

        let mut cached = Vec::new();
        let (stats, _) = write_select_with_limits(
            Source::Result(&r),
            fmt,
            Some(CacheLimits::default()),
            &[],
            &mut cached,
        )
        .unwrap();
        assert_eq!(
            cached, uncached,
            "{fmt:?}: tight-memory fallback must match uncached byte-for-byte"
        );
        // Refusal must not poison the query context or leak live bytes.
        r.test_context().check_memory_failure().unwrap();
        assert!(
            !r.test_context().has_mem_refusal(),
            "{fmt:?}: optional cache refusal must not set mem_refused"
        );
        assert_eq!(r.test_context().live_bytes(), blocked);
        // With only ~6.8 KiB left after RowOut, room/4 (~1.7 KiB) refuses the 4 KiB arena
        // cleanly without failing.
        assert_eq!(
            stats.arena_bytes, 0,
            "{fmt:?}: expected clean arena refusal"
        );
    }
    drop(blocker);

    // Also verify the streaming cursor path under tight memory budget.
    for fmt in FORMATS {
        let mut cursor = select_cursor(&store, q, &opts, 2);
        let ctx = cursor.output_ctx();
        let rem = ctx.memory_remaining();
        // Leave enough for cursor output buffer + batch row storage + single row decode,
        // while keeping room/4 tight enough to constrain optional cache growth.
        let cursor_blocker = crate::sparql::ctx::OwnedCharge::new(&ctx, rem - (48 << 10)).unwrap();
        let mut out = Vec::new();
        write_cursor_solutions(&mut cursor, fmt, &mut out, None).unwrap();
        drop(cursor_blocker);

        let mut expected = Vec::new();
        write_solutions(&r, fmt, &mut expected, None).unwrap();
        assert_eq!(
            out, expected,
            "{fmt:?}: tight-memory cursor output must match eager byte-for-byte"
        );
    }
}

#[test]
fn strict_byte_budget_and_oversized_entry_bounds() {
    struct JsonLike;
    impl TermFormatter for JsonLike {
        fn write_term(out: &mut impl Write, term: oxrdf::TermRef<'_>) -> std::io::Result<()> {
            match term {
                oxrdf::TermRef::Literal(l) => {
                    for &b in l.value().as_bytes() {
                        if b < 0x20 {
                            out.write_all(b"\\u0001")?;
                        } else {
                            out.write_all(&[b])?;
                        }
                    }
                    Ok(())
                }
                _ => out.write_all(b"x"),
            }
        }
    }

    // Verify tag and bnode eligibility helpers directly.
    assert!(is_cacheable_id(Id::vocab(0)));
    assert!(is_cacheable_id(Id::delta(0)));
    assert!(is_cacheable_id(Id::from_bool(true)));
    assert!(is_cacheable_id(Id::from_i64(7).unwrap()));
    assert!(!is_cacheable_id(Id::UNDEF));
    assert!(!is_cacheable_id(Id::DEFAULT_GRAPH));
    assert!(!is_cacheable_id(Id::bnode(1)));
    assert!(!is_cacheable_id(Id::bnode(Id::LOCAL_BNODE_BIT | 1)));
    assert!(!is_cacheable_id(Id::local(0)));

    let bnode_term = Term::BlankNode(BlankNode::new_unchecked("b0"));
    assert!(term_contains_bnode(bnode_term.as_ref()));
    let nested_with_bnode = Term::Triple(Box::new(Triple::new(
        NamedOrBlankNode::NamedNode(NamedNode::new_unchecked("urn:s")),
        NamedNode::new_unchecked("urn:p"),
        Term::Triple(Box::new(Triple::new(
            NamedOrBlankNode::BlankNode(BlankNode::new_unchecked("b1")),
            NamedNode::new_unchecked("urn:q"),
            Term::Literal(Literal::new_directional_language_tagged_literal_unchecked(
                "hi",
                "en",
                BaseDirection::Ltr,
            )),
        ))),
    )));
    assert!(term_contains_bnode(nested_with_bnode.as_ref()));
    let nested_clean = Term::Triple(Box::new(Triple::new(
        NamedOrBlankNode::NamedNode(NamedNode::new_unchecked("urn:s")),
        NamedNode::new_unchecked("urn:p"),
        Term::Literal(Literal::new_directional_language_tagged_literal_unchecked(
            "hi",
            "ar",
            BaseDirection::Rtl,
        )),
    )));
    assert!(!term_contains_bnode(nested_clean.as_ref()));

    // A short raw string (100 bytes) that expands 6x to 600 bytes (> max_entry_bytes = 256)
    // must NOT be cached, must leave 0 junk bytes in the arena, and must still serialize
    // identically.
    let limits = CacheLimits {
        max_arena_bytes: 512,
        max_entries: 8,
        max_total_bytes: 1024,
        max_entry_bytes: 256,
    };
    let mut cache = FormatCache::with_limits_borrowed(None, limits);
    let expanding = Term::Literal(Literal::new_simple_literal("\u{0001}".repeat(100)));
    let id_big = Id::vocab(10);
    let mut got = Vec::new();
    cache
        .write_term::<JsonLike>(&mut got, id_big, expanding.as_ref())
        .unwrap();
    let mut expected = Vec::new();
    JsonLike::write_term(&mut expected, expanding.as_ref()).unwrap();
    assert_eq!(got, expected);
    assert!(!cache.contains_id(id_big));
    assert_eq!(cache.stats().arena_bytes, 0);

    // Small entries fit up to the limits and never exceed max_total_bytes.
    for i in 0..32u64 {
        let term = Term::Literal(Literal::new_simple_literal(format!("term-{i:04}")));
        let mut out = Vec::new();
        cache
            .write_term::<JsonLike>(&mut out, Id::vocab(100 + i), term.as_ref())
            .unwrap();
        assert_eq!(out, format!("term-{i:04}").as_bytes());
        let st = cache.stats();
        assert!(st.entries <= limits.max_entries);
        assert!(st.arena_bytes <= limits.max_arena_bytes);
        assert!(st.charged_bytes <= limits.max_total_bytes as u64);
    }

    // Borrowed cache keeps an eager query on its fast memory account (no ledger created)
    // and releases 100% of its charge on drop.
    let store = Store::in_memory(StoreOptions::default());
    let r = query(
        store.snapshot(),
        "SELECT ?x WHERE { VALUES ?x { <urn:a> <urn:b> <urn:a> <urn:b> } }",
        &Default::default(),
    )
    .unwrap();
    assert!(!r.test_context().has_ledger());
    let live_before = r.test_context().live_bytes();
    for fmt in FORMATS {
        let mut out = Vec::new();
        write_solutions(&r, fmt, &mut out, None).unwrap();
        assert!(!out.is_empty());
        assert!(!r.test_context().has_ledger(), "{fmt:?}: created ledger");
        assert_eq!(r.test_context().live_bytes(), live_before);
    }
}

#[test]
fn cancellation_mid_serialization_with_cache_active_releases_memory() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
    let mut ttl = String::from("@prefix ex: <http://example.org/> .\n");
    for i in 0..257 {
        ttl.push_str(&format!("ex:s{i} ex:p ex:Common .\n"));
    }
    for j in 0..256 {
        ttl.push_str(&format!("ex:g{j} ex:q {j} .\n"));
    }
    store
        .load(&[IoSource::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();

    let q = "PREFIX ex: <http://example.org/> SELECT ?p ?n WHERE { ?s ex:p ?p . ?g ex:q ?n }";
    let r = query(
        store.snapshot(),
        q,
        &QueryOptions {
            no_cache: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(r.len() > DECODE_ROWS);
    let baseline = r.test_context().live_bytes();

    struct CancelAfterBytes {
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
        written: usize,
        limit: usize,
    }
    impl Write for CancelAfterBytes {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.written += buf.len();
            if self.written >= self.limit {
                self.cancel.store(true, Ordering::Relaxed);
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    for fmt in FORMATS {
        r.test_context().cancel.store(false, Ordering::Relaxed);
        let mut sink = CancelAfterBytes {
            cancel: r.test_context().cancel.clone(),
            written: 0,
            limit: 16 << 10,
        };
        let rows = RowCount::new();
        let err = write(
            Source::Result(&r),
            WriteOptions::new(Format::Solutions(fmt), &rows),
            &mut sink,
        )
        .unwrap_err();
        assert!(
            matches!(err, Error::Cancelled),
            "{fmt:?}: expected Cancelled, got {err:?}"
        );
        assert_eq!(
            r.test_context().live_bytes(),
            baseline,
            "{fmt:?}: cancelled eager serialization leaked cache credit"
        );
    }
    r.test_context().cancel.store(false, Ordering::Relaxed);

    // Streaming cursor cancellation mid-serialization.
    for fmt in FORMATS {
        let mut cursor = select_cursor(
            &store,
            q,
            &QueryOptions {
                no_cache: true,
                ..Default::default()
            },
            1024,
        );
        let cancel = cursor.output_ctx().cancel.clone();
        let mut sink = CancelAfterBytes {
            cancel,
            written: 0,
            limit: 16 << 10,
        };
        let err = write_cursor_solutions(&mut cursor, fmt, &mut sink, None).unwrap_err();
        assert!(
            matches!(err, Error::Cancelled),
            "{fmt:?}: expected cursor Cancelled, got {err:?}"
        );
    }
}

/// P2 regression: when early short repeated rows populate `FormatCache` and a later row
/// with a large literal hits `BudgetExceeded(Memory)` during decode or `RowOut` scratch
/// growth, the writer releases and disables the optional cache and retries the row once
/// uncached so an otherwise valid response never fails its memory budget.
#[test]
fn cache_releases_on_later_large_row_budget_exceeded() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
    let large = "z".repeat(48 << 10);
    let ttl = format!(
        "@prefix ex: <http://example.org/> .\n\
         ex:r0 ex:ord 0 ; ex:v \"short-repeated\" .\n\
         ex:r1 ex:ord 1 ; ex:v \"short-repeated\" .\n\
         ex:r2 ex:ord 2 ; ex:v \"short-repeated\" .\n\
         ex:r3 ex:ord 3 ; ex:v \"short-repeated\" .\n\
         ex:r4 ex:ord 4 ; ex:v \"{large}\" .\n"
    );
    store
        .load(&[IoSource::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();

    let q =
        "PREFIX ex: <http://example.org/> SELECT ?v WHERE { ?s ex:ord ?o ; ex:v ?v } ORDER BY ?o";
    let opts = QueryOptions {
        no_cache: true,
        max_memory_bytes: Some(2 << 20),
        ..Default::default()
    };

    for fmt in FORMATS {
        let r = query(store.snapshot(), q, &opts).unwrap();
        assert_eq!(r.len(), 5);

        let mut expected = Vec::new();
        write_select_with_limits(Source::Result(&r), fmt, None, &[], &mut expected).unwrap();

        // Binary-search the exact minimum remaining budget at which uncached serialization
        // succeeds for this format (covers RowOut + keys/tags + vocab rebuild scratch +
        // owned literal + RowOut spill scratch).
        let base_remaining = r.test_context().memory_remaining();
        let mut lo = 0u64;
        let mut hi = base_remaining;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let blocker = r.test_context().charge(base_remaining - mid).unwrap();
            let ok = write_select_with_limits(Source::Result(&r), fmt, None, &[], &mut Vec::new())
                .is_ok();
            drop(blocker);
            if ok {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        let exact_uncached_min = lo;
        // Sanity: the large literal needs well over 25 KiB, so rows 0..3 have plenty of
        // headroom (> 4 * 5,200 B) to admit FormatCache before row 4 arrives.
        assert!(
            exact_uncached_min > 64 << 10,
            "{fmt:?}: unexpected exact_uncached_min={exact_uncached_min}"
        );

        // Run with EXACTLY `exact_uncached_min` bytes available (zero spare room for the
        // 5,200-byte cache once row 4 needs its decode/output peak!). Rows 0..3 populate
        // and hit the cache; row 4 hits BudgetExceeded, releases the cache, retries once
        // uncached, and succeeds byte-for-byte identically.
        let blocker = r
            .test_context()
            .charge(base_remaining - exact_uncached_min)
            .unwrap();
        let blocked_live = r.test_context().live_bytes();

        let mut cached_out = Vec::new();
        let (stats, _) = write_select_with_limits(
            Source::Result(&r),
            fmt,
            Some(CacheLimits::default()),
            &[],
            &mut cached_out,
        )
        .unwrap();
        assert_eq!(
            cached_out, expected,
            "{fmt:?}: recovered output must match uncached byte-for-byte"
        );
        assert!(
            stats.hits >= 3,
            "{fmt:?}: rows 1..3 should have hit FormatCache before row 4 released it (hits={})",
            stats.hits
        );
        assert_eq!(
            stats.charged_bytes, 0,
            "{fmt:?}: FormatCache must have released its charge on row 4 recovery"
        );
        assert_eq!(
            stats.entries, 0,
            "{fmt:?}: FormatCache must be empty after release"
        );
        assert_eq!(r.test_context().live_bytes(), blocked_live);
        drop(blocker);
    }

    // Also verify the streaming cursor path (SelectWriter) releases its optional cache
    // and recovers cleanly when a later large literal row exceeds the remaining budget.
    for fmt in [SolutionsFormat::Tsv, SolutionsFormat::Json] {
        let mut uncached_cur = select_cursor(&store, q, &opts, 8);
        let mut expected = Vec::new();
        write_select_with_limits(
            Source::Select(&mut uncached_cur),
            fmt,
            None,
            &[],
            &mut expected,
        )
        .unwrap();

        // Measure exact minimum remaining budget for uncached cursor serialization.
        let mut lo = 0u64;
        let mut hi = 1 << 20;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let mut cur = select_cursor(&store, q, &opts, 8);
            let ctx = cur.output_ctx();
            let rem = ctx.memory_remaining();
            let ok = if rem <= mid {
                true
            } else {
                let blocker = crate::sparql::ctx::OwnedCharge::new(&ctx, rem - mid).unwrap();
                let res = write_select_with_limits(
                    Source::Select(&mut cur),
                    fmt,
                    None,
                    &[],
                    &mut Vec::new(),
                )
                .is_ok();
                drop(blocker);
                res
            };
            if ok {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        let cursor_min = lo;

        // Run SelectWriter (write_until + finish) at exact `cursor_min` (with a small
        // allowance for SelectWriter's extra CursorRows header if needed, still far below
        // `cursor_min + 5200` so recovery is forced).
        let cur = select_cursor(&store, q, &opts, 8);
        let ctx = cur.output_ctx();
        let rem = ctx.memory_remaining();
        let budget = cursor_min.saturating_add(512);
        let blocker = crate::sparql::ctx::OwnedCharge::new(&ctx, rem - budget).unwrap();
        let mut writer = CursorWriter::<Vec<u8>>::select(cur, cursor_write_options(fmt));
        let mut out = Some(Vec::new());
        writer.finish(&mut out).unwrap();
        drop(blocker);
        assert_eq!(
            out.unwrap(),
            expected,
            "{fmt:?}: cursor SelectWriter must release optional cache and match uncached"
        );
    }
}

/// P2 regression: a paused 2-row TSV `SelectWriter` whose second row is a cache hit must
/// immediately observe cancellation on resume (`write_until` or `finish`) instead of
/// returning `WriteStep::Paused` repeatedly.
#[test]
fn paused_select_writer_cancelled_before_resume_observes_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
    let ttl = "@prefix ex: <http://example.org/> .\n\
               ex:a ex:p ex:RepeatedValue .\n\
               ex:b ex:p ex:RepeatedValue .\n";
    store
        .load(&[IoSource::from_bytes(
            ttl.as_bytes().to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let q = "PREFIX ex: <http://example.org/> SELECT ?v WHERE { ?s ex:p ?v }";
    let opts = QueryOptions {
        no_cache: true,
        ..Default::default()
    };

    // Header is "?v\n" (3 B); each row is "<http://example.org/RepeatedValue>\n" (35 B).
    // Limit = 40 B fits header + row 0 (38 B), pauses before row 1 (which hits the cache).
    let cur = select_cursor(&store, q, &opts, 4);
    let cancel = cur.output_ctx().cancel.clone();
    let mut writer =
        CursorWriter::<Vec<u8>>::select(cur, cursor_write_options(SolutionsFormat::Tsv));
    let mut out = Some(Vec::new());
    let step = writer.write_until(&mut out, 40).unwrap();
    assert!(matches!(step, WriteStep::Paused));
    assert_eq!(writer.rows_written(), 1);

    // Cancel before resuming with the exact same tight limit.
    cancel.store(true, Ordering::Relaxed);
    match writer.write_until(&mut out, 40) {
        Err(Error::Cancelled) => {}
        Err(other) => panic!("paused SelectWriter must return Cancelled on resume, got {other:?}"),
        Ok(WriteStep::Paused) => panic!("paused SelectWriter returned Paused after cancellation"),
        Ok(WriteStep::Done(_)) => panic!("paused SelectWriter returned Done after cancellation"),
    }

    // Also verify `finish()` observes cancellation after pause on a cache hit.
    let cur2 = select_cursor(&store, q, &opts, 4);
    let cancel2 = cur2.output_ctx().cancel.clone();
    let mut writer2 =
        CursorWriter::<Vec<u8>>::select(cur2, cursor_write_options(SolutionsFormat::Tsv));
    let mut out2 = Some(Vec::new());
    assert!(matches!(
        writer2.write_until(&mut out2, 40).unwrap(),
        WriteStep::Paused
    ));
    assert_eq!(writer2.rows_written(), 1);
    cancel2.store(true, Ordering::Relaxed);
    let err2 = writer2.finish(&mut out2).unwrap_err();
    assert!(
        matches!(err2, Error::Cancelled),
        "paused SelectWriter::finish must return Cancelled, got {err2:?}"
    );
}

/// P3 regression: transient peak physical memory (including old + new allocation overlap
/// during both hash-map and arena reallocations) stays strictly `<= max_total_bytes`.
#[test]
fn cache_peak_memory_never_exceeds_max_total_bytes_during_reallocation() {
    struct RawFmt;
    impl TermFormatter for RawFmt {
        fn write_term(out: &mut impl Write, term: oxrdf::TermRef<'_>) -> std::io::Result<()> {
            match term {
                oxrdf::TermRef::Literal(l) => out.write_all(l.value().as_bytes()),
                _ => out.write_all(b"x"),
            }
        }
    }

    for limits in [
        CacheLimits {
            max_arena_bytes: 32 << 10,
            max_entries: 1024,
            max_total_bytes: 32 << 10,
            max_entry_bytes: 1024,
        },
        CacheLimits::default(),
    ] {
        let mut cache = FormatCache::with_limits_borrowed(None, limits);
        // Insert enough distinct 200-byte terms to force multiple arena & map doublings
        // all the way to saturation.
        let payload = "a".repeat(190);
        for i in 0..4500u64 {
            let term = Term::Literal(Literal::new_simple_literal(format!("{i:010}{payload}")));
            let mut sink = Vec::new();
            cache
                .write_term::<RawFmt>(&mut sink, Id::vocab(i), term.as_ref())
                .unwrap();
            let st = cache.stats();
            assert!(
                st.peak_charged_bytes <= limits.max_total_bytes as u64,
                "transient peak {} exceeded max_total_bytes {} (limits={limits:?})",
                st.peak_charged_bytes,
                limits.max_total_bytes
            );
            assert!(st.charged_bytes <= limits.max_total_bytes as u64);
        }
        assert!(cache.stats().entries > 0);
        assert!(cache.stats().arena_bytes > 0);
    }
}
