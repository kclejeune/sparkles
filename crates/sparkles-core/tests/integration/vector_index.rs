//! Configured vector indexes: the HNSW graph against the exact oracle, the delta overlay,
//! point-in-time reads, files, background builds, and the search options that read the
//! rest of the group.

use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::update::update;
use sparkles_core::sparql::{QueryOptions, query};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_core::vector::{self, HnswConfig, SearchMode, VectorIndexConfig};

const EMB: &str = "urn:emb";
const DIM: usize = 32;

fn splitmix(z: &mut u64) -> f64 {
    *z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut x = *z;
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    ((x ^ (x >> 31)) >> 11) as f64 / (1u64 << 53) as f64
}

/// Clustered vectors: `n` points around 40 centres, fixed seed.
fn clustered(n: usize, seed: u64) -> Vec<Vec<f32>> {
    let mut z = seed;
    let centres: Vec<Vec<f32>> = (0..40)
        .map(|_| {
            (0..DIM)
                .map(|_| (splitmix(&mut z) * 2.0 - 1.0) as f32)
                .collect()
        })
        .collect();
    (0..n)
        .map(|_| {
            let c = &centres[(splitmix(&mut z) * 40.0) as usize];
            c.iter()
                .map(|x| x + ((splitmix(&mut z) - 0.5) * 0.6) as f32)
                .collect()
        })
        .collect()
}

fn nt(rows: &[(usize, &Vec<f32>)]) -> String {
    let mut s = String::new();
    for (i, v) in rows {
        s += &format!(
            "<urn:n{i}> <{EMB}> \"{}\"^^<urn:x-sparkles:vector> .\n",
            vector::canonical(v)
        );
    }
    s
}

fn load(s: &Store, text: String) {
    s.load(&[Source::from_bytes(
        text.into_bytes(),
        RdfFormat::NTriples,
        None,
    )])
    .unwrap();
}

/// A store whose base holds `vs`.
fn store_with(s: Store, vs: &[Vec<f32>]) -> Store {
    load(&s, nt(&vs.iter().enumerate().collect::<Vec<_>>()));
    s.compact().unwrap();
    s
}

fn config(threshold: usize) -> VectorIndexConfig {
    VectorIndexConfig {
        hnsw: Some(HnswConfig {
            m: 8,
            ef_construction: 64,
            ef_search: 64,
        }),
        exact_threshold: threshold,
        ..VectorIndexConfig::new(EMB, DIM)
    }
}

/// (subject id, score) of a search on the current snapshot, with its info.
fn search(
    snap: &sparkles_core::store::Snapshot,
    q: &[f32],
    k: usize,
    mode: SearchMode,
) -> (Vec<(u64, f32)>, vector::SearchInfo) {
    let pred = snap.lookup_iri(EMB).unwrap().0;
    let all = |_: u64| true;
    let (hits, info) = vector::search(
        snap,
        &vector::Search {
            pred,
            query: q,
            k,
            metric: vector::Metric::Cosine,
            graph: &all,
            dedup: false,
            distinct_subject: false,
            subjects: None,
            mode,
        },
        &|| Ok(()),
    )
    .unwrap();
    (hits.iter().map(|h| (h.s, h.score)).collect(), info)
}

const EXACT: SearchMode = SearchMode {
    exact: true,
    ef: None,
};

fn recall(got: &[(u64, f32)], exact: &[(u64, f32)]) -> f64 {
    got.iter()
        .filter(|g| exact.iter().any(|e| e.0 == g.0))
        .count() as f64
        / exact.len() as f64
}

#[test]
fn first_load_vectors_are_searchable_before_and_after_compaction() {
    let s = Store::in_memory(StoreOptions::default());
    let vs = clustered(4, 35);
    load(&s, nt(&vs.iter().enumerate().collect::<Vec<_>>()));
    assert_eq!(s.snapshot().delta.inserts(), 4);
    assert_eq!(s.vector_dimension_of(EMB).unwrap(), Some(DIM));
    s.create_vector_index("emb", config(0)).unwrap();
    for base in [0, 4] {
        if base != 0 {
            s.compact().unwrap();
        }
        let st = s.wait_vector_index("emb").unwrap();
        assert_eq!(st.state, "ready");
        assert_eq!(st.rows, base);
        assert_eq!(st.overlay.inserts, 4 - base);
        let snap = s.snapshot();
        let (hits, _) = search(&snap, &vs[0], 4, EXACT);
        assert_eq!(hits.len(), 4);
        assert_eq!(hits[0].0, snap.lookup_iri("urn:n0").unwrap().0);
    }
}

#[test]
fn recall_against_the_exact_oracle() {
    // queries from the same distribution as the data, not loaded
    let all = clustered(20_200, 7);
    let (vs, queries) = all.split_at(20_000);
    let s = store_with(Store::in_memory(StoreOptions::default()), vs);
    assert!(s.create_vector_index("emb", config(0)).unwrap());
    let st = s.wait_vector_index("emb").unwrap();
    assert_eq!(st.state, "ready", "{st:?}");
    assert_eq!(st.rows, 20_000);
    assert_eq!(st.hnsw.unwrap().nodes, 20_000);
    let snap = s.snapshot();
    let (mut sum, mut sum_low) = (0.0, 0.0);
    for q in queries {
        let (exact, info) = search(&snap, q, 10, EXACT);
        assert_eq!(info.method, "exact");
        let (ann, info) = search(&snap, q, 10, SearchMode::default());
        assert_eq!((info.method, info.ef), ("hnsw", 64));
        assert!(info.scored < 5_000, "{}", info.scored);
        // a row's score does not depend on the path
        for a in &ann {
            if let Some(e) = exact.iter().find(|e| e.0 == a.0) {
                assert_eq!(a.1.to_bits(), e.1.to_bits());
            }
        }
        sum += recall(&ann, &exact);
        let (low, _) = search(
            &snap,
            q,
            10,
            SearchMode {
                exact: false,
                ef: Some(10),
            },
        );
        sum_low += recall(&low, &exact);
    }
    let (r, r_low) = (sum / 200.0, sum_low / 200.0);
    assert!(r >= 0.95, "recall@10 at ef=64: {r}");
    assert!(r >= r_low, "ef=64 {r} < ef=10 {r_low}");
    // the exact path of an index equals the implicit partition's (Phase 1)
    s.drop_vector_index("emb").unwrap();
    let plain = s.snapshot();
    for q in queries.iter().take(20) {
        let (a, info) = search(&plain, q, 10, SearchMode::default());
        assert!(info.index.is_none());
        let (b, _) = search(&snap, q, 10, EXACT);
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(&b) {
            assert_eq!((x.0, x.1.to_bits()), (y.0, y.1.to_bits()));
        }
    }
}

