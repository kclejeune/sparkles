//! Configuration-dependent operations must fail explicitly even when a query
//! reaches the index indirectly or reads an older retained commit.
use sparkles_core::history::At;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::query;
use sparkles_core::store::{AuxiliaryIndex, Snapshot, Store, StoreOptions};
use std::sync::Arc;

const PREFIXES: &str = "PREFIX spk: <urn:x-sparkles:> PREFIX geo: <http://www.opengis.net/ont/geosparql#> PREFIX geof: <http://www.opengis.net/def/function/geosparql/> PREFIX spatial: <http://jena.apache.org/spatial#> PREFIX spatialF: <http://jena.apache.org/function/spatial#> PREFIX uom: <http://www.opengis.net/def/uom/OGC/1.0/> ";
const WINDOW: &str = "SELECT ?s WHERE { ?s spatial:withinBox (0 0 2 2) }";

fn fixture(index: AuxiliaryIndex) -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let store = Store::open(root, Default::default()).unwrap();
    let data = br#"<urn:a> <urn:emb> "[1,0]"^^<urn:x-sparkles:vector> .
        <urn:a> <http://www.w3.org/2000/01/rdf-schema#label> "brown fox" .
        <urn:a> <http://www.opengis.net/ont/geosparql#asWKT> "POINT(1 1)"^^<http://www.opengis.net/ont/geosparql#wktLiteral> ."#;
    store
        .load(&[Source::from_bytes(data.to_vec(), RdfFormat::NTriples, None)])
        .unwrap();
    if index == AuxiliaryIndex::Vector {
        store.enable_text(Default::default()).unwrap();
    }
    drop(store);
    std::fs::create_dir(root.join(format!("{index}.json"))).unwrap();
    let store = Store::open(
        root,
        StoreOptions {
            result_cache_min_ms: 0.0,
            ..Default::default()
        },
    )
    .unwrap();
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
    let (_dir, store) = fixture(AuxiliaryIndex::Vector);
    refuses(
        store.snapshot(),
        r#"SELECT ?s { VALUES ?q { "brown" } (?s ?score) spk:vectorSearch (<urn:emb> ?q 1 "metric:dot") }"#,
        "vector",
    );
}

#[test]
fn bound_hybrid_text() {
    let (_dir, store) = fixture(AuxiliaryIndex::Vector);
    refuses(
        store.snapshot(),
        r#"SELECT ?s { VALUES ?q { "brown"@en } (?s ?score) spk:hybridSearch (("brown") (<urn:emb> ?q 1 "metric:dot") 1) }"#,
        "vector",
    );
}

#[test]
fn predicate_metric() {
    let (_dir, store) = fixture(AuxiliaryIndex::Vector);
    refuses(
        store.snapshot(),
        r#"SELECT ?s { (?s ?score) spk:vectorSearch (<urn:emb> "[1,0]"^^spk:vector 1) }"#,
        "vector",
    );
}

#[test]
fn historical_spatial_query() {
    let (_dir, store) = fixture(AuxiliaryIndex::Geo);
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
    let (dir, store) = fixture(AuxiliaryIndex::Geo);
    assert!(store.disable_geo().is_err());
    assert!(
        store
            .degraded_indexes()
            .iter()
            .any(|f| f.index == AuxiliaryIndex::Geo)
    );
    refuses(store.snapshot(), WINDOW, "geo");
    std::fs::remove_dir(dir.path().join("geo.json")).unwrap();
    store.disable_geo().unwrap();
    assert!(store.degraded_indexes().is_empty());
}

#[test]
fn topological_rewrite() {
    let (_dir, store) = fixture(AuxiliaryIndex::Geo);
    refuses(store.snapshot(), "SELECT ?a { ?a geo:sfWithin ?b }", "geo");
}

#[test]
fn geosparql_distance() {
    let (_dir, store) = fixture(AuxiliaryIndex::Geo);
    refuses(
        store.snapshot(),
        r#"SELECT (geof:distance("POINT(1 1)"^^geo:wktLiteral, "POINT(2 2)"^^geo:wktLiteral, uom:metre) AS ?d) WHERE {}"#,
        "geo",
    );
}

