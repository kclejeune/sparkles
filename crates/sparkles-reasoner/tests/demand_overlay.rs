//! End-to-end tests for zero-copy shared demand-table overlays (R2), per-demand cache
//! filtering, and O(1) cached `session.report()` counts (M2).

use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::{QueryOptions, QueryResult, query};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_reasoner::query::QueryReasoner;
use sparkles_reasoner::{
    Extras, INFERRED_GRAPH, Inputs, Profile, ReasonOptions, materialize, tables,
};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

/// Serialize tests because `sparkles_reasoner::tables` is process-wide.
static CACHE_LOCK: Mutex<()> = Mutex::new(());

const EX: &str = "http://ex.org/";
const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const RDFS: &str = "http://www.w3.org/2000/01/rdf-schema#";

const PREFIXES: &str = "\
@prefix ex: <http://ex.org/> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
";

fn prefixes() -> Vec<(String, String)> {
    vec![
        ("ex".into(), EX.into()),
        ("rdf".into(), RDF.into()),
        ("rdfs".into(), RDFS.into()),
    ]
}

fn build_store(ttl: &str) -> Store {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            format!("{PREFIXES}{ttl}").into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    store
}

fn sorted_rows(r: &QueryResult) -> Vec<String> {
    let mut out: Vec<String> = r
        .rows()
        .unwrap()
        .iter()
        .map(|row| format!("{:?}", row.values()))
        .collect();
    out.sort();
    out
}

fn run_materialized(ttl: &str, sparql: &str) -> Vec<String> {
    let store = build_store(ttl);
    materialize(&store, &Profile::Rdfs, &ReasonOptions::default()).unwrap();
    let opts = QueryOptions {
        prefixes: prefixes(),
        default_graph_extra: vec![INFERRED_GRAPH.into()],
        ..Default::default()
    };
    sorted_rows(&query(store.snapshot(), sparql, &opts).unwrap())
}

fn run_demand(
    store: &Store,
    reasoner: &QueryReasoner,
    sparql: &str,
    no_cache: bool,
) -> (Vec<String>, sparkles_core::sparql::reasoning::Report) {
    let opts = QueryOptions {
        prefixes: prefixes(),
        reasoning: Some(reasoner.provider()),
        no_cache,
        ..Default::default()
    };
    let res = query(store.snapshot(), sparql, &opts).unwrap();
    let report = res.reasoning().expect("reasoning applied").report.clone();
    (sorted_rows(&res), report)
}

fn sample_ttl() -> String {
    let mut ttl = String::from(
        "ex:Sub1 rdfs:subClassOf ex:Base .\n\
         ex:Sub2 rdfs:subClassOf ex:Base .\n\
         ex:Sub3 rdfs:subClassOf ex:Sub2 .\n\
         ex:p1 rdfs:subPropertyOf ex:p .\n\
         ex:p2 rdfs:subPropertyOf ex:p .\n",
    );
    for i in 0..40 {
        ttl.push_str(&format!(
            "ex:a{i} a ex:Sub1 ; ex:p1 ex:b{i} ; ex:tag \"t{i}\" .\n\
             ex:c{i} a ex:Sub3 ; ex:p2 ex:d{i} .\n"
        ));
    }
    for i in 0..10 {
        ttl.push_str(&format!("ex:root ex:anchor ex:a{i} .\n"));
    }
    ttl
}