#[test]
fn the_delta_is_overlaid_exactly() {
    let vs = clustered(5_000, 3);
    let s = store_with(Store::in_memory(StoreOptions::default()), &vs);
    // the graph searches below are compared with exact ones, so the graph must not depend
    // on thread timing
    s.sequential_vector_builds(true);
    s.create_vector_index("emb", config(0)).unwrap();
    s.wait_vector_index("emb").unwrap();
    let q = vs[42].clone();
    let n42 = s.snapshot().lookup_iri("urn:n42").unwrap().0;
    // a wide search, so the stored vector is found for itself
    let wide = SearchMode {
        exact: false,
        ef: Some(200),
    };
    let (hits, info) = search(&s.snapshot(), &q, 5, wide);
    assert_eq!(info.method, "hnsw");
    assert_eq!(hits[0].0, n42);
    // a new row, the only one in its direction, comes first for itself
    let near: Vec<f32> = (0..DIM)
        .map(|i| if i % 2 == 0 { 3.0 } else { -3.0 })
        .collect();
    load(&s, nt(&[(900_001, &near)]));
    let n_new = s.snapshot().lookup_iri("urn:n900001").unwrap().0;
    let before_delete = s.snapshot();
    let (hits, info) = search(&s.snapshot(), &near, 5, SearchMode::default());
    assert_eq!((info.method, info.inserted), ("hnsw", 1));
    assert_eq!(hits[0].0, n_new);
    // a deleted base row is gone, and comes back when inserted again
    let del = format!(
        "DELETE DATA {{ <urn:n42> <{EMB}> \"{}\"^^<urn:x-sparkles:vector> }}",
        vector::canonical(&q)
    );
    update(&s, &del, &QueryOptions::default()).unwrap();
    let (hits, info) = search(&s.snapshot(), &q, 5, SearchMode::default());
    assert_eq!((info.method, info.deleted), ("hnsw", 1));
    assert!(hits.iter().all(|h| h.0 != n42));
    // the snapshot from before the delete still finds it
    let (old, _) = search(&before_delete, &q, 5, wide);
    assert!(old.iter().any(|h| h.0 == n42));
    update(
        &s,
        &del.replace("DELETE", "INSERT"),
        &QueryOptions::default(),
    )
    .unwrap();
    let (hits, info) = search(&s.snapshot(), &q, 5, wide);
    assert_eq!((info.deleted, info.inserted), (0, 1));
    assert_eq!(hits[0].0, n42);
    // the same through SPARQL, with the per-query options
    let sparql = |opts: &str| {
        let r = query(
            s.snapshot(),
            &format!(
                "SELECT ?s {{ (?s ?score) <urn:x-sparkles:vectorSearch> (<{EMB}> <urn:n42> 3 {opts}) }} ORDER BY DESC(?score)"
            ),
            &QueryOptions::default(),
        )
        .unwrap();
        r.rows()
            .unwrap()
            .into_iter()
            .map(|r| r.values()[0].as_ref().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(sparql("\"ef:200\""), sparql("\"exact:true\""));
    assert_eq!(sparql("")[0], "<urn:n42>");
    // after a compaction the new generation is indexed again, with the delta folded in
    s.compact().unwrap();
    let st = s.wait_vector_index("emb").unwrap();
    assert_eq!(st.state, "ready");
    assert_eq!(
        (st.rows, st.overlay.inserts, st.overlay.deletes),
        (5_001, 0, 0)
    );
    let (hits, info) = search(&s.snapshot(), &near, 2, SearchMode::default());
    assert_eq!((info.method, info.inserted), ("hnsw", 0));
    assert_eq!(hits[0].0, s.snapshot().lookup_iri("urn:n900001").unwrap().0);
}

#[test]
fn many_random_changes_match_the_oracle() {
    let all = clustered(3_400, 11);
    let (vs, extra) = all.split_at(3_000);
    let s = store_with(Store::in_memory(StoreOptions::default()), vs);
    // A parallel build's graph depends on how its threads interleave, so on the machine's
    // load, and one query's recall@10 then varies between 0.8 and 1 from run to run. The
    // graph is built one node at a time instead, so every run checks the same graph.
    s.sequential_vector_builds(true);
    s.create_vector_index("emb", config(0)).unwrap();
    s.wait_vector_index("emb").unwrap();
    let mut z = 5u64;
    let mut present: Vec<bool> = vec![true; 3_000];
    for round in 0..40 {
        // delete some base rows, re-insert some, add new ones
        let mut ops = String::new();
        for _ in 0..10 {
            let i = (splitmix(&mut z) * 3_000.0) as usize;
            let quad = format!(
                "<urn:n{i}> <{EMB}> \"{}\"^^<urn:x-sparkles:vector> .",
                vector::canonical(&vs[i])
            );
            ops += &if present[i] {
                format!("DELETE DATA {{ {quad} }} ;\n")
            } else {
                format!("INSERT DATA {{ {quad} }} ;\n")
            };
            present[i] = !present[i];
        }
        let e = &extra[round * 10];
        ops += &format!(
            "INSERT DATA {{ <urn:x{round}> <{EMB}> \"{}\"^^<urn:x-sparkles:vector> }}",
            vector::canonical(e)
        );
        update(&s, &ops, &QueryOptions::default()).unwrap();
        let snap = s.snapshot();
        let q = &extra[round * 10 + 1];
        let (exact, _) = search(&snap, q, 10, EXACT);
        let (ann, info) = search(
            &snap,
            q,
            10,
            SearchMode {
                exact: false,
                ef: Some(200),
            },
        );
        assert_eq!(info.method, "hnsw");
        // nothing deleted ever appears
        for (i, p) in present.iter().enumerate() {
            if !p {
                let id = snap.lookup_iri(&format!("urn:n{i}")).unwrap().0;
                assert!(ann.iter().all(|h| h.0 != id));
            }
        }
        // a row's score does not depend on the path
        for a in &ann {
            if let Some(e) = exact.iter().find(|e| e.0 == a.0) {
                assert_eq!(a.1.to_bits(), e.1.to_bits());
            }
        }
        // a wide search finds nearly all of the exact result
        assert!(recall(&ann, &exact) >= 0.9, "round {round}");
        // inserted rows are scored exactly: the new one is found for itself
        let (own, _) = search(&snap, e, 1, SearchMode::default());
        assert_eq!(
            own[0].0,
            snap.lookup_iri(&format!("urn:x{round}")).unwrap().0
        );
    }
}

#[test]
fn past_states_are_searched_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let vs = clustered(2_000, 21);
    let s = store_with(
        Store::open(dir.path(), StoreOptions::default()).unwrap(),
        &vs,
    );
    s.create_vector_index("emb", config(0)).unwrap();
    s.wait_vector_index("emb").unwrap();
    let head = s.snapshot().commit;
    load(&s, nt(&[(777_777, &vs[5])]));
    let (past, _) = s
        .snapshot_at(
            &sparkles_core::history::At::Commit(head),
            &Default::default(),
        )
        .unwrap();
    assert!(past.historical);
    let (hits, info) = search(&past, &vs[5], 3, SearchMode::default());
    assert_eq!(info.method, "exact");
    assert_eq!(info.reason, Some("a past state is searched exactly"));
    let n777 = s.snapshot().lookup_iri("urn:n777777").unwrap().0;
    assert!(hits.iter().all(|h| h.0 != n777));
    let (now, info) = search(&s.snapshot(), &vs[5], 3, SearchMode::default());
    assert_eq!(info.method, "hnsw");
    assert!(now.iter().any(|h| h.0 == n777));
}

#[test]
fn files_are_mapped_on_reopen_and_rebuilt_when_damaged() {
    let dir = tempfile::tempdir().unwrap();
    let vs = clustered(3_000, 31);
    let q = vs[9].clone();
    let first;
    {
        let s = store_with(
            Store::open(dir.path(), StoreOptions::default()).unwrap(),
            &vs,
        );
        s.create_vector_index("emb", config(0)).unwrap();
        let st = s.wait_vector_index("emb").unwrap();
        assert_eq!(
            st.memory.residency,
            "mmap",
            "{st:?} {:?}",
            std::fs::read_dir(dir.path())
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect::<Vec<_>>()
        );
        assert!(!st.files.unwrap().opened);
        first = search(&s.snapshot(), &q, 10, SearchMode::default()).0;
        assert!(dir.path().join("vector.json").exists());
    }
    let file = |d: &std::path::Path| {
        let cur = std::fs::read_to_string(d.join("CURRENT")).unwrap();
        d.join(cur.trim()).join("vectors").join("emb.spkv")
    };
    let path = file(dir.path());
    let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
    {
        let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let st = s.wait_vector_index("emb").unwrap();
        assert_eq!(st.state, "ready");
        assert!(st.files.unwrap().opened, "{st:?}");
        assert_eq!(st.rows, 3_000);
        let (again, info) = search(&s.snapshot(), &q, 10, SearchMode::default());
        assert_eq!(info.method, "hnsw");
        assert_eq!(
            again
                .iter()
                .map(|h| (h.0, h.1.to_bits()))
                .collect::<Vec<_>>(),
            first
                .iter()
                .map(|h| (h.0, h.1.to_bits()))
                .collect::<Vec<_>>()
        );
    }
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), mtime);
    // a damaged id section fails the open checksum: the index is built again
    let mut b = std::fs::read(&path).unwrap();
    let n = b.len();
    b[n / 3] ^= 0xFF;
    b.truncate(n - 1);
    std::fs::write(&path, &b).unwrap();
    {
        let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let st = s.wait_vector_index("emb").unwrap();
        assert_eq!(st.state, "ready");
        assert!(!st.files.unwrap().opened);
        assert_eq!(st.rows, 3_000);
        // a new efSearch keeps the build; a new M builds again
        let mut c = config(0);
        c.hnsw.as_mut().unwrap().ef_search = 100;
        assert!(!s.create_vector_index("emb", c.clone()).unwrap());
        let st = s.vector_index("emb").unwrap();
        assert_eq!(
            (st.state.as_str(), st.hnsw.unwrap().ef_search),
            ("ready", 100)
        );
        c.hnsw.as_mut().unwrap().m = 6;
        s.create_vector_index("emb", c).unwrap();
        let st = s.wait_vector_index("emb").unwrap();
        assert_eq!((st.state.as_str(), st.hnsw.unwrap().m), ("ready", 6));
        s.drop_vector_index("emb").unwrap();
        assert!(!file(dir.path()).exists());
        assert!(!dir.path().join("vector.json").exists());
        assert!(s.vector_indexes().is_empty());
    }
}