#[test]
fn jena_distance() {
    let (_dir, store) = fixture(AuxiliaryIndex::Geo);
    refuses(
        store.snapshot(),
        r#"SELECT (spatialF:distance("POINT(1 1)"^^geo:wktLiteral, "POINT(2 2)"^^geo:wktLiteral, uom:metre) AS ?d) WHERE {}"#,
        "geo",
    );
}

#[test]
fn predicate_topk_dimension() {
    let (_dir, store) = fixture(AuxiliaryIndex::Vector);
    refuses(
        store.snapshot(),
        r#"SELECT ?s { ?s <urn:emb> ?v } ORDER BY DESC(spk:cosine(?v, "[1,0]"^^spk:vector)) LIMIT 1"#,
        "vector",
    );
}

#[test]
fn explicit_metric_still_needs_the_index_dimension() {
    let (_dir, store) = fixture(AuxiliaryIndex::Vector);
    refuses(
        store.snapshot(),
        r#"SELECT ?s { (?s ?score) spk:vectorSearch (<urn:emb> "[1,0]"^^spk:vector 1 "metric:dot") }"#,
        "vector",
    );
}

#[test]
fn calculations_independent_of_index_settings_work() {
    for index in [AuxiliaryIndex::Geo, AuxiliaryIndex::Vector] {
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

const DISTANCE_JOIN: &str = "SELECT ?a ?b {
    ?a geo:asWKT ?wa . ?b geo:asWKT ?wb .
    FILTER(geof:metricDistance(?wa, ?wb) < 1000)
}";
const LATERAL_KNN: &str = "SELECT ?a ?b ?d {
    ?a geo:asWKT ?wa .
    LATERAL {
        SELECT ?wa ?b ?d {
            ?b geo:asWKT ?wb .
            BIND(geof:metricDistance(?wa, ?wb) AS ?d)
            FILTER(BOUND(?d))
        } ORDER BY ?d ?b LIMIT 1
    }
}";

#[test]
fn eager_distance_join() {
    let (_dir, store) = fixture(AuxiliaryIndex::Geo);
    refuses(store.snapshot(), DISTANCE_JOIN, "geo");
    // A topological join needs no configured distance model.
    let q = "ASK { ?a geo:asWKT ?wa . ?b geo:asWKT ?wb . FILTER(geof:sfIntersects(?wa, ?wb)) }";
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

#[test]
fn cursor_distance_join() {
    let (_dir, store) = fixture(AuxiliaryIndex::Geo);
    let result = sparkles_core::sparql::select_cursor(
        store.snapshot(),
        &format!("{PREFIXES}{DISTANCE_JOIN}"),
        &Default::default(),
        &Default::default(),
    );
    let err = result.err().expect("refuse before publishing cursor");
    assert_eq!(err.code(), "index-degraded");
    assert!(err.to_string().contains("geo"));
}

#[test]
fn lateral_nearest_neighbour() {
    let (_dir, store) = fixture(AuxiliaryIndex::Geo);
    refuses(store.snapshot(), LATERAL_KNN, "geo");
}

#[test]
fn checked_metric_property() {
    let (_dir, store) = fixture(AuxiliaryIndex::Geo);
    let result = sparkles_core::sparql::query_snapshot_prepared(
        store.snapshot(),
        &format!("{PREFIXES}SELECT ?g ?v {{ ?g geo:hasMetricLength ?v }}"),
        Default::default(),
    );
    let err = result
        .err()
        .expect("metric properties require geo settings");
    assert_eq!(err.code(), "index-degraded");
    assert!(err.to_string().contains("geo"));
}

#[test]
fn cold_branch_spatial_query() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), Default::default()).unwrap();
    let id = store.create_branch("cold", &Default::default()).unwrap().id;
    let branch = store.branch("cold").unwrap();
    sparkles_core::sparql::update::update(
        &branch,
        "INSERT DATA { <urn:b> <urn:p> 1 }",
        &Default::default(),
    )
    .unwrap();
    let at = At::Commit(branch.head_commit().seq);
    let path = branch.root().unwrap().join("geo.json");
    drop(branch);
    drop(store);
    let store = Store::open(dir.path(), Default::default()).unwrap();
    let read = || store.snapshot_of_branch_limited(id, &at, &Default::default(), 64 << 20);
    // A control failure while decoding geo.json must still abort the read.
    std::fs::write(&path, vec![b' '; 1 << 20]).unwrap();
    assert!(matches!(
        read(),
        Err(sparkles_core::error::Error::BudgetExceeded(_))
    ));
    for bad in [Some("{"), Some(r#"{"formatVersion":999}"#), None] {
        if let Some(contents) = bad {
            std::fs::write(&path, contents).unwrap();
        } else {
            std::fs::remove_file(&path).unwrap();
            std::fs::create_dir(&path).unwrap();
        }
        let (past, _, origin) = read().unwrap();
        assert_eq!(origin, id);
        assert!(
            store
                .try_resident_branch(id, &Default::default())
                .unwrap()
                .is_none()
        );
        assert!(
            query(
                past.clone(),
                "ASK { <urn:b> <urn:p> 1 }",
                &Default::default()
            )
            .unwrap()
            .boolean
        );
        refuses(past, WINDOW, "geo");
    }
}

