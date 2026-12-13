//! Spatial joins and nearest-neighbour ordering end to end: the acceptance cases, the
//! plans and warnings EXPLAIN shows, and random data on which every rewritten query
//! answers as the plain plan does (the `spatial_join` and `spatial_knn` optimizations
//! switched off): in the default graph, under `GRAPH ?g`, over a merged default graph,
//! with optional parts and duplicate rows, and with rows written after the index was
//! built.
#![cfg(feature = "geo")]

use oxrdf::Term;
use sparkles_core::geo::GeoConfig;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::{Optimizations, PlanInfo, QueryOptions, QueryResult, query};
use sparkles_core::store::{Snapshot, Store, StoreOptions};
use std::sync::Arc;

const FIXTURE: &str = r#"
@prefix ex: <http://example.org/> .
@prefix geo: <http://www.opengis.net/ont/geosparql#> .
ex:A geo:hasDefaultGeometry ex:gA . ex:gA geo:asWKT "POLYGON((0 0, 10 0, 10 10, 0 10, 0 0))"^^geo:wktLiteral .
ex:B geo:hasDefaultGeometry ex:gB . ex:gB geo:asWKT "POLYGON((5 5, 15 5, 15 15, 5 15, 5 5))"^^geo:wktLiteral .
ex:C geo:hasDefaultGeometry ex:gC . ex:gC geo:asWKT "POLYGON((10 0, 20 0, 20 10, 10 10, 10 0))"^^geo:wktLiteral .
ex:p1 geo:hasGeometry ex:g1 .  ex:g1 geo:asWKT "POINT(2 2)"^^geo:wktLiteral .
ex:p2 geo:hasGeometry ex:g2 .  ex:g2 geo:asWKT "<http://www.opengis.net/def/crs/EPSG/0/4326> POINT(2 12)"^^geo:wktLiteral .
ex:p3 geo:hasGeometry ex:g3 .  ex:g3 geo:asGeoJSON "{\"type\":\"Point\",\"coordinates\":[30,30]}"^^geo:geoJSONLiteral .
ex:bad geo:hasGeometry ex:gX . ex:gX geo:asWKT "POINT(1)"^^geo:wktLiteral .
ex:nil geo:hasGeometry ex:gE . ex:gE geo:asWKT ""^^geo:wktLiteral .
ex:mars geo:hasGeometry ex:gM . ex:gM geo:asWKT "<http://example.org/crs/mars> POINT(1 1)"^^geo:wktLiteral .
ex:G1 { ex:p4 geo:hasGeometry ex:g4 . ex:g4 geo:asWKT "POINT(3 3)"^^geo:wktLiteral . }
"#;

const P: &str = "PREFIX ex: <http://example.org/> \
    PREFIX geo: <http://www.opengis.net/ont/geosparql#> \
    PREFIX geof: <http://www.opengis.net/def/function/geosparql/> \
    PREFIX uom: <http://www.opengis.net/def/uom/OGC/1.0/> ";

fn load(s: &Store, data: &str) {
    s.load(&[Source::from_bytes(
        data.as_bytes().to_vec(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap();
}

/// Query options with the spatial join and nearest-neighbour rewrites on or off.
fn opts(on: bool) -> QueryOptions {
    let mut o = Optimizations::ALL;
    o.spatial_join = on;
    o.spatial_knn = on;
    QueryOptions {
        optimizations: Some(o),
        no_cache: true,
        ..Default::default()
    }
}

fn run(snap: &Arc<Snapshot>, q: &str, o: &QueryOptions) -> QueryResult {
    let q = format!("{P}{q}");
    query(snap.clone(), &q, o).unwrap_or_else(|e| panic!("{q}: {e}"))
}

fn term(t: Option<Term>) -> String {
    t.map_or("UNDEF".into(), |t| {
        t.to_string()
            .replace("<http://example.org/", "")
            .replace('>', "")
    })
}

/// The solutions as text, sorted (a multiset).
fn rows(r: &QueryResult) -> Vec<String> {
    let mut v: Vec<String> = r
        .rows()
        .unwrap()
        .iter()
        .map(|row| row.values().to_vec())
        .collect::<Vec<_>>()
        .into_iter()
        .map(|row| row.into_iter().map(term).collect::<Vec<_>>().join(" "))
        .collect();
    v.sort();
    v
}

fn find<'a>(p: &'a PlanInfo, op: &str) -> Option<&'a PlanInfo> {
    if p.operator == op {
        return Some(p);
    }
    p.children.iter().find_map(|c| find(c, op))
}

fn find_cursor<'a>(p: &'a sparkles_core::sparql::CursorPlan, op: &str) -> Option<&'a PlanInfo> {
    if p.operator.operator == op {
        return Some(&p.operator);
    }
    p.children.iter().find_map(|c| find_cursor(c, op))
}

fn warned(r: &QueryResult, code: &str) -> bool {
    r.plan().warnings.iter().any(|w| w.code == code)
}

/// The answer with the rewrites equals the plain plan's; returns the rewritten result.
fn same(snap: &Arc<Snapshot>, q: &str) -> QueryResult {
    let fast = run(snap, q, &opts(true));
    let slow = run(snap, q, &opts(false));
    assert!(find(slow.plan(), "SpatialJoin").is_none(), "{q}");
    assert!(find(slow.plan(), "SpatialKnn").is_none(), "{q}");
    assert_eq!(rows(&fast), rows(&slow), "{q}");
    fast
}

/// [`same`], and the rewritten plan joins spatially.
fn joined(snap: &Arc<Snapshot>, q: &str) -> QueryResult {
    let r = same(snap, q);
    assert!(
        find(r.plan(), "SpatialJoin").is_some(),
        "{q}: not joined: {:#?}",
        r.plan()
    );
    r
}

#[test]
fn a_spatial_join_finds_containment() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s, FIXTURE);
    let q = "SELECT ?a ?b { ?a geo:asWKT ?wa . ?b geo:asWKT ?wb \
             FILTER(geof:sfContains(?wa, ?wb) && ?a != ?b) }";
    // without an index the components are packed into trees for the query
    let r = joined(&s.snapshot(), q);
    assert_eq!(rows(&r), ["gA g1", "gC g2"]);
    let j = find(r.plan(), "SpatialJoin").unwrap();
    assert_eq!(j.description, "?wa sfContains ?wb [tree join]");
    // each WKT geometry of the default graph contains itself (gM too), then gA g1
    // and gC g2
    let c = j.counters.as_ref().unwrap();
    assert_eq!(
        (&c["pairs"], &c["matched"]),
        (&8.into(), &8.into()),
        "{c:?}"
    );
    s.enable_geo(GeoConfig::default()).unwrap();
    let r = joined(&s.snapshot(), q);
    assert_eq!(rows(&r), ["gA g1", "gC g2"]);
    // a literal in an unknown CRS is not in the index, yet relates to itself: the
    // scans are read
    let j = find(r.plan(), "SpatialJoin").unwrap();
    assert!(j.description.ends_with("[tree join]"), "{}", j.description);
    let r = run(
        &s.snapshot(),
        "SELECT ?a { ?a geo:asWKT ?wa . ?b geo:asWKT ?wb \
         FILTER(geof:sfEquals(?wa, ?wb) && ?a = ex:gM) }",
        &opts(true),
    );
    assert_eq!(rows(&r), ["gM"]);
}

#[test]
fn an_indexed_scan_is_probed() {
    let s = Store::in_memory(StoreOptions::default());
    // the fixture without its literal in an unknown CRS
    let data: String = FIXTURE
        .lines()
        .filter(|l| !l.contains("mars"))
        .collect::<Vec<_>>()
        .join("\n");
    load(&s, &data);
    s.enable_geo(GeoConfig::default()).unwrap();
    let snap = s.snapshot();
    let q = "SELECT ?a ?b { ?a geo:asWKT ?wa . ?b geo:asWKT ?wb \
             FILTER(geof:sfContains(?wa, ?wb) && ?a != ?b) }";
    let r = joined(&snap, q);
    assert_eq!(rows(&r), ["gA g1", "gC g2"]);
    let j = find(r.plan(), "SpatialJoin").unwrap();
    assert_eq!(
        j.description,
        "?wa sfContains ?wb [index nested loop on <http://www.opengis.net/ont/geosparql#asWKT>]"
    );
    let c = j.counters.as_ref().unwrap();
    assert_eq!(
        (&c["index"], &c["fallback"]),
        (&"ready".into(), &false.into())
    );
    // a few features of one side: each of their geometries searches the index
    let q = "SELECT ?f ?b { ?f geo:hasDefaultGeometry ?ga . ?ga geo:asWKT ?wa . \
             ?b geo:asWKT ?wb FILTER(geof:sfIntersects(?wa, ?wb)) }";
    let r = joined(&snap, q);
    assert_eq!(
        rows(&r),
        [
            "A g1", "A gA", "A gB", "A gC", "B gA", "B gB", "B gC", "C g2", "C gA", "C gB", "C gC"
        ]
    );
    // distance joins in both argument orders and with the bound on either side
    for q in [
        "SELECT ?a ?b { ?a geo:asWKT ?wa . ?b geo:asWKT ?wb \
         FILTER(geof:metricDistance(?wa, ?wb) < 400000 && ?a != ?b) }",
        "SELECT ?a ?b { ?a geo:asWKT ?wa . ?b geo:asWKT ?wb \
         FILTER(400 >= geof:distance(?wb, ?wa, uom:kilometre) && ?a != ?b) }",
        "SELECT ?a ?b { ?a geo:asWKT ?wa . ?b geo:asWKT ?wb \
         FILTER(geof:distance(?wa, ?wb, uom:degree) < 3.6 && ?a != ?b) }",
    ] {
        let r = joined(&snap, q);
        assert!(
            rows(&r).contains(&"g1 gA".to_string()),
            "{q}: {:?}",
            rows(&r)
        );
    }
}

#[test]
fn unjoinable_shapes_warn() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s, FIXTURE);
    s.enable_geo(GeoConfig::default()).unwrap();
    let snap = s.snapshot();
    for (q, why) in [
        (
            "SELECT ?a ?b { ?a geo:asWKT ?wa . ?b geo:asWKT ?wb FILTER(geof:sfDisjoint(?wa, ?wb)) }",
            "do not meet",
        ),
        (
            "SELECT ?a ?b { ?a geo:asWKT ?wa . ?b geo:asWKT ?wb \
             FILTER(geof:metricDistance(?wa, ?wb) > 1000) }",
            "lower bound",
        ),
        (
            "SELECT ?a ?b { ?a geo:asWKT ?wa . ?b geo:asWKT ?wb \
             FILTER(geof:relate(?wa, ?wb, \"FF*FF****\")) }",
            "do not intersect",
        ),
    ] {
        let r = same(&snap, q);
        assert!(find(r.plan(), "SpatialJoin").is_none(), "{q}");
        let w = r
            .plan()
            .warnings
            .iter()
            .find(|w| w.code == "geo-not-joined")
            .unwrap_or_else(|| panic!("{q}: {:?}", r.plan().warnings));
        assert!(w.message.contains(why), "{q}: {}", w.message);
    }
    // a relate pattern that needs an intersection is joined
    joined(
        &snap,
        "SELECT ?a ?b { ?a geo:asWKT ?wa . ?b geo:asWKT ?wb \
         FILTER(geof:relate(?wa, ?wb, \"T*F**F***\")) }",
    );
}