#[test]
fn builds_run_while_writes_go_on() {
    let vs = clustered(2_000, 41);
    let s = store_with(Store::in_memory(StoreOptions::default()), &vs);
    s.pause_vector_builds(true);
    s.create_vector_index("emb", config(0)).unwrap();
    assert_eq!(s.vector_index("emb").unwrap().state, "building");
    // searches answer exactly meanwhile, and writes go on
    let (hits, info) = search(&s.snapshot(), &vs[3], 1, SearchMode::default());
    assert_eq!(info.method, "exact");
    assert_eq!(hits[0].0, s.snapshot().lookup_iri("urn:n3").unwrap().0);
    let near: Vec<f32> = (0..DIM)
        .map(|i| if i % 3 == 0 { 3.0 } else { -3.0 })
        .collect();
    load(&s, nt(&[(123_456, &near)]));
    s.pause_vector_builds(false);
    let st = s.wait_vector_index("emb").unwrap();
    assert_eq!(st.state, "ready");
    assert_eq!((st.rows, st.overlay.inserts), (2_000, 1));
    let (hits, info) = search(&s.snapshot(), &near, 1, SearchMode::default());
    assert_eq!(info.method, "hnsw");
    assert_eq!(hits[0].0, s.snapshot().lookup_iri("urn:n123456").unwrap().0);
}

#[test]
fn configuration_errors() {
    let s = store_with(
        Store::in_memory(StoreOptions::default()),
        &clustered(100, 1),
    );
    s.create_vector_index("emb", config(0)).unwrap();
    s.wait_vector_index("emb").unwrap();
    let e = s.create_vector_index("other", config(0)).unwrap_err();
    assert!(matches!(e, sparkles_core::Error::Conflict(_)), "{e}");
    assert!(matches!(
        s.drop_vector_index("nope").unwrap_err(),
        sparkles_core::Error::NotFound(_)
    ));
    assert!(s.create_vector_index("bad/name", config(0)).is_err());
    let mut c = config(0);
    c.dimension = 0;
    assert!(
        s.create_vector_index("x", c)
            .unwrap_err()
            .to_string()
            .contains("dimension")
    );
    // a query of another dimension than the index's
    let r = query(
        s.snapshot(),
        &format!(
            "SELECT ?s {{ ?s <urn:x-sparkles:vectorSearch> (<{EMB}> \"[1,2]\"^^<urn:x-sparkles:vector>) }}"
        ),
        &QueryOptions::default(),
    );
    let e = r.err().unwrap().to_string();
    assert!(
        e.contains("dimension mismatch") && e.contains("index emb"),
        "{e}"
    );
    for bad in ["\"ef:0\"", "\"ef:x\"", "\"exact:maybe\""] {
        let r = query(
            s.snapshot(),
            &format!("SELECT ?s {{ ?s <urn:x-sparkles:vectorSearch> (<{EMB}> <urn:n1> 3 {bad}) }}"),
            &QueryOptions::default(),
        );
        assert!(r.is_err(), "{bad}");
    }
}

