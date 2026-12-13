//! Differential and scaling tests for set-oriented `GRAPH ?g { ... }` execution (EXT-06).

use super::graph_group::DISABLE_SET_ORIENTED;
use super::opt_tests::{load, solutions};
use super::*;
use crate::access::{
    Caller, GraphAccess, GraphRule, Graphs, Limits, Protection, Rule, TripleRules,
};
use crate::io::RdfFormat;
use crate::store::{Store, StoreOptions};
use std::fmt::Write;
use std::sync::Arc;

const PFX: &str = "PREFIX ex: <http://ex.org/>\n";

struct DisableSetOrientedGuard(bool);

impl DisableSetOrientedGuard {
    fn new(disable: bool) -> Self {
        let prev = DISABLE_SET_ORIENTED.with(|f| f.replace(disable));
        Self(prev)
    }
}

impl Drop for DisableSetOrientedGuard {
    fn drop(&mut self) {
        DISABLE_SET_ORIENTED.with(|f| f.set(self.0));
    }
}

/// Build a store with `num_graphs` small named graphs plus a default graph, designed to
/// exercise every edge case: matching/unmatching OPTIONALs, shared and disjoint MINUS
/// domains (including OPTIONAL-induced UNDEF values), UNIONs, BINDs, self-referencing
/// graph metadata, cross-graph links, and delta insertions/deletions.
fn build_multi_graph_store(num_graphs: usize) -> Store {
    let store = Store::in_memory(StoreOptions::default());
    let mut nq = String::new();
    // Default graph data that must never leak into `GRAPH ?g`.
    writeln!(nq, "<http://ex.org/def_s> <http://ex.org/a> \"999\"^^<http://www.w3.org/2001/XMLSchema#integer> .").unwrap();
    writeln!(
        nq,
        "<http://ex.org/def_s> <http://ex.org/b> <http://ex.org/def_o> ."
    )
    .unwrap();

    for g in 0..num_graphs {
        let graph = format!("<http://ex.org/g{g}>");
        // Every graph has at least one triple so it exists in the dataset.
        writeln!(nq, "<http://ex.org/anchor{g}> <http://ex.org/exists> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> {graph} .").unwrap();

        // Populate a subset of graphs with primary items (`ex:a`), optional labels (`ex:opt`),
        // secondary facts (`ex:b`), and exclusions (`ex:drop`, `ex:excl`).
        if g % 2 == 0 {
            let s = format!("<http://ex.org/s{}>", g % 17);
            let val = (g % 11) + 1;
            writeln!(
                nq,
                "{s} <http://ex.org/a> \"{val}\"^^<http://www.w3.org/2001/XMLSchema#integer> {graph} ."
            )
            .unwrap();
            // Some graphs also have a second subject to test multi-row joins/optional/minus.
            if g % 6 == 0 {
                let s2 = format!("<http://ex.org/s{}>", (g + 3) % 17);
                writeln!(
                    nq,
                    "{s2} <http://ex.org/a> \"{}\"^^<http://www.w3.org/2001/XMLSchema#integer> {graph} .",
                    val + 5
                )
                .unwrap();
            }
            // Optional property present only on g % 4 == 0 (leaves g % 4 == 2 unmatched).
            if g % 4 == 0 {
                let opt = format!("<http://ex.org/u{}>", g % 7);
                writeln!(nq, "{s} <http://ex.org/opt> {opt} {graph} .").unwrap();
            }
            // Nested optional property present only on g % 8 == 0.
            if g % 8 == 0 {
                let opt = format!("<http://ex.org/u{}>", g % 7);
                writeln!(nq, "{opt} <http://ex.org/tag> \"t{g}\" {graph} .").unwrap();
            }
            // Self-referencing graph metadata: sometimes matches `graph`, sometimes another graph!
            if g % 10 == 0 {
                writeln!(nq, "{graph} <http://ex.org/meta> \"self_{g}\" {graph} .").unwrap();
                writeln!(nq, "{s} <http://ex.org/self> {graph} {graph} .").unwrap();
            } else if g % 10 == 4 {
                let other = format!("<http://ex.org/g{}>", (g + 1) % num_graphs);
                writeln!(nq, "{other} <http://ex.org/meta> \"other_{g}\" {graph} .").unwrap();
                writeln!(nq, "{s} <http://ex.org/self> {other} {graph} .").unwrap();
            }
        }

        // Secondary branch (`ex:b`) present on g % 3 == 0 (overlaps with g % 2 == 0 on g % 6 == 0).
        if g % 3 == 0 {
            let s = format!("<http://ex.org/s{}>", g % 17);
            writeln!(nq, "{s} <http://ex.org/b> <http://ex.org/o{g}> {graph} .").unwrap();
            // Disjoint-variable target (`ex:other`) in the same graph for disjoint-domain MINUS.
            writeln!(
                nq,
                "<http://ex.org/y{g}> <http://ex.org/other> <http://ex.org/z{g}> {graph} ."
            )
            .unwrap();
        }

        // MINUS target on `?u`: present in BOTH g % 4 == 0 (where `?u` is bound) AND
        // g % 4 == 2 (where `?u` is UNDEF on left — MUST NOT cancel!).
        if g % 4 == 0 || g % 4 == 2 {
            let u = format!("<http://ex.org/u{}>", g % 7);
            writeln!(
                nq,
                "<http://ex.org/blocker{g}> <http://ex.org/excl> {u} {graph} ."
            )
            .unwrap();
        }

        // MINUS target on `?s`: cancels only in the same graph (g % 12 == 0), while
        // g % 12 == 2 puts the blocker in a DIFFERENT graph (g - 1) to verify graph scoping.
        if g % 12 == 0 {
            let s = format!("<http://ex.org/s{}>", g % 17);
            writeln!(nq, "{s} <http://ex.org/drop> <http://ex.org/yes> {graph} .").unwrap();
        } else if g % 12 == 2 && g > 0 {
            let s = format!("<http://ex.org/s{}>", g % 17);
            let prev_graph = format!("<http://ex.org/g{}>", g - 1);
            writeln!(
                nq,
                "{s} <http://ex.org/drop> <http://ex.org/yes> {prev_graph} ."
            )
            .unwrap();
        }
    }

    load(&store, &nq, RdfFormat::NQuads);
    store.compact().unwrap();
    // Add a live delta triple to cover base + delta merge under set-oriented graph scans.
    if num_graphs >= 5 {
        super::opt_tests::update(
            &store,
            "INSERT DATA { GRAPH <http://ex.org/g3> { <http://ex.org/s3> <http://ex.org/a> 42 . <http://ex.org/s3> <http://ex.org/opt> <http://ex.org/u_delta> } }",
        );
    }
    store
}