#[test]
fn all_hit_mixed_hit_miss_cold_seeded_and_overlapping_match_materialized_and_report() {
    let _guard = CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    tables::clear();
    tables::set_capacity(tables::DEFAULT_CAPACITY);

    let ttl = sample_ttl();
    let store = build_store(&ttl);
    let reasoner =
        QueryReasoner::new(Profile::Rdfs, &Extras::default(), Inputs::default()).unwrap();

    let q_single = "SELECT ?x WHERE { ?x a ex:Base }";
    let q_mixed = "SELECT ?x ?y WHERE { ?x a ex:Base . ?x ex:p ?y }";
    let q_seeded = "SELECT ?x WHERE { ex:root ex:anchor ?x . ?x a ex:Base }";
    let q_overlap = "SELECT ?x ?p WHERE { ?x a ex:Base . ?x ?p ex:Base }";

    // Baseline materialized answers and `no_cache: true` reports.
    let mat_single = run_materialized(&ttl, q_single);
    let mat_mixed = run_materialized(&ttl, q_mixed);
    let mat_seeded = run_materialized(&ttl, q_seeded);
    let mat_overlap = run_materialized(&ttl, q_overlap);

    let (nc_single, nc_rep_single) = run_demand(&store, &reasoner, q_single, true);
    let (nc_mixed, nc_rep_mixed) = run_demand(&store, &reasoner, q_mixed, true);
    let (nc_seeded, nc_rep_seeded) = run_demand(&store, &reasoner, q_seeded, true);
    let (nc_overlap, nc_rep_overlap) = run_demand(&store, &reasoner, q_overlap, true);
    assert_eq!(nc_single, mat_single);
    assert_eq!(nc_mixed, mat_mixed);
    assert_eq!(nc_seeded, mat_seeded);
    assert_eq!(nc_overlap, mat_overlap);

    // 1. Cold run on q_single.
    tables::clear();
    let (cold_single, cold_rep_single) = run_demand(&store, &reasoner, q_single, false);
    assert_eq!(cold_single, mat_single);
    assert_eq!(cold_rep_single.cached, 0);
    assert_eq!(cold_rep_single.tables, nc_rep_single.tables);
    assert_eq!(
        cold_rep_single
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>(),
        nc_rep_single
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>()
    );

    // 2. All-hit run on q_single.
    let (hit_single, hit_rep_single) = run_demand(&store, &reasoner, q_single, false);
    assert_eq!(hit_single, mat_single);
    assert_eq!(hit_rep_single.cached, hit_rep_single.tables);
    assert_eq!(hit_rep_single.derived, 0);
    assert_eq!(
        hit_rep_single
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>(),
        nc_rep_single
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>()
    );

    // 3. Mixed hit/miss on q_mixed (`?x a ex:Base` hits cache, `?x ex:p ?y` misses).
    let (mixed_1, mixed_rep_1) = run_demand(&store, &reasoner, q_mixed, false);
    assert_eq!(mixed_1, mat_mixed);
    assert!(mixed_rep_1.cached > 0 && mixed_rep_1.cached < mixed_rep_1.tables);
    assert_eq!(
        mixed_rep_1
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>(),
        nc_rep_mixed
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>()
    );

    // 4. All-hit on q_mixed.
    let (mixed_2, mixed_rep_2) = run_demand(&store, &reasoner, q_mixed, false);
    assert_eq!(mixed_2, mat_mixed);
    assert_eq!(mixed_rep_2.cached, mixed_rep_2.tables);
    assert_eq!(mixed_rep_2.derived, 0);
    assert_eq!(
        mixed_rep_2
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>(),
        nc_rep_mixed
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>()
    );

    // 5. Progressive seeded derivation: cold then all-hit.
    let (seeded_1, seeded_rep_1) = run_demand(&store, &reasoner, q_seeded, false);
    let (seeded_2, seeded_rep_2) = run_demand(&store, &reasoner, q_seeded, false);
    assert_eq!(seeded_1, mat_seeded);
    assert_eq!(seeded_2, mat_seeded);
    assert_eq!(seeded_rep_2.cached, seeded_rep_2.tables);
    assert_eq!(
        seeded_rep_1
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>(),
        nc_rep_seeded
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        seeded_rep_2
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>(),
        nc_rep_seeded
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>()
    );

    // 6. Overlapping demands: cold then all-hit.
    let (overlap_1, overlap_rep_1) = run_demand(&store, &reasoner, q_overlap, false);
    let (overlap_2, overlap_rep_2) = run_demand(&store, &reasoner, q_overlap, false);
    assert_eq!(overlap_1, mat_overlap);
    assert_eq!(overlap_2, mat_overlap);
    assert_eq!(overlap_rep_2.cached, overlap_rep_2.tables);
    assert_eq!(
        overlap_rep_1
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>(),
        nc_rep_overlap
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        overlap_rep_2
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>(),
        nc_rep_overlap
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>()
    );

    tables::clear();
}