#[test]
fn linked_branches_reuse_immutable_vector_files_with_independent_overlays() {
    let dir = tempfile::tempdir().unwrap();
    let vs = clustered(80, 7);
    let s = store_with(Store::open(dir.path(), Default::default()).unwrap(), &vs);
    s.create_vector_index("emb", config(0)).unwrap();
    s.wait_vector_index("emb").unwrap();
    let path = s
        .root()
        .unwrap()
        .join(s.snapshot().generation.name.clone())
        .join("vectors/emb.spkv");
    let before = std::fs::read(&path).unwrap();
    s.create_branch("work", &Default::default()).unwrap();
    let work = s.branch("work").unwrap();
    assert!(work.wait_vector_index("emb").unwrap().files.unwrap().opened);
    assert_eq!(
        search(&s.snapshot(), &vs[0], 10, EXACT).0,
        search(&work.snapshot(), &vs[0], 10, EXACT).0
    );
    update(
        &work,
        "DELETE WHERE { <urn:n0> <urn:emb> ?v }",
        &Default::default(),
    )
    .unwrap();
    assert_ne!(
        search(&s.snapshot(), &vs[0], 10, EXACT).0,
        search(&work.snapshot(), &vs[0], 10, EXACT).0
    );
    let mut changed = config(0);
    changed.hnsw.as_mut().unwrap().m = 10;
    work.create_vector_index("emb", changed).unwrap();
    work.wait_vector_index("emb").unwrap();
    assert_eq!(std::fs::read(path).unwrap(), before);
}

/// Rows inserted after the build join the graph in the background: searches then find
/// them through it, each snapshot sees exactly its own rows, and their scores are the
/// exact ones.
#[test]
fn inserted_rows_join_the_graph() {
    let all = clustered(6_300, 13);
    let (vs, rest) = all.split_at(5_000);
    let (extra, queries) = rest.split_at(1_200);
    let s = store_with(Store::in_memory(StoreOptions::default()), vs);
    // A parallel build's graph depends on how its threads interleave, so on the machine's
    // load, and the search below can then miss a node it should find. The graph is built
    // one node at a time instead, so every run checks the same graph.
    s.sequential_vector_builds(true);
    s.create_vector_index("emb", config(0)).unwrap();
    s.wait_vector_index("emb").unwrap();
    // held: the new rows are scored exactly
    s.pause_vector_catch_up(true);
    for (c, chunk) in extra.chunks(200).enumerate() {
        let rows: Vec<(usize, &Vec<f32>)> = chunk
            .iter()
            .enumerate()
            .map(|(i, v)| (100_000 + c * 200 + i, v))
            .collect();
        load(&s, nt(&rows));
    }
    let st = s.vector_index("emb").unwrap();
    assert_eq!(
        (st.overlay.inserts, st.overlay.indexed, st.overlay.pending),
        (1_200, 0, 1_200)
    );
    let (_, info) = search(&s.snapshot(), &extra[7], 10, SearchMode::default());
    assert_eq!(
        (info.method, info.inserted, info.pending),
        ("hnsw", 1_200, 1_200)
    );
    // released: they join the graph
    s.pause_vector_catch_up(false);
    assert!(s.wait_vector_catch_up(std::time::Duration::from_secs(120)));
    let st = s.vector_index("emb").unwrap();
    assert_eq!(
        (st.overlay.inserts, st.overlay.indexed, st.overlay.pending),
        (1_200, 1_200, 0)
    );
    assert_eq!(st.hnsw.unwrap().nodes, 6_200);
    let snap = s.snapshot();
    // every inserted row is found for itself through the graph
    for (i, v) in extra.iter().enumerate().step_by(37) {
        let (hits, info) = search(&snap, v, 1, SearchMode::default());
        assert_eq!((info.method, info.pending), ("hnsw", 0));
        let id = snap.lookup_iri(&format!("urn:n{}", 100_000 + i)).unwrap().0;
        assert_eq!(hits[0].0, id, "row {i}");
    }
    // recall over base and inserted rows, with the exact scores
    let mut sum = 0.0;
    for q in queries {
        let (exact, _) = search(&snap, q, 10, EXACT);
        let (ann, info) = search(&snap, q, 10, SearchMode::default());
        assert_eq!(info.method, "hnsw");
        for a in &ann {
            if let Some(e) = exact.iter().find(|e| e.0 == a.0) {
                assert_eq!(a.1.to_bits(), e.1.to_bits());
            }
        }
        sum += recall(&ann, &exact);
    }
    let r = sum / queries.len() as f64;
    assert!(r >= 0.95, "recall@10 with inserted rows: {r}");
    // a deleted inserted row stays a node that no search returns; the snapshot from
    // before the delete still finds it
    let before = s.snapshot();
    let gone = snap.lookup_iri("urn:n100007").unwrap().0;
    update(
        &s,
        &format!(
            "DELETE DATA {{ <urn:n100007> <{EMB}> \"{}\"^^<urn:x-sparkles:vector> }}",
            vector::canonical(&extra[7])
        ),
        &QueryOptions::default(),
    )
    .unwrap();
    let wide = SearchMode {
        exact: false,
        ef: Some(200),
    };
    let (hits, info) = search(&s.snapshot(), &extra[7], 10, wide);
    assert_eq!((info.method, info.pending), ("hnsw", 0));
    assert!(hits.iter().all(|h| h.0 != gone));
    let (hits, _) = search(&before, &extra[7], 1, wide);
    assert_eq!(hits[0].0, gone);
    // a row inserted later is not seen by the older snapshot, through the graph or not
    let near: Vec<f32> = (0..DIM)
        .map(|i| if i % 2 == 0 { 3.0 } else { -3.0 })
        .collect();
    load(&s, nt(&[(900_001, &near)]));
    assert!(s.wait_vector_catch_up(std::time::Duration::from_secs(60)));
    let late = s.snapshot().lookup_iri("urn:n900001").unwrap().0;
    let (hits, info) = search(&s.snapshot(), &near, 1, SearchMode::default());
    assert_eq!((hits[0].0, info.pending), (late, 0));
    let (hits, _) = search(&before, &near, 10, wide);
    assert!(hits.iter().all(|h| h.0 != late));
    // the plan counters split the overlay
    let r = query(
        s.snapshot(),
        &format!(
            "SELECT ?s {{ (?s ?score) <urn:x-sparkles:vectorSearch> (<{EMB}> <urn:n900001> 3) }}"
        ),
        &QueryOptions::default(),
    )
    .unwrap();
    let plan = format!("{:?}", r.plan());
    assert!(plan.contains("overlayPending"), "{plan}");
}

