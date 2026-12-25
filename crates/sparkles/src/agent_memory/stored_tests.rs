//! Memory operations over facts that SPARQL text cannot name, and reads larger than
//! their caps.

use super::*;
use serde_json::json;
use std::fmt::Write as _;
use std::sync::Arc;

const PREFIXES: &str = "PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> PREFIX prov: <http://www.w3.org/ns/prov#> PREFIX spk: <urn:x-sparkles:> ";

/// A dataset whose `agentGraphs` are `urn:agent/*`, with `data` inserted in one update.
fn dataset(data: &str) -> (tempfile::TempDir, Dataset) {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    std::fs::write(
        dir.path().join("memory.json"),
        r#"{"format": 1, "agentGraphs": ["urn:agent/*"]}"#,
    )
    .unwrap();
    insert(&ds, data);
    (dir, ds)
}

fn insert(ds: &Dataset, data: &str) {
    ds.update(&format!("{PREFIXES}INSERT DATA {{ {data} }}"))
        .unwrap();
}

/// The rows of a query, each value in N-Triples.
fn rows(ds: &Dataset, q: &str) -> Vec<Vec<String>> {
    crate::sparql::query(
        ds.store().snapshot(),
        &format!("{PREFIXES}{q}"),
        &Default::default(),
    )
    .unwrap()
    .rows()
    .unwrap()
    .iter()
    .map(|r| {
        r.values()
            .iter()
            .map(|t| t.as_ref().map(ToString::to_string).unwrap_or_default())
            .collect()
    })
    .collect()
}