#[test]
fn postcommit_and_snapshot_deletes_preserve_overlay_correctness() {
    let _guard = CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    tables::clear();
    tables::set_capacity(tables::DEFAULT_CAPACITY);

    let mut ttl = sample_ttl();
    // Explicitly assert `ex:a0 a ex:Base` in base so we can delete it in a later transaction
    // while keeping `ex:a0 a ex:Sub1` (so reasoning re-derives `ex:a0 a ex:Base`).
    ttl.push_str("ex:a0 a ex:Base .\n");
    let store = build_store(&ttl);
    // Use RdfsSimple so an unrelated predicate (`ex:note`) is outside the rules' relevance
    // footprint and triggers postcommit anchor reuse with non-empty `snap.delta.ins`.
    let reasoner =
        QueryReasoner::new(Profile::RdfsSimple, &Extras::default(), Inputs::default()).unwrap();

    let q_types = "SELECT ?x WHERE { ?x a ex:Base }";
    let q_with_note = "SELECT ?x ?n WHERE { ?x a ex:Base . OPTIONAL { ?x ex:note ?n } }";
    let q_tags = "SELECT ?x ?t WHERE { ?x a ex:Base . ?x ex:tag ?t }";

    // Warm cache on initial commit.
    let (warm_rows, _) = run_demand(&store, &reasoner, q_types, false);
    assert_eq!(warm_rows.len(), 80);

    // Postcommit transactional insert of an irrelevant predicate (triggers anchor reuse
    // with non-empty `snap.delta.ins`).
    sparkles_core::sparql::update::update(
        &store,
        "INSERT DATA { <http://ex.org/a0> <http://ex.org/note> \"postcommit\" }",
        &QueryOptions::default(),
    )
    .unwrap();

    let (post_rows, post_rep) = run_demand(&store, &reasoner, q_with_note, false);
    let (nc_post_rows, nc_post_rep) = run_demand(&store, &reasoner, q_with_note, true);
    assert_eq!(post_rows, nc_post_rows);
    assert!(
        post_rep.cached > 0,
        "irrelevant postcommit write should reuse cached overlay"
    );
    assert_eq!(
        post_rep
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>(),
        nc_post_rep
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>()
    );

    // Snapshot delete: delete `ex:a0 a ex:Base` (still entailed via ex:Sub1) and
    // delete `ex:a0 ex:tag "t0"` (not entailed, must disappear).
    sparkles_core::sparql::update::update(
        &store,
        "DELETE DATA {
            <http://ex.org/a0> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex.org/Base> .
            <http://ex.org/a0> <http://ex.org/tag> \"t0\" .
        }",
        &QueryOptions::default(),
    )
    .unwrap();

    // First run populates cache for post-delete view; second run hits cache with non-empty `delta.del`.
    let (del_1, del_rep_1) = run_demand(&store, &reasoner, q_types, false);
    let (del_2, del_rep_2) = run_demand(&store, &reasoner, q_types, false);
    let (nc_del, nc_del_rep) = run_demand(&store, &reasoner, q_types, true);
    assert_eq!(del_1, nc_del);
    assert_eq!(del_2, nc_del);
    assert_eq!(
        del_2.len(),
        80,
        "re-derived base-deleted fact must appear exactly once"
    );
    assert_eq!(del_rep_2.cached, del_rep_2.tables);
    assert_eq!(
        del_rep_1
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>(),
        nc_del_rep
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        del_rep_2
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>(),
        nc_del_rep
            .demands
            .iter()
            .map(|d| d.derived)
            .collect::<Vec<_>>()
    );

    let (tags_cached, _) = run_demand(&store, &reasoner, q_tags, false);
    let (tags_nc, _) = run_demand(&store, &reasoner, q_tags, true);
    assert_eq!(tags_cached, tags_nc);
    assert_eq!(
        tags_cached.len(),
        39,
        "deleted ex:a0 ex:tag must stay hidden"
    );

    tables::clear();
}