fn cursor_solutions(
    store: &Store,
    q: &str,
    opts: &QueryOptions,
    copts: &CursorOptions,
) -> Vec<String> {
    let mut cursor = select_cursor(store.snapshot(), q, opts, copts).unwrap();
    let mut rows = Vec::new();
    while let Some(batch) = cursor.next_batch().unwrap() {
        for r in 0..batch.len() {
            let row = batch.row(r).unwrap();
            let s: Vec<String> = row
                .values()
                .iter()
                .map(|t| t.as_ref().map_or("UNDEF".to_string(), |t| t.to_string()))
                .collect();
            rows.push(s.join(" "));
        }
    }
    rows.sort();
    rows
}

fn assert_differential(store: &Store, body: &str, opts: &QueryOptions) {
    let q = format!("{PFX}{body}");
    let set_res = {
        let _g = DisableSetOrientedGuard::new(false);
        query(store.snapshot(), &q, opts).unwrap()
    };
    let per_graph_res = {
        let _g = DisableSetOrientedGuard::new(true);
        query(store.snapshot(), &q, opts).unwrap()
    };
    assert_eq!(
        solutions(&set_res),
        solutions(&per_graph_res),
        "eager mismatch for query:\n{body}"
    );

    // Also verify streaming cursor equivalence (both RejectMaterialization when eligible and AllowMaterialization).
    let copts = CursorOptions {
        batch_rows: 17,
        fallback: FallbackPolicy::AllowMaterialization,
        ..Default::default()
    };
    let set_cursor = {
        let _g = DisableSetOrientedGuard::new(false);
        cursor_solutions(store, &q, opts, &copts)
    };
    assert_eq!(
        set_cursor,
        solutions(&per_graph_res),
        "cursor mismatch for query:\n{body}"
    );
}

fn count_plan_nodes(info: &PlanInfo) -> usize {
    1 + info.children.iter().map(count_plan_nodes).sum::<usize>()
}

fn max_union_branches(info: &PlanInfo) -> usize {
    let here = if info.operator == "Union" {
        info.children.len()
    } else {
        0
    };
    info.children
        .iter()
        .map(max_union_branches)
        .fold(here, usize::max)
}

#[test]
fn differential_520_named_graphs_core_algebra() {
    let store = build_multi_graph_store(520);
    let opts = QueryOptions {
        no_cache: true,
        ..Default::default()
    };

    let queries = [
        // UNION of mandatory scans (overlapping, disjoint, and with empty arm)
        "SELECT ?g ?s ?v WHERE { GRAPH ?g { { ?s ex:a ?v } UNION { ?s ex:b ?v } } }",
        "SELECT ?g ?s ?a ?b WHERE { GRAPH ?g { { ?s ex:a ?a } UNION { ?s ex:b ?b } } }",
        "SELECT ?g ?s ?v WHERE { GRAPH ?g { { ?s ex:a ?v } UNION { ?s ex:b ?v } UNION { ?s ex:meta ?v } } }",
        "SELECT ?g ?s ?v WHERE { GRAPH ?g { { ?s ex:unknownPred ?v } UNION { ?s ex:a ?v } } }",
        "SELECT ?g ?s ?v WHERE { GRAPH ?g { { ?s ex:unknownPred1 ?v } UNION { ?s ex:unknownPred2 ?v } } }",
        // Joins inside GRAPH ?g (including disjoint cross-product within each graph and VALUES+scan)
        "SELECT ?g ?s ?v ?o WHERE { GRAPH ?g { ?s ex:a ?v . ?s ex:b ?o } }",
        "SELECT ?g ?s ?v ?y ?z WHERE { GRAPH ?g { ?s ex:a ?v . ?y ex:other ?z } }",
        "SELECT ?g ?s ?v WHERE { GRAPH ?g { VALUES ?v { 1 3 5 42 } . ?s ex:a ?v } }",
        // OPTIONAL (matched, unmatched, conditional filter, disjoint user vars, nested)
        "SELECT ?g ?s ?v ?u WHERE { GRAPH ?g { ?s ex:a ?v . OPTIONAL { ?s ex:opt ?u } } }",
        "SELECT ?g ?s ?v ?u WHERE { GRAPH ?g { ?s ex:a ?v . OPTIONAL { ?s ex:opt ?u . FILTER(?v > 5) } } }",
        "SELECT ?g ?s ?v ?y ?z WHERE { GRAPH ?g { ?s ex:a ?v . OPTIONAL { ?y ex:other ?z } } }",
        "SELECT ?g ?s ?v ?u ?t WHERE { GRAPH ?g { ?s ex:a ?v . OPTIONAL { ?s ex:opt ?u . OPTIONAL { ?u ex:tag ?t } } } }",
        "SELECT ?g ?s ?v ?u WHERE { GRAPH ?g { ?s ex:a ?v . OPTIONAL { ?s ex:unknownPred ?u } } }",
        // MINUS — CRITICAL: disjoint user-var domain MUST NOT cancel rows in the same graph!
        "SELECT ?g ?s ?v WHERE { GRAPH ?g { ?s ex:a ?v MINUS { ?y ex:other ?z } } }",
        // MINUS — CRITICAL: shared user var `?u` is UNDEF on some left rows and bound on others!
        "SELECT ?g ?s ?v ?u WHERE { GRAPH ?g { ?s ex:a ?v . OPTIONAL { ?s ex:opt ?u } MINUS { ?blk ex:excl ?u } } }",
        // MINUS — shared user var bound on both sides, scoped to same graph only!
        "SELECT ?g ?s ?v WHERE { GRAPH ?g { ?s ex:a ?v MINUS { ?s ex:drop ?d } } }",
        // MINUS — right side empty (unknown predicate)
        "SELECT ?g ?s ?v WHERE { GRAPH ?g { ?s ex:a ?v MINUS { ?s ex:unknownPred ?d } } }",
        // MINUS — combined with UNION and OPTIONAL
        "SELECT ?g ?s ?v ?u WHERE { GRAPH ?g { { ?s ex:a ?v } UNION { ?s ex:b ?v } OPTIONAL { ?s ex:opt ?u } MINUS { ?s ex:drop ?d } } }",
        // BIND over mandatory scans and OPTIONAL
        "SELECT ?g ?s ?v ?w WHERE { GRAPH ?g { ?s ex:a ?v . BIND(?v * 2 AS ?w) } }",
        "SELECT ?g ?s ?v ?lbl WHERE { GRAPH ?g { ?s ex:a ?v . OPTIONAL { ?s ex:opt ?u } BIND(COALESCE(?u, <http://ex.org/none>) AS ?lbl) } }",
        // Empty-graph-sensitive fallback shapes (VALUES-only, empty group, bare OPTIONAL, bare BIND, mixed UNION)
        "SELECT ?g ?x WHERE { GRAPH ?g { VALUES ?x { 1 2 } } }",
        "SELECT ?g WHERE { GRAPH ?g {} }",
        "SELECT ?g ?s ?v WHERE { GRAPH ?g { OPTIONAL { ?s ex:a ?v } } }",
        "SELECT ?g ?x WHERE { GRAPH ?g { BIND(7 AS ?x) } }",
        "SELECT ?g ?v WHERE { GRAPH ?g { { ?s ex:a ?v } UNION { VALUES ?v { 99 } } } }",
    ];

    for q in queries {
        assert_differential(&store, q, &opts);
    }
}

