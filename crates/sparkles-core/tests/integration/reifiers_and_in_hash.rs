//! Differential integration tests for:
//! - EXT-05: Selective `reifiers.bin` / `Delta::reifiers_ins` pushdown (`Kind::ReifierScan`).
//! - EXT-10: Hash-indexed all-IRI constant `IN` / `NOT IN` evaluation (`IriInSet`).

use oxrdf::Term;
use sparkles_core::access::triples::{Caller, Limits, Protection, Rule, TripleRules};
use sparkles_core::access::{GraphAccess, Graphs};
use sparkles_core::reifiers::RDF_REIFIES;
use sparkles_core::sparql::update::update;
use sparkles_core::sparql::{QueryOptions, query};
use sparkles_core::store::{Snapshot, Store, StoreOptions};
use std::sync::Arc;

fn sorted_rows(snap: Arc<Snapshot>, sparql: &str, opts: &QueryOptions) -> (Vec<String>, String) {
    let mut run_opts = opts.clone();
    run_opts.no_cache = true;
    let res =
        query(snap, sparql, &run_opts).unwrap_or_else(|e| panic!("query failed: {e}\n{sparql}"));
    let plan = format!("{:?}", res.plan());
    let mut rows: Vec<String> = res
        .rows()
        .unwrap()
        .into_iter()
        .map(|row| {
            row.values()
                .iter()
                .map(|cell| {
                    cell.as_ref()
                        .map_or_else(|| "UNDEF".to_string(), ToString::to_string)
                })
                .collect::<Vec<_>>()
                .join(" | ")
        })
        .collect();
    rows.sort();
    (rows, plan)
}

fn plan_uses_reifier_scan(plan: &str) -> bool {
    plan.contains("\"ReifierScan\"") || plan.contains("operator: \"ReifierScan\"")
}

// ---------------------------------------------------------------------------
// EXT-05: Selective reifiers.bin + Delta::reifiers_ins pushdown
// ---------------------------------------------------------------------------