/// Reopening a store inserts its delta's rows into the graph again.
#[test]
fn reopened_stores_catch_up_again() {
    let dir = tempfile::tempdir().unwrap();
    let all = clustered(2_300, 17);
    let (vs, extra) = all.split_at(2_000);
    let rows: Vec<(usize, &Vec<f32>)> = extra
        .iter()
        .enumerate()
        .map(|(i, v)| (50_000 + i, v))
        .collect();
    {
        let s = store_with(
            Store::open(dir.path(), StoreOptions::default()).unwrap(),
            vs,
        );
        s.create_vector_index("emb", config(0)).unwrap();
        s.wait_vector_index("emb").unwrap();
        load(&s, nt(&rows));
        assert!(s.wait_vector_catch_up(std::time::Duration::from_secs(60)));
        assert_eq!(s.vector_index("emb").unwrap().overlay.indexed, 300);
    }
    let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
    let st = s.wait_vector_index("emb").unwrap();
    assert!(st.files.unwrap().opened);
    assert!(s.wait_vector_catch_up(std::time::Duration::from_secs(60)));
    let st = s.vector_index("emb").unwrap();
    assert_eq!((st.overlay.indexed, st.overlay.pending), (300, 0));
    let snap = s.snapshot();
    let (hits, info) = search(&snap, &extra[5], 1, SearchMode::default());
    assert_eq!((info.method, info.pending), ("hnsw", 0));
    assert_eq!(hits[0].0, snap.lookup_iri("urn:n50005").unwrap().0);
}

/// Mean recall@10 of the default search against the exact one.
fn mean_recall(snap: &sparkles_core::store::Snapshot, queries: &[Vec<f32>], ef: usize) -> f64 {
    let mode = SearchMode {
        exact: false,
        ef: Some(ef),
    };
    let mut sum = 0.0;
    for q in queries {
        let (exact, _) = search(snap, q, 10, EXACT);
        let (ann, info) = search(snap, q, 10, mode);
        assert_eq!(info.method, "hnsw");
        sum += recall(&ann, &exact);
    }
    sum / queries.len() as f64
}

/// A compaction that changed few rows carries the graph over before it switches: the
/// first search after it goes through a graph, deleted rows are gone and new ones are
/// nodes, the recall matches a full rebuild's, and the carried graph is written to the
/// new generation's file, which a reopened store maps.
#[test]
fn compactions_carry_the_graph_over() {
    let dir = tempfile::tempdir().unwrap();
    let all = clustered(6_300, 23);
    let (vs, rest) = all.split_at(6_000);
    let (extra, queries) = rest.split_at(100);
    let s = store_with(
        Store::open(dir.path(), StoreOptions::default()).unwrap(),
        vs,
    );
    // The graph that is carried over and the one built from scratch are compared below.
    // Built in parallel, each depends on how its threads interleave, so on the machine's
    // load, and their mean recalls then differ by more than the margin of the comparison
    // from run to run (0.977 against 0.988 on a loaded machine, where the runs on an idle
    // one differ by under 0.005). Both are built one node at a time instead, so every
    // run compares the same two graphs, and the margin still catches a carry that loses
    // links.
    s.sequential_vector_builds(true);
    s.create_vector_index("emb", config(0)).unwrap();
    s.wait_vector_index("emb").unwrap();
    // 1 % of the rows deleted, 100 new ones, part of them in the graph's live layer
    let mut del = String::new();
    for i in (0..6_000).step_by(100) {
        del += &format!(
            "DELETE DATA {{ <urn:n{i}> <{EMB}> \"{}\"^^<urn:x-sparkles:vector> }} ;\n",
            vector::canonical(&vs[i])
        );
    }
    update(&s, del.trim_end_matches(";\n"), &QueryOptions::default()).unwrap();
    let rows: Vec<(usize, &Vec<f32>)> = extra
        .iter()
        .enumerate()
        .map(|(i, v)| (70_000 + i, v))
        .collect();
    load(&s, nt(&rows[..60]));
    assert!(s.wait_vector_catch_up(std::time::Duration::from_secs(60)));
    s.pause_vector_catch_up(true);
    load(&s, nt(&rows[60..]));
    s.compact().unwrap();
    s.pause_vector_catch_up(false);
    // no window of exact scans: the carried index is installed with the switch
    let st = s.vector_index("emb").unwrap();
    assert_eq!(st.state, "ready", "{st:?}");
    assert!(st.last_build.as_ref().unwrap().carried, "{st:?}");
    assert_eq!((st.rows, st.overlay.inserts), (6_040, 0));
    assert_eq!(st.hnsw.as_ref().unwrap().nodes, 6_040);
    let snap = s.snapshot();
    let (hits, info) = search(&snap, &extra[70], 1, SearchMode::default());
    assert_eq!((info.method, info.inserted), ("hnsw", 0));
    assert_eq!(hits[0].0, snap.lookup_iri("urn:n70070").unwrap().0);
    // a deleted row's subject may have left the vocabulary with it
    let (hits, _) = search(
        &snap,
        &vs[100],
        10,
        SearchMode {
            exact: false,
            ef: Some(200),
        },
    );
    let n100 = snap.lookup_iri("urn:n100");
    assert!(n100.is_none_or(|n| hits.iter().all(|h| h.0 != n.0)));
    let carried = mean_recall(&snap, queries, 64);
    assert!(carried >= 0.97, "carried recall {carried}");
    // the same generation built from scratch
    s.rebuild_vector_index("emb").unwrap();
    let st = s.wait_vector_index("emb").unwrap();
    assert!(!st.last_build.as_ref().unwrap().carried);
    let rebuilt = mean_recall(&s.snapshot(), queries, 64);
    assert!(
        carried >= rebuilt - 0.01,
        "carried {carried}, rebuilt {rebuilt}"
    );
    // compact again, carrying the rebuilt graph over unchanged, then reopen: the file
    // fits the new generation
    s.compact().unwrap();
    assert!(s.vector_index("emb").unwrap().last_build.unwrap().carried);
    drop(s);
    let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
    let st = s.wait_vector_index("emb").unwrap();
    assert!(st.files.as_ref().unwrap().opened, "{st:?}");
    assert_eq!(st.rows, 6_040);
    let (_, info) = search(&s.snapshot(), &extra[3], 1, SearchMode::default());
    assert_eq!(info.method, "hnsw");
}

/// A small bulk commit, which switches generations, carries the graph over in its
/// background build.
#[test]
fn bulk_commits_carry_the_graph_over() {
    let all = clustered(3_050, 31);
    let (vs, extra) = all.split_at(3_000);
    let s = store_with(
        Store::in_memory(StoreOptions {
            bulk_threshold: 10,
            ..Default::default()
        }),
        vs,
    );
    s.create_vector_index("emb", config(0)).unwrap();
    s.wait_vector_index("emb").unwrap();
    let gen0 = s.snapshot().generation.name.clone();
    let uid0 = s.snapshot().generation.uid;
    let rows: Vec<(usize, &Vec<f32>)> = extra
        .iter()
        .enumerate()
        .map(|(i, v)| (80_000 + i, v))
        .collect();
    load(&s, nt(&rows));
    assert_eq!(s.snapshot().generation.name, gen0);
    assert_ne!(s.snapshot().generation.uid, uid0, "a bulk commit");
    let st = s.wait_vector_index("emb").unwrap();
    assert_eq!((st.state.as_str(), st.rows), ("ready", 3_050));
    assert!(st.last_build.unwrap().carried);
    let snap = s.snapshot();
    let (hits, info) = search(&snap, &extra[9], 1, SearchMode::default());
    assert_eq!(info.method, "hnsw");
    assert_eq!(hits[0].0, snap.lookup_iri("urn:n80009").unwrap().0);
}