#[test]
fn concurrent_live_readers_and_tight_cache_eviction() {
    let _guard = CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    tables::clear();
    tables::set_capacity(tables::DEFAULT_CAPACITY);

    let ttl = sample_ttl();
    let store = Arc::new(build_store(&ttl));
    let reasoner =
        Arc::new(QueryReasoner::new(Profile::Rdfs, &Extras::default(), Inputs::default()).unwrap());

    let queries = [
        "SELECT ?x WHERE { ?x a ex:Base }",
        "SELECT ?x WHERE { ?x a ex:Sub2 }",
        "SELECT ?x ?y WHERE { ?x ex:p ?y }",
        "SELECT ?x ?y WHERE { ?x a ex:Base . ?x ex:p ?y }",
    ];
    let expected: Vec<Vec<String>> = queries
        .iter()
        .map(|q| run_demand(&store, &reasoner, q, true).0)
        .collect();

    // Warm cache.
    for (q, exp) in queries.iter().zip(&expected) {
        let (rows, _) = run_demand(&store, &reasoner, q, false);
        assert_eq!(&rows, exp);
    }
    let full = tables::snapshot().estimated_bytes;
    let tight = (full / 3).max(4096);

    // Concurrent readers + budget pressure.
    std::thread::scope(|s| {
        for tid in 0..6 {
            let store = store.clone();
            let reasoner = reasoner.clone();
            let expected = &expected;
            s.spawn(move || {
                for iter in 0..12 {
                    let idx = (tid + iter) % queries.len();
                    let (rows, _) = run_demand(&store, &reasoner, queries[idx], false);
                    assert_eq!(&rows, &expected[idx]);
                }
            });
        }
        s.spawn(|| {
            for i in 0usize..8 {
                tables::set_capacity(if i.is_multiple_of(2) { tight } else { full });
                std::thread::yield_now();
            }
            tables::set_capacity(tight);
        });
    });

    let stats = tables::snapshot();
    assert!(
        stats.estimated_bytes <= tight,
        "estimated_bytes {} exceeded tight cap {}",
        stats.estimated_bytes,
        tight
    );

    tables::clear();
    tables::set_capacity(tables::DEFAULT_CAPACITY);
}

#[test]
fn cancellation_stops_cold_and_cached_overlay_queries() {
    let _guard = CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    tables::clear();
    tables::set_capacity(tables::DEFAULT_CAPACITY);

    let ttl = sample_ttl();
    let store = build_store(&ttl);
    let reasoner =
        QueryReasoner::new(Profile::Rdfs, &Extras::default(), Inputs::default()).unwrap();
    let sparql = "SELECT ?x WHERE { ?x a ex:Base }";

    // Cold cancelled query.
    let cancel = Arc::new(AtomicBool::new(true));
    let opts = QueryOptions {
        prefixes: prefixes(),
        reasoning: Some(reasoner.provider()),
        cancel: Some(cancel.clone()),
        ..Default::default()
    };
    let err = match query(store.snapshot(), sparql, &opts) {
        Err(e) => e,
        Ok(_) => panic!("expected Cancelled on cold query"),
    };
    assert!(
        matches!(err, sparkles_core::Error::Cancelled),
        "expected Cancelled, got {err:?}"
    );

    // Warm the cache, then run a cancelled cached query.
    let (warm, _) = run_demand(&store, &reasoner, sparql, false);
    assert_eq!(warm.len(), 80);
    let err = match query(store.snapshot(), sparql, &opts) {
        Err(e) => e,
        Ok(_) => panic!("expected Cancelled on cached hit"),
    };
    assert!(
        matches!(err, sparkles_core::Error::Cancelled),
        "expected Cancelled on cached hit, got {err:?}"
    );

    // Mid-build cancellation inside SharedOverlay::from_sorted_pos_triples.
    let snap = store.snapshot();
    let facts: Vec<[u64; 3]> = (0..5_000u64).map(|i| [i + 1, 1, 2]).collect();
    let mut checks = 0usize;
    let build_err = sparkles_core::store::SharedOverlay::from_sorted_pos_triples(
        &snap.generation,
        Arc::new(facts),
        &mut || {
            checks += 1;
            if checks >= 3 {
                Err(sparkles_core::Error::Cancelled)
            } else {
                Ok(())
            }
        },
    )
    .unwrap_err();
    assert!(
        matches!(build_err, sparkles_core::Error::Cancelled),
        "expected Cancelled mid-overlay-build, got {build_err:?}"
    );

    tables::clear();
}