#[test]
fn ext05_selective_reifiers_pushdown_base_delta_positions_and_repeated_vars() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), StoreOptions::default()).unwrap();

    // Seed 200 background reified triples in <urn:g1> plus selective target claims,
    // another graph <urn:g2>, default-graph reifiers, non-reifies predicates,
    // multiple reifiers per proposition (including a blank-node reifier), repeated-var
    // patterns, nested triple terms, and an IRI that only exists inside a triple term.
    let mut ins = String::from("INSERT DATA {\n");
    ins.push_str("  GRAPH <urn:g1> {\n");
    for i in 0..200 {
        ins.push_str(&format!(
            "    <urn:noise_{i}> <{RDF_REIFIES}> <<( <urn:bg_s_{i}> <urn:bg_p> <urn:bg_o_{i}> )>> .\n"
        ));
    }
    // Subject-only, object-only, and self-loop occurrences of <urn:rare>.
    ins.push_str(&format!(
        "    <urn:c_sub_1> <{RDF_REIFIES}> <<( <urn:rare> <urn:p1> <urn:o1> )>> .\n\
             <urn:c_sub_2> <{RDF_REIFIES}> <<( <urn:rare> <urn:p1> <urn:o1> )>> .\n\
             _:b_reifier <{RDF_REIFIES}> <<( <urn:rare> <urn:p1> <urn:o1> )>> .\n\
             <urn:c_obj_only> <{RDF_REIFIES}> <<( <urn:other_s> <urn:p2> <urn:rare> )>> .\n\
             <urn:c_both> <{RDF_REIFIES}> <<( <urn:rare> <urn:self> <urn:rare> )>> .\n\
             <urn:c_reifier_eq_s> <{RDF_REIFIES}> <<( <urn:c_reifier_eq_s> <urn:p3> <urn:rare> )>> .\n\
             <urn:c_pred_eq_obj> <{RDF_REIFIES}> <<( <urn:rare> <urn:same_po> <urn:same_po> )>> .\n\
             <urn:c_non_reifies> <urn:mentions> <<( <urn:rare> <urn:p1> <urn:o1> )>> .\n\
             <urn:c_nested_outer> <{RDF_REIFIES}> <<( <urn:rare> <urn:nest> <<( <urn:ns> <urn:np> <urn:no> )>> )>> .\n\
             <urn:c_nested_only> <{RDF_REIFIES}> <<( <urn:wrap_s> <urn:wrap_p> <<( <urn:rare> <urn:np> <urn:no> )>> )>> .\n\
             <urn:c_inner_only> <{RDF_REIFIES}> <<( <urn:only_inside_tt> <urn:p_inner> \"42\"^^<http://www.w3.org/2001/XMLSchema#integer> )>> .\n\
             <urn:c_del_base> <{RDF_REIFIES}> <<( <urn:rare> <urn:p_del> <urn:o_del> )>> .\n"
    ));
    ins.push_str("  }\n");
    ins.push_str(&format!(
        "  GRAPH <urn:g2> {{\n\
             <urn:c_g2> <{RDF_REIFIES}> <<( <urn:rare> <urn:p_g2> <urn:o_g2> )>> .\n\
           }}\n\
           <urn:c_default> <{RDF_REIFIES}> <<( <urn:rare> <urn:p_def> <urn:o_def> )>> .\n\
         }}"
    ));
    update(&store, &ins, &QueryOptions::default()).unwrap();

    // Compact to materialize `reifiers.bin` on disk.
    store.compact().unwrap();
    assert!(
        store.snapshot().generation.reifiers.file.is_some(),
        "compaction must write reifiers.bin"
    );

    // Apply live delta mutations: delete a base reifier, insert a delta reifier,
    // and insert+re-insert a base reifier to test base/delta reconciliation.
    update(
        &store,
        &format!(
            "DELETE DATA {{ GRAPH <urn:g1> {{ <urn:c_del_base> <{RDF_REIFIES}> <<( <urn:rare> <urn:p_del> <urn:o_del> )>> }} }};\n\
             INSERT DATA {{ GRAPH <urn:g1> {{ <urn:c_delta> <{RDF_REIFIES}> <<( <urn:rare> <urn:p_delta> <urn:o_delta> )>> }} }}"
        ),
        &QueryOptions::default(),
    )
    .unwrap();

    let snap = store.snapshot();
    let opts = QueryOptions::default();

    // Helper comparing a ReifierScan query against an identical-semantics baseline query
    // that binds predicate via variable + FILTER (forcing ordinary Scan + TripleTerm Unpack).
    let assert_diff = |fast_q: &str, oracle_q: &str, expect_reifier_scan: bool| {
        let (fast_rows, fast_plan) = sorted_rows(snap.clone(), fast_q, &opts);
        let (oracle_rows, oracle_plan) = sorted_rows(snap.clone(), oracle_q, &opts);
        assert_eq!(
            fast_rows, oracle_rows,
            "mismatch between ReifierScan and oracle:\nfast_q: {fast_q}\noracle_q: {oracle_q}"
        );
        assert_eq!(
            plan_uses_reifier_scan(&fast_plan),
            expect_reifier_scan,
            "unexpected ReifierScan choice for {fast_q}\nplan: {fast_plan}"
        );
        assert!(
            !plan_uses_reifier_scan(&oracle_plan),
            "oracle should not use ReifierScan: {oracle_plan}"
        );
        (fast_rows, fast_plan)
    };

    // 1. Selective subject endpoint in <urn:g1>: excludes object-only, deleted base, other
    //    graphs, and non-reifies predicates; includes all 3 reifiers (including bnode) + delta.
    let (sub_rows, sub_plan) = assert_diff(
        &format!(
            "SELECT ?c ?p ?o WHERE {{ GRAPH <urn:g1> {{ ?c <{RDF_REIFIES}> <<( <urn:rare> ?p ?o )>> }} }}"
        ),
        &format!(
            "SELECT ?c ?p ?o WHERE {{ GRAPH <urn:g1> {{ ?c ?rp <<( <urn:rare> ?p ?o )>> FILTER(STR(?rp) = \"{RDF_REIFIES}\") }} }}"
        ),
        true,
    );
    assert!(sub_rows.iter().any(|r| r.contains("urn:c_sub_1")));
    assert!(sub_rows.iter().any(|r| r.contains("urn:c_sub_2")));
    assert!(sub_rows.iter().any(|r| r.starts_with("_:")));
    assert!(sub_rows.iter().any(|r| r.contains("urn:c_both")));
    assert!(sub_rows.iter().any(|r| r.contains("urn:c_delta")));
    assert!(
        !sub_rows.iter().any(|r| r.contains("urn:c_obj_only")),
        "subject query must reject object-only match: {sub_rows:?}"
    );
    assert!(
        !sub_rows.iter().any(|r| r.contains("urn:c_del_base")),
        "deleted base quad must not be returned: {sub_rows:?}"
    );
    assert!(
        !sub_rows.iter().any(|r| r.contains("urn:c_non_reifies")),
        "non-reifies predicate must not match rdf:reifies: {sub_rows:?}"
    );
    assert!(
        !sub_rows
            .iter()
            .any(|r| r.contains("urn:c_g2") || r.contains("urn:c_default")),
        "graph restriction must isolate <urn:g1>: {sub_rows:?}"
    );
    // Verify probe count stayed tiny (not scanning the 200 noise triples).
    assert!(
        !sub_plan.contains("probed 200"),
        "expected selective candidate probe, plan: {sub_plan}"
    );

    // 2. Selective object endpoint in <urn:g1>: rejects subject-only matches.
    let (obj_rows, _) = assert_diff(
        &format!(
            "SELECT ?c ?s ?p WHERE {{ GRAPH <urn:g1> {{ ?c <{RDF_REIFIES}> <<( ?s ?p <urn:rare> )>> }} }}"
        ),
        &format!(
            "SELECT ?c ?s ?p WHERE {{ GRAPH <urn:g1> {{ ?c ?rp <<( ?s ?p <urn:rare> )>> FILTER(STR(?rp) = \"{RDF_REIFIES}\") }} }}"
        ),
        true,
    );
    assert!(obj_rows.iter().any(|r| r.contains("urn:c_obj_only")));
    assert!(obj_rows.iter().any(|r| r.contains("urn:c_both")));
    assert!(obj_rows.iter().any(|r| r.contains("urn:c_reifier_eq_s")));
    assert!(!obj_rows.iter().any(|r| r.contains("urn:c_sub_1")));

    // 3. Both subject and object constant (<urn:rare> ?p <urn:rare>): emitted once.
    let (both_rows, _) = assert_diff(
        &format!(
            "SELECT ?c ?p WHERE {{ GRAPH <urn:g1> {{ ?c <{RDF_REIFIES}> <<( <urn:rare> ?p <urn:rare> )>> }} }}"
        ),
        &format!(
            "SELECT ?c ?p WHERE {{ GRAPH <urn:g1> {{ ?c ?rp <<( <urn:rare> ?p <urn:rare> )>> FILTER(STR(?rp) = \"{RDF_REIFIES}\") }} }}"
        ),
        true,
    );
    assert_eq!(both_rows.len(), 1);
    assert!(both_rows[0].contains("urn:c_both"));

    // 4. Repeated variables: reifier == subject, and predicate == object.
    let (rep1, _) = assert_diff(
        &format!(
            "SELECT ?x ?p WHERE {{ GRAPH <urn:g1> {{ ?x <{RDF_REIFIES}> <<( ?x ?p <urn:rare> )>> }} }}"
        ),
        &format!(
            "SELECT ?x ?p WHERE {{ GRAPH <urn:g1> {{ ?x ?rp <<( ?x ?p <urn:rare> )>> FILTER(STR(?rp) = \"{RDF_REIFIES}\") }} }}"
        ),
        true,
    );
    assert_eq!(rep1.len(), 1);
    assert!(rep1[0].contains("urn:c_reifier_eq_s"));

    let (rep2, _) = assert_diff(
        &format!(
            "SELECT ?c ?x WHERE {{ GRAPH <urn:g1> {{ ?c <{RDF_REIFIES}> <<( <urn:rare> ?x ?x )>> }} }}"
        ),
        &format!(
            "SELECT ?c ?x WHERE {{ GRAPH <urn:g1> {{ ?c ?rp <<( <urn:rare> ?x ?x )>> FILTER(STR(?rp) = \"{RDF_REIFIES}\") }} }}"
        ),
        true,
    );
    assert_eq!(rep2.len(), 1);
    assert!(rep2[0].contains("urn:c_pred_eq_obj"));

    // 5. Outer constant IRI + nested triple term: outer uses ReifierScan, inner uses TripleTerm.
    let (nest_outer, _) = assert_diff(
        &format!(
            "SELECT ?c ?a ?b ?d WHERE {{ GRAPH <urn:g1> {{ ?c <{RDF_REIFIES}> <<( <urn:rare> <urn:nest> <<( ?a ?b ?d )>> )>> }} }}"
        ),
        &format!(
            "SELECT ?c ?a ?b ?d WHERE {{ GRAPH <urn:g1> {{ ?c ?rp <<( <urn:rare> <urn:nest> <<( ?a ?b ?d )>> )>> FILTER(STR(?rp) = \"{RDF_REIFIES}\") }} }}"
        ),
        true,
    );
    assert_eq!(nest_outer.len(), 1);
    assert!(nest_outer[0].contains("urn:c_nested_outer"));

    // 6. Nested-only constant IRI: MUST retain ordinary Unpack (not ReifierScan).
    let (nest_only, _) = assert_diff(
        &format!(
            "SELECT ?c ?s ?p ?q ?r WHERE {{ GRAPH <urn:g1> {{ ?c <{RDF_REIFIES}> <<( ?s ?p <<( <urn:rare> ?q ?r )>> )>> }} }}"
        ),
        &format!(
            "SELECT ?c ?s ?p ?q ?r WHERE {{ GRAPH <urn:g1> {{ ?c ?rp <<( ?s ?p <<( <urn:rare> ?q ?r )>> )>> FILTER(STR(?rp) = \"{RDF_REIFIES}\") }} }}"
        ),
        false,
    );
    assert_eq!(nest_only.len(), 1);
    assert!(nest_only[0].contains("urn:c_nested_only"));

    // 7. Other predicate (<urn:mentions>): MUST retain ordinary Unpack and find the triple term.
    let (other_pred, other_plan) = sorted_rows(
        snap.clone(),
        "SELECT ?c ?p ?o WHERE { GRAPH <urn:g1> { ?c <urn:mentions> <<( <urn:rare> ?p ?o )>> } }",
        &opts,
    );
    assert!(!plan_uses_reifier_scan(&other_plan));
    assert_eq!(other_pred.len(), 1);
    assert!(other_pred[0].contains("urn:c_non_reifies"));

    // 8. Default graph isolation: uses ReifierScan on DEFAULT_GRAPH and finds only <urn:c_default>.
    let (def_rows, _) = assert_diff(
        &format!("SELECT ?c ?p ?o WHERE {{ ?c <{RDF_REIFIES}> <<( <urn:rare> ?p ?o )>> }}"),
        &format!(
            "SELECT ?c ?p ?o WHERE {{ ?c ?rp <<( <urn:rare> ?p ?o )>> FILTER(STR(?rp) = \"{RDF_REIFIES}\") }}"
        ),
        true,
    );
    assert_eq!(def_rows.len(), 1);
    assert!(def_rows[0].contains("urn:c_default"));

    // 9. Dataset restriction (FROM NAMED <urn:g2> excludes GRAPH <urn:g1>).
    let (restricted, _) = sorted_rows(
        snap.clone(),
        &format!(
            "SELECT ?c ?p ?o FROM NAMED <urn:g2> WHERE {{ GRAPH <urn:g1> {{ ?c <{RDF_REIFIES}> <<( <urn:rare> ?p ?o )>> }} }}"
        ),
        &opts,
    );
    assert!(restricted.is_empty());

    // 10. IRI appearing ONLY inside a triple term (not in top-level store vocabulary).
    let (inner_only, _) = assert_diff(
        &format!(
            "SELECT ?c ?p ?o WHERE {{ GRAPH <urn:g1> {{ ?c <{RDF_REIFIES}> <<( <urn:only_inside_tt> ?p ?o )>> }} }}"
        ),
        &format!(
            "SELECT ?c ?p ?o WHERE {{ GRAPH <urn:g1> {{ ?c ?rp <<( <urn:only_inside_tt> ?p ?o )>> FILTER(STR(?rp) = \"{RDF_REIFIES}\") }} }}"
        ),
        true,
    );
    assert_eq!(inner_only.len(), 1);
    assert!(inner_only[0].contains("urn:c_inner_only"));

    // 11. LIMIT early stop on ReifierScan.
    let (lim_rows, _) = sorted_rows(
        snap.clone(),
        &format!(
            "SELECT ?c ?p ?o WHERE {{ GRAPH <urn:g1> {{ ?c <{RDF_REIFIES}> <<( <urn:rare> ?p ?o )>> }} }} LIMIT 2"
        ),
        &opts,
    );
    assert_eq!(lim_rows.len(), 2);

    // 12. Re-inserting previously deleted base reifier yields it once (no duplicate).
    update(
        &store,
        &format!(
            "INSERT DATA {{ GRAPH <urn:g1> {{ <urn:c_del_base> <{RDF_REIFIES}> <<( <urn:rare> <urn:p_del> <urn:o_del> )>> }} }}"
        ),
        &QueryOptions::default(),
    )
    .unwrap();
    let (reinserted, _) = sorted_rows(
        store.snapshot(),
        &format!(
            "SELECT ?c WHERE {{ GRAPH <urn:g1> {{ ?c <{RDF_REIFIES}> <<( <urn:rare> <urn:p_del> <urn:o_del> )>> }} }}"
        ),
        &opts,
    );
    assert_eq!(reinserted, vec!["<urn:c_del_base>"]);

    // 13. Triple-level access mask hides both base and delta reifiers.
    let access = GraphAccess::with_triples(
        Graphs::All,
        Graphs::none(),
        TripleRules {
            rules: vec![Rule {
                protection: Arc::new(Protection {
                    name: "hide-reifies".into(),
                    predicates: Some(vec![RDF_REIFIES.into()]),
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
        },
    );
    let masked_opts = QueryOptions {
        graphs: Some(Arc::new(access)),
        ..Default::default()
    };
    let (masked_rows, _) = sorted_rows(
        store.snapshot(),
        &format!(
            "SELECT ?c ?p ?o WHERE {{ GRAPH <urn:g1> {{ ?c <{RDF_REIFIES}> <<( <urn:rare> ?p ?o )>> }} }}"
        ),
        &masked_opts,
    );
    assert!(
        masked_rows.is_empty(),
        "triple mask must hide reifiers from ReifierScan: {masked_rows:?}"
    );

    // 14. Missing reifiers.bin falls back cleanly to ordinary Scan + TripleTerm Unpack
    //     and produces identical rows.
    let (before_missing, _) = sorted_rows(
        store.snapshot(),
        &format!(
            "SELECT ?c ?p ?o WHERE {{ GRAPH <urn:g1> {{ ?c <{RDF_REIFIES}> <<( <urn:rare> ?p ?o )>> }} }}"
        ),
        &opts,
    );
    drop(snap);
    drop(store);
    let mut removed = false;
    for entry in std::fs::read_dir(dir.path()).unwrap() {
        let p = entry.unwrap().path().join(sparkles_core::reifiers::FILE);
        if p.exists() {
            std::fs::remove_file(&p).unwrap();
            removed = true;
        }
    }
    assert!(removed, "expected reifiers.bin in generation directory");
    let reopened = Store::open(dir.path(), StoreOptions::default()).unwrap();
    assert!(!reopened.snapshot().generation.reifiers.is_indexed());
    let (after_missing, missing_plan) = sorted_rows(
        reopened.snapshot(),
        &format!(
            "SELECT ?c ?p ?o WHERE {{ GRAPH <urn:g1> {{ ?c <{RDF_REIFIES}> <<( <urn:rare> ?p ?o )>> }} }}"
        ),
        &opts,
    );
    assert!(
        !plan_uses_reifier_scan(&missing_plan),
        "missing reifiers.bin must fall back to ordinary Unpack: {missing_plan}"
    );
    assert_eq!(after_missing, before_missing);
}

// ---------------------------------------------------------------------------
// EXT-10: Hash-indexed constant all-IRI IN / NOT IN evaluation
// ---------------------------------------------------------------------------

#[test]
fn ext10_500_iri_in_and_not_in_filter_bind_three_valued_and_fallbacks() {
    let store = Store::in_memory(StoreOptions::default());
    let mut ins = String::from("INSERT DATA {\n");
    ins.push_str(
        "  <urn:row_hit_first>  <urn:v> <urn:iri_0> .\n\
         <urn:row_hit_mid>    <urn:v> <urn:iri_250> .\n\
         <urn:row_hit_last>   <urn:v> <urn:iri_499> .\n\
         <urn:row_miss_iri>   <urn:v> <urn:iri_999> .\n\
         <urn:row_bnode>      <urn:v> _:b1 .\n\
         <urn:row_int>        <urn:v> 42 .\n\
         <urn:row_str>        <urn:v> \"urn:iri_0\" .\n\
         <urn:row_nan>        <urn:v> \"NaN\"^^<http://www.w3.org/2001/XMLSchema#double> .\n\
         <urn:row_custom>     <urn:v> \"abc\"^^<urn:custom> .\n\
         <urn:row_invalid>    <urn:v> \"bad\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n\
         <urn:row_dt_notz>    <urn:v> \"2024-01-01T00:00:00\"^^<http://www.w3.org/2001/XMLSchema#dateTime> .\n\
         <urn:row_tt>         <urn:v> <<( <urn:iri_0> <urn:p> <urn:o> )>> .\n\
         <urn:row_unbound>    <urn:marker> 1 .\n",
    );
    for id in [
        "row_hit_first",
        "row_hit_mid",
        "row_hit_last",
        "row_miss_iri",
        "row_bnode",
        "row_int",
        "row_str",
        "row_nan",
        "row_custom",
        "row_invalid",
        "row_dt_notz",
        "row_tt",
    ] {
        ins.push_str(&format!("  <urn:{id}> <urn:marker> 1 .\n"));
    }
    ins.push('}');
    update(&store, &ins, &QueryOptions::default()).unwrap();

    let list_500 = (0..500)
        .map(|i| format!("<urn:iri_{i}>"))
        .collect::<Vec<_>>()
        .join(", ");
    let snap = store.snapshot();
    let opts = QueryOptions {
        no_cache: true,
        ..Default::default()
    };

    // 1. BIND exposes exact three-valued results (true / false / UNBOUND on error/unbound).
    let bind_q = format!(
        "SELECT ?r ?in_res ?not_in_res WHERE {{\n\
           ?r <urn:marker> 1 .\n\
           OPTIONAL {{ ?r <urn:v> ?v }}\n\
           BIND(?v IN ({list_500}) AS ?in_res)\n\
           BIND(?v NOT IN ({list_500}) AS ?not_in_res)\n\
         }}"
    );
    let res = query(snap.clone(), &bind_q, &opts).unwrap();
    let rows: Vec<Vec<Option<Term>>> = res
        .rows()
        .unwrap()
        .into_iter()
        .map(|r| r.values().to_vec())
        .collect();
    assert_eq!(rows.len(), 13);
    for row in rows {
        let r_name = match row[0].as_ref().unwrap() {
            Term::NamedNode(n) => n.as_str(),
            other => panic!("unexpected subject {other}"),
        };
        let in_b = row[1].as_ref().map(ToString::to_string);
        let not_in_b = row[2].as_ref().map(ToString::to_string);
        match r_name {
            "urn:row_hit_first" | "urn:row_hit_mid" | "urn:row_hit_last" => {
                assert_eq!(
                    in_b.as_deref(),
                    Some("\"true\"^^<http://www.w3.org/2001/XMLSchema#boolean>"),
                    "{r_name}"
                );
                assert_eq!(
                    not_in_b.as_deref(),
                    Some("\"false\"^^<http://www.w3.org/2001/XMLSchema#boolean>"),
                    "{r_name}"
                );
            }
            "urn:row_unbound" => {
                // Crucial W3C SPARQL 1.1 check: BIND exposes error as UNBOUND for BOTH IN and NOT IN!
                assert_eq!(in_b, None, "unbound IN must be UNBOUND in BIND");
                assert_eq!(not_in_b, None, "unbound NOT IN must be UNBOUND in BIND");
            }
            _ => {
                assert_eq!(
                    in_b.as_deref(),
                    Some("\"false\"^^<http://www.w3.org/2001/XMLSchema#boolean>"),
                    "{r_name}"
                );
                assert_eq!(
                    not_in_b.as_deref(),
                    Some("\"true\"^^<http://www.w3.org/2001/XMLSchema#boolean>"),
                    "{r_name}"
                );
            }
        }
    }

    // 2. FILTER drops unbound rows for BOTH IN and NOT IN.
    let filter_in_q = format!(
        "SELECT ?r WHERE {{ ?r <urn:marker> 1 . OPTIONAL {{ ?r <urn:v> ?v }} FILTER(?v IN ({list_500})) }}"
    );
    let (filter_in_rows, _) = sorted_rows(snap.clone(), &filter_in_q, &opts);
    assert_eq!(
        filter_in_rows,
        vec![
            "<urn:row_hit_first>",
            "<urn:row_hit_last>",
            "<urn:row_hit_mid>"
        ]
    );

    let filter_not_in_q = format!(
        "SELECT ?r WHERE {{ ?r <urn:marker> 1 . OPTIONAL {{ ?r <urn:v> ?v }} FILTER(?v NOT IN ({list_500})) }}"
    );
    let (filter_not_in_rows, _) = sorted_rows(snap.clone(), &filter_not_in_q, &opts);
    assert_eq!(filter_not_in_rows.len(), 9);
    assert!(!filter_not_in_rows.iter().any(|r| r.contains("row_unbound")));
    assert!(!filter_not_in_rows.iter().any(|r| r.contains("row_hit_")));

    // 3. Dynamically computed IRI (`Val::V(Value::Iri)`) and LHS error (`1/0`) in BIND.
    let dyn_q = format!(
        "SELECT ?hit ?miss ?err_in ?err_not_in WHERE {{\n\
           BIND(IRI(CONCAT(\"urn:iri_\", \"499\")) IN ({list_500}) AS ?hit)\n\
           BIND(IRI(CONCAT(\"urn:iri_\", \"9999\")) IN ({list_500}) AS ?miss)\n\
           BIND((1 / 0) IN ({list_500}) AS ?err_in)\n\
           BIND((1 / 0) NOT IN ({list_500}) AS ?err_not_in)\n\
         }}"
    );
    let dyn_rows: Vec<Vec<Option<Term>>> = query(snap.clone(), &dyn_q, &opts)
        .unwrap()
        .rows()
        .unwrap()
        .into_iter()
        .map(|r| r.values().to_vec())
        .collect();
    assert_eq!(dyn_rows.len(), 1);
    assert_eq!(
        dyn_rows[0][0].as_ref().map(ToString::to_string).as_deref(),
        Some("\"true\"^^<http://www.w3.org/2001/XMLSchema#boolean>")
    );
    assert_eq!(
        dyn_rows[0][1].as_ref().map(ToString::to_string).as_deref(),
        Some("\"false\"^^<http://www.w3.org/2001/XMLSchema#boolean>")
    );
    assert_eq!(dyn_rows[0][2], None, "LHS error IN must be UNBOUND");
    assert_eq!(dyn_rows[0][3], None, "LHS error NOT IN must be UNBOUND");

    // 4. Scalar fallback preserves W3C edge cases: error-followed-by-match, error-with-miss,
    //    2^53 numeric promotion, signed zero, timezone uncertainty, and unknown datatypes.
    let edge_q = format!(
        "SELECT ?e_hit ?e_miss ?e_not_miss ?big_dbl ?big_int ?neg_zero ?tz_err ?dt_err WHERE {{\n\
           BIND(<urn:iri_0> IN (1/0, {list_500}) AS ?e_hit)\n\
           BIND(<urn:iri_999> IN ({list_500}, 1/0) AS ?e_miss)\n\
           BIND(<urn:iri_999> NOT IN ({list_500}, 1/0) AS ?e_not_miss)\n\
           BIND(9007199254740993 IN (9007199254740992.0e0, 1, 2, 3, 4, 5, 6, 7, 8, 9) AS ?big_dbl)\n\
           BIND(9007199254740993 IN (9007199254740992, 1, 2, 3, 4, 5, 6, 7, 8, 9) AS ?big_int)\n\
           BIND(\"-0.0\"^^<http://www.w3.org/2001/XMLSchema#double> IN (0.0e0, 1, 2, 3, 4, 5, 6, 7, 8, 9) AS ?neg_zero)\n\
           BIND(\"2024-01-01T00:00:00\"^^<http://www.w3.org/2001/XMLSchema#dateTime> IN (\"2024-01-01T00:00:00Z\"^^<http://www.w3.org/2001/XMLSchema#dateTime>, 1, 2, 3, 4, 5, 6, 7, 8) AS ?tz_err)\n\
           BIND(\"a\"^^<urn:custom> IN (\"b\"^^<urn:custom>, 1, 2, 3, 4, 5, 6, 7, 8) AS ?dt_err)\n\
         }}"
    );
    let edge_rows: Vec<Vec<Option<Term>>> = query(snap.clone(), &edge_q, &opts)
        .unwrap()
        .rows()
        .unwrap()
        .into_iter()
        .map(|r| r.values().to_vec())
        .collect();
    assert_eq!(edge_rows.len(), 1);
    let row = &edge_rows[0];
    let t = Some("\"true\"^^<http://www.w3.org/2001/XMLSchema#boolean>");
    let f = Some("\"false\"^^<http://www.w3.org/2001/XMLSchema#boolean>");
    assert_eq!(
        row[0].as_ref().map(ToString::to_string).as_deref(),
        t,
        "error followed by match is true"
    );
    assert_eq!(row[1], None, "miss with error in list is UNBOUND");
    assert_eq!(row[2], None, "NOT IN miss with error in list is UNBOUND");
    assert_eq!(
        row[3].as_ref().map(ToString::to_string).as_deref(),
        t,
        "2^53+1 == 2^53 double promotion"
    );
    assert_eq!(
        row[4].as_ref().map(ToString::to_string).as_deref(),
        f,
        "2^53+1 != 2^53 exact integer"
    );
    assert_eq!(
        row[5].as_ref().map(ToString::to_string).as_deref(),
        t,
        "-0.0 == 0.0"
    );
    assert_eq!(row[6], None, "timezone uncertainty produces error");
    assert_eq!(row[7], None, "unknown datatype inequality produces error");

    // 5. Tight memory budget on 500-IRI IN query either falls back cleanly to scalar with
    //    exact answers or refuses cleanly with BudgetExceeded (never panicking or breaching cap).
    let tight_opts = QueryOptions {
        no_cache: true,
        max_memory_bytes: Some(32 << 10),
        ..Default::default()
    };
    match query(snap, &filter_in_q, &tight_opts) {
        Ok(r) => {
            let mut got: Vec<String> = r
                .rows()
                .unwrap()
                .into_iter()
                .map(|row| row.values()[0].as_ref().unwrap().to_string())
                .collect();
            got.sort();
            assert_eq!(got, filter_in_rows);
        }
        Err(sparkles_core::Error::BudgetExceeded(_)) => {}
        Err(other) => panic!("unexpected error under tight budget: {other}"),
    }
}