#[test]
fn differential_520_named_graphs_shadowing_and_subselects() {
    let store = build_multi_graph_store(520);
    let opts = QueryOptions {
        no_cache: true,
        ..Default::default()
    };

    let queries = [
        // Self-referencing `?g` as subject / object
        "SELECT ?g ?m ?s ?v WHERE { GRAPH ?g { ?g ex:meta ?m . ?s ex:a ?v } }",
        "SELECT ?g ?s ?v WHERE { GRAPH ?g { ?s ex:a ?v . OPTIONAL { ?s ex:self ?g } } }",
        "SELECT ?g ?s ?m WHERE { GRAPH ?g { { ?g ex:meta ?m } UNION { ?s ex:b ?m } } }",
        // Self-referencing `?g` inside FILTER(!BOUND(?g)) and FILTER(BOUND(?g))
        "SELECT ?g ?s ?v WHERE { GRAPH ?g { ?s ex:a ?v . FILTER(!BOUND(?g)) } }",
        "SELECT ?g ?s ?v WHERE { GRAPH ?g { ?s ex:a ?v . FILTER(BOUND(?g)) } }",
        // Self-referencing BIND(... AS ?g) — both constant IRI and error->UNDEF!
        "SELECT ?g ?s ?v WHERE { GRAPH ?g { ?s ex:a ?v . BIND(<http://ex.org/g10> AS ?g) } }",
        "SELECT ?g ?s ?v WHERE { GRAPH ?g { ?s ex:a ?v . BIND(1/0 AS ?g) } }",
        // Self-referencing MINUS on `?g`
        "SELECT ?g ?m WHERE { GRAPH ?g { ?g ex:meta ?m MINUS { ?g ex:self ?g } } }",
        // Nested GRAPH shadowing `?g` (same var) and inner GRAPH `?g2` (different var) and constant graph
        "SELECT ?g ?s ?v ?o WHERE { GRAPH ?g { ?s ex:a ?v . GRAPH ?g { ?s ex:b ?o } } }",
        "SELECT ?g ?g2 ?s ?v ?o WHERE { GRAPH ?g { ?s ex:a ?v . GRAPH ?g2 { ?s ex:b ?o } } }",
        "SELECT ?g ?s ?v ?o WHERE { GRAPH ?g { ?s ex:a ?v . GRAPH <http://ex.org/g0> { ?s ex:b ?o } } }",
        // Inner SELECT projecting `?g` vs hiding `?g` vs projecting unbound `?g` vs DISTINCT
        "SELECT ?g ?m WHERE { GRAPH ?g { { SELECT ?g ?m WHERE { ?g ex:meta ?m } } } }",
        "SELECT ?g ?m WHERE { GRAPH ?g { { SELECT ?m WHERE { ?g ex:meta ?m } } } }",
        "SELECT ?g ?s ?v WHERE { GRAPH ?g { { SELECT ?g ?s ?v WHERE { ?s ex:a ?v } } } }",
        "SELECT ?g ?s WHERE { GRAPH ?g { { SELECT DISTINCT ?s WHERE { { ?s ex:a ?v } UNION { ?s ex:b ?v } } } } }",
    ];

    for q in queries {
        assert_differential(&store, q, &opts);
    }
}

