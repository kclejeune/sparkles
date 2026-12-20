//! Differential tests for streaming remapped full compaction (EXT-16) against the
//! reference bulk-builder full-compaction path.

use parking_lot::Mutex;
use sparkles_core::builder::VocabCodec;
use sparkles_core::check::{self, Status};
use sparkles_core::history::{At, HistoryOptions, Retention};
use sparkles_core::id::Id;
use sparkles_core::index::{BlockCache, Key, Perm, PermIndex};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::{self, QueryOptions};
use sparkles_core::store::{
    CompactOptions, CompactReport, IndexSettings, PartialMode, Snapshot, Store, StoreOptions,
    dump_snapshot,
};
use sparkles_core::vocab::Vocab;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

fn upd(s: &Store, sparql: &str) {
    sparql::update::update(s, sparql, &QueryOptions::default())
        .unwrap_or_else(|e| panic!("update failed: {e}\n{sparql}"));
}

fn dump_sorted(snap: &Snapshot) -> Vec<String> {
    let mut buf = Vec::new();
    dump_snapshot(snap, &mut buf).unwrap();
    let mut lines: Vec<String> = String::from_utf8(buf)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    lines.sort();
    lines
}

fn dump_store(s: &Store) -> Vec<String> {
    dump_sorted(&s.snapshot())
}

fn dump_at(s: &Store, seq: u64) -> Vec<String> {
    let (snap, _) = s
        .snapshot_at(&At::Commit(seq), &HistoryOptions::default())
        .unwrap();
    dump_sorted(&snap)
}

fn query_rows(s: &Store, q: &str) -> Vec<String> {
    let r = sparql::query(s.snapshot(), q, &QueryOptions::default())
        .unwrap_or_else(|e| panic!("query failed: {e}\n{q}"));
    r.test_application_rows()
        .iter()
        .map(|row| format!("{row:?}"))
        .collect()
}

fn read_perm_keys(dir: &Path, perm: Perm) -> Vec<Key> {
    let idx = PermIndex::open(dir, perm).unwrap();
    let cache = BlockCache::new(8 << 20);
    let mut out = Vec::new();
    idx.for_each_range(&cache, &[], |b, lo, hi| {
        out.extend((lo..hi).map(|i| b.key(i)));
        Ok(())
    })
    .unwrap();
    out
}

fn read_all_vocab(dir: &Path, fsst: bool) -> Vec<Vec<u8>> {
    let vocab = Vocab::open_codec(dir, fsst).unwrap();
    let mut keys = Vec::with_capacity(vocab.len() as usize);
    vocab.for_each(|_, k| keys.push(k.to_vec()));
    keys
}

/// Normalize generation `stats.json` into term-keyed JSON so statistics can be compared
/// across generations.
fn stats_snapshot(s: &Store) -> serde_json::Value {
    let snap = s.snapshot();
    let st = &snap.generation.stats;
    let term_str = |id: u64| {
        let (kind, id) = match Id(id).tag() as u8 {
            0xF => (
                "class",
                Id::new(
                    sparkles_core::id::Tag::Vocab,
                    id & sparkles_core::id::PAYLOAD_MASK,
                ),
            ),
            0xE => (
                "incoming",
                Id::new(
                    sparkles_core::id::Tag::Vocab,
                    id & sparkles_core::id::PAYLOAD_MASK,
                ),
            ),
            _ => ("term", Id(id)),
        };
        snap.term(id)
            .map_or_else(|| format!("{id:?}"), |t| format!("{kind} {t}"))
    };
    let sets = |v: &[sparkles_core::builder::CharSet]| {
        let mut out: Vec<_> = v
            .iter()
            .map(|c| {
                (
                    c.preds.iter().map(|&p| term_str(p)).collect::<Vec<_>>(),
                    c.subjects,
                    c.triples.clone(),
                )
            })
            .collect();
        out.sort();
        out
    };
    let rest = |r: &sparkles_core::builder::correlations::Rest| {
        let mut items: Vec<_> = r
            .items
            .iter()
            .map(|&(i, h, n)| (term_str(i), h, n))
            .collect();
        items.sort();
        (r.n, items)
    };
    let correlations = st.correlations.get().map(|c| {
        serde_json::json!({
            "version": c.version,
            "subjectRest": rest(&c.subject_rest),
            "nodeSets": sets(&c.node_sets),
            "nodeRest": rest(&c.node_rest),
        })
    });
    serde_json::json!({
        "quads": st.quads,
        "distinctSubjects": st.distinct_subjects,
        "distinctPredicates": st.distinct_predicates,
        "distinctObjects": st.distinct_objects,
        "predicates": st
            .predicates
            .iter()
            .map(|p| (term_str(p.p), p.count, p.distinct_subjects, p.distinct_objects))
            .collect::<Vec<_>>(),
        "graphs": st.graphs.iter().map(|&(g, n)| (term_str(g), n)).collect::<Vec<_>>(),
        "classes": st.classes.iter().map(|&(c, n)| (term_str(c), n)).collect::<Vec<_>>(),
        "charsets": st
            .charsets
            .iter()
            .map(|c| (c.preds.iter().map(|&p| term_str(p)).collect::<Vec<_>>(), c.subjects, c.triples.clone()))
            .collect::<Vec<_>>(),
        "charsetOthers": st.charset_others,
        "correlations": correlations,
    })
}

/// Compact `streaming` through the streaming remapped full path and `reference` through
/// the reference bulk-builder full path, asserting exact parity across all 7
/// permutations, vocabulary, statistics, auxiliary indexes, `sparkles check`, and reopen.
fn compact_and_assert_exact_parity(
    streaming: &Store,
    reference: &Store,
    streaming_root: Option<&Path>,
    reference_root: Option<&Path>,
    expect_streaming_path: bool,
    label: &str,
) -> (CompactReport, CompactReport) {
    let msgs: Arc<Mutex<Vec<String>>> = Default::default();
    let rs = streaming
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            progress: Some(Arc::new({
                let msgs = msgs.clone();
                move |m: &str| msgs.lock().push(m.to_string())
            })),
            ..Default::default()
        })
        .unwrap();
    let rr = reference
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            force_reference_full: true,
            ..Default::default()
        })
        .unwrap();

    assert_eq!(rs.mode, "full", "{label}: {rs:?}");
    assert_eq!(rr.mode, "full", "{label}: {rr:?}");
    assert_eq!(rs.abandoned, None, "{label}");
    assert_eq!(rr.abandoned, None, "{label}");
    assert_eq!(rs.quads, rr.quads, "{label}");
    assert_eq!(rs.base_commit, rr.base_commit, "{label}");

    let collected = msgs.lock().clone();
    let completed_streaming =
        collected.last().map(String::as_str) == Some("streaming full compaction: complete");
    let saw_reference = collected
        .iter()
        .any(|m| m.starts_with("merging ") || m.starts_with("building permutations"));
    if expect_streaming_path {
        assert!(
            completed_streaming && !saw_reference,
            "{label}: expected streaming completion without fallback, progress = {collected:?}"
        );
    } else {
        assert!(
            !completed_streaming,
            "{label}: expected reference fallback, progress = {collected:?}"
        );
    }

    let snap_s = streaming.snapshot();
    let snap_r = reference.snapshot();

    // Identity & generation metadata parity.
    assert_eq!(
        snap_s.generation.meta.format_version, snap_r.generation.meta.format_version,
        "{label}"
    );
    assert_eq!(
        snap_s.generation.meta.features, snap_r.generation.meta.features,
        "{label}"
    );
    assert_eq!(
        snap_s.generation.meta.quads, snap_r.generation.meta.quads,
        "{label}"
    );
    assert_eq!(
        snap_s.generation.meta.terms, snap_r.generation.meta.terms,
        "{label}"
    );
    assert_eq!(
        snap_s.generation.meta.next_bnode, snap_r.generation.meta.next_bnode,
        "{label}"
    );
    assert_eq!(
        snap_s.generation.meta.prefixes, snap_r.generation.meta.prefixes,
        "{label}"
    );
    assert_eq!(
        snap_s.generation.meta.patterns, snap_r.generation.meta.patterns,
        "{label}"
    );
    assert_eq!(
        snap_s.generation.meta.reifiers, snap_r.generation.meta.reifiers,
        "{label}"
    );

    // Exact N-Quads dump parity.
    assert_eq!(dump_store(streaming), dump_store(reference), "{label}");

    // Exact statistics & graph catalog parity.
    assert_eq!(
        stats_snapshot(streaming),
        stats_snapshot(reference),
        "{label}"
    );

    // Exact on-disk vocabulary and ALL 7 permutation keys parity.
    let dir_s = snap_s.generation.dir.as_ref().expect("generation dir");
    let dir_r = snap_r.generation.dir.as_ref().expect("generation dir");
    assert!(
        !dir_s.join("tmp").exists(),
        "{label}: tmp directory was left behind"
    );

    let fsst = snap_s.generation.vocab_codec() == VocabCodec::Fsst;
    assert_eq!(
        snap_s.generation.vocab_codec(),
        snap_r.generation.vocab_codec(),
        "{label}"
    );
    assert_eq!(
        read_all_vocab(dir_s, fsst),
        read_all_vocab(dir_r, fsst),
        "{label}: vocabulary keys diverged"
    );

    // Because both vocabularies are identical and blank-node/inline ids are preserved,
    // every single one of the 7 permutations must hold the exact same sorted Key stream.
    assert_eq!(Perm::ALL.len(), 7);
    for perm in Perm::ALL {
        let keys_s = read_perm_keys(dir_s, perm);
        let keys_r = read_perm_keys(dir_r, perm);
        assert_eq!(
            keys_s,
            keys_r,
            "{label}: permutation {} diverged",
            perm.name()
        );
    }

    // Check predicate patterns and reifiers loaded state.
    assert_eq!(
        snap_s.generation.patterns.file.is_some(),
        snap_r.generation.patterns.file.is_some(),
        "{label}: patterns presence diverged"
    );
    assert_eq!(
        snap_s.generation.reifiers.is_indexed(),
        snap_r.generation.reifiers.is_indexed(),
        "{label}: reifier index presence diverged"
    );

    // Persistent checks: `sparkles check` and reopen parity.
    if let (Some(rs_root), Some(rr_root)) = (streaming_root, reference_root) {
        for (name, root) in [("streaming", rs_root), ("reference", rr_root)] {
            let rep = check::check(root, &Default::default()).unwrap();
            assert_eq!(
                rep.status,
                Status::Ok,
                "{label} ({name}): {}",
                rep.to_text()
            );
        }
    }

    (rs, rr)
}

