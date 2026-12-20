//! A physical index can cover every assertion and still miss the best answer.
#![cfg(feature = "reasoning")]

use sparkles::Dataset;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::{Optimizations, PlanInfo, QueryOptions, query};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_reasoner::{Profile, ReasonOptions, Storage, materialize};

const PREFIXES: &str = "
    PREFIX : <urn:ex:>
    PREFIX spk: <urn:x-sparkles:>
    PREFIX spatial: <http://jena.apache.org/spatial#>
    PREFIX geo: <http://www.opengis.net/ont/geosparql#>
    PREFIX geof: <http://www.opengis.net/def/function/geosparql/>
";

fn base(data: &str) -> Store {
    let store = Store::in_memory(StoreOptions {
        union_default_graph: true,
        ..Default::default()
    });
    store
        .load(&[Source::from_bytes(
            format!("{PREFIXES}{data}").into_bytes(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();
    store.compact().unwrap();
    assert!(store.snapshot().delta.is_empty());
    store
}

fn derive(store: &Store, predicate: &str, storage: Storage) {
    derive_count(store, predicate, storage, 1);
}

fn derive_count(store: &Store, predicate: &str, storage: Storage, expected: u64) {
    let rule = format!("[copy: (?s <urn:ex:source> ?v) -> (?s <{predicate}> ?v)]");
    let report = materialize(
        store,
        &Profile::Rules(rule),
        &ReasonOptions {
            storage,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(report.inferred, expected);
    if storage == Storage::Layer {
        assert!(store.snapshot().delta.is_empty());
        assert!(store.snapshot().derived_layer().is_some());
    }
}

fn has(plan: &PlanInfo, op: &str) -> bool {
    plan.operator == op || plan.children.iter().any(|p| has(p, op))
}

fn run(store: &Store, q: &str, op: &str, patterns: bool, expects_op: bool) -> Vec<Vec<String>> {
    let opts = QueryOptions {
        no_cache: true,
        optimizations: Some(Optimizations {
            predicate_patterns: patterns,
            ..Optimizations::ALL
        }),
        ..Default::default()
    };
    let result = query(store.snapshot(), &format!("{PREFIXES}{q}"), &opts).unwrap();

    let mut rows: Vec<_> = result
        .rows()
        .unwrap()
        .iter()
        .map(|row| {
            row.values()
                .iter()
                .map(|v| match v.as_ref().unwrap() {
                    oxrdf::Term::NamedNode(n) => n.as_str().to_owned(),
                    oxrdf::Term::Literal(l) => l.value().to_owned(),
                    v => v.to_string(),
                })
                .collect::<Vec<_>>()
        })
        .collect();
    rows.sort();
    assert_eq!(
        has(result.plan(), op),
        expects_op,
        "{q} yielded {rows:?} with plan {:#?}",
        result.plan()
    );
    rows
}

#[test]
fn union_default_vector_top_k_finds_an_inferred_winner() {
    let q = r#"SELECT ?s { ?s :emb ?v } ORDER BY DESC(spk:cosine(?v,"[1,0]"^^spk:vector)) LIMIT 1"#;
    for storage in [Storage::Graph, Storage::Layer] {
        let store =
            base(r#":winner :source "[1,0]"^^spk:vector . :g { :other :emb "[0,1]"^^spk:vector }"#);
        store
            .create_vector_index(
                "emb",
                sparkles_core::vector::VectorIndexConfig::new("urn:ex:emb", 2),
            )
            .unwrap();
        assert_eq!(store.wait_vector_index("emb").unwrap().state, "ready");
        derive(&store, "urn:ex:emb", storage);
        assert_eq!(
            run(&store, q, "VectorSearch", true, storage == Storage::Graph),
            [["urn:ex:winner"]]
        );
    }
}

#[cfg(feature = "geo")]
fn spatial(q: &str, op: &str, expected: &[&str]) {
    // A selective window makes the planner choose the index on the graph control.
    let mut data = String::from(
        r#"
        :winner :source "POINT(1 1)"^^geo:wktLiteral .
        :g {
            :area geo:asWKT "POLYGON((0 0, 3 0, 3 3, 0 3, 0 0))"^^geo:wktLiteral .
    "#,
    );
    for i in 0..80 {
        data.push_str(&format!(
            r#":far{i} geo:asWKT "POINT({i} 30)"^^geo:wktLiteral . "#
        ));
    }
    data.push('}');
    for storage in [Storage::Graph, Storage::Layer] {
        let store = base(&data);
        store.enable_geo(Default::default()).unwrap();
        assert_eq!(store.wait_geo().unwrap().state.as_str(), "ready");
        derive(
            &store,
            "http://www.opengis.net/ont/geosparql#asWKT",
            storage,
        );
        assert_eq!(store.wait_geo().unwrap().state.as_str(), "ready");
        assert_eq!(
            run(&store, q, op, true, storage == Storage::Graph),
            [expected]
        );
    }
}

#[test]
#[cfg(feature = "geo")]
fn spatial_filter_finds_inferred_geometry() {
    spatial(
        r#"SELECT ?s { ?s geo:asWKT ?w FILTER(geof:sfEquals(?w,"POINT(1 1)"^^geo:wktLiteral)) }"#,
        "SpatialScan",
        &["urn:ex:winner"],
    );
}

#[test]
#[cfg(feature = "geo")]
fn spatial_join_finds_inferred_geometry() {
    spatial(
        "SELECT ?a ?b { ?a geo:asWKT ?x . ?b geo:asWKT ?y FILTER(geof:sfContains(?x,?y) && ?a != ?b) }",
        "SpatialJoin",
        &["urn:ex:area", "urn:ex:winner"],
    );
}

#[test]
#[cfg(feature = "geo")]
fn nearest_neighbour_finds_inferred_geometry() {
    spatial(
        r#"SELECT ?s { ?s geo:asWKT ?w FILTER(?s != :area) } ORDER BY geof:metricDistance(?w,"POINT(1 1)"^^geo:wktLiteral) LIMIT 1"#,
        "SpatialKnn",
        &["urn:ex:winner"],
    );
}

fn patterns(q: &str, op: &str, expected: &[[&str; 2]]) {
    for storage in [Storage::Graph, Storage::Layer] {
        let store = base(":winner :source :v . :g { :original :p :v }");
        assert!(
            store
                .snapshot()
                .generation
                .patterns
                .file
                .as_ref()
                .unwrap()
                .table(sparkles_core::patterns::Scope::Named)
                .is_some()
        );
        derive(&store, "urn:ex:q", storage);
        for on in [true, false] {
            assert_eq!(
                run(&store, q, op, on, on && storage == Storage::Graph),
                expected
            );
        }
    }
}

#[test]
fn named_predicate_counts_include_inferred_subjects() {
    patterns(
        "SELECT ?p (COUNT(DISTINCT ?s) AS ?n) WHERE { GRAPH <urn:x-arq:UnionGraph> { ?s ?p ?o } } GROUP BY ?p",
        "PatternCount",
        &[["urn:ex:p", "1"], ["urn:ex:q", "1"]],
    );
}

#[test]
fn named_has_predicate_includes_inferred_pairs() {
    patterns(
        "SELECT ?s ?p WHERE { GRAPH <urn:x-arq:UnionGraph> { ?s spk:hasPredicate ?p } }",
        "PatternScan",
        &[
            ["urn:ex:original", "urn:ex:p"],
            ["urn:ex:winner", "urn:ex:q"],
        ],
    );
}

#[test]
fn class_statistics_include_layer_only_types_after_compaction() {
    let store = base(":winner :source :Class . :g { :original a :Class }");
    derive(&store, oxrdf::vocab::rdf::TYPE.as_str(), Storage::Layer);
    let ds = Dataset::from_store(store);
    let stats = ds.stats(&Default::default()).unwrap();
    assert_eq!(
        stats
            .classes
            .iter()
            .find(|c| c.iri == "urn:ex:Class")
            .unwrap()
            .instances,
        2
    );
}

#[test]
#[cfg(feature = "geo")]
fn lateral_nearest_neighbour_finds_inferred_geometry() {
    spatial(
        r#"SELECT ?s {
            VALUES ?origin { "POINT(1 1)"^^geo:wktLiteral }
            LATERAL {
                SELECT ?origin ?s ?d {
                    ?s geo:asWKT ?w
                    BIND(geof:metricDistance(?origin, ?w) AS ?d)
                    FILTER(BOUND(?d) && ?s != :area)
                } ORDER BY ?d LIMIT 1
            }
        }"#,
        "SpatialKnn",
        &["urn:ex:winner"],
    );
}

#[test]
fn schema_predicate_pruning_requires_complete_tables() {
    use sparkles_core::patterns::predicates_of_subjects;
    let store = base(":winner :source :v . :g { :original :p :v }");
    derive(&store, "urn:ex:q", Storage::Layer);
    let snap = store.snapshot();
    let subjects = [snap.lookup_iri("urn:ex:winner").unwrap().0];
    let used = |view: &sparkles_core::store::Snapshot| {
        predicates_of_subjects(view, &subjects, &|| Ok(())).unwrap()
    };
    assert!(used(&snap.asserted()).is_some());
    assert!(used(&snap).is_none());
}

#[test]
fn layer_only_predicate_statistics_count_distinct_terms() {
    for storage in [Storage::Graph, Storage::Layer] {
        let store = base(":a :source :x, :y . :b :source :x . :c :source :y .");
        derive_count(&store, "urn:ex:q", storage, 4);
        let stats = Dataset::from_store(store)
            .stats(&Default::default())
            .unwrap();
        let q = stats
            .predicates
            .iter()
            .find(|p| p.iri == "urn:ex:q")
            .unwrap();
        assert_eq!(
            (q.count, q.distinct_subjects, q.distinct_objects),
            (4, 3, 2),
            "{storage:?}"
        );
    }
}

#[cfg(feature = "geo")]
mod spatial_properties {
    use super::*;
    use sparkles_core::geo::GeoConfig;
    use sparkles_core::sparql::{CursorOptions, FallbackPolicy, select_cursor};

    fn check(q: &str, op: &str, expected: &str, stream: bool) {
        for storage in [Storage::Graph, Storage::Layer] {
            // The base geometry is close enough to compete in a limited nearby search.
            let store = base(
                r#"
                :point :source "POINT(1 1)"^^geo:wktLiteral .
                :g {
                    :winner geo:hasGeometry :point .
                    :other geo:hasGeometry :second .
                    :second geo:asWKT "POINT(1.5 1.5)"^^geo:wktLiteral .
                }
            "#,
            );
            store
                .enable_geo(GeoConfig {
                    query_rewrite: true,
                    ..Default::default()
                })
                .unwrap();
            derive(
                &store,
                "http://www.opengis.net/ont/geosparql#asWKT",
                storage,
            );
            assert_eq!(store.wait_geo().unwrap().state.as_str(), "ready");
            assert_eq!(run(&store, q, op, true, true), [[expected]], "{storage:?}");
            if stream {
                let mut cursor = select_cursor(
                    store.snapshot(),
                    &format!("{PREFIXES}{q}"),
                    &QueryOptions {
                        no_cache: true,
                        ..Default::default()
                    },
                    &CursorOptions {
                        batch_rows: 1,
                        fallback: FallbackPolicy::RejectMaterialization,
                        ..Default::default()
                    },
                )
                .unwrap();
                let mut rows = Vec::new();
                while let Some(batch) = cursor.next_batch().unwrap() {
                    for i in 0..batch.len() {
                        rows.push(
                            batch.row(i).unwrap().values()[0]
                                .as_ref()
                                .unwrap()
                                .to_string(),
                        );
                    }
                }
                assert_eq!(rows, [format!("<{expected}>")], "{storage:?}");
            }
        }
    }

    #[test]
    fn spatial_equals_matches_the_inferred_point() {
        check(
            r#"SELECT ?s { ?s spatial:equals "POINT(1 1)"^^geo:wktLiteral }"#,
            "SpatialRelate",
            "urn:ex:point",
            true,
        );
    }

    #[test]
    fn rewritten_sf_within_matches_the_inferred_point() {
        check(
            r#"SELECT ?s { ?s geo:sfWithin "POLYGON((0 0, 1.2 0, 1.2 1.2, 0 1.2, 0 0))"^^geo:wktLiteral }"#,
            "SpatialRelate",
            "urn:ex:point",
            true,
        );
    }

    #[test]
    fn within_box_finds_the_feature_with_inferred_geometry() {
        check(
            "SELECT ?s { ?s spatial:withinBox(0 0 1.2 1.2) }",
            "SpatialPf",
            "urn:ex:winner",
            true,
        );
    }

    #[test]
    fn limited_nearby_prefers_the_feature_with_inferred_geometry() {
        // Limited property functions use the eager nearest-first operator.
        check(
            "SELECT ?s { ?s spatial:nearby(1 1 100000 <http://www.opengis.net/def/uom/OGC/1.0/metre> 1) }",
            "SpatialPf",
            "urn:ex:winner",
            false,
        );
    }
}