const GA: &str = "\"POINT(9 1)\"^^geo:wktLiteral";

#[test]
fn nearest_neighbours_come_first() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s, FIXTURE);
    s.enable_geo(GeoConfig::default()).unwrap();
    let snap = s.snapshot();
    let q = format!(
        "SELECT ?g ?d {{ ?g geo:asWKT ?w BIND(geof:metricDistance(?w, {GA}) AS ?d) \
         FILTER(BOUND(?d)) }} ORDER BY ?d LIMIT 2"
    );
    let r = same(&snap, &q);
    let k = find(r.plan(), "SpatialKnn").expect("nearest neighbours");
    assert_eq!(k.description, "?w k=2 metricDistance POINT(9 1)");
    assert_eq!(k.counters.as_ref().unwrap()["errorRows"], 0);
    let got: Vec<(String, f64)> = r
        .rows()
        .unwrap()
        .iter()
        .map(|row| row.values().to_vec())
        .collect::<Vec<_>>()
        .into_iter()
        .map(|row| {
            let d = match &row[1] {
                Some(Term::Literal(l)) => l.value().parse::<f64>().unwrap(),
                other => panic!("{other:?}"),
            };
            (term(row[0].clone()), d)
        })
        .collect();
    assert_eq!(got[0], ("gA".to_string(), 0.0));
    assert_eq!(got[1].0, "gC");
    // the geodesic from (9 1) to (10 1)
    assert!((got[1].1 - 111_302.6).abs() < 1.0, "{}", got[1].1);
    // without the filter, the rows whose distance is an error sort first
    let q = format!(
        "SELECT ?g ?d {{ ?g geo:asWKT ?w BIND(geof:metricDistance(?w, {GA}) AS ?d) }} \
         ORDER BY ?d LIMIT 2"
    );
    let fast = run(&snap, &q, &opts(true));
    let slow = run(&snap, &q, &opts(false));
    let k = find(fast.plan(), "SpatialKnn").expect("nearest neighbours");
    assert_eq!(k.counters.as_ref().unwrap()["errorRows"], 3);
    for r in [&fast, &slow] {
        let v = rows(r);
        assert_eq!(v.len(), 2);
        for row in v {
            let (g, d) = row.split_once(' ').unwrap();
            assert!(["gX", "gE", "gM"].contains(&g) && d == "UNDEF", "{row}");
        }
    }
    let q = format!(
        "SELECT ?g ?d {{ ?g geo:asWKT ?w BIND(geof:metricDistance(?w, {GA}) AS ?d) }} \
         ORDER BY ?d LIMIT 5"
    );
    assert_eq!(rows(&same(&snap, &q)).len(), 5);
    // the largest LIMIT saturates the search's batch size instead of overflowing
    let q = format!(
        "SELECT ?g ?d {{ ?g geo:asWKT ?w BIND(geof:metricDistance(?w, {GA}) AS ?d) \
         FILTER(BOUND(?d)) }} ORDER BY ?d OFFSET 1 LIMIT {}",
        u64::MAX
    );
    let all = format!(
        "SELECT ?g ?d {{ ?g geo:asWKT ?w BIND(geof:metricDistance(?w, {GA}) AS ?d) \
         FILTER(BOUND(?d)) }}"
    );
    let r = same(&snap, &q);
    assert!(find(r.plan(), "SpatialKnn").is_some(), "{:#?}", r.plan());
    assert_eq!(
        rows(&r).len(),
        rows(&run(&snap, &all, &opts(false))).len() - 1
    );
}

fn indexed_points(n: u32) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    let mut data = String::new();
    for i in 0..n {
        data.push_str(&format!(
            "<http://example.org/g{i}> <http://www.opengis.net/ont/geosparql#asWKT> \
             \"POINT({} 0)\"^^<http://www.opengis.net/ont/geosparql#wktLiteral> ; \
             <http://example.org/rank> {i} .\n",
            f64::from(i) / 1000.0
        ));
    }
    data.push_str("<http://example.org/setting> <http://example.org/minRank> 140 ; <http://example.org/enabled> true .\n");
    load(&s, &data);
    s.enable_geo(GeoConfig::default()).unwrap();
    s
}

#[test]
fn nearest_neighbours_join_disconnected_patterns_after_empty_batches() {
    let s = indexed_points(160);
    let snap = s.snapshot();
    for (independent, expected) in [
        ("VALUES ?threshold { 140 145 }", 6),
        ("VALUES ?threshold { 140 140 }", 6),
        ("?setting ex:minRank ?threshold ; ex:enabled true .", 6),
        ("VALUES ?threshold { 999 }", 0),
    ] {
        let q = format!(
            "SELECT ?g ?threshold ?d {{ ?g geo:asWKT ?w ; ex:rank ?rank . \
             {independent} \
             BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) \
             FILTER(BOUND(?d) && ?rank >= ?threshold) }} \
             ORDER BY ?d ?g ?threshold LIMIT 6"
        );
        let r = same(&snap, &q);
        assert_eq!(r.table().len(), expected, "{q}");
        let knn = find(r.plan(), "SpatialKnn").expect("disconnected nearest-neighbour join");
        assert!(
            knn.counters.as_ref().unwrap()["batches"].as_u64().unwrap() >= 2,
            "the search must continue after an empty batch: {:#?}",
            r.plan()
        );
        assert!(
            knn.counters.as_ref().unwrap()["emptyBatches"]
                .as_u64()
                .unwrap()
                >= 1,
            "{q}"
        );
    }
}

#[test]
fn nearest_neighbours_preserve_independent_filter_scope_and_budget() {
    let s = indexed_points(3);
    let values = (0..100)
        .map(|n| n.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    for independent in [
        "{ VALUES ?x { 1 } FILTER(!BOUND(?g)) }".to_string(),
        format!("{{ VALUES ?x {{ {values} }} FILTER(?x = 0) }}"),
    ] {
        let q = format!(
            "SELECT ?g ?x {{ ?g geo:asWKT ?w . {independent} }} \
             ORDER BY geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) LIMIT 5"
        );
        let mut fast = opts(true);
        fast.max_rows = Some(150);
        let mut slow = opts(false);
        slow.max_rows = Some(150);
        let fast = run(&s.snapshot(), &q, &fast);
        let slow = run(&s.snapshot(), &q, &slow);
        assert_eq!(fast.table().len(), 3, "{q}");
        assert_eq!(rows(&fast), rows(&slow), "{q}");
        assert!(find(fast.plan(), "SpatialKnn").is_some(), "{q}");
    }
}

#[test]
fn nearest_neighbours_keep_callback_cardinality_and_volatile_group_identity() {
    use sparkles_core::sparql::extensions::{ExtensionRegistry, ScalarContext, ScalarDescriptor};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let s = indexed_points(160);
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let mut registry = ExtensionRegistry::builder();
    registry
        .register_scalar(
            ScalarDescriptor::new(
                "urn:test:once",
                0..=0,
                move |_: &ScalarContext<'_>, _: &[Term]| {
                    Ok(oxrdf::Literal::from(count.fetch_add(1, Ordering::SeqCst) == 0).into())
                },
            )
            .unwrap(),
        )
        .unwrap();
    let registry = registry.build();
    let q = "SELECT ?g ?x { ?g geo:asWKT ?w ; ex:rank ?rank . \
             { VALUES ?x { 1 } FILTER(<urn:test:once>()) } \
             BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) \
             FILTER(BOUND(?d) && ?rank >= 140) } ORDER BY ?d LIMIT 6";
    let mut fast = opts(true);
    fast.extensions = Some(registry.clone());
    let mut slow = opts(false);
    slow.extensions = Some(registry);
    let fast = run(&s.snapshot(), q, &fast);
    assert_eq!(calls.swap(0, Ordering::SeqCst), 1);
    let slow = run(&s.snapshot(), q, &slow);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(fast.table().len(), 6);
    assert_eq!(rows(&fast), rows(&slow));
    assert!(find(fast.plan(), "SpatialKnn").is_none());

    let q = "SELECT ?g ?id { ?g geo:asWKT ?w . { BIND(UUID() AS ?id) } } \
             ORDER BY geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) LIMIT 5";
    let r = run(&s.snapshot(), q, &opts(true));
    assert_eq!(r.table().len(), 5);
    assert!(find(r.plan(), "SpatialKnn").is_none());
    let got = r
        .rows()
        .unwrap()
        .iter()
        .map(|row| row.values().to_vec())
        .collect::<Vec<_>>();
    assert!(
        got.iter()
            .all(|row| row[1].is_some() && row[1] == got[0][1])
    );
}

#[test]
fn nearest_neighbours_preserve_volatile_arq_group_identity_across_batches() {
    let s = indexed_points(160);
    for expression in [
        "<http://jena.apache.org/ARQ/function#uuid>()",
        "<http://jena.apache.org/ARQ/function#struuid>()",
        "<http://www.w3.org/2005/xpath-functions#apply>(<http://jena.apache.org/ARQ/function#uuid>)",
        "<http://jena.apache.org/ARQ/function#eval>(<http://jena.apache.org/ARQ/function#uuid>)",
    ] {
        let q = format!(
            "SELECT ?g ?id {{ ?g geo:asWKT ?w ; ex:rank ?rank . \
             {{ BIND({expression} AS ?id) }} \
             BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) \
             FILTER(BOUND(?d) && ?rank >= 110) }} ORDER BY ?d LIMIT 40"
        );
        let r = run(&s.snapshot(), &q, &opts(true));
        assert_eq!(r.table().len(), 40, "{expression}");
        let got = r
            .rows()
            .unwrap()
            .iter()
            .map(|row| row.values().to_vec())
            .collect::<Vec<_>>();
        assert!(
            got.iter()
                .all(|row| row[1].is_some() && row[1] == got[0][1]),
            "{expression}: a group identity must survive every batch"
        );
        assert!(find(r.plan(), "SpatialKnn").is_none(), "{expression}");
    }
}

#[test]
fn nearest_neighbours_keep_connected_groups_within_the_batch_budget() {
    let s = Store::in_memory(StoreOptions::default());
    let mut data = String::new();
    for i in 0..500 {
        data.push_str(&format!(
            "ex:g{i} a ex:Restaurant ; ex:label \"selected\" .\n"
        ));
        if i < 3 {
            data.push_str(&format!(
                "ex:g{i} geo:asWKT \"POINT({i} 0)\"^^geo:wktLiteral .\n"
            ));
        }
    }
    load(&s, &format!("{P}{data}"));
    s.enable_geo(GeoConfig::default()).unwrap();
    let q = "SELECT ?g ?label { ?g geo:asWKT ?w . \
             { ?g a ex:Restaurant ; ex:label ?label FILTER(STRLEN(?label) > 0) } } \
             ORDER BY geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) LIMIT 5";
    let expected = run(&s.snapshot(), q, &opts(false));
    let mut fast = opts(true);
    fast.max_rows = Some(150);
    let fast = run(&s.snapshot(), q, &fast);
    assert_eq!(fast.table().len(), 3);
    assert_eq!(rows(&fast), rows(&expected));
    assert!(find(fast.plan(), "SpatialKnn").is_some());
}