/// The status of each fact of a recall, by predicate.
fn statuses(ds: &Dataset, args: Value) -> Vec<(String, String)> {
    let out = ds.agent_memory().recall(&args, &Control::none()).unwrap();
    let mut all: Vec<(String, String)> = out["entities"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|e| e["facts"].as_array().unwrap())
        .map(|f| {
            (
                f["p"].as_str().unwrap().to_string(),
                f["status"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    all.sort();
    all
}

fn expect(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(p, s)| (format!("<{p}>"), s.to_string()))
        .collect()
}

#[test]
fn recall_checks_blank_node_and_triple_term_facts_in_other_graphs() {
    let shared =
        "<urn:e> <urn:blank> _:b ; <urn:iri> <urn:x> ; <urn:quoted> <<( <urn:a> <urn:b> _:b )>> .";
    let (_dir, ds) = dataset(&format!(
        "GRAPH <urn:agent/a> {{ {shared} <urn:e> <urn:only> _:c }} GRAPH <urn:reviewed> {{ {shared} }}"
    ));
    assert_eq!(
        statuses(
            &ds,
            json!({"seeds": ["urn:e"], "graphs": ["urn:agent/a"], "hops": 0})
        ),
        expect(&[
            ("urn:blank", "reviewed"),
            ("urn:iri", "reviewed"),
            ("urn:only", "unreviewed"),
            ("urn:quoted", "reviewed"),
        ])
    );
}

#[test]
fn recall_on_a_branch_proposes_only_what_main_does_not_assert() {
    let (_dir, ds) = dataset(
        "GRAPH <urn:reviewed> { <urn:e> <urn:blank> _:b ; <urn:iri> <urn:x> ; <urn:quoted> <<( <urn:a> <urn:b> _:b )>> . }",
    );
    ds.create_branch("scratch", &Default::default()).unwrap();
    insert(
        &ds.branch("scratch").unwrap(),
        "GRAPH <urn:reviewed> { <urn:e> <urn:new> _:n ; <urn:newquoted> <<( <urn:a> <urn:b> _:n )>> . }",
    );
    assert_eq!(
        statuses(
            &ds,
            json!({"seeds": ["urn:e"], "branch": "scratch", "hops": 0})
        ),
        expect(&[
            ("urn:blank", "reviewed"),
            ("urn:iri", "reviewed"),
            ("urn:new", "proposed"),
            ("urn:newquoted", "proposed"),
            ("urn:quoted", "reviewed"),
        ])
    );
}

#[test]
fn recall_checks_every_fact_it_returns() {
    // 20 seeds with 20 outgoing and 10 incoming facts each: more than one lookup holds
    let mut data = String::new();
    for e in 0..20 {
        for i in 0..20 {
            let _ = writeln!(data, "<urn:e{e}> <urn:out> <urn:o{i}> .");
        }
        for i in 0..10 {
            let _ = writeln!(data, "<urn:s{e}-{i}> <urn:in> <urn:e{e}> .");
        }
    }
    let (_dir, ds) = dataset(&format!(
        "GRAPH <urn:agent/a> {{ {data} }} GRAPH <urn:reviewed> {{ {data} }}"
    ));
    let seeds: Vec<String> = (0..20).map(|e| format!("urn:e{e}")).collect();
    let all = statuses(
        &ds,
        json!({"seeds": seeds, "graphs": ["urn:agent/a"], "hops": 0, "maxTriples": 1000, "maxBytes": 200_000}),
    );
    assert_eq!(all.len(), 600);
    let open = all.iter().filter(|(_, s)| s != "reviewed").count();
    assert_eq!(open, 0);
}

#[test]
fn replace_refuses_more_old_values_than_it_reads() {
    let values = |n: usize| {
        let mut data = String::from("GRAPH <urn:g> { <urn:e> <urn:p> ");
        for i in 0..n {
            let _ = write!(data, "{}\"{i}\"", if i == 0 { "" } else { ", " });
        }
        data.push_str(" }");
        data
    };
    let replace = json!({"graph": "urn:g",
        "facts": [{"s": "urn:e", "p": "urn:p", "o": "\"new\"", "mode": "replace"}]});
    let left = "SELECT ?o { GRAPH <urn:g> { <urn:e> <urn:p> ?o } }";

    let (_dir, ds) = dataset(&values(10_001));
    let e = ds
        .agent_memory()
        .assert_facts(&replace, &Control::none())
        .unwrap_err();
    assert_eq!(e.code(), "too-many-values", "{e}");
    assert_eq!(rows(&ds, left).len(), 10_001);

    let (_dir, ds) = dataset(&values(150));
    let out = ds
        .agent_memory()
        .assert_facts(&replace, &Control::none())
        .unwrap();
    assert_eq!(out["superseded"].as_array().unwrap().len(), 150);
    assert_eq!(rows(&ds, left), [["\"new\""]]);
}

/// Source `src` in `urn:g` with renditions `src-1` and `src-2`.
fn renditions(src: &str) -> String {
    format!(
        "<{src}-1> a spk:TextRendition ; prov:wasDerivedFrom <{src}> . <{src}-2> a spk:TextRendition ; prov:wasDerivedFrom <{src}> .\n"
    )
}

/// A fact `triple` whose reifier `r` cites rendition `rend`.
fn cited(r: &str, triple: &str, rend: &str) -> String {
    format!(
        "{triple} . <{r}> rdf:reifies <<( {triple} )>> ; prov:wasDerivedFrom <{rend}#char=0,1> .\n"
    )
}

#[test]
fn retract_stale_reads_only_the_citations_of_its_source() {
    // the citations of another source fill the read on their own
    let mut data = renditions("urn:other");
    for i in 0..10_001 {
        data += &cited(
            &format!("urn:ro{i}"),
            &format!("<urn:o{i}> <urn:p> \"x\""),
            "urn:other-1",
        );
    }
    data += &renditions("urn:src");
    data += &cited("urn:r1", "<urn:stale> <urn:p> \"x\"", "urn:src-1");
    data += &cited("urn:r2", "<urn:both> <urn:p> \"x\"", "urn:src-1");
    data += &cited("urn:r3", "<urn:both> <urn:p> \"x\"", "urn:src-2");
    let (_dir, ds) = dataset(&format!("GRAPH <urn:g> {{ {data} }}"));
    let out = ds
        .agent_memory()
        .assert_facts(
            &json!({"graph": "urn:g", "retractStale": "urn:src-2"}),
            &Control::none(),
        )
        .unwrap();
    let retracted = out["retracted"].as_array().unwrap();
    assert_eq!(retracted.len(), 1, "{retracted:?}");
    assert_eq!(retracted[0]["reifier"], "<urn:r1>", "{retracted:?}");
    let q =
        "SELECT ?s { GRAPH <urn:g> { ?s <urn:p> \"x\" FILTER(?s IN (<urn:stale>, <urn:both>)) } }";
    assert_eq!(rows(&ds, q), [["<urn:both>"]]);
}

#[test]
fn retract_stale_refuses_more_citations_than_it_reads() {
    let mut data = renditions("urn:src");
    for i in 0..10_001 {
        data += &cited(
            &format!("urn:r{i}"),
            &format!("<urn:o{i}> <urn:p> \"x\""),
            "urn:src-1",
        );
    }
    let (_dir, ds) = dataset(&format!("GRAPH <urn:g> {{ {data} }}"));
    let e = ds
        .agent_memory()
        .assert_facts(
            &json!({"graph": "urn:g", "retractStale": "urn:src-2"}),
            &Control::none(),
        )
        .unwrap_err();
    assert_eq!(e.code(), "too-many-citations", "{e}");
    let q = "SELECT ?s { GRAPH <urn:g> { ?s <urn:p> \"x\" } }";
    assert_eq!(rows(&ds, q).len(), 10_001);
}

#[test]
fn retract_stale_deletes_the_stored_blank_node_and_no_other() {
    let mut data = renditions("urn:src");
    data += &cited("urn:r1", "_:a <urn:p> _:b", "urn:src-1");
    data += &cited("urn:r2", "_:c <urn:p> _:d", "urn:src-2");
    let (_dir, ds) = dataset(&format!("GRAPH <urn:g> {{ {data} }}"));
    let kept = rows(
        &ds,
        "SELECT ?s ?o { GRAPH <urn:g> { <urn:r2> rdf:reifies <<( ?s <urn:p> ?o )>> } }",
    );
    let quoted = "SELECT ?t { GRAPH <urn:g> { <urn:r1> rdf:reifies ?t } }";
    let before = rows(&ds, quoted);
    let out = ds
        .agent_memory()
        .assert_facts(
            &json!({"graph": "urn:g", "retractStale": "urn:src-2"}),
            &Control::none(),
        )
        .unwrap();
    assert_eq!(out["retracted"].as_array().unwrap().len(), 1, "{out}");
    let asserted = "SELECT ?s ?o { GRAPH <urn:g> { ?s <urn:p> ?o } }";
    assert_eq!(rows(&ds, asserted), kept);
    // the record of the retracted fact still names its own nodes
    assert_eq!(rows(&ds, quoted), before);
    let invalidated = "SELECT ?r { GRAPH <urn:g> { ?r prov:wasInvalidatedBy ?a } }";
    assert_eq!(rows(&ds, invalidated), [["<urn:r1>"]]);
}

#[test]
fn replace_counts_old_values_over_all_its_facts() {
    // 101 facts read in two queries, each with fewer old values than the call may read
    let mut data = String::new();
    let mut facts = Vec::new();
    for e in 0..101 {
        for i in 0..100 {
            let _ = writeln!(data, "<urn:e{e}> <urn:p> \"{i}\" .");
        }
        facts.push(
            json!({"s": format!("urn:e{e}"), "p": "urn:p", "o": "\"new\"", "mode": "replace"}),
        );
    }
    let (_dir, ds) = dataset(&format!("GRAPH <urn:g> {{ {data} }}"));
    let e = ds
        .agent_memory()
        .assert_facts(&json!({"graph": "urn:g", "facts": facts}), &Control::none())
        .unwrap_err();
    assert_eq!(e.code(), "too-many-values", "{e}");
    let left = "SELECT ?s ?o { GRAPH <urn:g> { ?s <urn:p> ?o } }";
    assert_eq!(rows(&ds, left).len(), 10_100);
}

#[test]
fn a_plan_with_more_reifiers_than_it_reads_writes_nothing() {
    let mut data = String::from("<urn:e> <urn:p> \"old\" .\n");
    for i in 0..10_001 {
        let _ = writeln!(
            data,
            "<urn:r{i}> rdf:reifies <<( <urn:e> <urn:p> \"old\" )>> ."
        );
    }
    let (_dir, ds) = dataset(&format!("GRAPH <urn:g> {{ {data} }}"));
    for args in [
        json!({"graph": "urn:g",
            "facts": [{"s": "urn:e", "p": "urn:p", "o": "\"new\"", "mode": "replace"}]}),
        json!({"graph": "urn:g",
            "retract": [{"s": "urn:e", "p": "urn:p", "o": "\"old\"", "graph": "urn:g"}]}),
    ] {
        let e = ds
            .agent_memory()
            .assert_facts(&args, &Control::none())
            .unwrap_err();
        assert_eq!(e.code(), "too-many-reifiers", "{e}");
    }
    let left = "SELECT ?o { GRAPH <urn:g> { <urn:e> <urn:p> ?o } }";
    assert_eq!(rows(&ds, left), [["\"old\""]]);
    let gone = "SELECT ?r { GRAPH <urn:g> { ?r prov:wasInvalidatedBy ?a } }";
    assert!(rows(&ds, gone).is_empty());
}

/// A reader of `ds` with `opts`.
fn reader_with(ds: &Dataset, opts: crate::sparql::QueryOptions) -> reader::Reader {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    reader::Reader::from_snapshot(ds.store().snapshot(), opts, deadline, false)
}

#[test]
fn what_an_operation_keeps_is_admitted_and_given_back() {
    use crate::error::{BudgetKind, Error};
    let (_dir, ds) = dataset("GRAPH <urn:g> { <urn:e> <urn:p> <urn:o> }");
    let kind = |e: Error| match e {
        Error::BudgetExceeded(b) => b.kind,
        e => panic!("{e}"),
    };
    // the limit of the caller's queries covers the sum
    let r = reader_with(
        &ds,
        crate::sparql::QueryOptions {
            max_memory_bytes: Some(1000),
            ..Default::default()
        },
    );
    let mut kept = r.kept();
    kept.keep(600).unwrap();
    assert_eq!(kind(kept.keep(600).unwrap_err()), BudgetKind::Memory);
    // a refusal accounts for nothing
    kept.keep(400).unwrap();
    // and so does the server's pool
    let pool = crate::sparql::pool::QueryPool::new(64 << 20);
    let r = reader_with(
        &ds,
        crate::sparql::QueryOptions {
            pool: Some(pool.clone()),
            ..Default::default()
        },
    );
    let mut kept = r.kept();
    kept.keep(1 << 20).unwrap();
    assert!(pool.granted() >= 1 << 20);
    assert_eq!(
        kind(kept.keep(64 << 20).unwrap_err()),
        BudgetKind::ServerMemory
    );
    drop(kept);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn asserting_graphs_accounts_for_every_graph_it_keeps() {
    let mut data = String::new();
    for g in 0..500 {
        let _ = writeln!(data, "GRAPH <urn:g{g}> {{ <urn:e> <urn:p> <urn:o> }}");
    }
    let (_dir, ds) = dataset(&data);
    let grant = Arc::new(crate::sparql::pool::QueryPool::new(256 << 20).empty_grant());
    let r = reader_with(
        &ds,
        crate::sparql::QueryOptions {
            grant: Some(grant.clone()),
            ..Default::default()
        },
    );
    let s: oxrdf::Term = reader::iri("urn:e").into();
    let p = reader::iri("urn:p");
    let o: oxrdf::Term = reader::iri("urn:o").into();
    let asserted = stored::asserting_graphs(&r, [(&s, &p, &o)]).unwrap();
    let key = stored::triple_key(&s, &p, &o);
    assert_eq!(asserted.graphs(&key).unwrap().len(), 500);
    let held = grant.used();
    drop(asserted);
    let given_back = held - grant.used();
    assert!(given_back >= 500 * reader::Kept::ENTRY, "{given_back}");
}

#[test]
fn a_read_stops_when_the_call_is_cancelled() {
    use crate::error::Error;
    use std::sync::atomic::{AtomicBool, Ordering};
    let (_dir, ds) = dataset("GRAPH <urn:g> { <urn:e> <urn:p> 1, 2, 3 }");
    let cancel = Arc::new(AtomicBool::new(false));
    let r = reader_with(
        &ds,
        crate::sparql::QueryOptions {
            cancel: Some(cancel.clone()),
            ..Default::default()
        },
    );
    let mut kept = r.kept();
    let mut seen = 0;
    let q = "SELECT ?o { GRAPH <urn:g> { <urn:e> <urn:p> ?o } }";
    let e = r
        .each_row(q, Vec::new(), &mut kept, |_, _| {
            seen += 1;
            cancel.store(true, Ordering::Relaxed);
            Ok(())
        })
        .unwrap_err();
    assert!(matches!(e, Error::Cancelled), "{e}");
    assert_eq!(seen, 1);
    assert!(matches!(kept.keep(1), Err(Error::Cancelled)));
}

#[test]
fn an_update_accounts_for_the_names_of_its_graphs() {
    use crate::error::{BudgetKind, Error};
    let (_dir, ds) = dataset("GRAPH <urn:g> { <urn:e> <urn:p> <urn:o> }");
    let r = reader_with(
        &ds,
        crate::sparql::QueryOptions {
            max_memory_bytes: Some(10_000),
            ..Default::default()
        },
    );
    let long = reader::iri(&format!("urn:{}", "g".repeat(4000)));
    let mut kept = r.kept();
    let mut body = std::collections::BTreeMap::new();
    // the name stands in the lines, the operation and the final text
    let e = stored::keep_line(&mut kept, &mut body, &long, "<urn:e> <urn:p> <urn:o> .");
    assert!(
        matches!(&e, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
        "{e:?}"
    );
    assert!(body.is_empty());
    // a graph counts once, however many lines it has
    let g = reader::iri(&format!("urn:{}", "g".repeat(2000)));
    for i in 0..10 {
        let line = format!("<urn:e> <urn:p> {i} .");
        stored::keep_line(&mut kept, &mut body, &g, &line).unwrap();
    }
    assert_eq!(body[g.as_str()].lines().count(), 10);
}