#[test]
fn differential_dataset_restrictions_acl_and_checked_preparation() {
    let store = build_multi_graph_store(64);
    let opts = QueryOptions {
        no_cache: true,
        ..Default::default()
    };

    // 1. FROM NAMED restrictions: multiple graphs, single graph, non-existent graph, mixed.
    let from_named_queries = [
        "SELECT ?g ?s ?v ?u FROM NAMED <http://ex.org/g0> FROM NAMED <http://ex.org/g2> FROM NAMED <http://ex.org/g4> FROM NAMED <http://ex.org/g12> WHERE { GRAPH ?g { ?s ex:a ?v OPTIONAL { ?s ex:opt ?u } MINUS { ?blk ex:excl ?u } } }",
        "SELECT ?g ?s ?v FROM NAMED <http://ex.org/g0> WHERE { GRAPH ?g { { ?s ex:a ?v } UNION { ?s ex:b ?v } } }",
        "SELECT ?g ?s ?v FROM NAMED <http://ex.org/does_not_exist> WHERE { GRAPH ?g { ?s ex:a ?v OPTIONAL { ?s ex:opt ?u } } }",
        "SELECT ?g ?s ?v FROM NAMED <http://ex.org/does_not_exist> FROM NAMED <http://ex.org/g6> FROM NAMED <http://ex.org/g12> WHERE { GRAPH ?g { ?s ex:a ?v MINUS { ?s ex:drop ?d } } }",
    ];
    for q in from_named_queries {
        assert_differential(&store, q, &opts);
    }

    // 2. Graph-level ACL (`GraphAccess` restricting visible named graphs).
    let graph_acl = {
        let r = Graphs::Only(GraphRule::new(
            [
                "http://ex.org/g0",
                "http://ex.org/g2",
                "http://ex.org/g4",
                "http://ex.org/g6",
                "http://ex.org/g12",
            ],
            &[],
        ));
        Arc::new(GraphAccess {
            read: r.clone(),
            write: r,
            triples: None,
            views: Default::default(),
        })
    };
    let acl_opts = QueryOptions {
        graphs: Some(graph_acl),
        no_cache: true,
        ..Default::default()
    };
    for q in [
        "SELECT ?g ?s ?v ?u WHERE { GRAPH ?g { ?s ex:a ?v OPTIONAL { ?s ex:opt ?u } MINUS { ?s ex:drop ?d } } }",
        "SELECT ?g ?s ?v WHERE { GRAPH ?g { { ?s ex:a ?v } UNION { ?s ex:b ?v } } }",
        "SELECT ?g ?m WHERE { GRAPH ?g { ?g ex:meta ?m . ?s ex:a ?v } }",
    ] {
        assert_differential(&store, q, &acl_opts);
    }

    // 3. Triple-level ACL mask hiding `ex:opt` and `ex:drop`.
    let triple_rules = TripleRules {
        rules: vec![Rule {
            protection: Arc::new(Protection {
                name: "hide-opt-and-drop".into(),
                predicates: Some(vec![
                    "http://ex.org/opt".into(),
                    "http://ex.org/drop".into(),
                ]),
                classes: None,
                subclasses: false,
                graphs: None,
                pattern: None,
                prefixes: Default::default(),
                hide_inferences: false,
            }),
            read: Graphs::none(),
            write: Graphs::none(),
        }],
        caller: Caller::default(),
        limits: Limits::default(),
    };
    let mask_opts = QueryOptions {
        graphs: Some(Arc::new(GraphAccess::with_triples(
            Graphs::All,
            Graphs::All,
            triple_rules,
        ))),
        no_cache: true,
        ..Default::default()
    };
    for q in [
        "SELECT ?g ?s ?v ?u WHERE { GRAPH ?g { ?s ex:a ?v OPTIONAL { ?s ex:opt ?u } MINUS { ?s ex:drop ?d } } }",
        "SELECT ?g ?s ?v ?u WHERE { GRAPH ?g { ?s ex:a ?v OPTIONAL { ?s ex:opt ?u } MINUS { ?blk ex:excl ?u } } }",
    ] {
        assert_differential(&store, q, &mask_opts);
    }

    for (access, fast) in [(&acl_opts, true), (&mask_opts, false)] {
        let got = query(store.snapshot(), GRAPH_SIZES, access).unwrap();
        assert_eq!(
            super::opt_tests::has_op(got.plan(), "GraphSizesFromMetadata"),
            fast
        );
        let mut off = access.clone();
        off.optimizations = Some(Optimizations {
            metadata_counts: false,
            ..Optimizations::ALL
        });
        let reference = query(store.snapshot(), GRAPH_SIZES, &off).unwrap();
        assert_eq!(
            got.test_application_rows(),
            reference.test_application_rows()
        );
        assert_eq!(
            cursor_solutions(&store, GRAPH_SIZES, access, &CursorOptions::default()),
            solutions(&reference)
        );
    }

    // 4. Checked source preparation (`ctx.source_preparation` via `query_snapshot_prepared`)
    //    must match set-oriented ordinary execution identically.
    for q in [
        "SELECT ?g ?s ?v WHERE { GRAPH ?g { { ?s ex:a ?v } UNION { ?s ex:b ?v } } }",
        "SELECT ?g ?s ?v ?u WHERE { GRAPH ?g { ?s ex:a ?v OPTIONAL { ?s ex:opt ?u } } }",
        "SELECT ?g ?s ?v WHERE { GRAPH ?g { ?s ex:a ?v MINUS { ?y ex:other ?z } } }",
        "SELECT ?g ?s ?v ?u WHERE { GRAPH ?g { ?s ex:a ?v OPTIONAL { ?s ex:opt ?u } MINUS { ?blk ex:excl ?u } } }",
        "SELECT ?g ?s ?v ?w WHERE { GRAPH ?g { ?s ex:a ?v . BIND(?v * 2 AS ?w) } }",
        "SELECT ?g ?m ?s ?v WHERE { GRAPH ?g { ?g ex:meta ?m . ?s ex:a ?v } }",
        "SELECT ?g ?s ?v FROM NAMED <http://ex.org/g0> FROM NAMED <http://ex.org/g4> WHERE { GRAPH ?g { ?s ex:a ?v OPTIONAL { ?s ex:opt ?u } } }",
    ] {
        let full = format!("{PFX}{q}");
        let set_res = {
            let _g = DisableSetOrientedGuard::new(false);
            query(store.snapshot(), &full, &opts).unwrap()
        };
        let checked_res = query_snapshot_prepared(store.snapshot(), &full, opts.clone()).unwrap();
        assert_eq!(
            solutions(&set_res),
            solutions(&checked_res),
            "checked source preparation mismatch for:\n{q}"
        );
    }
}