#[test]
fn nearest_neighbours_preserve_volatile_connected_probe_filters() {
    let s = indexed_points(3);
    for i in 0..3 {
        load(
            &s,
            &format!("{P} ex:g{i} a ex:Restaurant ; ex:label \"x\" ."),
        );
    }
    // Make a label probe cheaper than scanning all labels, without changing the
    // restaurant group's three results. The small balanced fixture uses a merge join.
    for i in 0..500 {
        load(&s, &format!("{P} ex:other{i} ex:label \"x\" ."));
    }
    s.wait_geo();
    let q = "SELECT ?g ?label ?x { ?g geo:asWKT ?w . \
             { ?g a ex:Restaurant ; ex:label ?label FILTER(RAND() < STRLEN(?label)) } \
             VALUES ?x { 1 2 } } \
             ORDER BY geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) LIMIT 10";
    let r = same(&s.snapshot(), q);
    assert_eq!(r.table().len(), 6);
    assert!(
        find(r.plan(), "SpatialKnn").is_none(),
        "a volatile connected probe must keep its original evaluation scope: {:#?}",
        r.plan()
    );
}

#[test]
fn nearest_neighbours_preserve_volatile_probe_copy_groups() {
    let s = indexed_points(3);
    for i in 0..3 {
        load(
            &s,
            &format!("{P} ex:g{i} a ex:Restaurant ; ex:label \"x\" ."),
        );
    }
    for i in 0..500 {
        load(&s, &format!("{P} ex:other{i} ex:label \"x\" ."));
    }
    s.wait_geo();
    let values = (0..100)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let q = format!(
        "SELECT ?g ?x {{ ?g geo:asWKT ?w . {{ ?g a ex:Restaurant ; ex:label ?label FILTER(RAND() < STRLEN(?label) / 2) }} VALUES ?x {{ {values} }} }} ORDER BY geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) LIMIT 300"
    );
    let r = run(&s.snapshot(), &q, &opts(true));
    let mut copies = std::collections::BTreeMap::new();
    for row in r
        .rows()
        .unwrap()
        .iter()
        .map(|row| row.values().to_vec())
        .collect::<Vec<_>>()
    {
        *copies.entry(term(row[0].clone())).or_insert(0usize) += 1;
    }
    assert!(
        copies.values().all(|&n| n == 100),
        "partial volatile copy groups: {copies:?}"
    );
    assert!(find(r.plan(), "SpatialKnn").is_none());
}

#[test]
fn nearest_neighbours_preserve_unbound_probe_filter_scope() {
    let s = indexed_points(3);
    for i in 0..3 {
        load(
            &s,
            &format!("{P} ex:g{i} a ex:Restaurant ; ex:label \"x\" ; ex:guard 1 ."),
        );
    }
    for i in 0..500 {
        load(&s, &format!("{P} ex:other{i} ex:label \"x\" ."));
    }
    s.wait_geo();
    let q = "SELECT ?g ?label ?guard ?x { ?g geo:asWKT ?w . ?g a ex:Restaurant ; ex:guard ?guard . { ?g ex:label ?label FILTER(!BOUND(?guard)) } VALUES ?x { 1 2 } } ORDER BY geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) LIMIT 10";
    let r = same(&s.snapshot(), q);
    assert_eq!(r.table().len(), 6);
}

#[test]
fn nearest_neighbours_filter_connected_groups_before_crossing() {
    let s = indexed_points(3);
    for i in 0..3 {
        load(
            &s,
            &format!("{P} ex:g{i} a ex:Restaurant ; ex:label \"\" ."),
        );
    }
    s.wait_geo();
    let values = (0..100)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let q = format!(
        "SELECT ?g ?label ?x {{ ?g geo:asWKT ?w . \
         {{ ?g a ex:Restaurant ; ex:label ?label FILTER(STRLEN(?label) > 0) }} \
         VALUES ?x {{ {values} }} }} \
         ORDER BY geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) LIMIT 5"
    );
    let mut fast = opts(true);
    fast.max_rows = Some(150);
    let mut slow = opts(false);
    slow.max_rows = Some(150);
    let expected = run(&s.snapshot(), &q, &slow);
    let r = run(&s.snapshot(), &q, &fast);
    assert_eq!(r.table().len(), 0);
    assert_eq!(rows(&r), rows(&expected));
    assert!(find(r.plan(), "SpatialKnn").is_some());
}

#[test]
fn nearest_neighbour_shapes_that_stay_generic_warn() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s, FIXTURE);
    let q =
        format!("SELECT ?g {{ ?g geo:asWKT ?w }} ORDER BY geof:metricDistance(?w, {GA}) LIMIT 2");
    let r = same(&s.snapshot(), &q);
    assert!(warned(&r, "geo-not-knn"), "{:?}", r.plan().warnings);
    s.enable_geo(GeoConfig::default()).unwrap();
    let snap = s.snapshot();
    let r = same(&snap, &q);
    assert!(find(r.plan(), "SpatialKnn").is_some());
    for (q, why) in [
        (
            format!(
                "SELECT ?g {{ ?g geo:asWKT ?w }} ORDER BY DESC(geof:metricDistance(?w, {GA})) LIMIT 2"
            ),
            "descending",
        ),
        (
            format!(
                "SELECT ?g {{ ?g geo:asWKT ?w }} ORDER BY geof:distance(?w, {GA}, uom:degree) LIMIT 2"
            ),
            "angle",
        ),
    ] {
        let r = same(&snap, &q);
        assert!(find(r.plan(), "SpatialKnn").is_none(), "{q}");
        let w = r.plan().warnings.iter().find(|w| w.code == "geo-not-knn");
        if !why.is_empty() {
            let w = w.unwrap_or_else(|| panic!("{q}: {:?}", r.plan().warnings));
            assert!(w.message.contains(why), "{q}: {}", w.message);
        }
    }
}

// ------------------------------------------------------------------ random data ------

/// A seeded generator (xorshift).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn f(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (self.next() % 1_000_000) as f64 / 1_000_000.0 * (hi - lo)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn r1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// A geometry literal: points, boxes on a grid (so neighbours touch), triangles and
/// lines, some in EPSG:4326 (latitude first); with `odd`, also malformed, empty and
/// unknown-CRS ones.
fn geometry(rng: &mut Rng, odd: bool) -> String {
    let (x, y) = (r1(rng.f(-12.0, 12.0)), r1(rng.f(-12.0, 12.0)));
    let wkt = match rng.below(if odd { 11 } else { 8 }) {
        0 | 1 => format!("POINT({x} {y})"),
        2 => {
            let (i, j) = (x.floor(), y.floor());
            format!(
                "POLYGON(({i} {j}, {} {j}, {} {}, {i} {}, {i} {j}))",
                i + 2.0,
                i + 2.0,
                j + 2.0,
                j + 2.0
            )
        }
        3 => format!(
            "POLYGON(({x} {y}, {} {y}, {x} {}, {x} {y}))",
            r1(x + rng.f(0.5, 4.0)),
            r1(y + rng.f(0.5, 4.0))
        ),
        4 => format!(
            "LINESTRING({x} {y}, {} {}, {} {})",
            r1(x + rng.f(-3.0, 3.0)),
            r1(y + rng.f(-3.0, 3.0)),
            r1(x + rng.f(-3.0, 3.0)),
            r1(y + rng.f(-3.0, 3.0))
        ),
        5 => format!("<http://www.opengis.net/def/crs/EPSG/0/4326> POINT({y} {x})"),
        6 => format!("MULTIPOINT(({x} {y}), ({} {}))", r1(-x), r1(y + 1.0)),
        // Web Mercator, where distances are measured in the projection
        7 => {
            let r = 6_378_137.0f64;
            let my = r
                * (std::f64::consts::FRAC_PI_4 + y.to_radians() / 2.0)
                    .tan()
                    .ln();
            format!(
                "<http://www.opengis.net/def/crs/EPSG/0/3857> POINT({} {})",
                (r * x.to_radians()).round(),
                my.round()
            )
        }
        8 => "POINT(1)".into(),
        9 => String::new(),
        _ => format!(
            "<http://example.org/crs/mars> POINT({} {})",
            x.round(),
            y.round()
        ),
    };
    format!("\"{wkt}\"^^geo:wktLiteral")
}

/// `n` geometries in the default graph and two named graphs (some in both), each with a
/// feature; a third of the features have a kind, a few are rare.
fn random_data(seed: u64, n: usize, odd: bool) -> String {
    let mut rng = Rng(seed);
    let mut out = String::from(
        "@prefix ex: <http://example.org/> .\n\
         @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n",
    );
    for i in 0..n {
        let lit = geometry(&mut rng, odd);
        let triple = format!(
            "ex:f{i} geo:hasDefaultGeometry ex:g{i} . ex:g{i} geo:asWKT {lit} .{}{}\n",
            match i % 3 {
                0 => format!(" ex:f{i} ex:kind \"k{}\" .", rng.below(3)),
                _ => String::new(),
            },
            if i % 37 == 0 {
                format!(" ex:f{i} ex:rare true .")
            } else {
                String::new()
            }
        );
        match rng.below(6) {
            0 => out.push_str(&format!("ex:G1 {{ {triple} }}\n")),
            1 => out.push_str(&format!("ex:G2 {{ {triple} }}\n")),
            // the same triples in the default graph and a named graph
            2 => out.push_str(&format!("{triple}ex:G1 {{ {triple} }}\n")),
            _ => out.push_str(&triple),
        }
    }
    out
}

const JOIN_TESTS: &[&str] = &[
    "geof:sfIntersects(?wa, ?wb)",
    "geof:sfContains(?wa, ?wb)",
    "geof:sfWithin(?wa, ?wb)",
    "geof:sfTouches(?wa, ?wb)",
    "geof:sfCrosses(?wa, ?wb)",
    "geof:sfEquals(?wa, ?wb)",
    "geof:ehOverlap(?wb, ?wa)",
    "geof:rcc8ntpp(?wa, ?wb)",
    "geof:relate(?wa, ?wb, \"T*F**F***\")",
    "geof:relate(?wa, ?wb, \"****T****\")",
    "geof:metricDistance(?wa, ?wb) < 150000",
    "geof:distance(?wb, ?wa, uom:kilometre) <= 200",
    "1.5 > geof:distance(?wa, ?wb, uom:degree)",
];