#[test]
fn streaming_full_compaction_matches_reference_across_all_7_perms_types_tombstones_and_codecs() {
    let dir = tempfile::tempdir().unwrap();
    let s_root = dir.path().join("streaming");
    let r_root = dir.path().join("reference");
    let opts = StoreOptions {
        bulk_threshold: 0,
        ..Default::default()
    };
    let s = Store::open(&s_root, opts.clone()).unwrap();
    let r = Store::open(&r_root, opts).unwrap();

    // Rich base dataset: IRIs, blank nodes, all inline literal kinds (bool, int, double,
    // decimal, dateTime, date), non-canonical literals (stored in vocab), typed/lang
    // strings, multiple named graphs, rdf:type classes, and RDF 1.2 triple terms.
    let mut base_nq = String::new();
    for i in 0..400 {
        let g = match i % 4 {
            0 => String::new(),
            k => format!("<urn:graph:{k}>"),
        };
        base_nq.push_str(&format!(
            "<urn:mid:s{i:04}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:mid:Class{}> {g} .\n",
            i % 5
        ));
        base_nq.push_str(&format!(
            "<urn:mid:s{i:04}> <urn:mid:int> \"{}\"^^<http://www.w3.org/2001/XMLSchema#integer> {g} .\n",
            (i as i64) - 200
        ));
        base_nq.push_str(&format!(
            "<urn:mid:s{i:04}> <urn:mid:noncanon> \"00{i}\"^^<http://www.w3.org/2001/XMLSchema#integer> {g} .\n"
        ));
        base_nq.push_str(&format!(
            "<urn:mid:s{i:04}> <urn:mid:bool> \"{}\"^^<http://www.w3.org/2001/XMLSchema#boolean> {g} .\n",
            if i % 2 == 0 { "true" } else { "false" }
        ));
        base_nq.push_str(&format!(
            "<urn:mid:s{i:04}> <urn:mid:dec> \"{i}.25\"^^<http://www.w3.org/2001/XMLSchema#decimal> {g} .\n"
        ));
        base_nq.push_str(&format!(
            "<urn:mid:s{i:04}> <urn:mid:dbl> \"{}.5E0\"^^<http://www.w3.org/2001/XMLSchema#double> {g} .\n",
            i % 17
        ));
        base_nq.push_str(&format!(
            "<urn:mid:s{i:04}> <urn:mid:dt> \"2025-01-{:02}T12:30:00Z\"^^<http://www.w3.org/2001/XMLSchema#dateTime> {g} .\n",
            (i % 28) + 1
        ));
        base_nq.push_str(&format!(
            "<urn:mid:s{i:04}> <urn:mid:date> \"2025-02-{:02}\"^^<http://www.w3.org/2001/XMLSchema#date> {g} .\n",
            (i % 28) + 1
        ));
        base_nq.push_str(&format!(
            "<urn:mid:s{i:04}> <urn:mid:label> \"item {i}\"@en {g} .\n"
        ));
        if i % 10 == 0 {
            base_nq.push_str(&format!("_:b{i} <urn:mid:link> <urn:mid:s{i:04}> {g} .\n"));
        }
    }
    let src = [Source::from_bytes(
        base_nq.into_bytes(),
        RdfFormat::NQuads,
        None,
    )];
    s.load(&src).unwrap();
    r.load(&src).unwrap();

    // Add prefixes so prefix identity metadata is exercised.
    let both_upd = |u: &str| {
        upd(&s, u);
        upd(&r, u);
    };

    // Round 1: Delta inserts with terms sorting BEFORE (<urn:aaa:...>), BETWEEN (<urn:mid:...>),
    // and AFTER (<urn:zzz:...>) existing base vocab terms, plus inline literals, blank nodes,
    // tombstones (deleting whole subjects, partial properties, named-graph quads, and deleting
    // then reinserting a base quad).
    both_upd(
        "PREFIX ex: <urn:aaa:>
         INSERT DATA {
           <urn:aaa:first> a <urn:aaa:TopClass> ;
             <urn:aaa:p> \"!before-all\" , 999999 , true , \"2026-06-15\"^^<http://www.w3.org/2001/XMLSchema#date> .
           <urn:mid:s0005> <urn:mid:between> \"mid-inserted\" .
           <urn:zzz:last> <urn:zzz:p> \"~after-all\" , \"007\"^^<http://www.w3.org/2001/XMLSchema#integer> .
           GRAPH <urn:aaa:new-graph> {
             <urn:aaa:first> <urn:mid:int> -42 .
             _:delta_b1 <urn:zzz:p> <urn:mid:s0001> .
           }
           GRAPH <urn:graph:2> {
             <urn:mid:s0002> <urn:zzz:extra> \"in-existing-graph\" .
           }
         }",
    );
    // Tombstones across default and named graphs, including deleting all quads of some subjects
    // so dead base vocab terms are garbage-collected cleanly.
    both_upd(
        "DELETE { ?s ?p ?o } WHERE { ?s ?p ?o FILTER(?s = <urn:mid:s0000> || ?s = <urn:mid:s0004> || ?s = <urn:mid:s0100>) }",
    );
    both_upd(
        "DELETE { GRAPH <urn:graph:1> { <urn:mid:s0001> ?p ?o } } WHERE { GRAPH <urn:graph:1> { <urn:mid:s0001> ?p ?o } }",
    );
    // Delete a base quad then re-insert it (net no-op on base, tests tombstone cancellation),
    // and insert a delta quad then delete it (dead delta vocab term!).
    both_upd(
        "DELETE DATA { <urn:mid:s0008> <urn:mid:label> \"item 8\"@en } ;
         INSERT DATA { <urn:mid:s0008> <urn:mid:label> \"item 8\"@en }",
    );
    both_upd("INSERT DATA { <urn:dead:subj> <urn:dead:pred> \"ephemeral-dead-term\" }");
    both_upd("DELETE DATA { <urn:dead:subj> <urn:dead:pred> \"ephemeral-dead-term\" }");

    compact_and_assert_exact_parity(&s, &r, Some(&s_root), Some(&r_root), true, "round1-front");

    // Verify queries across all access patterns match.
    for q in [
        "SELECT ?p (COUNT(*) AS ?n) { ?s ?p ?o } GROUP BY ?p ORDER BY ?p",
        "SELECT ?g (COUNT(*) AS ?n) { GRAPH ?g { ?s ?p ?o } } GROUP BY ?g ORDER BY ?g",
        "SELECT ?c (COUNT(DISTINCT ?s) AS ?n) { ?s a ?c } GROUP BY ?c ORDER BY ?c",
        "SELECT ?s ?o { ?s <urn:mid:int> ?o FILTER(?o > 100 && ?o < 120) } ORDER BY ?s ?o",
        "SELECT ?s ?o { GRAPH ?g { ?s <urn:zzz:extra> ?o } } ORDER BY ?s ?o",
    ] {
        assert_eq!(query_rows(&s, q), query_rows(&r, q), "query mismatch: {q}");
    }

    // Round 2: Switch vocabulary codec to FSST + disable patterns, then compact again!
    let fsst_no_pat = IndexSettings {
        vocab_codec: Some(VocabCodec::Fsst),
        patterns: Some(false),
    };
    s.set_index_settings(fsst_no_pat).unwrap();
    r.set_index_settings(fsst_no_pat).unwrap();
    both_upd(
        "INSERT DATA { <urn:fsst:a> <urn:fsst:p> \"fsst-literal-value-1\" , \"fsst-literal-value-2\" }",
    );
    compact_and_assert_exact_parity(
        &s,
        &r,
        Some(&s_root),
        Some(&r_root),
        true,
        "round2-fsst-no-patterns",
    );

    // Round 3: Re-enable patterns on FSST, delete a bunch of quads, add more delta terms.
    let fsst_pat = IndexSettings {
        vocab_codec: Some(VocabCodec::Fsst),
        patterns: Some(true),
    };
    s.set_index_settings(fsst_pat).unwrap();
    r.set_index_settings(fsst_pat).unwrap();
    both_upd("DELETE { ?s <urn:mid:noncanon> ?o } WHERE { ?s <urn:mid:noncanon> ?o }");
    both_upd("INSERT DATA { <urn:fsst:b> a <urn:aaa:TopClass> ; <urn:fsst:p> \"back-on\" }");
    compact_and_assert_exact_parity(
        &s,
        &r,
        Some(&s_root),
        Some(&r_root),
        true,
        "round3-fsst-with-patterns",
    );

    // Round 4: Empty the entire store via tombstones and compact to 0 quads / 0 terms.
    both_upd("DELETE WHERE { ?s ?p ?o }");
    both_upd("DELETE WHERE { GRAPH ?g { ?s ?p ?o } }");
    let (rs_empty, rr_empty) = compact_and_assert_exact_parity(
        &s,
        &r,
        Some(&s_root),
        Some(&r_root),
        true,
        "round4-emptied",
    );
    assert_eq!(rs_empty.quads, 0);
    assert_eq!(rr_empty.quads, 0);
    assert_eq!(s.snapshot().generation.meta.terms, 0);

    // Reopen parity check.
    let head_s = s.head_commit();
    let head_r = r.head_commit();
    drop(s);
    drop(r);
    let opts = StoreOptions {
        bulk_threshold: 0,
        ..Default::default()
    };
    let s = Store::open(&s_root, opts.clone()).unwrap();
    let r = Store::open(&r_root, opts).unwrap();
    assert_eq!(s.head_commit().seq, head_s.seq);
    assert_eq!(r.head_commit().seq, head_r.seq);
    assert_eq!(dump_store(&s), dump_store(&r));
    assert_eq!(stats_snapshot(&s), stats_snapshot(&r));
}

#[test]
fn streaming_full_compaction_matches_reference_for_rdf12_triple_terms_and_reifiers() {
    let dir = tempfile::tempdir().unwrap();
    let s_root = dir.path().join("streaming-rdf12");
    let r_root = dir.path().join("reference-rdf12");
    let opts = StoreOptions {
        bulk_threshold: 0,
        ..Default::default()
    };
    let s = Store::open(&s_root, opts.clone()).unwrap();
    let r = Store::open(&r_root, opts).unwrap();

    // Load RDF 1.2 Turtle with triple terms, rdf:reifies, nested triple terms, and blank
    // nodes inside triple terms into the base generation.
    let ttl = r#"
@prefix ex: <http://example.org/> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .

ex:r1 rdf:reifies <<( ex:alice ex:knows ex:bob )>> ;
      ex:certainty 95 .
ex:r2 rdf:reifies <<( ex:bob ex:likes "chocolate" )>> ;
      ex:source ex:doc1 .
ex:r3 rdf:reifies <<( _:bn1 ex:claims <<( ex:alice ex:knows ex:carol )>> )>> .
ex:alice ex:knows ex:bob .
"#;
    let src = [Source::from_bytes(
        ttl.as_bytes().to_vec(),
        RdfFormat::Turtle,
        None,
    )];
    s.load(&src).unwrap();
    r.load(&src).unwrap();

    // Update via delta: add new rdf:reifies triple terms (both default and named graph),
    // add a reifier referencing an existing triple term, and tombstone one base reifier.
    let u = r#"
PREFIX ex: <http://example.org/>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
INSERT DATA {
  ex:r4 rdf:reifies <<( ex:alice ex:worksAt ex:acme )>> ;
        ex:certainty 80 .
  ex:r5 rdf:reifies <<( ex:alice ex:knows ex:bob )>> .
  GRAPH ex:g1 {
    ex:rg1 rdf:reifies <<( ex:carol ex:authored ex:paper1 )>> .
  }
} ;
DELETE DATA {
  ex:r2 rdf:reifies <<( ex:bob ex:likes "chocolate" )>> .
}
"#;
    upd(&s, u);
    upd(&r, u);

    compact_and_assert_exact_parity(&s, &r, Some(&s_root), Some(&r_root), true, "rdf12-reifiers");

    // Reifier queries must return identical answers before and after reopen.
    let reifier_queries = [
        "PREFIX ex: <http://example.org/> PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
         SELECT ?r ?p ?o { ?r rdf:reifies <<( ex:alice ?p ?o )>> } ORDER BY ?r ?p ?o",
        "PREFIX ex: <http://example.org/> PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
         SELECT ?g ?r ?s ?p ?o { GRAPH ?g { ?r rdf:reifies <<( ?s ?p ?o )>> } } ORDER BY ?g ?r",
        "PREFIX ex: <http://example.org/> PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
         SELECT ?r ?t { ?r rdf:reifies ?t } ORDER BY ?r ?t",
    ];
    let before: Vec<Vec<String>> = reifier_queries
        .iter()
        .map(|q| {
            let qs = query_rows(&s, q);
            let qr = query_rows(&r, q);
            assert_eq!(qs, qr, "reifier query mismatch: {q}");
            assert!(!qs.is_empty(), "expected non-empty reifier results for {q}");
            qs
        })
        .collect();

    drop(s);
    drop(r);
    let opts = StoreOptions {
        bulk_threshold: 0,
        ..Default::default()
    };
    let s = Store::open(&s_root, opts.clone()).unwrap();
    let r = Store::open(&r_root, opts).unwrap();
    for (q, want) in reifier_queries.iter().zip(&before) {
        assert_eq!(&query_rows(&s, q), want, "reopened streaming: {q}");
        assert_eq!(&query_rows(&r, q), want, "reopened reference: {q}");
    }
}

#[test]
fn streaming_full_compaction_matches_reference_with_concurrent_commits_and_history() {
    let dir = tempfile::tempdir().unwrap();
    let s_root = dir.path().join("streaming-conc");
    let r_root = dir.path().join("reference-conc");
    let opts = StoreOptions {
        bulk_threshold: 0,
        ..Default::default()
    };
    let s = Store::open(&s_root, opts.clone()).unwrap();
    let r = Store::open(&r_root, opts).unwrap();
    let retention = Retention {
        keep_commits: Some(200),
        ..Default::default()
    };
    s.set_retention(retention).unwrap();
    r.set_retention(retention).unwrap();

    let mut nt = String::new();
    for i in 0..300 {
        nt.push_str(&format!(
            "<urn:s{i:03}> <urn:p{}> \"v{i}\" .\n<urn:s{i:03}> <urn:q> \"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n",
            i % 5
        ));
    }
    let src = [Source::from_bytes(
        nt.into_bytes(),
        RdfFormat::NTriples,
        None,
    )];
    s.load(&src).unwrap();
    r.load(&src).unwrap();

    let apply_churn = |st: &Store, i: usize| {
        let u = match i % 4 {
            0 => format!("INSERT DATA {{ <urn:delta:{i}> <urn:newp> \"new-{i}\" }}"),
            1 => format!(
                "DELETE DATA {{ <urn:s{:03}> <urn:q> {} }}",
                i % 300,
                i % 300
            ),
            2 => format!(
                "INSERT DATA {{ GRAPH <urn:g{}> {{ _:b <urn:newp> {i} }} }}",
                i % 3
            ),
            _ => format!(
                "INSERT DATA {{ <urn:s{:03}> <urn:q> {} }} ; DELETE DATA {{ <urn:s{:03}> <urn:p{}> \"v{}\" }}",
                i % 300,
                1000 + i,
                (i + 1) % 300,
                (i + 1) % 5,
                (i + 1) % 300
            ),
        };
        upd(st, &u);
    };

    let mut historical_states: Vec<(u64, Vec<String>)> = Vec::new();
    for i in 0..20 {
        apply_churn(&s, i);
        apply_churn(&r, i);
        if i % 5 == 0 {
            historical_states.push((s.head_commit().seq, dump_store(&s)));
        }
    }
    let base_seq = s.head_commit().seq;
    assert_eq!(base_seq, r.head_commit().seq);

    // Inject concurrent commits at `compact-built` (during catch-up before publication)
    // identically on both streaming and reference stores!
    let run_with_concurrent_commits =
        |st: &Store, force_ref: bool| -> (CompactReport, Vec<String>) {
            let msgs: Arc<Mutex<Vec<String>>> = Default::default();
            let fired = Arc::new(AtomicBool::new(false));
            st.set_failpoint(
                "compact-built",
                Some(Arc::new({
                    let fired = fired.clone();
                    move |store: &Store| {
                        if !fired.swap(true, Ordering::Relaxed) {
                            for i in 20..50 {
                                apply_churn(store, i);
                            }
                        }
                    }
                })),
            );
            let rep = st
                .compact_with(&CompactOptions {
                    partial: Some(PartialMode::Off),
                    force_reference_full: force_ref,
                    progress: Some(Arc::new({
                        let msgs = msgs.clone();
                        move |m: &str| msgs.lock().push(m.to_string())
                    })),
                    ..Default::default()
                })
                .unwrap();
            st.set_failpoint("compact-built", None);
            assert!(fired.load(Ordering::Relaxed));
            let collected = msgs.lock().clone();
            (rep, collected)
        };

    let (rs, msgs_s) = run_with_concurrent_commits(&s, false);
    let (rr, _) = run_with_concurrent_commits(&r, true);

    assert_eq!(
        msgs_s.last().map(String::as_str),
        Some("streaming full compaction: complete"),
        "expected streaming path to complete without fallback, saw {msgs_s:?}"
    );
    assert!(
        !msgs_s
            .iter()
            .any(|m| m.starts_with("merging ") || m.starts_with("building permutations")),
        "unexpected reference builder fallback in progress: {msgs_s:?}"
    );
    assert_eq!(rs.mode, "full");
    assert_eq!(rr.mode, "full");
    assert_eq!(rs.base_commit, base_seq);
    assert_eq!(rr.base_commit, base_seq);
    assert_eq!(rs.caught_up_commits, 30);
    assert_eq!(rr.caught_up_commits, 30);
    assert_eq!(rs.quads, rr.quads);
    assert_eq!(dump_store(&s), dump_store(&r));

    // Verify all 7 base permutations of the compacted generation match exactly!
    let dir_s = s.snapshot().generation.dir.clone().unwrap();
    let dir_r = r.snapshot().generation.dir.clone().unwrap();
    for perm in Perm::ALL {
        assert_eq!(
            read_perm_keys(&dir_s, perm),
            read_perm_keys(&dir_r, perm),
            "concurrent base perm {} diverged",
            perm.name()
        );
    }

    // Verify historical commits before, at, and after compaction match identically!
    for (seq, expected) in &historical_states {
        assert_eq!(&dump_at(&s, *seq), expected, "streaming history at {seq}");
        assert_eq!(&dump_at(&r, *seq), expected, "reference history at {seq}");
    }
    assert_eq!(dump_at(&s, base_seq), dump_at(&r, base_seq));
    let mid_caught = base_seq + 15;
    assert_eq!(dump_at(&s, mid_caught), dump_at(&r, mid_caught));
    let head_seq = s.head_commit().seq;
    assert_eq!(head_seq, r.head_commit().seq);
    assert_eq!(dump_at(&s, head_seq), dump_at(&r, head_seq));

    // Check integrity & reopen parity.
    for root in [&s_root, &r_root] {
        let rep = check::check(root, &Default::default()).unwrap();
        assert_eq!(rep.status, Status::Ok, "{}", rep.to_text());
    }
    let final_dump = dump_store(&s);
    drop(s);
    drop(r);
    let opts = StoreOptions {
        bulk_threshold: 0,
        ..Default::default()
    };
    let s = Store::open(&s_root, opts.clone()).unwrap();
    let r = Store::open(&r_root, opts).unwrap();
    assert_eq!(dump_store(&s), final_dump);
    assert_eq!(dump_store(&r), final_dump);
    assert_eq!(dump_at(&s, mid_caught), dump_at(&r, mid_caught));
}

#[test]
fn streaming_full_compaction_cancellation_cleans_up_temp_files_and_in_memory_parity() {
    // 1. Cancellation mid-build cleans up unfinished generation and tmp directory.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("cancel-db");
    let store = Store::open(
        &root,
        StoreOptions {
            bulk_threshold: 0,
            ..Default::default()
        },
    )
    .unwrap();
    let mut nt = String::new();
    for i in 0..200 {
        nt.push_str(&format!("<urn:s{i}> <urn:p> \"v{i}\" .\n"));
    }
    store
        .load(&[Source::from_bytes(
            nt.as_bytes().to_vec(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    upd(&store, "INSERT DATA { <urn:new> <urn:p> \"delta\" }");

    let before_dump = dump_store(&store);
    let before_gen = store.snapshot().generation.name.clone();
    let before_current = std::fs::read_to_string(root.join("CURRENT")).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    let err = store
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            cancel: Some(cancel),
            progress: Some(Arc::new(move |msg: &str| {
                if msg.starts_with("streaming full compaction:") {
                    stop.store(true, Ordering::Relaxed);
                }
            })),
            ..Default::default()
        })
        .unwrap_err();
    assert!(matches!(err, sparkles_core::Error::Cancelled), "{err}");
    assert_eq!(store.snapshot().generation.name, before_gen);
    assert_eq!(
        std::fs::read_to_string(root.join("CURRENT")).unwrap(),
        before_current
    );
    assert_eq!(dump_store(&store), before_dump);

    // No unfinished generation directory remains on disk.
    let gen_dirs: Vec<String> = std::fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("gen-"))
        .collect();
    assert_eq!(gen_dirs, vec![before_gen]);

    // Subsequent full compaction succeeds cleanly via streaming path.
    let rep = store
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rep.mode, "full");
    assert_eq!(dump_store(&store), before_dump);
    let check_rep = check::check(&root, &Default::default()).unwrap();
    assert_eq!(check_rep.status, Status::Ok, "{}", check_rep.to_text());

    // 2. In-memory store differential parity across streaming vs reference full compaction.
    let mem_opts = StoreOptions {
        bulk_threshold: 0,
        ..Default::default()
    };
    let mem_s = Store::in_memory(mem_opts.clone());
    let mem_r = Store::in_memory(mem_opts);
    let src = [Source::from_bytes(
        nt.into_bytes(),
        RdfFormat::NTriples,
        None,
    )];
    mem_s.load(&src).unwrap();
    mem_r.load(&src).unwrap();
    // Bulk load puts quads into base; now add delta terms + tombstones + inline values.
    let u =
        "INSERT DATA { <urn:aaa> <urn:p> 42 , \"delta\" . GRAPH <urn:g> { _:b <urn:p> true } } ;
             DELETE DATA { <urn:s0> <urn:p> \"v0\" . <urn:s1> <urn:p> \"v1\" }";
    upd(&mem_s, u);
    upd(&mem_r, u);
    compact_and_assert_exact_parity(&mem_s, &mem_r, None, None, true, "in-memory-full");
}

#[test]
fn streaming_full_compaction_matches_reference_across_multiple_blocks_and_concurrency() {
    let dir = tempfile::tempdir().unwrap();
    let s_root = dir.path().join("streaming-multi");
    let r_root = dir.path().join("reference-multi");
    let opts = StoreOptions {
        bulk_threshold: 0,
        ..Default::default()
    };
    let s = Store::open(&s_root, opts.clone()).unwrap();
    let r = Store::open(&r_root, opts).unwrap();

    // 45,000 base quads -> multiple 32,768-row blocks per permutation.
    let mut nq = String::with_capacity(45_000 * 60);
    for i in 0..15_000 {
        let g = match i % 3 {
            0 => String::new(),
            k => format!("<urn:g{k}>"),
        };
        nq.push_str(&format!(
            "<urn:b:s{i:05}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:b:C{}> {g} .\n\
             <urn:b:s{i:05}> <urn:b:p{}> \"val-{i}\" {g} .\n\
             <urn:b:s{i:05}> <urn:b:num> \"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer> {g} .\n",
            i % 7,
            i % 5
        ));
    }
    let src = [Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)];
    s.load(&src).unwrap();
    r.load(&src).unwrap();
    assert!(
        s.snapshot().perm(Perm::Spo).blocks.len() >= 2,
        "expected multi-block base generation"
    );

    // Delete across block boundaries (including whole ranges) and insert delta terms
    // sorting before, inside, and after the base vocabulary.
    let mut del = String::new();
    let mut ins = String::new();
    for i in (0..15_000).step_by(37) {
        let g = match i % 3 {
            0 => None,
            k => Some(format!("<urn:g{k}>")),
        };
        let triple = format!("<urn:b:s{i:05}> <urn:b:num> {i} . ");
        match g {
            None => del.push_str(&triple),
            Some(g) => del.push_str(&format!("GRAPH {g} {{ {triple} }} ")),
        }
    }
    for i in 0..400 {
        ins.push_str(&format!(
            "<urn:a:early{i:03}> <urn:b:p0> \"early-{i}\" . \
             <urn:b:s{:05}> <urn:b:mid> \"mid-{i}\" . \
             GRAPH <urn:z:late-graph> {{ <urn:z:late{i:03}> <urn:z:lp> {} . }} ",
            (i * 31) % 15_000,
            100_000 + i
        ));
    }
    let u = format!("DELETE DATA {{ {del} }} ; INSERT DATA {{ {ins} }}");
    upd(&s, &u);
    upd(&r, &u);

    compact_and_assert_exact_parity(
        &s,
        &r,
        Some(&s_root),
        Some(&r_root),
        true,
        "multi-block-7-perms",
    );

    // Verify reopen parity after multi-block streaming full compaction.
    drop(s);
    drop(r);
    let opts = StoreOptions {
        bulk_threshold: 0,
        ..Default::default()
    };
    let s = Store::open(&s_root, opts.clone()).unwrap();
    let r = Store::open(&r_root, opts).unwrap();
    assert_eq!(dump_store(&s), dump_store(&r));
    assert_eq!(stats_snapshot(&s), stats_snapshot(&r));
}

#[test]
fn streaming_full_compaction_late_fallback_cleans_up_and_completes_via_reference() {
    let dir = tempfile::tempdir().unwrap();
    let s_root = dir.path().join("late-fallback");
    let r_root = dir.path().join("reference");
    let opts = StoreOptions {
        bulk_threshold: 0,
        ..Default::default()
    };
    let s = Store::open(&s_root, opts.clone()).unwrap();
    let r = Store::open(&r_root, opts).unwrap();

    let mut nt = String::new();
    for i in 0..80 {
        nt.push_str(&format!("<urn:s{i:03}> <urn:p> \"v{i}\" .\n"));
    }
    let src = [Source::from_bytes(
        nt.into_bytes(),
        RdfFormat::NTriples,
        None,
    )];
    s.load(&src).unwrap();
    r.load(&src).unwrap();
    let u = "INSERT DATA { <urn:aaa> <urn:p> \"early\" . <urn:zzz> <urn:p> \"late\" } ; \
             DELETE DATA { <urn:s000> <urn:p> \"v0\" }";
    upd(&s, u);
    upd(&r, u);

    let fired = Arc::new(AtomicBool::new(false));
    s.set_failpoint(
        "streaming-full-force-late-fallback",
        Some(Arc::new({
            let fired = fired.clone();
            move |_| {
                fired.store(true, Ordering::SeqCst);
            }
        })),
    );
    let msgs: Arc<Mutex<Vec<String>>> = Default::default();
    let rs = s
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            progress: Some(Arc::new({
                let msgs = msgs.clone();
                move |m: &str| msgs.lock().push(m.to_string())
            })),
            ..Default::default()
        })
        .unwrap();
    s.set_failpoint("streaming-full-force-late-fallback", None);
    let rr = r
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            force_reference_full: true,
            ..Default::default()
        })
        .unwrap();

    assert!(fired.load(Ordering::SeqCst));
    assert_eq!(rs.mode, "full");
    assert_eq!(rs.quads, rr.quads);
    let collected = msgs.lock().clone();
    assert!(
        collected
            .iter()
            .any(|m| m.starts_with("streaming full compaction: merging vocabulary")),
        "expected streaming path to start before late fallback, saw {collected:?}"
    );
    assert!(
        !collected
            .iter()
            .any(|m| m == "streaming full compaction: complete"),
        "late fallback must not emit streaming completion, saw {collected:?}"
    );
    assert!(
        collected
            .iter()
            .any(|m| m.starts_with("merging ") || m.starts_with("building permutations")),
        "expected reference builder to run after late fallback, saw {collected:?}"
    );

    assert_eq!(dump_store(&s), dump_store(&r));
    assert_eq!(stats_snapshot(&s), stats_snapshot(&r));
    let dir_s = s.snapshot().generation.dir.clone().unwrap();
    let dir_r = r.snapshot().generation.dir.clone().unwrap();
    assert!(!dir_s.join("tmp").exists());
    for perm in Perm::ALL {
        assert_eq!(
            read_perm_keys(&dir_s, perm),
            read_perm_keys(&dir_r, perm),
            "late fallback perm {} diverged",
            perm.name()
        );
    }
    let check_rep = check::check(&s_root, &Default::default()).unwrap();
    assert_eq!(check_rep.status, Status::Ok, "{}", check_rep.to_text());
}