#[test]
fn set_oriented_avoids_per_graph_branch_explosion_on_520_graphs() {
    let store = build_multi_graph_store(520);
    let opts = QueryOptions {
        no_cache: true,
        ..Default::default()
    };

    let cases = [
        (
            "UNION of mandatory scans",
            "SELECT ?g ?s ?v WHERE { GRAPH ?g { { ?s ex:a ?v } UNION { ?s ex:b ?v } } }",
            2usize,
        ),
        (
            "OPTIONAL",
            "SELECT ?g ?s ?v ?u WHERE { GRAPH ?g { ?s ex:a ?v . OPTIONAL { ?s ex:opt ?u } } }",
            0usize,
        ),
        (
            "MINUS shared user var",
            "SELECT ?g ?s ?v ?u WHERE { GRAPH ?g { ?s ex:a ?v . OPTIONAL { ?s ex:opt ?u } MINUS { ?blk ex:excl ?u } } }",
            0usize,
        ),
        (
            "MINUS disjoint user var",
            "SELECT ?g ?s ?v WHERE { GRAPH ?g { ?s ex:a ?v MINUS { ?y ex:other ?z } } }",
            0usize,
        ),
        (
            "BIND over scan",
            "SELECT ?g ?s ?v ?w WHERE { GRAPH ?g { ?s ex:a ?v . BIND(?v * 2 AS ?w) } }",
            0usize,
        ),
        (
            "self-referencing ?g",
            "SELECT ?g ?m ?s ?v WHERE { GRAPH ?g { ?g ex:meta ?m . ?s ex:a ?v } }",
            0usize,
        ),
        (
            "inner SELECT hiding ?g",
            "SELECT ?g ?m WHERE { GRAPH ?g { { SELECT ?m WHERE { ?g ex:meta ?m } } } }",
            0usize,
        ),
    ];

    for (label, body, expected_max_union) in cases {
        let q = format!("{PFX}{body}");
        let set_res = {
            let _g = DisableSetOrientedGuard::new(false);
            query(store.snapshot(), &q, &opts).unwrap()
        };
        let per_graph_res = {
            let _g = DisableSetOrientedGuard::new(true);
            query(store.snapshot(), &q, &opts).unwrap()
        };

        let set_nodes = count_plan_nodes(set_res.plan());
        let set_union = max_union_branches(set_res.plan());
        let per_graph_nodes = count_plan_nodes(per_graph_res.plan());
        let per_graph_union = max_union_branches(per_graph_res.plan());

        assert_eq!(
            solutions(&set_res),
            solutions(&per_graph_res),
            "{label}: answers must match"
        );
        assert!(
            set_nodes <= 16,
            "{label}: set-oriented plan must stay O(1) in graph count, got {set_nodes} nodes (per-graph had {per_graph_nodes})"
        );
        assert!(
            set_union <= expected_max_union,
            "{label}: expected at most {expected_max_union} union branches, got {set_union} (per-graph had {per_graph_union})"
        );
        assert!(
            per_graph_union >= 500 || per_graph_nodes >= 500,
            "{label}: baseline per-graph plan should have expanded across 520 graphs (got {per_graph_nodes} nodes, {per_graph_union} union branches)"
        );
    }
}

#[test]
fn from_named_default_graph_does_not_leak_physical_default_graph() {
    let store = build_multi_graph_store(16);
    let opts = QueryOptions {
        no_cache: true,
        ..Default::default()
    };

    for body in [
        "SELECT ?g ?s ?v FROM NAMED <urn:x-arq:DefaultGraph> FROM NAMED <http://ex.org/g0> FROM NAMED <http://ex.org/g2> FROM NAMED <http://ex.org/g4> WHERE { GRAPH ?g { { ?s ex:a ?v } UNION { ?s ex:b ?v } } }",
        "SELECT ?g ?s ?v ?u FROM NAMED <urn:x-arq:DefaultGraph> FROM NAMED <http://ex.org/g0> FROM NAMED <http://ex.org/g2> FROM NAMED <http://ex.org/g4> WHERE { GRAPH ?g { ?s ex:a ?v . OPTIONAL { ?s ex:opt ?u } } }",
    ] {
        assert_differential(&store, body, &opts);
        let q = format!("{PFX}{body}");
        let res = query(store.snapshot(), &q, &opts).unwrap();
        let rows = solutions(&res);
        assert!(!rows.is_empty());
        assert!(
            !rows.iter().any(|r| r.contains("def_s")),
            "physical default graph triple leaked into GRAPH ?g: {rows:?}"
        );
    }
}

#[test]
fn volatile_bind_in_graph_runs_per_graph() {
    let store = build_multi_graph_store(20);
    let opts = QueryOptions {
        no_cache: true,
        ..Default::default()
    };

    for expr in ["UUID()", "STRUUID()", "BNODE()", "RAND()"] {
        let q = format!(
            "{PFX}SELECT (COUNT(DISTINCT ?u) AS ?n) WHERE {{ GRAPH ?g {{ ?s ex:a ?v . {{ BIND({expr} AS ?u) }} }} }}"
        );
        let set_res = {
            let _g = DisableSetOrientedGuard::new(false);
            query(store.snapshot(), &q, &opts).unwrap()
        };
        let per_graph_res = {
            let _g = DisableSetOrientedGuard::new(true);
            query(store.snapshot(), &q, &opts).unwrap()
        };
        let set_rows = solutions(&set_res);
        let per_graph_rows = solutions(&per_graph_res);
        assert_eq!(
            set_rows, per_graph_rows,
            "volatile {expr} must evaluate per graph"
        );
        // Must have produced more than 1 distinct value (one per matching graph, not 1 globally).
        assert_ne!(
            set_rows,
            vec!["\"1\"^^<http://www.w3.org/2001/XMLSchema#integer>".to_string()],
            "volatile {expr} must not collapse to a single global value"
        );
    }
}