/// Two components, each binding one geometry, in several shapes.
fn join_queries(test: &str) -> Vec<String> {
    vec![
        format!("SELECT ?a ?b {{ ?a geo:asWKT ?wa . ?b geo:asWKT ?wb FILTER({test}) }}"),
        format!(
            "SELECT ?f ?b {{ ?f ex:rare true ; geo:hasDefaultGeometry ?a . ?a geo:asWKT ?wa . \
             ?b geo:asWKT ?wb FILTER({test}) }}"
        ),
        format!(
            "SELECT ?f ?k ?b {{ ?f ex:kind ?k ; geo:hasDefaultGeometry ?a . ?a geo:asWKT ?wa . \
             ?h geo:hasDefaultGeometry ?b . ?b geo:asWKT ?wb FILTER({test} && ?k != \"k2\") }}"
        ),
        format!(
            "SELECT ?a ?b ?k {{ ?a geo:asWKT ?wa . ?f geo:hasDefaultGeometry ?b . \
             ?b geo:asWKT ?wb OPTIONAL {{ ?f ex:kind ?k }} FILTER({test}) }}"
        ),
        format!(
            "SELECT ?a ?b ?g ?h {{ GRAPH ?g {{ ?a geo:asWKT ?wa }} GRAPH ?h {{ ?b geo:asWKT ?wb }} \
             FILTER({test}) }}"
        ),
        format!(
            "SELECT ?a ?b ?g {{ GRAPH ?g {{ ?a geo:asWKT ?wa . ?b geo:asWKT ?wb FILTER({test}) }} }}"
        ),
        format!(
            "SELECT ?a ?b {{ GRAPH ex:G1 {{ ?a geo:asWKT ?wa }} ?b geo:asWKT ?wb FILTER({test}) }}"
        ),
        format!(
            "SELECT ?a ?b {{ VALUES ?a {{ ex:g1 ex:g2 ex:g3 ex:g1 }} ?a geo:asWKT ?wa . \
             ?b geo:asWKT ?wb FILTER({test}) }}"
        ),
        format!(
            "SELECT ?a ?b {{ ?a geo:asWKT ?wa . ?b geo:asWKT ?wb FILTER({test} && \
             NOT EXISTS {{ ?f geo:hasDefaultGeometry ?a ; ex:kind \"k0\" }}) }}"
        ),
    ]
}

/// Every join shape answers as the cross product with its filter, on `snap` and over a
/// merged default graph; returns how many rewritten plans probed the index.
fn joins_agree(snap: &Arc<Snapshot>) -> usize {
    let mut probed = 0;
    let union = |on: bool| QueryOptions {
        default_graph_uris: vec!["urn:x-arq:UnionGraph".into()],
        ..opts(on)
    };
    for test in JOIN_TESTS {
        for (i, q) in join_queries(test).iter().enumerate() {
            let r = same(snap, q);
            // the query whose geometries are in one GRAPH pattern is one component
            if i != 5 {
                let j = find(r.plan(), "SpatialJoin")
                    .unwrap_or_else(|| panic!("{q}: not joined: {:#?}", r.plan()));
                if j.counters.as_ref().unwrap()["indexProbes"] == true {
                    probed += 1;
                }
            }
            if i == 0 || i == 3 {
                let fast = run(snap, q, &union(true));
                let slow = run(snap, q, &union(false));
                assert_eq!(rows(&fast), rows(&slow), "union default graph: {q}");
                assert!(find(fast.plan(), "SpatialJoin").is_some());
            }
        }
    }
    probed
}

fn knn_queries(c: &str, k: usize) -> Vec<String> {
    vec![
        format!(
            "SELECT ?g ?d {{ ?g geo:asWKT ?w BIND(geof:metricDistance(?w, {c}) AS ?d) \
             FILTER(BOUND(?d)) }} ORDER BY ?d LIMIT {k}"
        ),
        format!(
            "SELECT ?g ?d {{ ?g geo:asWKT ?w BIND(geof:metricDistance({c}, ?w) AS ?d) }} \
             ORDER BY ?d ?g LIMIT {k}"
        ),
        format!(
            "SELECT ?g ?d {{ ?g geo:asWKT ?w BIND(geof:distance(?w, {c}, uom:kilometre) AS ?d) \
             FILTER(?d < 1500) }} ORDER BY ?d LIMIT {k} OFFSET 2"
        ),
        format!(
            "SELECT ?g (geof:metricDistance(?w, {c}) AS ?d) {{ ?g geo:asWKT ?w }} \
             ORDER BY geof:metricDistance(?w, {c}) LIMIT {k}"
        ),
        format!(
            "SELECT ?g ?d ?k {{ ?f geo:hasDefaultGeometry ?g . ?g geo:asWKT ?w . \
             ?f ex:kind ?k BIND(geof:metricDistance(?w, {c}) AS ?d) FILTER(BOUND(?d)) }} \
             ORDER BY ?d LIMIT {k}"
        ),
        format!(
            "SELECT ?g ?d ?gr {{ GRAPH ?gr {{ ?g geo:asWKT ?w }} \
             BIND(geof:metricDistance(?w, {c}) AS ?d) FILTER(BOUND(?d)) }} ORDER BY ?d LIMIT {k}"
        ),
        format!(
            "SELECT ?g ?d ?f {{ ?g geo:asWKT ?w OPTIONAL {{ ?f geo:hasDefaultGeometry ?g }} \
             BIND(geof:metricDistance(?w, {c}) AS ?d) }} ORDER BY ?d LIMIT {k}"
        ),
        format!(
            "SELECT ?g ?d {{ ?g geo:asWKT ?w BIND(geof:metricDistance(?w, {c}) AS ?d) \
             FILTER(EXISTS {{ ?f geo:hasDefaultGeometry ?g ; ex:kind ?k }}) }} \
             ORDER BY ?d LIMIT {k}"
        ),
    ]
}

/// The ordering keys of the first rows (the distances; ties may pick other rows).
fn keys(r: &QueryResult) -> Vec<String> {
    let col = r.variables().iter().position(|v| v == "d").unwrap();
    r.rows()
        .unwrap()
        .iter()
        .map(|row| row.values().to_vec())
        .collect::<Vec<_>>()
        .into_iter()
        .map(|row| term(row[col].clone()))
        .collect()
}

/// Every nearest-neighbour shape orders as the generic sort does.
fn knn_agrees(snap: &Arc<Snapshot>, seed: u64) {
    let mut rng = Rng(seed);
    let union = |on: bool| QueryOptions {
        default_graph_uris: vec!["urn:x-arq:UnionGraph".into()],
        ..opts(on)
    };
    for k in [1, 3, 10, 40] {
        let c = format!(
            "\"POINT({} {})\"^^geo:wktLiteral",
            r1(rng.f(-15.0, 15.0)),
            r1(rng.f(-15.0, 15.0))
        );
        for (i, q) in knn_queries(&c, k).iter().enumerate() {
            let fast = run(snap, q, &opts(true));
            let slow = run(snap, q, &opts(false));
            assert_eq!(keys(&fast), keys(&slow), "{q}");
            assert!(
                find(fast.plan(), "SpatialKnn").is_some(),
                "{q}: {:?} {:#?}",
                fast.plan().warnings,
                fast.plan()
            );
            if i == 0 || i == 6 {
                let fast = run(snap, q, &union(true));
                let slow = run(snap, q, &union(false));
                assert_eq!(keys(&fast), keys(&slow), "union default graph: {q}");
            }
        }
    }
}

#[test]
fn random_joins_and_nearest_neighbours_agree() {
    for (seed, odd) in [(7, false), (11, true)] {
        let s = Store::in_memory(StoreOptions::default());
        load(&s, &random_data(seed, 160, odd));
        // without an index: trees packed per query
        joins_agree(&s.snapshot());
        s.enable_geo(GeoConfig::default()).unwrap();
        let probed = joins_agree(&s.snapshot());
        if !odd {
            assert!(probed > 0, "no plan probed the index");
        }
        knn_agrees(&s.snapshot(), seed);
        // rows written after the build: in the tail, then the overlay
        let mut rng = Rng(seed + 1);
        let mut ins = String::from("INSERT DATA { ");
        for i in 0..40 {
            ins.push_str(&format!(
                "ex:n{i} geo:hasDefaultGeometry ex:m{i} . ex:m{i} geo:asWKT {} . ",
                geometry(&mut rng, odd)
            ));
        }
        ins.push_str("GRAPH ex:G2 { ex:m1 geo:asWKT \"POINT(0 0)\"^^geo:wktLiteral } }");
        sparkles_core::sparql::update::update(&s, &format!("{P}{ins}"), &QueryOptions::default())
            .unwrap();
        sparkles_core::sparql::update::update(
            &s,
            &format!("{P}DELETE WHERE {{ ex:g3 geo:asWKT ?w }} ; DELETE WHERE {{ ex:g10 ?p ?o }}"),
            &QueryOptions::default(),
        )
        .unwrap();
        joins_agree(&s.snapshot());
        knn_agrees(&s.snapshot(), seed + 2);
    }
}

#[test]
fn the_candidate_budget_is_the_row_limit() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s, &random_data(3, 200, false));
    s.enable_geo(GeoConfig::default()).unwrap();
    let q = format!(
        "{P}SELECT ?a ?b {{ ?a geo:asWKT ?wa . ?b geo:asWKT ?wb \
         FILTER(geof:metricDistance(?wa, ?wb) < 5000000) }}"
    );
    let o = QueryOptions {
        max_rows: Some(1000),
        ..opts(true)
    };
    match query(s.snapshot(), &q, &o) {
        Err(sparkles_core::Error::BudgetExceeded(b)) => {
            assert_eq!((b.kind, b.limit), (sparkles_core::BudgetKind::Rows, 1000));
        }
        other => panic!("{:?}", other.map(|r| r.table().len())),
    }
}

/// A reopened database reads its index from files; W3C Basic Geo points (indexed under
/// `wgs84_pos:lat`) are not geometry literals and stay out of joins and orders over
/// `geo:asWKT`.
#[test]
fn a_reopened_index_with_basic_geo_points_agrees() {
    let dir = tempfile::tempdir().unwrap();
    let mut data = random_data(5, 120, true);
    data.push_str(
        "@prefix wgs: <http://www.w3.org/2003/01/geo/wgs84_pos#> .\n\
         ex:here wgs:lat 1.5 ; wgs:long 2.5 .\n",
    );
    {
        let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
        load(&s, &data);
        s.compact().unwrap();
        s.enable_geo(GeoConfig {
            wgs84: true,
            ..GeoConfig::default()
        })
        .unwrap();
    }
    let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
    assert_eq!(s.wait_geo().unwrap().state, "ready");
    let snap = s.snapshot();
    joins_agree(&snap);
    knn_agrees(&snap, 5);
}