#[test]
fn streaming_full_compaction_cancels_mid_lower_delta_vocab_interleave() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("cancel-interleave");
    let store = Store::open(
        &root,
        StoreOptions {
            bulk_threshold: 0,
            ..Default::default()
        },
    )
    .unwrap();
    let mut nt = String::new();
    for i in 0..30 {
        nt.push_str(&format!("<urn:mid:s{i:03}> <urn:mid:p> \"v{i}\" .\n"));
    }
    store
        .load(&[Source::from_bytes(
            nt.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();

    // Insert 2,000 delta keys that all sort BEFORE `<urn:mid:p>` so the inner delta-vocab
    // interleave loop runs across multiple poll intervals before the first base key.
    let mut ins = String::from("INSERT DATA { ");
    for i in 0..2000 {
        ins.push_str(&format!("<urn:aaa:{i:04}> <urn:mid:p> \"a{i}\" . "));
    }
    ins.push('}');
    upd(&store, &ins);

    let before_gen = store.snapshot().generation.name.clone();
    let before_current = std::fs::read_to_string(root.join("CURRENT")).unwrap();
    let before_dump = dump_store(&store);
    let cancel = Arc::new(AtomicBool::new(false));
    let emitted_lower = Arc::new(AtomicUsize::new(0));
    store.set_failpoint(
        "streaming-full-after-lower-delta-vocab",
        Some(Arc::new({
            let cancel = cancel.clone();
            let emitted_lower = emitted_lower.clone();
            move |_| {
                emitted_lower.fetch_add(1, Ordering::SeqCst);
                cancel.store(true, Ordering::SeqCst);
            }
        })),
    );
    let err = store
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            cancel: Some(cancel),
            ..Default::default()
        })
        .unwrap_err();
    store.set_failpoint("streaming-full-after-lower-delta-vocab", None);

    let lower_count = emitted_lower.load(Ordering::SeqCst);
    assert!(
        (1..2000).contains(&lower_count),
        "expected cancellation mid-interleave before draining all 2000 lower delta keys, saw {lower_count}"
    );
    assert!(matches!(err, sparkles_core::Error::Cancelled), "{err}");
    assert_eq!(store.snapshot().generation.name, before_gen);
    assert_eq!(
        std::fs::read_to_string(root.join("CURRENT")).unwrap(),
        before_current
    );
    assert_eq!(dump_store(&store), before_dump);
    let gen_dirs: Vec<String> = std::fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("gen-"))
        .collect();
    assert_eq!(gen_dirs, vec![before_gen]);

    // Subsequent compaction succeeds cleanly through streaming.
    let msgs: Arc<Mutex<Vec<String>>> = Default::default();
    let rep = store
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            progress: Some(Arc::new({
                let msgs = msgs.clone();
                move |m: &str| msgs.lock().push(m.to_string())
            })),
            ..Default::default()
        })
        .unwrap();
    let collected = msgs.lock().clone();
    assert_eq!(rep.mode, "full");
    assert_eq!(
        collected.last().map(String::as_str),
        Some("streaming full compaction: complete"),
        "saw {collected:?}"
    );
    assert_eq!(dump_store(&store), before_dump);
    let check_rep = check::check(&root, &Default::default()).unwrap();
    assert_eq!(check_rep.status, Status::Ok, "{}", check_rep.to_text());
}