#[test]
fn overlapping_shared_overlays_emit_restored_base_quad_once() {
    let store = build_store("ex:a0 a ex:Base . ex:a1 a ex:Other .");
    store.compact().unwrap();
    let snap0 = store.snapshot();
    let a0 = snap0
        .lookup_term(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
            "http://ex.org/a0",
        )))
        .unwrap()
        .0;
    let a1 = snap0
        .lookup_term(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
            "http://ex.org/a1",
        )))
        .unwrap()
        .0;
    let ty = snap0
        .lookup_term(&oxrdf::Term::NamedNode(
            oxrdf::vocab::rdf::TYPE.into_owned(),
        ))
        .unwrap()
        .0;
    let base_cls = snap0
        .lookup_term(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
            "http://ex.org/Base",
        )))
        .unwrap()
        .0;
    let other_cls = snap0
        .lookup_term(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
            "http://ex.org/Other",
        )))
        .unwrap()
        .0;

    // Delete the base quad `ex:a0 a ex:Base` so it lives in `delta.del`.
    sparkles_core::sparql::update::update(
        &store,
        "DELETE DATA { <http://ex.org/a0> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex.org/Base> }",
        &QueryOptions::default(),
    )
    .unwrap();
    let del_snap = store.snapshot();
    assert_eq!(del_snap.delta.deletes(), 1);

    // Two distinct SharedOverlays both containing the deleted base quad `[a0, ty, base_cls]`.
    let mut f1 = vec![[a0, ty, base_cls], [a1, ty, base_cls]];
    f1.sort_unstable_by_key(|t| (t[1], t[2], t[0]));
    let mut f2 = vec![[a0, ty, base_cls], [a0, ty, other_cls]];
    f2.sort_unstable_by_key(|t| (t[1], t[2], t[0]));

    let ov1 = sparkles_core::store::SharedOverlay::from_sorted_pos_triples(
        &del_snap.generation,
        Arc::new(f1),
        &mut || Ok(()),
    )
    .unwrap();
    let ov2 = sparkles_core::store::SharedOverlay::from_sorted_pos_triples(
        &del_snap.generation,
        Arc::new(f2),
        &mut || Ok(()),
    )
    .unwrap();

    let s1 = del_snap
        .with_shared_overlay(&ov1, true, None, &mut || Ok(()), &mut |_| Ok(()))
        .unwrap();
    let s2 = s1
        .with_shared_overlay(&ov2, true, None, &mut || Ok(()), &mut |_| Ok(()))
        .unwrap();

    // `[a0, ty, base_cls]` must appear exactly once across scans and counts.
    let keys = s2
        .scan_keys(sparkles_core::index::Perm::Spo, &[a0, ty, base_cls])
        .unwrap();
    assert_eq!(keys.len(), 1, "restored base quad must not be duplicated");
    assert_eq!(
        s2.count(sparkles_core::index::Perm::Spo, &[a0, ty, base_cls])
            .unwrap(),
        1
    );
}

