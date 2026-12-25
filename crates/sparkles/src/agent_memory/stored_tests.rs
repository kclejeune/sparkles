//! Memory operations over facts that SPARQL text cannot name, and reads larger than
//! their caps.

use super::*;
use serde_json::json;
use std::fmt::Write as _;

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