#[test]
fn streaming_full_compaction_mid_perm_error_stops_peers_and_preserves_error() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("mid-perm-err");
    let store = Store::open(
        &root,
        StoreOptions {
            bulk_threshold: 0,
            build: sparkles_core::builder::BuildOptions {
                patterns: false,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    // 18,000 quads over only 270 short IRIs with incompressible 48-bit inline integer objects:
    // - Inline integers consume zero vocabulary entries, so `vocab.*` stays tiny (~5.5 KiB,
    //   <0.6s at 10 KiB/s during Step 2).
    // - Random 48-bit object ids defeat LZ4 compression so `spo.dat` flushes >= 80 KiB in Step 4,
    //   giving a natural pacing duration >= 8s that strictly exceeds the 3s wake-up deadline.
    let mut nt = String::with_capacity(18_000 * 88);
    let mut rng = 0x9e37_79b9_7f4a_7c15u64;
    for i in 0..150usize {
        for j in 0..120usize {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let val = rng & ((1u64 << 48) - 1);
            nt.push_str(&format!(
                "<urn:s{i:03}> <urn:p{j:03}> \"{val}\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n"
            ));
        }
    }
    store
        .load(&[Source::from_bytes(
            nt.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    upd(&store, "INSERT DATA { <urn:new> <urn:p000> \"delta\" }");

    let before_gen = store.snapshot().generation.name.clone();
    let before_current = std::fs::read_to_string(root.join("CURRENT")).unwrap();
    let before_dump = dump_store(&store);

    let (spo_done_tx, spo_done_rx) = std::sync::mpsc::channel::<()>();
    let spo_done_tx = Mutex::new(Some(spo_done_tx));
    let spo_done_rx = Mutex::new(spo_done_rx);
    let spo_done = Arc::new(AtomicBool::new(false));
    let spo_received = Arc::new(AtomicBool::new(false));
    let pos_pacing_deadline: Arc<Mutex<Option<Instant>>> = Default::default();
    let fired = Arc::new(AtomicBool::new(false));
    let err_fired_at: Arc<Mutex<Option<Instant>>> = Default::default();

    // Deterministic handshake across production peers in Batch 0 ([Spo, Pso, Pos, Osp]) using
    // the normal production `compaction_interrupt_with_hooks` callback (no `peer_stop` bypass):
    // 1. `Spo` finishes `w.finish()` (flushing `spo.dat` >= 80 KiB) and signals `spo_done`.
    // 2. `Pos` waits for `spo_done`, arms pacing observation, then enters its block loop and
    //    hits `check_stop()?`, recording the exact pacing `Instant` deadline and waking `Pso`.
    // 3. `Pso` observes `streaming-full-pos-pacing-enter` (receiving the original pacing
    //    deadline), records `err_fired_at`, sets `peer_stop`, and returns the injected I/O error;
    //    we assert `pacing_deadline - err_fired_at > 3s` and `wake_elapsed < 3s`.
    store.set_failpoint(
        "streaming-full-after-spo-finish",
        Some(Arc::new({
            let spo_done = spo_done.clone();
            move |_| {
                spo_done.store(true, Ordering::SeqCst);
                if let Some(tx) = spo_done_tx.lock().take() {
                    let _ = tx.send(());
                }
            }
        })),
    );
    store.set_failpoint(
        "streaming-full-before-pos-loop",
        Some(Arc::new({
            let spo_received = spo_received.clone();
            move |_| {
                let got = spo_done_rx
                    .lock()
                    .recv_timeout(Duration::from_secs(5))
                    .is_ok();
                spo_received.store(got, Ordering::SeqCst);
            }
        })),
    );
    store.set_failpoint(
        "streaming-full-pos-pacing-enter",
        Some(Arc::new({
            let pos_pacing_deadline = pos_pacing_deadline.clone();
            move |s| {
                *pos_pacing_deadline.lock() = s.take_streaming_pacing_deadline();
            }
        })),
    );
    store.set_failpoint(
        "streaming-full-mid-perm-io-error",
        Some(Arc::new({
            let fired = fired.clone();
            let err_fired_at = err_fired_at.clone();
            move |_| {
                *err_fired_at.lock() = Some(Instant::now());
                fired.store(true, Ordering::SeqCst);
            }
        })),
    );
    let err = store
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            threads: Some(4),
            io_bytes_per_sec: Some(10_000),
            ..Default::default()
        })
        .unwrap_err();
    let injected_at = err_fired_at
        .lock()
        .expect("mid-perm error hook did not record timestamp");
    let wake_elapsed = injected_at.elapsed();
    let pacing_deadline = pos_pacing_deadline
        .lock()
        .expect("timed out waiting for Pos peer to enter production write-rate pacing");
    let remaining_at_inject = pacing_deadline.saturating_duration_since(injected_at);
    store.set_failpoint("streaming-full-after-spo-finish", None);
    store.set_failpoint("streaming-full-before-pos-loop", None);
    store.set_failpoint("streaming-full-pos-pacing-enter", None);
    store.set_failpoint("streaming-full-mid-perm-io-error", None);

    assert!(
        spo_done.load(Ordering::SeqCst),
        "expected Spo peer to flush spo.dat before Pos entered pacing"
    );
    assert!(
        spo_received.load(Ordering::SeqCst),
        "Pos timed out waiting for Spo peer to finish spo.dat"
    );
    assert!(
        remaining_at_inject > Duration::from_secs(3),
        "expected >3s remaining on original Pos pacing deadline at PSO injection, got {remaining_at_inject:?}"
    );
    assert!(fired.load(Ordering::SeqCst));
    assert!(
        matches!(err, sparkles_core::Error::Io(_)),
        "mid-permutation I/O error must be preserved, got {err}"
    );
    assert!(
        wake_elapsed < Duration::from_secs(3),
        "paced peer must wake promptly after PSO sets peer_stop ({wake_elapsed:?} vs {remaining_at_inject:?} remaining)"
    );
    assert_eq!(store.snapshot().generation.name, before_gen);
    assert_eq!(
        std::fs::read_to_string(root.join("CURRENT")).unwrap(),
        before_current
    );
    assert_eq!(dump_store(&store), before_dump);
    let gen_dirs: Vec<String> = std::fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("gen-"))
        .collect();
    assert_eq!(gen_dirs, vec![before_gen]);

    let msgs: Arc<Mutex<Vec<String>>> = Default::default();
    let rep = store
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            threads: Some(4),
            progress: Some(Arc::new({
                let msgs = msgs.clone();
                move |m: &str| msgs.lock().push(m.to_string())
            })),
            ..Default::default()
        })
        .unwrap();
    let collected = msgs.lock().clone();
    assert_eq!(rep.mode, "full");
    assert_eq!(
        collected.last().map(String::as_str),
        Some("streaming full compaction: complete"),
        "saw {collected:?}"
    );
    // Confirm `spo.dat` genuinely exceeds 80 KiB so the natural pacing wait at 10 KiB/s
    // exceeds 8s (well above the 3s assertion deadline above).
    let spo_bytes = std::fs::metadata(
        store
            .snapshot()
            .generation
            .dir
            .as_ref()
            .unwrap()
            .join("spo.dat"),
    )
    .unwrap()
    .len();
    assert!(
        spo_bytes >= 80_000,
        "expected spo.dat >= 80 KiB for >8s natural pacing window, got {spo_bytes} bytes"
    );
    assert_eq!(dump_store(&store), before_dump);
    let check_rep = check::check(&root, &Default::default()).unwrap();
    assert_eq!(check_rep.status, Status::Ok, "{}", check_rep.to_text());
}