/// A later operation of one Update request searches the transaction's own view, which
/// shares the published commit number and row count after a delta vector is replaced.
/// The replacement row must still be found.
#[test]
fn transaction_view_finds_a_replaced_delta_vector() {
    let all = clustered(2_002, 31);
    let (vs, extra) = all.split_at(2_000);
    let s = store_with(Store::in_memory(StoreOptions::default()), vs);
    s.create_vector_index("emb", config(0)).unwrap();
    s.wait_vector_index("emb").unwrap();
    load(&s, nt(&[(50_000, &extra[0])]));
    assert!(s.wait_vector_catch_up(std::time::Duration::from_secs(60)));
    let st = s.vector_index("emb").unwrap();
    assert_eq!((st.overlay.indexed, st.overlay.pending), (1, 0));
    // a vector far from every clustered point, so it is the single best hit
    let far: Vec<f32> = (0..DIM)
        .map(|i| if i % 2 == 0 { 5.0 } else { -5.0 })
        .collect();
    let lit = |v: &[f32]| format!("\"{}\"^^<urn:x-sparkles:vector>", vector::canonical(v));
    update(
        &s,
        &format!(
            "DELETE DATA {{ <urn:n50000> <{EMB}> {} }} ;\n\
             INSERT DATA {{ <urn:n50001> <{EMB}> {} }} ;\n\
             INSERT {{ <urn:found> <urn:is> ?s }} WHERE {{ (?s ?score) <urn:x-sparkles:vectorSearch> (<{EMB}> {} 1) }}",
            lit(&extra[0]),
            lit(&far),
            lit(&far),
        ),
        &QueryOptions::default(),
    )
    .unwrap();
    let r = query(
        s.snapshot(),
        "ASK { <urn:found> <urn:is> <urn:n50001> }",
        &QueryOptions::default(),
    )
    .unwrap();
    assert!(
        r.boolean,
        "the search in the transaction view missed the replacement row"
    );
}

/// Control: the same request with catch-up held finds the replacement row.
#[test]
fn transaction_view_control_without_catch_up() {
    let all = clustered(2_002, 31);
    let (vs, extra) = all.split_at(2_000);
    let s = store_with(Store::in_memory(StoreOptions::default()), vs);
    s.create_vector_index("emb", config(0)).unwrap();
    s.wait_vector_index("emb").unwrap();
    s.pause_vector_catch_up(true);
    load(&s, nt(&[(50_000, &extra[0])]));
    let far: Vec<f32> = (0..DIM)
        .map(|i| if i % 2 == 0 { 5.0 } else { -5.0 })
        .collect();
    let lit = |v: &[f32]| format!("\"{}\"^^<urn:x-sparkles:vector>", vector::canonical(v));
    update(
        &s,
        &format!(
            "DELETE DATA {{ <urn:n50000> <{EMB}> {} }} ;\n\
             INSERT DATA {{ <urn:n50001> <{EMB}> {} }} ;\n\
             INSERT {{ <urn:found> <urn:is> ?s }} WHERE {{ (?s ?score) <urn:x-sparkles:vectorSearch> (<{EMB}> {} 1) }}",
            lit(&extra[0]),
            lit(&far),
            lit(&far),
        ),
        &QueryOptions::default(),
    )
    .unwrap();
    let r = query(
        s.snapshot(),
        "ASK { <urn:found> <urn:is> <urn:n50001> }",
        &QueryOptions::default(),
    )
    .unwrap();
    assert!(r.boolean);
}

/// An index created before its predicate has any row still takes rows inserted later
/// into its graph, and its status reports them.
#[test]
fn indexes_created_before_their_predicate_catch_up() {
    let vs = clustered(600, 37);
    let s = Store::in_memory(StoreOptions::default());
    // a base without the predicate
    load(&s, "<urn:a> <urn:p> <urn:b> .\n".to_string());
    s.compact().unwrap();
    s.create_vector_index("emb", config(0)).unwrap();
    s.wait_vector_index("emb").unwrap();
    for (c, chunk) in vs.chunks(100).enumerate() {
        let mut body = String::new();
        for (i, v) in chunk.iter().enumerate() {
            body += &format!(
                "<urn:n{}> <{EMB}> \"{}\"^^<urn:x-sparkles:vector> .\n",
                c * 100 + i,
                vector::canonical(v)
            );
        }
        update(
            &s,
            &format!("INSERT DATA {{ {body} }}"),
            &QueryOptions::default(),
        )
        .unwrap();
    }
    assert!(s.wait_vector_catch_up(std::time::Duration::from_secs(60)));
    let st = s.vector_index("emb").unwrap();
    let (_, info) = search(&s.snapshot(), &vs[7], 10, SearchMode::default());
    assert_eq!(st.overlay.inserts, 600);
    assert_eq!(
        st.overlay.indexed + st.overlay.pending,
        600,
        "every inserted row is either indexed or reported pending"
    );
    assert_eq!((st.overlay.indexed, st.overlay.pending), (600, 0));
    assert_eq!((info.method, info.pending), ("hnsw", 0));
}

/// A compaction that changed too many rows to carry the graph over leaves the full
/// build to the background after the switch instead of running it on the compaction's
/// thread. Background builds are held, so the index stays `building` until released.
#[test]
fn declined_carries_build_after_the_switch() {
    let all = clustered(3_000, 43);
    let s = store_with(Store::in_memory(StoreOptions::default()), &all);
    // A parallel build's graph depends on how its threads interleave, so on the machine's
    // load, and the search below can then miss a node it should find. The graph is built
    // one node at a time instead, so every run checks the same graph.
    s.sequential_vector_builds(true);
    s.create_vector_index("emb", config(0)).unwrap();
    s.wait_vector_index("emb").unwrap();
    let mut del = String::new();
    for (i, v) in all.iter().enumerate().take(1_200) {
        del += &format!(
            "DELETE DATA {{ <urn:n{i}> <{EMB}> \"{}\"^^<urn:x-sparkles:vector> }} ;\n",
            vector::canonical(v)
        );
    }
    update(&s, del.trim_end_matches(";\n"), &QueryOptions::default()).unwrap();
    s.pause_vector_builds(true);
    s.compact().unwrap();
    let st = s.vector_index("emb").unwrap();
    assert_eq!(st.state, "building", "{st:?}");
    let (_, info) = search(&s.snapshot(), &all[2_000], 1, SearchMode::default());
    assert_eq!(info.method, "exact");
    s.pause_vector_builds(false);
    let st = s.wait_vector_index("emb").unwrap();
    assert_eq!((st.state.as_str(), st.rows), ("ready", 1_800));
    assert!(!st.last_build.unwrap().carried);
    let (hits, info) = search(&s.snapshot(), &all[2_000], 1, SearchMode::default());
    assert_eq!(info.method, "hnsw");
    assert_eq!(hits[0].0, s.snapshot().lookup_iri("urn:n2000").unwrap().0);
}