#[test]
fn knn_max_radius_stops_early_with_fewer_qualifying_rows_than_k() {
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from(
        "@prefix ex: <http://example.org/> .\n\
         @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n",
    );
    // 10 nearby restaurants within 2 km of (0, 0) + 15 nearby non-restaurants.
    for i in 0..10 {
        let lon = 0.001 * f64::from(i + 1); // ~111 m .. 1113 m
        ttl.push_str(&format!(
            "ex:near_r{i} ex:amenity \"restaurant\" ; ex:name \"R{i:02}\" ; \
             geo:hasGeometry ex:gnr{i} . \
             ex:gnr{i} geo:asWKT \"POINT({lon} 0)\"^^geo:wktLiteral .\n"
        ));
    }
    for i in 0..15 {
        let lon = -0.001 * f64::from(i + 1);
        ttl.push_str(&format!(
            "ex:near_s{i} ex:amenity \"shop\" ; geo:hasGeometry ex:gns{i} . \
             ex:gns{i} geo:asWKT \"POINT({lon} 0)\"^^geo:wktLiteral .\n"
        ));
    }
    // 2500 far restaurants (50..300 km away) so the global restaurant scan is much
    // more expensive than a 2 km radius-bounded KNN search.
    for i in 0..2500 {
        let lon = 1.0 + f64::from(i % 100) * 0.05;
        let lat = 1.0 + f64::from(i / 100) * 0.05;
        ttl.push_str(&format!(
            "ex:far_r{i} ex:amenity \"restaurant\" ; ex:name \"Far{i}\" ; \
             geo:hasGeometry ex:gfr{i} . \
             ex:gfr{i} geo:asWKT \"POINT({lon} {lat})\"^^geo:wktLiteral .\n"
        ));
    }
    load(&s, &ttl);
    s.enable_geo(GeoConfig::default()).unwrap();
    let snap = s.snapshot();

    // LIMIT 100 asks for far more than the 10 qualifying restaurants within 2000m;
    // SpatialKnn must stop at the 2000m bound without walking the 2500 far geometries.
    let q = "SELECT ?place ?name ?dist WHERE { \
             ?place ex:amenity \"restaurant\" ; geo:hasGeometry ?geom . \
             ?geom geo:asWKT ?wkt . \
             OPTIONAL { ?place ex:name ?name } \
             BIND(geof:distance(?wkt, \"POINT(0 0)\"^^geo:wktLiteral, uom:metre) AS ?dist) \
             FILTER(?dist <= 2000) \
             } ORDER BY ?dist ?name LIMIT 100";
    let fast = run(&snap, q, &opts(true));
    let slow = run(&snap, q, &opts(false));
    assert_eq!(rows(&fast), rows(&slow));
    assert_eq!(fast.table().len(), 10);
    let knn = find(fast.plan(), "SpatialKnn").expect("radius-bounded SpatialKnn");
    assert!(
        knn.description.contains("<= 2000m"),
        "expected max radius in description: {}",
        knn.description
    );
    let c = knn.counters.as_ref().unwrap();
    let candidates = c["candidates"].as_u64().unwrap();
    let batches = c["batches"].as_u64().unwrap();
    assert!(
        candidates <= 64,
        "expected early stop at 2000m, got {candidates} candidates: {c:?}"
    );
    assert!(
        batches <= 2,
        "expected bounded batches at 2000m, got {batches}: {c:?}"
    );
    // Also verify streaming cursor mode stops early with identical answers.
    let sparkles_core::sparql::QueryExecution::Select(mut cursor) =
        sparkles_core::sparql::query_cursor(
            snap.clone(),
            &format!("{P}{q}"),
            &opts(true),
            &sparkles_core::sparql::CursorOptions::default(),
        )
        .unwrap()
    else {
        panic!("expected Select cursor");
    };
    let mut cursor_count = 0usize;
    while let Some(batch) = cursor.next_batch().unwrap() {
        cursor_count += batch.len();
    }
    assert_eq!(cursor_count, 10);
    let cknn = find_cursor(cursor.plan(), "SpatialKnn").expect("cursor SpatialKnn");
    assert!(
        cknn.counters.as_ref().unwrap()["candidates"]
            .as_u64()
            .unwrap()
            <= 64
    );
}

#[test]
fn knn_cost_guard_keeps_selective_partner_plan_when_cheaper() {
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from(
        "@prefix ex: <http://example.org/> .\n\
         @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n",
    );
    // 3000 geometries, only 8 rare restaurants globally, spread across the whole map.
    for i in 0..3000 {
        let lon = f64::from(i % 60) * 0.1;
        let lat = f64::from(i / 60) * 0.1;
        ttl.push_str(&format!(
            "ex:p{i} geo:hasGeometry ex:g{i} . \
             ex:g{i} geo:asWKT \"POINT({lon} {lat})\"^^geo:wktLiteral .\n"
        ));
        if i % 400 == 0 {
            ttl.push_str(&format!(
                "ex:p{i} ex:amenity \"rare_bistro\" ; ex:name \"Bistro{i}\" .\n"
            ));
        }
    }
    load(&s, &ttl);
    s.enable_geo(GeoConfig::default()).unwrap();
    let snap = s.snapshot();

    // Unbounded (or broad-radius) KNN for LIMIT 100 over only 8 rare bistros out of
    // 3000 geometries is much dearer than starting from `rare_bistro`.
    for q in [
        "SELECT ?place ?name ?dist WHERE { \
         ?place ex:amenity \"rare_bistro\" ; geo:hasGeometry ?geom . \
         ?geom geo:asWKT ?wkt . \
         OPTIONAL { ?place ex:name ?name } \
         BIND(geof:distance(?wkt, \"POINT(0 0)\"^^geo:wktLiteral, uom:metre) AS ?dist) \
         FILTER(BOUND(?dist)) \
         } ORDER BY ?dist ?name LIMIT 100",
        "SELECT ?place ?name ?dist WHERE { \
         ?place ex:amenity \"rare_bistro\" ; geo:hasGeometry ?geom . \
         ?geom geo:asWKT ?wkt . \
         OPTIONAL { ?place ex:name ?name } \
         BIND(geof:distance(?wkt, \"POINT(0 0)\"^^geo:wktLiteral, uom:metre) AS ?dist) \
         FILTER(?dist <= 1000000) \
         } ORDER BY ?dist ?name LIMIT 100",
    ] {
        let fast = run(&snap, q, &opts(true));
        let slow = run(&snap, q, &opts(false));
        assert_eq!(rows(&fast), rows(&slow), "{q}");
        assert!(
            find(fast.plan(), "SpatialKnn").is_none(),
            "selective partner plan should beat SpatialKnn: {:#?}",
            fast.plan()
        );
        assert!(
            warned(&fast, "geo-not-knn"),
            "expected geo-not-knn cost warning: {:?}",
            fast.plan().warnings
        );
    }
}