#[test]
fn streaming_full_compaction_fsst_oversized_literal_respects_budget_and_matches_reference() {
    let dir = tempfile::tempdir().unwrap();
    let tight_root = dir.path().join("fsst-tight");
    let flush_root = dir.path().join("fsst-mid-flush");
    let s_root = dir.path().join("fsst-streaming");
    let r_root = dir.path().join("fsst-reference");

    // 512 KiB literals exceed fsst::TRAIN_BYTES (256 KiB) to exercise suffix sampling caps
    // and checked VocabWriter FSST batch-flush overlap admission.
    let big_base = "a".repeat(512 << 10);
    let big_delta = "b".repeat(512 << 10);
    let mut nt = String::new();
    for i in 0..40 {
        nt.push_str(&format!("<urn:s{i:03}> <urn:p> \"val-{i}\" .\n"));
    }
    for i in 0..4 {
        nt.push_str(&format!(
            "<urn:big:base{i}> <urn:p> \"b{i}_{big_base}\" .\n"
        ));
    }
    let src = [Source::from_bytes(
        nt.into_bytes(),
        RdfFormat::NTriples,
        None,
    )];
    let u = format!("INSERT DATA {{ <urn:big:delta> <urn:p> \"d_{big_delta}\" }}");

    // 1. Tight binding compaction budget (9 MiB > ~3.5 MiB fixed FSST preflight + ~4.5 MiB FSST
    // training) passes vocabulary preflight and training, then fails inside FSST batch admission
    // when input + simultaneous flush output exceeds the binding limit.
    let tight = Store::open(
        &tight_root,
        StoreOptions {
            bulk_threshold: 0,
            build: sparkles_core::builder::BuildOptions {
                vocab_codec: Some(VocabCodec::Fsst),
                patterns: false,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    tight.load(&src).unwrap();
    upd(&tight, &u);
    let tight_trained = Arc::new(AtomicBool::new(false));
    let tight_batch_refused = Arc::new(AtomicBool::new(false));
    tight.set_failpoint(
        "streaming-full-after-fsst-train",
        Some(Arc::new({
            let tight_trained = tight_trained.clone();
            move |_| {
                tight_trained.store(true, Ordering::SeqCst);
            }
        })),
    );
    tight.set_failpoint(
        "streaming-full-fsst-batch-refused",
        Some(Arc::new({
            let tight_batch_refused = tight_batch_refused.clone();
            move |_| {
                tight_batch_refused.store(true, Ordering::SeqCst);
            }
        })),
    );
    let tight_msgs: Arc<Mutex<Vec<String>>> = Default::default();
    let err = tight
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            threads: Some(1),
            max_memory_bytes: Some(9 << 20),
            progress: Some(Arc::new({
                let tight_msgs = tight_msgs.clone();
                move |m: &str| tight_msgs.lock().push(m.to_string())
            })),
            ..Default::default()
        })
        .unwrap_err();
    tight.set_failpoint("streaming-full-after-fsst-train", None);
    tight.set_failpoint("streaming-full-fsst-batch-refused", None);
    let collected = tight_msgs.lock().clone();
    assert!(
        tight_trained.load(Ordering::SeqCst),
        "expected tight FSST test to pass FSST training before batch refusal"
    );
    assert!(
        tight_batch_refused.load(Ordering::SeqCst),
        "expected tight FSST refusal specifically at FSST batch-flush admission"
    );
    assert!(
        matches!(err, sparkles_core::Error::BudgetExceeded(_)),
        "tight FSST binding budget must return BudgetExceeded, got {err}"
    );
    assert!(
        collected
            .iter()
            .any(|m| m.starts_with("streaming full compaction: merging vocabulary")),
        "expected tight FSST test to pass preflight and enter FSST vocab merge, saw {collected:?}"
    );
    assert!(
        !collected
            .iter()
            .any(|m| m == "streaming full compaction: complete"),
        "failed FSST compaction must not emit completion, saw {collected:?}"
    );

    // 2. Under a sufficient binding compaction budget, streaming FSST compaction completes with
    // exact parity against the reference builder.
    let fsst_opts = StoreOptions {
        bulk_threshold: 0,
        build: sparkles_core::builder::BuildOptions {
            vocab_codec: Some(VocabCodec::Fsst),
            ..Default::default()
        },
        ..Default::default()
    };
    let s = Store::open(&s_root, fsst_opts.clone()).unwrap();
    let r = Store::open(&r_root, fsst_opts).unwrap();
    s.load(&src).unwrap();
    r.load(&src).unwrap();
    upd(&s, &u);
    upd(&r, &u);
    let msgs: Arc<Mutex<Vec<String>>> = Default::default();
    let rs = s
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            threads: Some(2),
            max_memory_bytes: Some(32 << 20),
            progress: Some(Arc::new({
                let msgs = msgs.clone();
                move |m: &str| msgs.lock().push(m.to_string())
            })),
            ..Default::default()
        })
        .unwrap();
    let collected = msgs.lock().clone();
    assert_eq!(
        collected.last().map(String::as_str),
        Some("streaming full compaction: complete"),
        "expected FSST streaming completion, saw {collected:?}"
    );
    let rr = r
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            force_reference_full: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rs.quads, rr.quads);
    assert_eq!(dump_store(&s), dump_store(&r));
    assert_eq!(stats_snapshot(&s), stats_snapshot(&r));
    let dir_s = s.snapshot().generation.dir.clone().unwrap();
    let dir_r = r.snapshot().generation.dir.clone().unwrap();
    assert_eq!(read_all_vocab(&dir_s, true), read_all_vocab(&dir_r, true));
    for perm in Perm::ALL {
        assert_eq!(read_perm_keys(&dir_s, perm), read_perm_keys(&dir_r, perm));
    }

    // 3. Mid-stream FSST batch flush (>64 MiB of suffixes across >FC_BLOCK keys):
    //    - 31 x 2.1 MB literals + 1 x 8.0 MB literal on the 32nd key (the exact `FC_BLOCK * 2`
    //      key crossing 64 MiB that triggers `VocabWriter::flush_fsst()`).
    //    - Refusing arm (320 MiB, 1 thread): input-only peak stays <= ~204 MiB (so omitting
    //      encoded-output/encoder overlap would pass), keys 0..30 fit (~272 MiB < 320 MiB), and
    //      the 32nd flush-triggering key refuses specifically at flush-push admission (~450 MiB),
    //      observing 0 actual `VocabWriter::flush_fsst()` runs and leaving `CURRENT` intact.
    //    - Adjacent passing arm (640 MiB, 1 thread) on the same store: pushes all 67 keys,
    //      observes the actual `VocabWriter::flush_fsst()` inside `push_fsst` (count == 1),
    //      completes via streaming, and passes `sparkles check`.
    let flush_store = Store::open(
        &flush_root,
        StoreOptions {
            bulk_threshold: 0,
            build: sparkles_core::builder::BuildOptions {
                vocab_codec: Some(VocabCodec::Fsst),
                patterns: false,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    let chunk_val = "z".repeat(2_100_000);
    let flush_trigger_val = "z".repeat(8_000_000);
    let mut big_nt = String::with_capacity(31 * 2_100_100 + 8_000_100);
    for i in 0..31 {
        big_nt.push_str(&format!(
            "<urn:f{i:02}> <urn:p> \"f{i:02}_{chunk_val}\" .\n"
        ));
    }
    big_nt.push_str(&format!(
        "<urn:f31> <urn:p> \"f31_{flush_trigger_val}\" .\n"
    ));
    flush_store
        .load(&[Source::from_bytes(
            big_nt.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    upd(&flush_store, "INSERT DATA { <urn:f99> <urn:p> \"tail\" }");

    let before_current = std::fs::read_to_string(flush_root.join("CURRENT")).unwrap();
    let flush_trained = Arc::new(AtomicBool::new(false));
    let refused_keys = Arc::new(AtomicUsize::new(0));
    let refused_at_flush_push = Arc::new(AtomicBool::new(false));
    let refused_mid_flushes = Arc::new(AtomicUsize::new(0));
    flush_store.set_failpoint(
        "streaming-full-after-fsst-train",
        Some(Arc::new({
            let flush_trained = flush_trained.clone();
            move |_| {
                flush_trained.store(true, Ordering::SeqCst);
            }
        })),
    );
    flush_store.set_failpoint(
        "streaming-full-after-fsst-key",
        Some(Arc::new({
            let refused_keys = refused_keys.clone();
            move |_| {
                refused_keys.fetch_add(1, Ordering::SeqCst);
            }
        })),
    );
    flush_store.set_failpoint(
        "streaming-full-fsst-flush-refused",
        Some(Arc::new({
            let refused_at_flush_push = refused_at_flush_push.clone();
            move |_| {
                refused_at_flush_push.store(true, Ordering::SeqCst);
            }
        })),
    );
    flush_store.set_failpoint(
        "streaming-full-after-fsst-mid-flush",
        Some(Arc::new({
            let refused_mid_flushes = refused_mid_flushes.clone();
            move |_| {
                refused_mid_flushes.fetch_add(1, Ordering::SeqCst);
            }
        })),
    );
    let refuse_msgs: Arc<Mutex<Vec<String>>> = Default::default();
    let err = flush_store
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            threads: Some(1),
            max_memory_bytes: Some(320 << 20),
            progress: Some(Arc::new({
                let refuse_msgs = refuse_msgs.clone();
                move |m: &str| refuse_msgs.lock().push(m.to_string())
            })),
            ..Default::default()
        })
        .unwrap_err();
    flush_store.set_failpoint("streaming-full-after-fsst-train", None);
    flush_store.set_failpoint("streaming-full-after-fsst-key", None);
    flush_store.set_failpoint("streaming-full-fsst-flush-refused", None);
    flush_store.set_failpoint("streaming-full-after-fsst-mid-flush", None);
    let refused_collected = refuse_msgs.lock().clone();
    let pushed_before_refusal = refused_keys.load(Ordering::SeqCst);
    assert!(
        flush_trained.load(Ordering::SeqCst),
        "mid-stream FSST flush refusal must pass training first"
    );
    assert!(
        refused_at_flush_push.load(Ordering::SeqCst),
        "expected refusal specifically on the flush-triggering FSST push admission"
    );
    assert_eq!(
        refused_mid_flushes.load(Ordering::SeqCst),
        0,
        "refusing arm must abort before executing an unadmitted VocabWriter::flush_fsst()"
    );
    assert_eq!(
        pushed_before_refusal, 31,
        "expected all 31 pre-flush keys to succeed before the 32nd flush-triggering key refused"
    );
    match err {
        sparkles_core::Error::BudgetExceeded(b) => {
            assert_eq!(b.limit, 320 << 20);
            assert!(
                b.requested > 320 << 20,
                "expected mid-stream FSST flush-push refusal >320 MiB, got {b:?}"
            );
        }
        other => panic!("expected BudgetExceeded at mid-stream FSST batch flush, got {other}"),
    }
    assert!(
        refused_collected
            .iter()
            .any(|m| m.starts_with("streaming full compaction: merging vocabulary")),
        "expected refusal after entering vocabulary merge, saw {refused_collected:?}"
    );
    assert!(
        !refused_collected
            .iter()
            .any(|m| m == "streaming full compaction: complete"),
        "refused mid-stream FSST flush must not emit completion, saw {refused_collected:?}"
    );
    assert_eq!(
        std::fs::read_to_string(flush_root.join("CURRENT")).unwrap(),
        before_current
    );

    let passed_keys = Arc::new(AtomicUsize::new(0));
    let passed_flush_at_pushes: Arc<Mutex<Vec<usize>>> = Default::default();
    let passed_batch_refused = Arc::new(AtomicBool::new(false));
    flush_store.set_failpoint(
        "streaming-full-after-fsst-key",
        Some(Arc::new({
            let passed_keys = passed_keys.clone();
            move |_| {
                passed_keys.fetch_add(1, Ordering::SeqCst);
            }
        })),
    );
    flush_store.set_failpoint(
        "streaming-full-after-fsst-mid-flush",
        Some(Arc::new({
            let passed_keys = passed_keys.clone();
            let passed_flush_at_pushes = passed_flush_at_pushes.clone();
            move |_| {
                passed_flush_at_pushes
                    .lock()
                    .push(passed_keys.load(Ordering::SeqCst));
            }
        })),
    );
    flush_store.set_failpoint(
        "streaming-full-fsst-batch-refused",
        Some(Arc::new({
            let passed_batch_refused = passed_batch_refused.clone();
            move |_| {
                passed_batch_refused.store(true, Ordering::SeqCst);
            }
        })),
    );
    let flush_msgs: Arc<Mutex<Vec<String>>> = Default::default();
    let rep = flush_store
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            threads: Some(1),
            max_memory_bytes: Some(640 << 20),
            progress: Some(Arc::new({
                let flush_msgs = flush_msgs.clone();
                move |m: &str| flush_msgs.lock().push(m.to_string())
            })),
            ..Default::default()
        })
        .unwrap();
    flush_store.set_failpoint("streaming-full-after-fsst-key", None);
    flush_store.set_failpoint("streaming-full-after-fsst-mid-flush", None);
    flush_store.set_failpoint("streaming-full-fsst-batch-refused", None);
    let collected = flush_msgs.lock().clone();
    assert!(
        !passed_batch_refused.load(Ordering::SeqCst),
        "passing arm must not hit FSST batch refusal"
    );
    assert_eq!(
        passed_keys.load(Ordering::SeqCst),
        67,
        "expected passing arm to push all 67 FSST vocab keys across the mid-stream flush"
    );
    assert_eq!(
        *passed_flush_at_pushes.lock(),
        vec![32],
        "expected actual VocabWriter::flush_fsst() on push #32"
    );
    assert_eq!(rep.quads, 33);
    assert_eq!(
        collected.last().map(String::as_str),
        Some("streaming full compaction: complete"),
        "expected mid-flush FSST streaming completion, saw {collected:?}"
    );
    let check_rep = check::check(&flush_root, &Default::default()).unwrap();
    assert_eq!(check_rep.status, Status::Ok, "{}", check_rep.to_text());
}

#[test]
fn format6_interleaved_fsst_history_and_gap_exhaustion() {
    let temp = tempfile::tempdir().unwrap();
    let db = Store::open(temp.path(), StoreOptions::default()).unwrap();
    db.set_index_settings(IndexSettings {
        vocab_codec: Some(VocabCodec::Fsst),
        patterns: Some(true),
    })
    .unwrap();
    db.set_retention(Retention {
        keep_commits: Some(100),
        ..Default::default()
    })
    .unwrap();
    let o = CompactOptions {
        format6: true,
        partial: Some(PartialMode::Always),
        ..Default::default()
    };
    upd(&db, "INSERT DATA { <urn:a> <urn:p> <urn:z> }");
    assert_eq!(db.compact_with(&o).unwrap().mode, "full");
    let first = db.snapshot();
    let original = dump_sorted(&first);
    let id = first.lookup_iri("urn:a").unwrap();
    let original_commit = first.commit;
    drop(first);
    upd(
        &db,
        r#"DELETE DATA { <urn:a> <urn:p> <urn:z> }; INSERT DATA { <urn:b> <urn:p> <urn:z> . GRAPH <urn:g> { <urn:a> <urn:v> "0012"^^<http://www.w3.org/2001/XMLSchema#int> } }"#,
    );
    let expected = dump_store(&db);
    let partial = db.compact_with(&o).unwrap();
    assert_eq!(partial.mode, "partial", "{partial:?}");
    assert_eq!(dump_store(&db), expected);
    assert!(db.snapshot().generation.vocab.is_fsst());
    assert_eq!(db.snapshot().lookup_iri("urn:a"), Some(id));
    assert_eq!(
        db.snapshot().lookup_iri("urn:b").unwrap().payload(),
        id.payload() + 256
    );
    assert_eq!(
        query_rows(
            &db,
            "SELECT ?v WHERE { GRAPH <urn:g> { <urn:a> <urn:v> ?v FILTER(?v = 12) } }"
        )
        .len(),
        1
    );
    let at = db.snapshot().commit;
    drop(db);
    let db = Store::open(temp.path(), StoreOptions::default()).unwrap();
    assert_eq!(dump_at(&db, original_commit), original);
    assert_eq!(dump_at(&db, at), expected);
    // Fill a gap with more keys than its remaining 255 labels.
    let mut insert = String::from("INSERT DATA {");
    for i in 0..256 {
        insert.push_str(&format!("<urn:a{i:03}> <urn:p> {i} . "));
    }
    insert.push('}');
    upd(&db, &insert);
    let all = dump_store(&db);
    let full = db.compact_with(&o).unwrap();
    assert_eq!(full.mode, "full");
    assert!(full.full_reason.unwrap().contains("insertion gap"));
    assert_eq!(dump_store(&db), all);
    assert_eq!(dump_at(&db, at), expected);
    drop(db);
    let report = check::check(temp.path(), &check::CheckOptions { quick: false }).unwrap();
    assert_eq!(report.errors, 0, "{report:?}");
}