/// A compaction that changed few rows still carries the graph over on its own thread,
/// so the index is ready at the switch even while background builds are held.
#[test]
fn small_carries_stay_on_the_compaction_thread() {
    let all = clustered(3_000, 47);
    let s = store_with(Store::in_memory(StoreOptions::default()), &all);
    s.create_vector_index("emb", config(0)).unwrap();
    s.wait_vector_index("emb").unwrap();
    let mut del = String::new();
    for i in (0..3_000).step_by(100) {
        del += &format!(
            "DELETE DATA {{ <urn:n{i}> <{EMB}> \"{}\"^^<urn:x-sparkles:vector> }} ;\n",
            vector::canonical(&all[i])
        );
    }
    update(&s, del.trim_end_matches(";\n"), &QueryOptions::default()).unwrap();
    s.pause_vector_builds(true);
    s.compact().unwrap();
    let st = s.vector_index("emb").unwrap();
    assert_eq!((st.state.as_str(), st.rows), ("ready", 2_970), "{st:?}");
    assert!(st.last_build.unwrap().carried);
    s.pause_vector_builds(false);
}

/// The projection of index `emb`, computed at the head.
fn projection(s: &Store) -> vector::Projection {
    s.vector_projection(
        "emb",
        &vector::ProjectionConfig::default(),
        &|_| Ok(()),
        &|| Ok(()),
        &|_| {},
    )
    .unwrap()
}

/// A projection's file answers the same projection after a restart, only at the commit it
/// was made at, and a damaged file and one of an unknown version are left alone.
#[test]
fn a_projection_file_is_read_only_for_its_own_state() {
    let dir = tempfile::tempdir().unwrap();
    let vs = clustered(300, 11);
    let s = store_with(
        Store::open(dir.path(), StoreOptions::default()).unwrap(),
        &vs,
    );
    load(
        &s,
        "<urn:n1> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:C> .\n".into(),
    );
    s.create_vector_index("emb", config(0)).unwrap();
    s.wait_vector_index("emb").unwrap();
    let p = projection(&s);
    assert!(s.save_vector_projection(&p).unwrap());
    let pca = vector::ProjectionMethod::Pca;
    let none = |_: u64| Ok(());
    let go = || Ok(());
    // the bytes are heard before the columns are read, and a refusal is passed on
    let heard = std::sync::Mutex::new(0);
    let hear = |b: u64| {
        *heard.lock().unwrap() = b;
        Ok(())
    };
    s.load_vector_projection("emb", pca, &hear, &go)
        .unwrap()
        .expect("the file is of the head");
    assert_eq!(*heard.lock().unwrap(), p.bytes());
    assert!(
        s.load_vector_projection(
            "emb",
            pca,
            &|_| Err(sparkles_core::Error::invalid("no")),
            &go
        )
        .is_err()
    );
    drop(s);

    let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
    let r = s
        .load_vector_projection("emb", pca, &none, &go)
        .unwrap()
        .expect("the file outlives a restart");
    assert_eq!(r.subjects, p.subjects);
    assert_eq!(r.xy, p.xy);
    assert_eq!(r.classes, p.classes);
    assert_eq!(r.class_ids, p.class_ids);
    assert_eq!(r.class_counts, p.class_counts);
    assert_eq!(r.priority, p.priority);
    assert_eq!(r.bounds, p.bounds);
    assert_eq!(r.explained, p.explained);
    assert_eq!((r.vectors, r.dimension), (p.vectors, p.dimension));
    // no file was written for the other method
    let neighbours = vector::ProjectionMethod::Neighbours;
    assert!(
        s.load_vector_projection("emb", neighbours, &none, &go)
            .unwrap()
            .is_none()
    );

    let file = walk(dir.path())
        .into_iter()
        .find(|p| p.extension().is_some_and(|x| x == "spkp"))
        .expect("a projection file");
    let good = std::fs::read(&file).unwrap();
    let refused = |bytes: &[u8]| {
        std::fs::write(&file, bytes).unwrap();
        assert!(
            s.load_vector_projection("emb", pca, &none, &go)
                .unwrap()
                .is_none()
        );
        assert_eq!(std::fs::read(&file).unwrap(), bytes, "the file is kept");
        assert!(
            !vector::projection_file::check_files(file.parent().unwrap().parent().unwrap(), true)
                .is_empty()
        );
    };
    let mut newer = good.clone();
    newer[8] = 2;
    refused(&newer);
    for at in [0, 12, 40, good.len() / 2, good.len() - 1] {
        let mut bad = good.clone();
        bad[at] ^= 0x40;
        refused(&bad);
    }
    refused(&good[..good.len() - 1]);
    refused(&good[..10]);
    refused(&[good.as_slice(), &[0]].concat());

    // Recomputing the projection needs the index that reopen builds in the background.
    s.wait_vector_index("emb").unwrap();
    assert!(s.save_vector_projection(&projection(&s)).unwrap());
    assert!(
        s.load_vector_projection("emb", pca, &none, &go)
            .unwrap()
            .is_some()
    );
    // a commit ends its use, and dropping the index removes it
    load(&s, "<urn:x> <urn:p> <urn:y> .\n".into());
    assert!(
        s.load_vector_projection("emb", pca, &none, &go)
            .unwrap()
            .is_none()
    );
    // and nothing is admitted for a file that will not be read
    let refuse = |_: u64| Err(sparkles_core::Error::invalid("no"));
    assert!(
        s.load_vector_projection("emb", pca, &refuse, &go)
            .unwrap()
            .is_none()
    );
    assert!(file.exists());
    s.drop_vector_index("emb").unwrap();
    assert!(!file.exists());
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        if e.file_type().unwrap().is_dir() {
            out.extend(walk(&e.path()));
        } else {
            out.push(e.path());
        }
    }
    out
}

/// A store in memory keeps no projection file.
#[test]
fn a_store_in_memory_writes_no_projection() {
    let s = store_with(Store::in_memory(StoreOptions::default()), &clustered(50, 3));
    s.create_vector_index("emb", config(0)).unwrap();
    s.wait_vector_index("emb").unwrap();
    assert!(!s.save_vector_projection(&projection(&s)).unwrap());
}

/// A persistent store with index `emb` and its written projection, and the projection's file.
fn projected(
    dir: &std::path::Path,
    vs: &[Vec<f32>],
) -> (Store, vector::Projection, std::path::PathBuf) {
    let s = store_with(Store::open(dir, StoreOptions::default()).unwrap(), vs);
    s.create_vector_index("emb", config(0)).unwrap();
    s.wait_vector_index("emb").unwrap();
    let p = projection(&s);
    assert!(s.save_vector_projection(&p).unwrap());
    let file = walk(dir)
        .into_iter()
        .find(|p| p.extension().is_some_and(|x| x == "spkp"))
        .expect("a projection file");
    (s, p, file)
}