#[test]
fn knn_max_radius_preserves_exact_ties_units_and_bounds() {
    let s = Store::in_memory(StoreOptions::default());
    // Compute exact WGS 84 geodesic distance from POINT(0 0) to POINT(0.01 0) and place
    // multiple symmetric tied features at that exact distance, plus closer and farther ones.
    let mut ttl = String::from(
        "@prefix ex: <http://example.org/> .\n\
         @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n\
         ex:c0 ex:name \"A0\" ; geo:asWKT \"POINT(0 0)\"^^geo:wktLiteral .\n\
         ex:t1 ex:name \"B2\" ; geo:asWKT \"POINT(0.01 0)\"^^geo:wktLiteral .\n\
         ex:t2 ex:name \"B1\" ; geo:asWKT \"POINT(-0.01 0)\"^^geo:wktLiteral .\n\
         ex:t3 ex:name \"B3\" ; geo:asWKT \"POINT(0.01 0)\"^^geo:wktLiteral .\n\
         ex:f1 ex:name \"C1\" ; geo:asWKT \"POINT(0.02 0)\"^^geo:wktLiteral .\n",
    );
    for i in 0..400 {
        let lon = 2.0 + f64::from(i) * 0.05;
        ttl.push_str(&format!(
            "ex:far{i} ex:name \"Z{i}\" ; geo:asWKT \"POINT({lon} 0)\"^^geo:wktLiteral .\n"
        ));
    }
    load(&s, &ttl);
    s.enable_geo(GeoConfig::default()).unwrap();
    let snap = s.snapshot();

    // Measure exact distance of ex:t1 in metres and kilometres via SPARQL itself.
    let exact_m: f64 = match &run(
        &snap,
        "SELECT ?d { ex:t1 geo:asWKT ?w BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) }",
        &opts(false),
    )
    .rows()
    .unwrap()
    .iter()
    .next()
    .unwrap()
    .values()[0]
    {
        Some(Term::Literal(l)) => l.value().parse().unwrap(),
        other => panic!("{other:?}"),
    };
    let exact_km = exact_m / 1000.0;

    // Exact <= includes all 3 ties at exact_m (ordered by ?name); strict < excludes all 3.
    let ordered_rows = |r: &QueryResult| -> Vec<String> {
        r.rows()
            .unwrap()
            .iter()
            .map(|row| {
                row.values()
                    .iter()
                    .cloned()
                    .map(term)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect()
    };
    for (q, expected_len) in [
        (
            format!(
                "SELECT ?g ?n ?d {{ ?g geo:asWKT ?w ; ex:name ?n \
                 BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) \
                 FILTER(?d <= {exact_m:.17e}) }} ORDER BY ?d ?n LIMIT 20"
            ),
            4,
        ),
        (
            format!(
                "SELECT ?g ?n ?d {{ ?g geo:asWKT ?w ; ex:name ?n \
                 BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) \
                 FILTER(?d < {exact_m:.17e}) }} ORDER BY ?d ?n LIMIT 20"
            ),
            1,
        ),
        (
            format!(
                "SELECT ?g ?n ?d {{ ?g geo:asWKT ?w ; ex:name ?n \
                 BIND(geof:distance(?w, \"POINT(0 0)\"^^geo:wktLiteral, uom:kilometre) AS ?d) \
                 FILTER(?d <= {exact_km:.17e}) }} ORDER BY ?d ?n LIMIT 20"
            ),
            4,
        ),
        (
            format!(
                "SELECT ?g ?n ?d {{ ?g geo:asWKT ?w ; ex:name ?n \
                 BIND(geof:distance(?w, \"POINT(0 0)\"^^geo:wktLiteral, uom:kilometre) AS ?d) \
                 FILTER({exact_km:.17e} > ?d) }} ORDER BY ?d ?n LIMIT 20"
            ),
            1,
        ),
        // Direct FILTER on distance expression without BIND, and exact k-th tie broken by ?n.
        (
            format!(
                "SELECT ?g ?n {{ ?g geo:asWKT ?w ; ex:name ?n \
                 FILTER(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) <= {exact_m:.17e}) }} \
                 ORDER BY geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) ?n LIMIT 3"
            ),
            3,
        ),
        // Impossible negative and < 0 bounds return 0 rows and prune immediately.
        (
            "SELECT ?g ?d { ?g geo:asWKT ?w \
             BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) \
             FILTER(?d < 0) } ORDER BY ?d LIMIT 10"
                .to_string(),
            0,
        ),
        (
            "SELECT ?g ?d { ?g geo:asWKT ?w \
             BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) \
             FILTER(?d <= -5) } ORDER BY ?d LIMIT 10"
                .to_string(),
            0,
        ),
    ] {
        let fast = run(&snap, &q, &opts(true));
        let slow = run(&snap, &q, &opts(false));
        assert_eq!(ordered_rows(&fast), ordered_rows(&slow), "{q}");
        assert_eq!(fast.table().len(), expected_len, "{q}");
        // Direct `FILTER(geof:metricDistance(...) <= r)` without BIND may push into
        // `SpatialScan` before `spatial_knn` runs; either bounded spatial operator
        // must examine <= 64 candidates.
        let spatial = find(fast.plan(), "SpatialKnn")
            .or_else(|| find(fast.plan(), "SpatialScan"))
            .unwrap_or_else(|| {
                panic!(
                    "expected SpatialKnn or SpatialScan for {q}: {:#?}",
                    fast.plan()
                )
            });
        assert!(
            spatial.counters.as_ref().unwrap()["candidates"]
                .as_u64()
                .unwrap()
                <= 64,
            "{q}: {:?}",
            spatial.counters
        );
    }
}

#[test]
fn knn_mixed_crs_cutoffs_match_scan() {
    use sparkles_core::geo::DistanceModel;
    use sparkles_core::sparql::{CursorOptions, FallbackPolicy, select_cursor};

    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from(
        "@prefix ex: <http://example.org/> .\n\
         @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n\
         ex:utm geo:asWKT \"<http://www.opengis.net/def/crs/EPSG/0/32631> POINT(500000 1500)\"^^geo:wktLiteral .\n",
    );
    // The first 16 + 32 + 64 hits fill one evaluation batch at 1500.2 m.
    // The next bound is about 1500.6 m, but UTM measures just 1500 m.
    for i in 0..112 {
        ttl.push_str(&format!(
            "ex:g{i} geo:asWKT \"POINT(3 0.0135673516)\"^^geo:wktLiteral .\n"
        ));
    }
    load(&s, &ttl);
    s.enable_geo(GeoConfig {
        distance: DistanceModel::Geodesic,
        ..GeoConfig::default()
    })
    .unwrap();
    let snap = s.snapshot();
    let origin = "\"POINT(3 0)\"^^geo:wktLiteral";
    for (args, filter, winner) in [
        (format!("?w, {origin}"), "", "utm"),
        (format!("?w, {origin}"), "FILTER(?d <= 1600)", "utm"),
        (format!("?w, {origin}"), "FILTER(?d <= 1500.1)", "utm"),
        // Constant first measures in CRS84, so the next bound still proves the winner.
        (format!("{origin}, ?w"), "", "g0"),
    ] {
        let q = format!(
            "SELECT ?s ?d {{ ?s geo:asWKT ?w . BIND(geof:metricDistance({args}) AS ?d) \
             {filter} }} ORDER BY ?d ?s LIMIT 1"
        );
        let scan = run(&snap, &q, &opts(false));
        assert!(find(scan.plan(), "SpatialKnn").is_none());
        assert!(find(scan.plan(), "SpatialScan").is_none());
        let expected = scan.test_application_rows();
        assert_eq!(expected.len(), 1, "{q}");
        assert_eq!(term(expected[0][0].clone()), winner, "{q}");

        let eager = run(&snap, &q, &opts(true));
        let eager_knn = find(eager.plan(), "SpatialKnn").expect("materialized SpatialKnn");
        let mut cursor = select_cursor(
            snap.clone(),
            &format!("{P}{q}"),
            &opts(true),
            &CursorOptions {
                fallback: FallbackPolicy::RejectMaterialization,
                ..Default::default()
            },
        )
        .unwrap();
        let mut streamed = Vec::new();
        while let Some(batch) = cursor.next_batch().unwrap() {
            for i in 0..batch.len() {
                streamed.push(batch.row(i).unwrap().values().to_vec());
            }
        }
        let cursor_knn = find_cursor(cursor.plan(), "SpatialKnn").expect("cursor SpatialKnn");
        assert_eq!(eager.test_application_rows(), expected, "materialized: {q}");
        assert_eq!(streamed, expected, "cursor: {q}");
        if winner == "g0" {
            for plan in [eager_knn, cursor_knn] {
                assert_eq!(plan.counters.as_ref().unwrap()["candidates"], 112, "{q}");
            }
        }
    }
}

#[test]
fn knn_max_radius_antimeridian_polar_projected_and_edge_scopes() {
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from(
        "@prefix ex: <http://example.org/> .\n\
         @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n\
         # Antimeridian pair (~2.2 km apart across +/-180)\n\
         ex:anti_w geo:asWKT \"POINT(-179.99 0)\"^^geo:wktLiteral .\n\
         ex:anti_e geo:asWKT \"POINT(179.99 0)\"^^geo:wktLiteral .\n\
         # Polar pair (~2.2 km apart across North Pole)\n\
         ex:pole_a geo:asWKT \"POINT(0 89.99)\"^^geo:wktLiteral .\n\
         ex:pole_b geo:asWKT \"POINT(180 89.99)\"^^geo:wktLiteral .\n\
         # Projected UTM 31N (central meridian scale 0.9996 < 1.0) & Web Mercator\n\
         ex:utm1 geo:asWKT \"<http://www.opengis.net/def/crs/EPSG/0/32631> POINT(500000 0)\"^^geo:wktLiteral .\n\
         ex:utm2 geo:asWKT \"<http://www.opengis.net/def/crs/EPSG/0/32631> POINT(501500 0)\"^^geo:wktLiteral .\n\
         ex:merc geo:asWKT \"<http://www.opengis.net/def/crs/EPSG/0/3857> POINT(0 0)\"^^geo:wktLiteral .\n\
         # Malformed, empty, unknown CRS\n\
         ex:bad geo:asWKT \"POINT(1)\"^^geo:wktLiteral .\n\
         ex:empty geo:asWKT \"\"^^geo:wktLiteral .\n\
         ex:mars geo:asWKT \"<http://example.org/crs/mars> POINT(0 0)\"^^geo:wktLiteral .\n\
         ex:G1 { ex:in_g1 geo:asWKT \"POINT(0.005 0)\"^^geo:wktLiteral . }\n",
    );
    for i in 0..300 {
        ttl.push_str(&format!(
            "ex:mid{i} geo:asWKT \"POINT({} {})\"^^geo:wktLiteral .\n",
            10.0 + f64::from(i % 30) * 0.5,
            10.0 + f64::from(i / 30) * 0.5
        ));
    }
    load(&s, &ttl);
    s.enable_geo(GeoConfig::default()).unwrap();
    let snap = s.snapshot();

    // Antimeridian, polar, projected (both w_first=true and w_first=false), named graph,
    // OPTIONAL rebinding ?d (ambiguous scope), UNION, UNDEF, nested BIND, unsupported
    // angle unit, and non-finite bound must all match spatial_knn=false exactly.
    let queries = [
        // Antimeridian
        "SELECT ?g ?d { ?g geo:asWKT ?w \
         BIND(geof:metricDistance(\"POINT(179.99 0)\"^^geo:wktLiteral, ?w) AS ?d) \
         FILTER(?d <= 5000) } ORDER BY ?d ?g LIMIT 20",
        // Polar
        "SELECT ?g ?d { ?g geo:asWKT ?w \
         BIND(geof:metricDistance(\"POINT(0 89.99)\"^^geo:wktLiteral, ?w) AS ?d) \
         FILTER(?d <= 5000) } ORDER BY ?d ?g LIMIT 20",
        // Projected input with w_first = true (must not unsafely prune projected CRS!)
        "SELECT ?g ?d { ?g geo:asWKT ?w \
         BIND(geof:metricDistance(?w, \"POINT(3 0)\"^^geo:wktLiteral) AS ?d) \
         FILTER(?d <= 1500.5) } ORDER BY ?d ?g LIMIT 20",
        // Projected input with w_first = false (geographic frame -> safe)
        "SELECT ?g ?d { ?g geo:asWKT ?w \
         BIND(geof:metricDistance(\"POINT(3 0)\"^^geo:wktLiteral, ?w) AS ?d) \
         FILTER(?d <= 2000) } ORDER BY ?d ?g LIMIT 20",
        // Named graph scope
        "SELECT ?g ?d { GRAPH ex:G1 { ?g geo:asWKT ?w } \
         BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) \
         FILTER(?d <= 2000) } ORDER BY ?d ?g LIMIT 10",
        // OPTIONAL binding ?d above BIND (ambiguous scope on error rows)
        "SELECT ?g ?d { ?g geo:asWKT ?w \
         BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) \
         OPTIONAL { VALUES (?g ?d) { (ex:bad 10) } } \
         FILTER(?d <= 2000) } ORDER BY ?d ?g LIMIT 20",
        // UNION and UNDEF
        "SELECT ?g ?tag ?d { ?g geo:asWKT ?w . \
         { BIND(\"a\" AS ?tag) } UNION { VALUES ?tag { UNDEF } } \
         BIND(geof:metricDistance(\"POINT(0 0)\"^^geo:wktLiteral, ?w) AS ?d) \
         FILTER(?d <= 5000) } ORDER BY ?d ?g ?tag LIMIT 20",
        // Nested BIND scope (subquery binds ?d differently)
        "SELECT ?g ?d { { SELECT ?g ?w (?inner AS ?d) { ?g geo:asWKT ?w BIND(100 AS ?inner) } } \
         FILTER(?d <= 200) } ORDER BY ?d ?g LIMIT 10",
        // Unsupported angle unit (uom:degree) stays generic
        "SELECT ?g ?d { ?g geo:asWKT ?w \
         BIND(geof:distance(?w, \"POINT(0 0)\"^^geo:wktLiteral, uom:degree) AS ?d) \
         FILTER(?d <= 1.0) } ORDER BY ?d ?g LIMIT 10",
        // Non-finite bound (1e308 * 1000 = INF in metres) stays safe
        "SELECT ?g ?d { ?g geo:asWKT ?w \
         BIND(geof:distance(\"POINT(0 0)\"^^geo:wktLiteral, ?w, uom:kilometre) AS ?d) \
         FILTER(?d <= 1e308) } ORDER BY ?d ?g LIMIT 10",
    ];
    for q in queries {
        let fast = run(&snap, q, &opts(true));
        let slow = run(&snap, q, &opts(false));
        assert_eq!(rows(&fast), rows(&slow), "{q}");
    }

    // Skipped (too_large) geometry + index fallback (paused build) preserve exact parity.
    let s2 = Store::in_memory(StoreOptions::default());
    let big =
        "POLYGON((0.001 0.001, 0.002 0.001, 0.003 0.001, 0.003 0.003, 0.001 0.003, 0.001 0.001))";
    let mut ttl2 = format!(
        "@prefix ex: <http://example.org/> .\n\
         @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n\
         ex:big geo:asWKT \"{big}\"^^geo:wktLiteral .\n"
    );
    for i in 0..200 {
        ttl2.push_str(&format!(
            "ex:f{i} geo:asWKT \"POINT({} 0)\"^^geo:wktLiteral .\n",
            5.0 + f64::from(i) * 0.1
        ));
    }
    load(&s2, &ttl2);
    s2.enable_geo(GeoConfig {
        max_geometry_bytes: 60,
        ..GeoConfig::default()
    })
    .unwrap();
    let q_big = "SELECT ?g ?d { ?g geo:asWKT ?w \
                 BIND(geof:metricDistance(\"POINT(0 0)\"^^geo:wktLiteral, ?w) AS ?d) \
                 FILTER(?d <= 5000) } ORDER BY ?d ?g LIMIT 10";
    let fast = run(&s2.snapshot(), q_big, &opts(true));
    let slow = run(&s2.snapshot(), q_big, &opts(false));
    assert_eq!(rows(&fast), rows(&slow));
    assert_eq!(fast.table().len(), 1);
    assert!(rows(&fast)[0].starts_with("big "));
}

#[test]
fn knn_max_radius_zero_preserves_geodesic_tiny_separation_match() {
    // Regression (P0-1): GeographicLib rounds POINT(0 0) vs POINT(1e-18 0) to 0.0 m
    // while the spherical lower bound stays positive (> 0), so FILTER(?d <= 0) must
    // apply a conservative outward rounding allowance and never prune the match.
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from(
        "@prefix ex: <http://example.org/> .\n\
         @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n\
         ex:tiny geo:asWKT \"POINT(1e-18 0)\"^^geo:wktLiteral .\n",
    );
    for i in 0..300 {
        let lon = 1.0 + f64::from(i) * 0.05;
        ttl.push_str(&format!(
            "ex:far{i} geo:asWKT \"POINT({lon} 0)\"^^geo:wktLiteral .\n"
        ));
    }
    load(&s, &ttl);
    s.enable_geo(GeoConfig::default()).unwrap();
    let snap = s.snapshot();

    let q = "SELECT ?g ?d { ?g geo:asWKT ?w \
             BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) \
             FILTER(?d <= 0) } ORDER BY ?d LIMIT 10";
    let fast = run(&snap, q, &opts(true));
    let slow = run(&snap, q, &opts(false));
    assert_eq!(rows(&fast), rows(&slow));
    assert_eq!(fast.table().len(), 1);
    assert!(rows(&fast)[0].starts_with("tiny "));
    let knn = find(fast.plan(), "SpatialKnn").expect("radius-bounded SpatialKnn");
    assert!(
        knn.description.contains("<= 0m"),
        "expected 0m bound in description: {}",
        knn.description
    );

    // Streaming cursor path must agree with eager and spatial_knn=false.
    let sparkles_core::sparql::QueryExecution::Select(mut cur) =
        sparkles_core::sparql::query_cursor(
            snap,
            &format!("{P}{q}"),
            &opts(true),
            &sparkles_core::sparql::CursorOptions::default(),
        )
        .unwrap()
    else {
        panic!("expected Select cursor");
    };
    let mut cur_rows = 0usize;
    while let Some(batch) = cur.next_batch().unwrap() {
        cur_rows += batch.len();
    }
    assert_eq!(cur_rows, 1);
}

#[test]
fn knn_does_not_prune_observable_cache_rm_in_template() {
    // Regression (P1-3): KNN / radius pruning must not bypass observable side-effecting
    // expressions such as `BIND(se:cacheRm(?id) AS ?removed)` in the template subtree.
    use oxrdf::Literal;
    use sparkles_core::sparql::svccache::{Parts, Rows, Slice, key};
    use std::sync::Arc;

    let s = Store::in_memory(StoreOptions::default());
    let snap0 = s.snapshot();
    let cache_key = key("", "http://example.org/sparql", "?s ?p ?o .", &[]);
    snap0.results.service.put(
        cache_key.clone(),
        Parts::of("", "http://example.org/sparql", "?s ?p ?o ."),
        Slice::ALL,
        Arc::new(Rows {
            vars: vec!["x".into()],
            rows: vec![vec![Some(Term::Literal(Literal::from(1i64)))]],
        }),
    );
    let entry_id = snap0
        .results
        .service
        .list("")
        .into_iter()
        .next()
        .expect("seeded service cache entry")
        .id;
    assert!(snap0.results.service.get(&cache_key, Slice::ALL).is_some());

    // Place the target cache entry id on a geometry far outside the 500m filter so KNN
    // radius pruning would have skipped evaluating `BIND(se:cacheRm(?id) AS ?removed)`.
    let mut ttl = format!(
        "@prefix ex: <http://example.org/> .\n\
         @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n\
         ex:near ex:cid 999999 ; geo:asWKT \"POINT(0 0)\"^^geo:wktLiteral .\n\
         ex:far_target ex:cid {entry_id} ; geo:asWKT \"POINT(5 5)\"^^geo:wktLiteral .\n"
    );
    for i in 0..200 {
        let lon = 1.0 + f64::from(i) * 0.05;
        ttl.push_str(&format!(
            "ex:far{i} ex:cid 999999 ; geo:asWKT \"POINT({lon} 0)\"^^geo:wktLiteral .\n"
        ));
    }
    load(&s, &ttl);
    s.enable_geo(GeoConfig::default()).unwrap();
    let snap = s.snapshot();

    let q = "PREFIX se: <http://jena.apache.org/service-enhancer#> \
             SELECT ?g ?d ?removed { \
               ?g geo:asWKT ?w ; ex:cid ?id . \
               BIND(se:cacheRm(?id) AS ?removed) \
               BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) \
               FILTER(?d <= 500) \
             } ORDER BY ?d LIMIT 10";
    let mut qopts = opts(true);
    qopts.service_cache_mgmt = true;
    let res = run(&snap, q, &qopts);
    assert!(
        find(res.plan(), "SpatialKnn").is_none(),
        "observable BIND(se:cacheRm(?id) ...) must not plan SpatialKnn: {:#?}",
        res.plan()
    );
    assert_eq!(res.table().len(), 1);
    assert!(
        snap.results.service.get(&cache_key, Slice::ALL).is_none(),
        "se:cacheRm(?id) side effect on far row must still run"
    );
}

#[test]
fn out_of_wgs84_bounds_point_and_interior_ring_parity() {
    // Regression (P0-1a + P0-2):
    // 1. `POINT(23592960 0)` (`360 * 65536`) wraps modulo 360° to 0 m from `POINT(0 0)`
    //    under geodesic distance while its spherical lower bound is ~0.000102 m (> 1e-6 m).
    // 2. `POLYGON ((60 0, 61 0, 61 1, 60 1, 60 0), (360 0, 361 0, 361 1, 360 1, 360 0))`
    //    has an exterior envelope `[60, 0, 61, 1]` inside WGS 84 bounds, yet its interior
    //    ring `(360 0, ...)` wraps to 0 m from `POINT(0 0)`.
    // Both must match pushdown-off across SpatialKnn (eager + cursor), SpatialScan, and
    // lateral KNN, on in-memory bases, reopened disk bases, and delta commits.
    let mut base_ttl = String::from(
        "@prefix ex: <http://example.org/> .\n\
         @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n\
         ex:origin a ex:Origin ; geo:asWKT \"POINT(0 0)\"^^geo:wktLiteral .\n\
         ex:near a ex:Target ; geo:asWKT \"POINT(0.001 0)\"^^geo:wktLiteral .\n",
    );
    for i in 0..300 {
        let lon = 1.0 + f64::from(i) * 0.05;
        base_ttl.push_str(&format!(
            "ex:far{i} a ex:Target ; geo:asWKT \"POINT({lon} 0)\"^^geo:wktLiteral .\n"
        ));
    }

    let cases = [
        ("wrap_point", "POINT(23592960 0)"),
        (
            "interior_ring_360",
            "POLYGON ((60 0, 61 0, 61 1, 60 1, 60 0), (360 0, 361 0, 361 1, 360 1, 360 0))",
        ),
    ];

    let all_off = || {
        let mut o = Optimizations::ALL;
        o.spatial_pushdown = false;
        o.spatial_join = false;
        o.spatial_knn = false;
        QueryOptions {
            optimizations: Some(o),
            no_cache: true,
            ..Default::default()
        }
    };
    let scan_only = || {
        let mut o = Optimizations::ALL;
        o.spatial_pushdown = true;
        o.spatial_join = false;
        o.spatial_knn = false;
        QueryOptions {
            optimizations: Some(o),
            no_cache: true,
            ..Default::default()
        }
    };

    let queries = [
        // SpatialKnn with FILTER(?d <= 0)
        (
            "knn_le_zero",
            "SELECT ?g ?d { ?g a ex:Target ; geo:asWKT ?w \
             BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) \
             FILTER(?d <= 0) } ORDER BY ?d ?g LIMIT 10",
            true,
        ),
        // SpatialKnn without FILTER (unfiltered ORDER BY ?d LIMIT 1 must not early-stop on ex:near)
        (
            "knn_top1",
            "SELECT ?g ?d { ?g a ex:Target ; geo:asWKT ?w \
             BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) \
             } ORDER BY ?d ?g LIMIT 1",
            true,
        ),
        // SpatialScan distance filter <= 0 (direct FILTER without ORDER BY)
        (
            "scan_le_zero",
            "SELECT ?g { ?g a ex:Target ; geo:asWKT ?w \
             FILTER(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) <= 0) }",
            true,
        ),
        // Lateral KNN with FILTER(?d <= 0)
        (
            "lateral_le_zero",
            "SELECT ?o ?g ?d { \
               ?o a ex:Origin ; geo:asWKT ?wo . \
               LATERAL { \
                 SELECT ?wo ?g ?d { \
                   ?g a ex:Target ; geo:asWKT ?wg . \
                   BIND(geof:metricDistance(?wo, ?wg) AS ?d) \
                   FILTER(?d <= 0) \
                 } ORDER BY ?d ?g LIMIT 10 \
               } \
             }",
            false,
        ),
    ];

    let check_snap = |label: &str, snap: &Arc<Snapshot>| {
        for (qname, q, check_cursor) in queries {
            let slow = run(snap, q, &all_off());
            let fast = run(snap, q, &opts(true));
            let scan = run(snap, q, &scan_only());
            assert_eq!(rows(&fast), rows(&slow), "{label}/{qname} fast vs off");
            assert_eq!(rows(&scan), rows(&slow), "{label}/{qname} scan vs off");
            assert_eq!(
                fast.table().len(),
                1,
                "{label}/{qname}: expected wrapping target match, got {:?}",
                rows(&fast)
            );
            assert!(
                rows(&fast)[0].contains("wrap_target"),
                "{label}/{qname}: expected ex:wrap_target, got {:?}",
                rows(&fast)
            );
            if check_cursor {
                let sparkles_core::sparql::QueryExecution::Select(mut cur) =
                    sparkles_core::sparql::query_cursor(
                        snap.clone(),
                        &format!("{P}{q}"),
                        &opts(true),
                        &sparkles_core::sparql::CursorOptions::default(),
                    )
                    .unwrap()
                else {
                    panic!("expected Select cursor");
                };
                let mut cur_rows = 0usize;
                while let Some(batch) = cur.next_batch().unwrap() {
                    cur_rows += batch.len();
                }
                assert_eq!(cur_rows, 1, "{label}/{qname} cursor row count");
            }
        }
    };

    for (label, target_wkt) in cases {
        let target_triple =
            format!("ex:wrap_target a ex:Target ; geo:asWKT \"{target_wkt}\"^^geo:wktLiteral .\n");

        // 1. Persisted and reopened disk base.
        let dir = tempfile::tempdir().unwrap();
        {
            let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
            load(&s, &format!("{base_ttl}{target_triple}"));
            s.compact().unwrap();
            s.enable_geo(GeoConfig::default()).unwrap();
        }
        let reopened = Store::open(dir.path(), StoreOptions::default()).unwrap();
        reopened.wait_geo().unwrap();
        check_snap(&format!("{label}_reopened"), &reopened.snapshot());

        // 2. Delta commit into tail on top of a clean WGS 84 base.
        let s_delta = Store::in_memory(StoreOptions::default());
        load(&s_delta, &base_ttl);
        s_delta.enable_geo(GeoConfig::default()).unwrap();
        sparkles_core::sparql::update::update(
            &s_delta,
            &format!(
                "PREFIX ex: <http://example.org/> \
                 PREFIX geo: <http://www.opengis.net/ont/geosparql#> \
                 INSERT DATA {{ {target_triple} }}"
            ),
            &QueryOptions::default(),
        )
        .unwrap();
        check_snap(&format!("{label}_delta"), &s_delta.snapshot());
    }
}

#[test]
fn lateral_knn_zero_distance_tie_preserves_tiny_separation_secondary_order() {
    // Regression (P0-1b): `POINT(0 0)` and `POINT(1e-18 0)` both have exact geodesic
    // distance 0.0 m from `POINT(0 0)`, while the spherical lower bound for
    // `POINT(1e-18 0)` is strictly positive (> 0). Under `ORDER BY ?d ?r LIMIT 1` where
    // the `1e-18` point's `?r` sorts first (`ex:r_a` < `ex:r_z`), lateral KNN heap and
    // child cutoffs must apply `PRUNE_EPS_M` so `ex:r_a` is never pruned before `?r` is
    // evaluated.
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from(
        "@prefix ex: <http://example.org/> .\n\
         @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n\
         ex:s1 a ex:Station ; geo:asWKT \"POINT(0 0)\"^^geo:wktLiteral .\n\
         ex:r_z a ex:Restaurant ; geo:asWKT \"POINT(0 0)\"^^geo:wktLiteral .\n\
         ex:r_a a ex:Restaurant ; geo:asWKT \"POINT(1e-18 0)\"^^geo:wktLiteral .\n",
    );
    for i in 0..300 {
        let lon = 1.0 + f64::from(i) * 0.05;
        ttl.push_str(&format!(
            "ex:r_far{i:03} a ex:Restaurant ; geo:asWKT \"POINT({lon} 0)\"^^geo:wktLiteral .\n"
        ));
    }
    load(&s, &ttl);
    s.enable_geo(GeoConfig::default()).unwrap();
    let snap = s.snapshot();

    for q in [
        "SELECT ?st ?r ?d { \
           ?st a ex:Station ; geo:asWKT ?ws . \
           LATERAL { \
             SELECT ?ws ?r ?d { \
               ?r a ex:Restaurant ; geo:asWKT ?wr . \
               BIND(geof:metricDistance(?ws, ?wr) AS ?d) \
             } ORDER BY ?d ?r LIMIT 1 \
           } \
         }",
        "SELECT ?st ?r ?d { \
           ?st a ex:Station ; geo:asWKT ?ws . \
           LATERAL { \
             SELECT ?ws ?r ?d { \
               ?r a ex:Restaurant ; geo:asWKT ?wr . \
               BIND(geof:distance(?ws, ?wr, uom:kilometre) AS ?d) \
             } ORDER BY ?d ?r LIMIT 1 \
           } \
         }",
    ] {
        let fast = run(&snap, q, &opts(true));
        let slow = run(&snap, q, &opts(false));
        let knn = find(fast.plan(), "SpatialKnn")
            .unwrap_or_else(|| panic!("expected lateral SpatialKnn for {q}: {:#?}", fast.plan()));
        assert!(
            knn.description.contains("per-row"),
            "expected SpatialKnnJoin per-row plan: {}",
            knn.description
        );
        assert_eq!(rows(&fast), rows(&slow), "{q}");
        assert_eq!(fast.table().len(), 1, "{q}");
        assert!(
            rows(&fast)[0].starts_with("s1 r_a "),
            "expected ex:r_a (POINT(1e-18 0)) to win ?r tie-break, got {:?}",
            rows(&fast)
        );
    }
}

#[test]
fn interior_ring_outside_exterior_envelope_parity() {
    // Regression: `POLYGON ((60 0, 61 0, 61 1, 60 1, 60 0), (0 0, 1 0, 1 1, 0 1, 0 0))`
    // has every coordinate within WGS 84 bounds, yet its interior ring `(0 0, ...)` lies
    // outside its exterior ring's indexed envelope `[60, 0, 61, 1]`. Because exact
    // distance evaluates interior rings too, distance from `POINT(0 0)` is 0 m; radius
    // scan, filtered KNN, unfiltered top-1 KNN, and lateral KNN must all match
    // pushdown-off on both reopened disk bases and delta commits.
    let mut base_ttl = String::from(
        "@prefix ex: <http://example.org/> .\n\
         @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n\
         ex:origin a ex:Origin ; geo:asWKT \"POINT(0 0)\"^^geo:wktLiteral .\n\
         ex:near a ex:Target ; geo:asWKT \"POINT(0.001 0)\"^^geo:wktLiteral .\n",
    );
    for i in 0..300 {
        let lon = 1.0 + f64::from(i) * 0.05;
        base_ttl.push_str(&format!(
            "ex:far{i} a ex:Target ; geo:asWKT \"POINT({lon} 0)\"^^geo:wktLiteral .\n"
        ));
    }

    let cases = [
        (
            "polygon_interior_outside_exterior",
            "POLYGON ((60 0, 61 0, 61 1, 60 1, 60 0), (0 0, 1 0, 1 1, 0 1, 0 0))",
        ),
        (
            "multipolygon_interior_outside_exterior",
            "MULTIPOLYGON (((60 0, 61 0, 61 1, 60 1, 60 0), (0 0, 1 0, 1 1, 0 1, 0 0)))",
        ),
        (
            "geomcollection_interior_outside_exterior",
            "GEOMETRYCOLLECTION (POLYGON ((60 0, 61 0, 61 1, 60 1, 60 0), (0 0, 1 0, 1 1, 0 1, 0 0)))",
        ),
    ];

    let all_off = || {
        let mut o = Optimizations::ALL;
        o.spatial_pushdown = false;
        o.spatial_join = false;
        o.spatial_knn = false;
        QueryOptions {
            optimizations: Some(o),
            no_cache: true,
            ..Default::default()
        }
    };
    let scan_only = || {
        let mut o = Optimizations::ALL;
        o.spatial_pushdown = true;
        o.spatial_join = false;
        o.spatial_knn = false;
        QueryOptions {
            optimizations: Some(o),
            no_cache: true,
            ..Default::default()
        }
    };

    let queries = [
        (
            "scan_le_zero",
            "SELECT ?g { ?g a ex:Target ; geo:asWKT ?w \
             FILTER(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) <= 0) }",
            true,
        ),
        (
            "knn_le_zero",
            "SELECT ?g ?d { ?g a ex:Target ; geo:asWKT ?w \
             BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) \
             FILTER(?d <= 0) } ORDER BY ?d ?g LIMIT 10",
            true,
        ),
        (
            "knn_top1",
            "SELECT ?g ?d { ?g a ex:Target ; geo:asWKT ?w \
             BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) \
             } ORDER BY ?d ?g LIMIT 1",
            true,
        ),
        (
            "lateral_le_zero",
            "SELECT ?o ?g ?d { \
               ?o a ex:Origin ; geo:asWKT ?wo . \
               LATERAL { \
                 SELECT ?wo ?g ?d { \
                   ?g a ex:Target ; geo:asWKT ?wg . \
                   BIND(geof:metricDistance(?wo, ?wg) AS ?d) \
                   FILTER(?d <= 0) \
                 } ORDER BY ?d ?g LIMIT 10 \
               } \
             }",
            false,
        ),
        (
            "lateral_top1",
            "SELECT ?o ?g ?d { \
               ?o a ex:Origin ; geo:asWKT ?wo . \
               LATERAL { \
                 SELECT ?wo ?g ?d { \
                   ?g a ex:Target ; geo:asWKT ?wg . \
                   BIND(geof:metricDistance(?wo, ?wg) AS ?d) \
                 } ORDER BY ?d ?g LIMIT 1 \
               } \
             }",
            false,
        ),
    ];

    let check_snap = |label: &str, snap: &Arc<Snapshot>| {
        for (qname, q, check_cursor) in queries {
            let slow = run(snap, q, &all_off());
            let fast = run(snap, q, &opts(true));
            let scan = run(snap, q, &scan_only());
            assert_eq!(rows(&fast), rows(&slow), "{label}/{qname} fast vs off");
            assert_eq!(rows(&scan), rows(&slow), "{label}/{qname} scan vs off");
            assert_eq!(
                fast.table().len(),
                1,
                "{label}/{qname}: expected interior-ring target match, got {:?}",
                rows(&fast)
            );
            assert!(
                rows(&fast)[0].contains("hole_target"),
                "{label}/{qname}: expected ex:hole_target, got {:?}",
                rows(&fast)
            );
            if check_cursor {
                let sparkles_core::sparql::QueryExecution::Select(mut cur) =
                    sparkles_core::sparql::query_cursor(
                        snap.clone(),
                        &format!("{P}{q}"),
                        &opts(true),
                        &sparkles_core::sparql::CursorOptions::default(),
                    )
                    .unwrap()
                else {
                    panic!("expected Select cursor");
                };
                let mut cur_rows = 0usize;
                while let Some(batch) = cur.next_batch().unwrap() {
                    cur_rows += batch.len();
                }
                assert_eq!(cur_rows, 1, "{label}/{qname} cursor row count");
            }
        }
    };

    for (label, target_wkt) in cases {
        let target_triple =
            format!("ex:hole_target a ex:Target ; geo:asWKT \"{target_wkt}\"^^geo:wktLiteral .\n");

        // 1. Persisted and reopened disk base.
        let dir = tempfile::tempdir().unwrap();
        {
            let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
            load(&s, &format!("{base_ttl}{target_triple}"));
            s.compact().unwrap();
            s.enable_geo(GeoConfig::default()).unwrap();
        }
        let reopened = Store::open(dir.path(), StoreOptions::default()).unwrap();
        reopened.wait_geo().unwrap();
        check_snap(&format!("{label}_reopened"), &reopened.snapshot());

        // 2. Delta commit into tail on top of a clean WGS 84 base.
        let s_delta = Store::in_memory(StoreOptions::default());
        load(&s_delta, &base_ttl);
        s_delta.enable_geo(GeoConfig::default()).unwrap();
        sparkles_core::sparql::update::update(
            &s_delta,
            &format!(
                "PREFIX ex: <http://example.org/> \
                 PREFIX geo: <http://www.opengis.net/ont/geosparql#> \
                 INSERT DATA {{ {target_triple} }}"
            ),
            &QueryOptions::default(),
        )
        .unwrap();
        check_snap(&format!("{label}_delta"), &s_delta.snapshot());
    }
}