#[test]
fn zero_length_property_path_matches_cold_warm_nocache_and_materialized() {
    let _guard = CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    tables::clear();
    tables::set_capacity(tables::DEFAULT_CAPACITY);

    let ttl = "ex:a ex:seed ex:b .\n";
    let rules = "\
@prefix ex: <http://ex.org/> .
[r1: (?x ex:seed ?y) -> (?x ex:mid ex:new)]
[r2: (?x ex:mid ?z) -> (?x ex:p ex:b)]
";
    let profile = Profile::Rules(rules.into());
    let sparql = "SELECT ?s ?o WHERE { ?s ex:p* ?o }";

    // Materialized baseline.
    let mat_store = build_store(ttl);
    materialize(&mat_store, &profile, &ReasonOptions::default()).unwrap();
    let mat_opts = QueryOptions {
        prefixes: prefixes(),
        default_graph_extra: vec![INFERRED_GRAPH.into()],
        ..Default::default()
    };
    let mat_rows = sorted_rows(&query(mat_store.snapshot(), sparql, &mat_opts).unwrap());
    assert!(
        mat_rows.iter().any(|r| r.contains("http://ex.org/new")),
        "materialized zero-length path must include derived node ex:new"
    );

    let store = build_store(ttl);
    let reasoner = QueryReasoner::new(profile, &Extras::default(), Inputs::default()).unwrap();

    let (nc_rows, _) = run_demand(&store, &reasoner, sparql, true);
    let (cold_rows, cold_rep) = run_demand(&store, &reasoner, sparql, false);
    let (warm_rows, warm_rep) = run_demand(&store, &reasoner, sparql, false);

    assert_eq!(nc_rows, mat_rows);
    assert_eq!(cold_rows, mat_rows);
    assert_eq!(warm_rows, mat_rows);
    assert_eq!(cold_rep.cached, 0);
    assert_eq!(warm_rep.cached, warm_rep.tables);

    tables::clear();
}

#[test]
fn cow_merge_charges_metered_node_copies_against_query_budget() {
    let _guard = CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    tables::clear();
    tables::set_capacity(tables::DEFAULT_CAPACITY);

    let mut ttl = String::from("ex:Sub rdfs:subClassOf ex:Base .\n");
    for i in 0..1_000 {
        ttl.push_str(&format!("ex:a{i} a ex:Sub .\n"));
    }
    let store = build_store(&ttl);
    let reasoner =
        QueryReasoner::new(Profile::RdfsSimple, &Extras::default(), Inputs::default()).unwrap();

    // Warm the cached SharedOverlay for `?x a ex:Base` (1,000 facts).
    let q = "SELECT (COUNT(*) AS ?n) WHERE { ?x a ex:Base }";
    let (warm, _) = run_demand(&store, &reasoner, q, false);
    assert_eq!(warm.len(), 1);

    // Add 1 irrelevant quad so postcommit hits the cached SharedOverlay via CoW merge.
    sparkles_core::sparql::update::update(
        &store,
        "INSERT DATA { <http://ex.org/u> <http://ex.org/note> \"cow\" }",
        &QueryOptions::default(),
    )
    .unwrap();

    // Measure metered bytes directly on the CoW merge: copying 1 leaf across 7 trees
    // must charge well over 448 B (> 10 KiB).
    let snap = store.snapshot();
    let facts: Vec<[u64; 3]> = (0..1_000u64).map(|i| [i + 10_000, 1, 2]).collect();
    let ov = sparkles_core::store::SharedOverlay::from_sorted_pos_triples(
        &snap.generation,
        Arc::new(facts),
        &mut || Ok(()),
    )
    .unwrap();
    let mut max_cow = 0u64;
    let _merged = snap
        .with_shared_overlay(&ov, true, None, &mut || Ok(()), &mut |b| {
            max_cow = max_cow.max(b);
            Ok(())
        })
        .unwrap();
    assert!(
        max_cow >= 7 * 2048,
        "expected metered CoW leaf copies across 7 trees (>= 14 KiB), got {max_cow}"
    );

    tables::clear();
}