/// The file whose size was admitted is the file read, even when another one replaces it at
/// its path in between.
#[test]
fn a_projection_is_read_from_the_file_that_was_admitted() {
    let dir = tempfile::tempdir().unwrap();
    let (s, p, file) = projected(dir.path(), &clustered(200, 5));
    let go = || Ok(());
    let replace = |_: u64| {
        let other = file.with_extension("other");
        std::fs::write(&other, b"another file").unwrap();
        std::fs::rename(&other, &file).unwrap();
        Ok(())
    };
    let pca = vector::ProjectionMethod::Pca;
    let r = s
        .load_vector_projection("emb", pca, &replace, &go)
        .unwrap()
        .expect("the admitted file");
    assert_eq!((r.subjects, r.xy), (p.subjects, p.xy));
    assert_eq!(std::fs::read(&file).unwrap(), b"another file");
}

/// A cancellation or a deadline ends the read of a projection with its own error, at any
/// piece, and leaves the file for the next read.
#[test]
fn a_stopped_read_of_a_projection_is_no_damage() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let dir = tempfile::tempdir().unwrap();
    let (s, _, file) = projected(dir.path(), &clustered(200, 5));
    let good = std::fs::read(&file).unwrap();
    let pca = vector::ProjectionMethod::Pca;
    let calls = AtomicUsize::new(0);
    let count = || {
        calls.fetch_add(1, SeqCst);
        Ok(())
    };
    s.load_vector_projection("emb", pca, &|_| Ok(()), &count)
        .unwrap()
        .expect("the file is of the head");
    let all = calls.load(SeqCst);
    // before the admission, before each of the four columns of points, and at the end
    assert!(all >= 6, "{all}");
    for stop in 0..all {
        calls.store(0, SeqCst);
        let late = || match calls.fetch_add(1, SeqCst) {
            n if n < stop => Ok(()),
            _ => Err(sparkles_core::Error::Timeout),
        };
        let r = s.load_vector_projection("emb", pca, &|_| Ok(()), &late);
        assert!(matches!(r, Err(sparkles_core::Error::Timeout)), "{stop}");
    }
    let cancelled = || Err(sparkles_core::Error::Cancelled);
    let r = s.load_vector_projection("emb", pca, &|_| Ok(()), &cancelled);
    assert!(matches!(r, Err(sparkles_core::Error::Cancelled)));
    assert_eq!(std::fs::read(&file).unwrap(), good);
}

/// The full check and a load apply the columns' rules across the pieces they read.
#[test]
fn a_projection_file_is_checked_across_its_pieces() {
    use vector::projection_file::{PIECE, check_files};
    let dir = tempfile::tempdir().unwrap();
    let (s, p, file) = projected(dir.path(), &clustered(PIECE + 100, 5));
    let n = p.subjects.len();
    assert_eq!(n, PIECE + 100);
    let gen_dir = file.parent().unwrap().parent().unwrap();
    assert!(check_files(gen_dir, true).is_empty());
    let good = std::fs::read(&file).unwrap();
    let at = 16 + u32::from_le_bytes(good[12..16].try_into().unwrap()) as usize;
    // each change is written with a checksum that fits it
    let refused = |change: &dyn Fn(&mut [u8])| {
        let mut bad = good.clone();
        change(&mut bad[at..]);
        let end = bad.len() - 4;
        let mut crc = flate2::Crc::new();
        crc.update(&bad[..end]);
        bad[end..].copy_from_slice(&crc.sum().to_le_bytes());
        std::fs::write(&file, bad).unwrap();
        let found = check_files(gen_dir, true);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1, "inconsistent columns");
        // the headers alone show nothing
        assert!(check_files(gen_dir, false).is_empty());
        let pca = vector::ProjectionMethod::Pca;
        let r = s.load_vector_projection("emb", pca, &|_| Ok(()), &|| Ok(()));
        assert!(r.unwrap().is_none());
    };
    // the first subject of the second piece repeats the last of the first
    refused(&|b| b.copy_within((PIECE - 1) * 8..PIECE * 8, PIECE * 8));
    // the last position is not a number
    refused(&|b| b[n * 16 - 4..n * 16].copy_from_slice(&f32::NAN.to_le_bytes()));
    // the last class is none of the file's
    refused(&|b| b[n * 20 - 4..n * 20].copy_from_slice(&7u32.to_le_bytes()));
    std::fs::write(&file, &good).unwrap();
    assert!(check_files(gen_dir, true).is_empty());
}

/// A branch keeps no projection file and leaves its base's files alone, while it reads the
/// base's generation and after its own compaction.
#[test]
fn a_branch_leaves_the_projection_files_of_its_base() {
    let dir = tempfile::tempdir().unwrap();
    let (s, _, file) = projected(dir.path(), &clustered(80, 7));
    let index = file.with_file_name("emb.spkv");
    let before = (
        std::fs::read(&file).unwrap(),
        std::fs::read(&index).unwrap(),
    );
    let pca = vector::ProjectionMethod::Pca;
    let files = || {
        walk(dir.path())
            .into_iter()
            .filter(|p| p.extension().is_some_and(|x| x == "spkp"))
            .collect::<Vec<_>>()
    };
    for (name, compacted) in [("linked", false), ("unlinked", true)] {
        s.create_branch(name, &Default::default()).unwrap();
        let work = s.branch(name).unwrap();
        work.wait_vector_index("emb").unwrap();
        if compacted {
            load(&work, "<urn:x> <urn:p> <urn:y> .\n".into());
            work.compact().unwrap();
            work.wait_vector_index("emb").unwrap();
        }
        assert_eq!(
            work.snapshot().generation.linked().is_none(),
            compacted,
            "{name}"
        );
        let loaded = || {
            work.load_vector_projection("emb", pca, &|_| Ok(()), &|| Ok(()))
                .unwrap()
        };
        assert!(loaded().is_none(), "{name}");
        assert!(!work.save_vector_projection(&projection(&work)).unwrap());
        assert!(loaded().is_none(), "{name}");
        assert_eq!(files(), std::slice::from_ref(&file), "{name}");
        // replaced, then dropped
        let mut changed = config(0);
        changed.hnsw.as_mut().unwrap().m = 10;
        work.create_vector_index("emb", changed).unwrap();
        work.wait_vector_index("emb").unwrap();
        work.drop_vector_index("emb").unwrap();
        assert_eq!(files(), std::slice::from_ref(&file), "{name}");
        let after = (
            std::fs::read(&file).unwrap(),
            std::fs::read(&index).unwrap(),
        );
        assert!(after == before, "{name}");
    }
    // the base still reads its own, and drops it with its index
    let r = s.load_vector_projection("emb", pca, &|_| Ok(()), &|| Ok(()));
    assert!(r.unwrap().is_some());
    s.drop_vector_index("emb").unwrap();
    assert!(files().is_empty());
}