#[test]
fn cached_history_after_geo_repair() {
    let (dir, store) = fixture(AuxiliaryIndex::Geo);
    let at = At::Commit(store.head_commit().seq);
    sparkles_core::sparql::update::update(
        &store,
        "INSERT DATA { <urn:b> <urn:p> 1 }",
        &Default::default(),
    )
    .unwrap();
    let read = || store.snapshot_at(&at, &Default::default()).unwrap().0;
    let held = read();
    refuses(held.clone(), WINDOW, "geo");
    let hits = store.history().hits;
    std::fs::remove_dir(dir.path().join("geo.json")).unwrap();
    store.disable_geo().unwrap();
    let repaired = read();
    assert_eq!(store.history().hits, hits + 1);
    let scalar = "SELECT ?s (geof:metricDistance(?w, ?w) < 1 AS ?ok) WHERE { ?s geo:asWKT ?w }";
    let q = format!("{PREFIXES}{scalar}");
    query(repaired.clone(), &q, &Default::default()).unwrap();
    let hits_before = store.result_cache().hits();
    query(repaired.clone(), &q, &Default::default()).unwrap();
    assert!(store.result_cache().hits() > hits_before);
    refuses(held.clone(), scalar, "geo");
    query(
        repaired.clone(),
        &format!("{PREFIXES}{WINDOW}"),
        &Default::default(),
    )
    .unwrap();
    store
        .enable_geo(sparkles_core::geo::GeoConfig {
            query_rewrite: true,
            ..Default::default()
        })
        .unwrap();
    let enabled = read();
    assert_eq!(store.history().hits, hits + 2);
    assert!(enabled.geo.as_ref().unwrap().config.query_rewrite);
    assert!(repaired.geo.is_none());
    refuses(held, WINDOW, "geo");
}

#[test]
fn cached_scalar_distance_tracks_the_model() {
    use sparkles_core::geo::{DistanceModel, GeoConfig};
    let (dir, store) = fixture(AuxiliaryIndex::Geo);
    std::fs::remove_dir(dir.path().join("geo.json")).unwrap();
    let configure = |distance| {
        store
            .enable_geo(GeoConfig {
                distance,
                ..Default::default()
            })
            .unwrap();
        store.snapshot()
    };
    // One degree of latitude from the equator spans less than 111 km on
    // the ellipsoid and more on the sphere.
    let q = format!(
        r#"{PREFIXES}SELECT ?s WHERE {{ ?s geo:asWKT ?w
        FILTER(geof:metricDistance(?w, "POINT(1 0)"^^geo:wktLiteral) < 111000) }}"#
    );
    let count = |snap| query(snap, &q, &Default::default()).unwrap().len();
    let geodesic = configure(DistanceModel::Geodesic);
    assert_eq!(count(geodesic.clone()), 1);
    assert_eq!(count(configure(DistanceModel::Haversine)), 0);
    assert_eq!(count(geodesic), 1);
}