#[test]
fn duplicate_deleted_base_quad_in_single_with_overlay_emits_once() {
    let store = build_store("ex:a0 a ex:Base .");
    store.compact().unwrap();
    let snap0 = store.snapshot();
    let a0 = snap0
        .lookup_term(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
            "http://ex.org/a0",
        )))
        .unwrap();
    let ty = snap0
        .lookup_term(&oxrdf::Term::NamedNode(
            oxrdf::vocab::rdf::TYPE.into_owned(),
        ))
        .unwrap();
    let base_cls = snap0
        .lookup_term(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
            "http://ex.org/Base",
        )))
        .unwrap();

    sparkles_core::sparql::update::update(
        &store,
        "DELETE DATA { <http://ex.org/a0> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex.org/Base> }",
        &QueryOptions::default(),
    )
    .unwrap();
    let del_snap = store.snapshot();
    assert_eq!(del_snap.delta.deletes(), 1);

    let q = [a0, ty, base_cls, sparkles_core::id::Id::DEFAULT_GRAPH];
    // Duplicate deleted base quad in a single `with_overlay` call with `absent = true`.
    let overlaid = del_snap.with_overlay(&[q, q], true).unwrap();
    let keys = overlaid
        .scan_keys(sparkles_core::index::Perm::Spo, &[a0.0, ty.0, base_cls.0])
        .unwrap();
    assert_eq!(
        keys.len(),
        1,
        "duplicate deleted base quad in one with_overlay call must not emit twice"
    );
    assert_eq!(
        overlaid
            .count(sparkles_core::index::Perm::Spo, &[a0.0, ty.0, base_cls.0],)
            .unwrap(),
        1
    );
}

#[test]
fn constant_endpoint_zero_length_path_avoids_wildcard_derivation() {
    let _guard = CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    tables::clear();
    tables::set_capacity(tables::DEFAULT_CAPACITY);

    let mut ttl = String::from("ex:a ex:seed ex:b .\n");
    for i in 0..50 {
        ttl.push_str(&format!("ex:x{i} ex:seed ex:y{i} .\n"));
    }
    let rules = "\
@prefix ex: <http://ex.org/> .
[r1: (?x ex:seed ?y) -> (?x ex:unrelated ?y)]
";
    let store = build_store(&ttl);
    let reasoner = QueryReasoner::new(
        Profile::Rules(rules.into()),
        &Extras::default(),
        Inputs::default(),
    )
    .unwrap();
    let opts = QueryOptions {
        prefixes: prefixes(),
        reasoning: Some(reasoner.provider()),
        ..Default::default()
    };
    let res = query(store.snapshot(), "ASK { ex:a ex:missing* ex:a }", &opts).unwrap();
    assert!(res.boolean);
    let derived = res.reasoning().map_or(0, |r| r.report.derived);
    assert_eq!(
        derived, 0,
        "constant-endpoint zero-length path must not trigger wildcard derivation"
    );

    // Nested zero-length path `(ex:missing*)+` evaluates the inner `*` with fresh
    // variables, so cold, warm, no_cache, and materialized must all agree.
    let nested_ttl = "ex:a ex:seed ex:b .\n";
    let nested_rules = "\
@prefix ex: <http://ex.org/> .
[r1: (?x ex:seed ?y) -> (?x ex:mid ex:new)]
";
    let nested_profile = Profile::Rules(nested_rules.into());
    let nested_sparql = "ASK { ex:new (ex:missing*)+ ex:new }";

    let mat_store = build_store(nested_ttl);
    materialize(&mat_store, &nested_profile, &ReasonOptions::default()).unwrap();
    let mat_opts = QueryOptions {
        prefixes: prefixes(),
        default_graph_extra: vec![INFERRED_GRAPH.into()],
        ..Default::default()
    };
    let mat_ans = query(mat_store.snapshot(), nested_sparql, &mat_opts)
        .unwrap()
        .boolean;

    let nested_store = build_store(nested_ttl);
    let nested_reasoner =
        QueryReasoner::new(nested_profile, &Extras::default(), Inputs::default()).unwrap();
    let ask_opts = |no_cache: bool| QueryOptions {
        prefixes: prefixes(),
        reasoning: Some(nested_reasoner.provider()),
        no_cache,
        ..Default::default()
    };
    let nc_ans = query(nested_store.snapshot(), nested_sparql, &ask_opts(true))
        .unwrap()
        .boolean;
    let cold_ans = query(nested_store.snapshot(), nested_sparql, &ask_opts(false))
        .unwrap()
        .boolean;
    let warm_ans = query(nested_store.snapshot(), nested_sparql, &ask_opts(false))
        .unwrap()
        .boolean;
    assert_eq!(nc_ans, mat_ans);
    assert_eq!(cold_ans, mat_ans);
    assert_eq!(warm_ans, mat_ans);

    tables::clear();
}
