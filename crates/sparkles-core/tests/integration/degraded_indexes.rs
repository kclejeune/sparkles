//! Configuration-dependent operations must fail explicitly even when a query
//! reaches the index indirectly or reads an older retained commit.
use sparkles_core::history::At;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::query;
use sparkles_core::store::{Snapshot, Store};
use std::sync::Arc;

const PREFIXES: &str = "PREFIX spk: <urn:x-sparkles:> PREFIX geo: <http://www.opengis.net/ont/geosparql#> PREFIX geof: <http://www.opengis.net/def/function/geosparql/> PREFIX spatial: <http://jena.apache.org/spatial#> PREFIX spatialF: <http://jena.apache.org/function/spatial#> PREFIX uom: <http://www.opengis.net/def/uom/OGC/1.0/> ";
const WINDOW: &str = "SELECT ?s WHERE { ?s spatial:withinBox (0 0 2 2) }";

fn fixture(index: &str) -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let store = Store::open(root, Default::default()).unwrap();
    let data = br#"<urn:a> <urn:emb> "[1,0]"^^<urn:x-sparkles:vector> .
        <urn:a> <http://www.w3.org/2000/01/rdf-schema#label> "brown fox" .
        <urn:a> <http://www.opengis.net/ont/geosparql#asWKT> "POINT(1 1)"^^<http://www.opengis.net/ont/geosparql#wktLiteral> ."#;
    store
        .load(&[Source::from_bytes(data.to_vec(), RdfFormat::NTriples, None)])
        .unwrap();
    if index == "vector" {
        store.enable_text(Default::default()).unwrap();
    }
    drop(store);
    std::fs::create_dir(root.join(format!("{index}.json"))).unwrap();
    let store = Store::open(root, Default::default()).unwrap();
    assert!(store.snapshot().check_index_config(index).is_err());
    (dir, store)
}

fn refuses(snap: Arc<Snapshot>, q: &str, index: &str) {
    match query(snap, &format!("{PREFIXES}{q}"), &Default::default()) {
        Err(e) => {
            assert_eq!(e.code(), "index-degraded", "{q}: {e}");
            assert!(e.to_string().contains(index), "{q}: {e}");
        }
        Ok(_) => panic!("silently accepted {q}"),
    }
}

#[test]
fn bound_vector_text() {
    let (_dir, store) = fixture("vector");
    refuses(
        store.snapshot(),
        r#"SELECT ?s { VALUES ?q { "brown" } (?s ?score) spk:vectorSearch (<urn:emb> ?q 1 "metric:dot") }"#,
        "vector",
    );
}

#[test]
fn bound_hybrid_text() {
    let (_dir, store) = fixture("vector");
    refuses(
        store.snapshot(),
        r#"SELECT ?s { VALUES ?q { "brown"@en } (?s ?score) spk:hybridSearch (("brown") (<urn:emb> ?q 1 "metric:dot") 1) }"#,
        "vector",
    );
}

#[test]
fn predicate_metric() {
    let (_dir, store) = fixture("vector");
    refuses(
        store.snapshot(),
        r#"SELECT ?s { (?s ?score) spk:vectorSearch (<urn:emb> "[1,0]"^^spk:vector 1) }"#,
        "vector",
    );
}

#[test]
fn historical_spatial_query() {
    let (_dir, store) = fixture("geo");
    let seq = store.head_commit().seq;
    sparkles_core::sparql::update::update(
        &store,
        "INSERT DATA { <urn:b> <urn:p> 1 }",
        &Default::default(),
    )
    .unwrap();
    let (past, _) = store
        .snapshot_at(&At::Commit(seq), &Default::default())
        .unwrap();
    refuses(past, WINDOW, "geo");
}

#[test]
fn failed_geo_disable() {
    let (dir, store) = fixture("geo");
    assert!(store.disable_geo().is_err());
    assert!(store.degraded_indexes().iter().any(|f| f.index == "geo"));
    refuses(store.snapshot(), WINDOW, "geo");
    std::fs::remove_dir(dir.path().join("geo.json")).unwrap();
    store.disable_geo().unwrap();
    assert!(store.degraded_indexes().is_empty());
}

#[test]
fn topological_rewrite() {
    let (_dir, store) = fixture("geo");
    refuses(store.snapshot(), "SELECT ?a { ?a geo:sfWithin ?b }", "geo");
}

#[test]
fn geosparql_distance() {
    let (_dir, store) = fixture("geo");
    refuses(
        store.snapshot(),
        r#"SELECT (geof:distance("POINT(1 1)"^^geo:wktLiteral, "POINT(2 2)"^^geo:wktLiteral, uom:metre) AS ?d) WHERE {}"#,
        "geo",
    );
}

#[test]
fn jena_distance() {
    let (_dir, store) = fixture("geo");
    refuses(
        store.snapshot(),
        r#"SELECT (spatialF:distance("POINT(1 1)"^^geo:wktLiteral, "POINT(2 2)"^^geo:wktLiteral, uom:metre) AS ?d) WHERE {}"#,
        "geo",
    );
}

#[test]
fn predicate_topk_dimension() {
    let (_dir, store) = fixture("vector");
    refuses(
        store.snapshot(),
        r#"SELECT ?s { ?s <urn:emb> ?v } ORDER BY DESC(spk:cosine(?v, "[1,0]"^^spk:vector)) LIMIT 1"#,
        "vector",
    );
}

#[test]
fn explicit_metric_still_needs_the_index_dimension() {
    let (_dir, store) = fixture("vector");
    refuses(
        store.snapshot(),
        r#"SELECT ?s { (?s ?score) spk:vectorSearch (<urn:emb> "[1,0]"^^spk:vector 1 "metric:dot") }"#,
        "vector",
    );
}

#[test]
fn calculations_independent_of_index_settings_work() {
    for index in ["geo", "vector"] {
        let (_dir, store) = fixture(index);
        let q = r#"ASK { ?s <urn:emb> ?v FILTER(spk:dot(?v, "[1,0]"^^spk:vector) > 0 && geof:sfEquals("POINT(1 1)"^^geo:wktLiteral, "POINT(1 1)"^^geo:wktLiteral)) }"#;
        assert!(
            query(
                store.snapshot(),
                &format!("{PREFIXES}{q}"),
                &Default::default()
            )
            .unwrap()
            .boolean
        );
    }
}