#[test]
fn property_path_in_complex_graph_matches_per_graph() {
    let store = build_multi_graph_store(32);
    let opts = QueryOptions {
        no_cache: true,
        ..Default::default()
    };
    let body = "SELECT ?g ?s ?v ?u WHERE { GRAPH ?g { ?s ex:a+ ?v . OPTIONAL { ?s ex:opt ?u } } }";
    assert_differential(&store, body, &opts);

    // Verify property paths inside complex GRAPH ?g conservatively fall back to per-graph
    // branches rather than set-oriented execution.
    let q = format!("{PFX}{body}");
    let res = {
        let _g = DisableSetOrientedGuard::new(false);
        query(store.snapshot(), &q, &opts).unwrap()
    };
    assert_eq!(
        max_union_branches(res.plan()),
        32,
        "expected per-graph branch fallback (32 union branches) for property path inside complex GRAPH ?g"
    );
}

fn find_cursor_plan_node<'a>(plan: &'a CursorPlan, op: &str) -> Option<&'a CursorPlan> {
    if plan.operator.operator == op {
        return Some(plan);
    }
    plan.children
        .iter()
        .find_map(|c| find_cursor_plan_node(c, op))
}

#[test]
fn scoped_minus_spilling_matches_eager_and_per_graph() {
    // Build a multi-graph store with enough `ex:excl` build rows (~16,000 rows, >384 KiB)
    // to force the scoped `Minus` cursor operator into `JoinSpill` under a 128 KiB budget.
    let store = Store::in_memory(StoreOptions::default());
    let mut nq = String::new();
    let num_graphs = 400usize;
    for g in 0..num_graphs {
        let graph = format!("<http://ex.org/g{g}>");
        let s = format!("<http://ex.org/s{}>", g % 13);
        writeln!(
            nq,
            "{s} <http://ex.org/a> \"{g}\"^^<http://www.w3.org/2001/XMLSchema#integer> {graph} ."
        )
        .unwrap();
        // Half of graphs bind `?u` via OPTIONAL; the other half leave `?u` UNDEF
        // (must NOT be cancelled by scoped MINUS even though `ex:excl` is present in the graph).
        if g % 2 == 0 {
            let u = format!("<http://ex.org/u{}>", g % 10);
            writeln!(nq, "{s} <http://ex.org/opt> {u} {graph} .").unwrap();
        }
        // Populate 40 `ex:excl` rows per graph (16,000 total build rows across 400 graphs).
        for k in 0..40 {
            let u = if k == 0 && g % 4 == 0 {
                format!("<http://ex.org/u{}>", g % 10)
            } else {
                format!("<http://ex.org/other_u_{k}>")
            };
            writeln!(
                nq,
                "<http://ex.org/blk_{g}_{k}> <http://ex.org/excl> {u} {graph} ."
            )
            .unwrap();
        }
    }
    load(&store, &nq, RdfFormat::NQuads);
    store.compact().unwrap();

    let tmp = tempfile::tempdir().unwrap();
    let spill = crate::spill::Spill::open(&crate::spill::SpillOptions {
        dir: tmp.path().to_path_buf(),
        max_bytes: 1 << 28,
        query_bytes: 1 << 28,
        min_free_bytes: 0,
        encrypted: false,
    })
    .unwrap();

    let q = format!(
        "{PFX}SELECT ?g ?s ?v ?u WHERE {{ GRAPH ?g {{ ?s ex:a ?v . OPTIONAL {{ ?s ex:opt ?u }} MINUS {{ ?blk ex:excl ?u }} }} }}"
    );
    let eager_expected = {
        let _g = DisableSetOrientedGuard::new(true);
        solutions(
            &query(
                store.snapshot(),
                &q,
                &QueryOptions {
                    no_cache: true,
                    ..Default::default()
                },
            )
            .unwrap(),
        )
    };

    // Tight memory limit + spill forces `Binary` -> `JoinSpill` specifically on `Minus`.
    let spill_opts = QueryOptions {
        no_cache: true,
        max_memory_bytes: Some(128 << 10),
        spill: Some(spill.clone()),
        ..Default::default()
    };
    let copts = CursorOptions {
        batch_rows: 16,
        fallback: FallbackPolicy::RejectMaterialization,
        ..Default::default()
    };
    let (streamed, minus_spilled_bytes) = {
        let _g = DisableSetOrientedGuard::new(false);
        let mut cursor = select_cursor(store.snapshot(), &q, &spill_opts, &copts).unwrap();
        let mut rows = Vec::new();
        while let Some(batch) = cursor.next_batch().unwrap() {
            for r in 0..batch.len() {
                let row = batch.row(r).unwrap();
                let s: Vec<String> = row
                    .values()
                    .iter()
                    .map(|t| t.as_ref().map_or("UNDEF".to_string(), |t| t.to_string()))
                    .collect();
                rows.push(s.join(" "));
            }
        }
        rows.sort();
        let minus_node = find_cursor_plan_node(cursor.plan(), "Minus")
            .expect("set-oriented cursor plan must contain a Minus operator");
        let spilled = minus_node
            .operator
            .counters
            .as_ref()
            .and_then(|c| c.get("spilledBytes"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        (rows, spilled)
    };
    assert_eq!(streamed, eager_expected);
    assert!(
        minus_spilled_bytes > 0,
        "expected scoped Minus operator to spill into JoinSpill, got spilledBytes={minus_spilled_bytes}"
    );
    assert_eq!(spill.reserved_bytes(), 0);
}

#[test]
fn scoped_minus_composite_key_handles_large_single_graph_and_spills() {
    // One large graph with 3,000 probe subjects and 3,500 build subjects (3,000 disjoint
    // + 500 overlapping), plus a second graph sharing the overlapping subjects without
    // drops: composite `(ag, ?s)` hashing avoids quadratic same-graph bucket scans while
    // keeping disjoint graphs isolated, both in-memory and under `JoinSpill`.
    let store = Store::in_memory(StoreOptions::default());
    let mut nq = String::new();
    for i in 0..3000 {
        writeln!(
            nq,
            "<http://ex.org/s{i}> <http://ex.org/a> \"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer> <http://ex.org/g0> ."
        )
        .unwrap();
        writeln!(
            nq,
            "<http://ex.org/d{i}> <http://ex.org/drop> <http://ex.org/y> <http://ex.org/g0> ."
        )
        .unwrap();
    }
    for i in 0..500 {
        writeln!(
            nq,
            "<http://ex.org/s{i}> <http://ex.org/drop> <http://ex.org/y> <http://ex.org/g0> ."
        )
        .unwrap();
        writeln!(
            nq,
            "<http://ex.org/s{i}> <http://ex.org/a> \"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer> <http://ex.org/g1> ."
        )
        .unwrap();
        writeln!(
            nq,
            "<http://ex.org/d{i}> <http://ex.org/drop> <http://ex.org/y> <http://ex.org/g1> ."
        )
        .unwrap();
    }
    load(&store, &nq, RdfFormat::NQuads);
    store.compact().unwrap();

    let body = "SELECT ?g ?s ?v WHERE { GRAPH ?g { ?s ex:a ?v MINUS { ?s ex:drop ?d } } }";
    let base_opts = QueryOptions {
        no_cache: true,
        ..Default::default()
    };
    assert_differential(&store, body, &base_opts);

    // Verify in-memory streaming cursor (`RejectMaterialization`) and spilled cursor
    // (`JoinSpill` on composite `(ag, ?s)`).
    let q = format!("{PFX}{body}");
    let expected = {
        let _g = DisableSetOrientedGuard::new(true);
        solutions(&query(store.snapshot(), &q, &base_opts).unwrap())
    };
    assert_eq!(expected.len(), 2500 + 500);

    let copts = CursorOptions {
        batch_rows: 32,
        fallback: FallbackPolicy::RejectMaterialization,
        ..Default::default()
    };
    let in_mem = {
        let _g = DisableSetOrientedGuard::new(false);
        cursor_solutions(&store, &q, &base_opts, &copts)
    };
    assert_eq!(in_mem, expected);

    let tmp = tempfile::tempdir().unwrap();
    let spill = crate::spill::Spill::open(&crate::spill::SpillOptions {
        dir: tmp.path().to_path_buf(),
        max_bytes: 1 << 28,
        query_bytes: 1 << 28,
        min_free_bytes: 0,
        encrypted: false,
    })
    .unwrap();
    let spill_opts = QueryOptions {
        no_cache: true,
        max_memory_bytes: Some(96 << 10),
        spill: Some(spill.clone()),
        ..Default::default()
    };
    let (spilled_rows, minus_spilled_bytes) = {
        let _g = DisableSetOrientedGuard::new(false);
        let mut cursor = select_cursor(store.snapshot(), &q, &spill_opts, &copts).unwrap();
        let mut rows = Vec::new();
        while let Some(batch) = cursor.next_batch().unwrap() {
            for r in 0..batch.len() {
                let row = batch.row(r).unwrap();
                let s: Vec<String> = row
                    .values()
                    .iter()
                    .map(|t| t.as_ref().map_or("UNDEF".to_string(), |t| t.to_string()))
                    .collect();
                rows.push(s.join(" "));
            }
        }
        rows.sort();
        let minus_node = find_cursor_plan_node(cursor.plan(), "Minus")
            .expect("set-oriented cursor plan must contain a Minus operator");
        let spilled = minus_node
            .operator
            .counters
            .as_ref()
            .and_then(|c| c.get("spilledBytes"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        (rows, spilled)
    };
    assert_eq!(spilled_rows, expected);
    assert!(
        minus_spilled_bytes > 0,
        "expected composite-key scoped Minus to spill into JoinSpill, got spilledBytes={minus_spilled_bytes}"
    );
    assert_eq!(spill.reserved_bytes(), 0);

    // Directly verify that Binary::select_build_key and Binary::select_spill_key choose
    // `JoinKey::Composite` (width >= 2: active graph + bound user var) for this plan,
    // while falling back to `JoinKey::Single` on the active graph when the user var may
    // be unbound (OPTIONAL).
    fn find_plan_minus(node: &plan::Node) -> Option<&plan::Node> {
        if matches!(node.kind, plan::Kind::Minus { scope: Some(_) }) {
            return Some(node);
        }
        node.children.iter().find_map(find_plan_minus)
    }

    let ctx = Ctx::new(store.snapshot());
    let Query::Select { pattern, .. } = parse_query(&q, None, &[]).unwrap() else {
        unreachable!()
    };
    let root = {
        let _g = DisableSetOrientedGuard::new(false);
        plan::Planner::new(&ctx)
            .plan(&pattern, &plan::ActiveGraph::Default, Vec::new())
            .unwrap()
    };
    let minus_plan = find_plan_minus(&root).expect("scoped Minus plan node");
    let binary = cursor::binary::Binary::new(&ctx, minus_plan, false).unwrap();
    let mut build_tbl = table::Table::new(minus_plan.children[1].vars.clone());
    build_tbl.push_row(&vec![Id::from_i64(1).unwrap(); build_tbl.width()]);
    let build_key = binary.select_build_key(&ctx, &build_tbl).unwrap();
    let spill_key = binary.select_spill_key(&ctx, &build_tbl, None).unwrap();
    assert!(
        matches!(
            &build_key,
            Some(cursor::binary::JoinKey::Composite { probe_cols, build_cols })
                if probe_cols.len() == 2 && build_cols.len() == 2
        ),
        "expected composite build key of width 2, got {build_key:?}"
    );
    assert!(
        matches!(
            &spill_key,
            Some(cursor::binary::JoinKey::Composite { probe_cols, build_cols })
                if probe_cols.len() == 2 && build_cols.len() == 2
        ),
        "expected composite spill key of width 2, got {spill_key:?}"
    );

    // When the only user shared var comes from OPTIONAL (not certain on probe), both
    // build and spill keys must fall back to `JoinKey::Single` on the active-graph column.
    let opt_q = format!(
        "{PFX}SELECT ?g ?s ?v ?u WHERE {{ GRAPH ?g {{ ?s ex:a ?v . OPTIONAL {{ ?s ex:opt ?u }} MINUS {{ ?blk ex:drop ?u }} }} }}"
    );
    let Query::Select {
        pattern: opt_pat, ..
    } = parse_query(&opt_q, None, &[]).unwrap()
    else {
        unreachable!()
    };
    let opt_root = {
        let _g = DisableSetOrientedGuard::new(false);
        plan::Planner::new(&ctx)
            .plan(&opt_pat, &plan::ActiveGraph::Default, Vec::new())
            .unwrap()
    };
    let opt_minus = find_plan_minus(&opt_root).expect("scoped optional Minus plan node");
    let opt_bin = cursor::binary::Binary::new(&ctx, opt_minus, false).unwrap();
    let mut opt_build = table::Table::new(opt_minus.children[1].vars.clone());
    opt_build.push_row(&vec![Id::from_i64(1).unwrap(); opt_build.width()]);
    assert!(
        matches!(
            opt_bin.select_build_key(&ctx, &opt_build).unwrap(),
            Some(cursor::binary::JoinKey::Single(..))
        ),
        "optional shared user var must fall back to single active-graph build key"
    );
    assert!(
        matches!(
            opt_bin.select_spill_key(&ctx, &opt_build, None).unwrap(),
            Some(cursor::binary::JoinKey::Single(..))
        ),
        "optional shared user var must fall back to single active-graph spill key"
    );
}

const GRAPH_SIZES: &str = "SELECT ?g (COUNT(*) AS ?quads) WHERE { GRAPH ?g { ?s ?p ?o } }
    GROUP BY ?g ORDER BY DESC(?quads) ASC(?g)";

#[test]
fn graph_directory_counts_follow_the_pinned_snapshot() {
    use super::opt_tests::{has_op, update};
    let store = Store::in_memory(StoreOptions::default());
    load(
        &store,
        "@prefix ex: <http://ex.org/> .
        ex:s ex:p 99 .
        ex:z { ex:s ex:p 1, 2, 3, 4 . }
        ex:b { ex:s ex:p 1, 2 . }
        ex:c { ex:s ex:p 1 . }",
        RdfFormat::TriG,
    );
    store.compact().unwrap();
    let old = store.snapshot();
    update(
        &store,
        "DELETE DATA { GRAPH ex:z { ex:s ex:p 4 } GRAPH ex:c { ex:s ex:p 1 } };
        INSERT DATA { GRAPH ex:a { ex:s ex:p 1, 2 } GRAPH ex:b { ex:s ex:p 3 } }",
    );
    let live = store.snapshot();
    update(
        &store,
        "DROP GRAPH ex:b; INSERT DATA { GRAPH ex:b { ex:s ex:p 1 } }",
    );
    let opts = QueryOptions {
        no_cache: true,
        max_rows: Some(3),
        ..Default::default()
    };
    for snap in [old, live, store.snapshot()] {
        let result = query(snap.clone(), GRAPH_SIZES, &opts).unwrap();
        assert!(
            has_op(result.plan(), "GraphSizesFromMetadata"),
            "{:#?}",
            result.plan()
        );
        let mut off = opts.clone();
        off.optimizations = Some(Optimizations {
            metadata_counts: false,
            ..Optimizations::ALL
        });
        assert!(matches!(query(snap.clone(), GRAPH_SIZES, &off),
            Err(crate::Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Rows));
        off.max_rows = None;
        let expected = query(snap.clone(), GRAPH_SIZES, &off)
            .unwrap()
            .test_application_rows();
        assert_eq!(result.test_application_rows(), expected);
        for row in &expected {
            let graph = snap.lookup_term(row[0].as_ref().unwrap()).unwrap();
            let n = snap.count(crate::index::Perm::Gspo, &[graph.0]).unwrap();
            assert_eq!(row[1], Some(oxrdf::Term::Literal(oxrdf::Literal::from(n))));
        }
        let mut cursor = select_cursor(
            snap,
            GRAPH_SIZES,
            &opts,
            &CursorOptions {
                batch_rows: 1,
                ..Default::default()
            },
        )
        .unwrap();
        let mut rows = Vec::new();
        while let Some(batch) = cursor.next_batch().unwrap() {
            for i in 0..batch.len() {
                rows.push(batch.row(i).unwrap().values().to_vec());
            }
        }
        assert_eq!(rows, expected);
    }
    let mut small = opts.clone();
    small.max_rows = Some(2);
    assert!(matches!(query(store.snapshot(), GRAPH_SIZES, &small),
        Err(crate::Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Rows));
    let restricted = GRAPH_SIZES.replace(
        "WHERE",
        "FROM NAMED <http://ex.org/b> FROM NAMED <http://ex.org/b> FROM NAMED <urn:absent> WHERE",
    );
    let r = query(store.snapshot(), &restricted, &opts).unwrap();
    assert_eq!(r.test_application_rows().len(), 1);
    assert!(has_op(r.plan(), "GraphSizesFromMetadata"));
    for other in [
        "?s <urn:p> ?o",
        "?s ?p ?s",
        "?g ?p ?o",
        "?s ?p ?o FILTER(bound(?s))",
    ] {
        let text = GRAPH_SIZES.replace("?s ?p ?o", other);
        let r = query(store.snapshot(), &text, &QueryOptions::default()).unwrap();
        assert!(!has_op(r.plan(), "GraphSizesFromMetadata"));
    }
}
