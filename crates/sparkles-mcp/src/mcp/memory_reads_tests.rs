//! Memory reads larger than their caps, and stored facts whose blank nodes SPARQL text
//! cannot name, through the review, source and brief routes.

use super::import::{BASE, send, writable};
use super::*;
use std::fmt::Write as _;

const PREFIXES: &str = "PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> PREFIX prov: <http://www.w3.org/ns/prov#> PREFIX spk: <urn:x-sparkles:> ";
const TRIG: &str = "@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> . @prefix prov: <http://www.w3.org/ns/prov#> . @prefix spk: <urn:x-sparkles:> .\n";

/// `s p o` with a reifier `r`, for the inside of a graph.
fn reified(r: &str, triple: &str) -> String {
    format!("{triple} . <{r}> rdf:reifies <<( {triple} )>> .\n")
}

fn dataset(server: &McpServer, branch: Option<&str>) -> Arc<crate::state::Dataset> {
    let ds = server.state.get("org").unwrap();
    match branch {
        Some(b) => server.state.branch_dataset(&ds, b).unwrap(),
        None => ds,
    }
}

fn update(server: &McpServer, branch: Option<&str>, u: &str) {
    dataset(server, branch)
        .dataset
        .update(&format!("{PREFIXES}{u}"))
        .unwrap();
}

/// The rows of a query, each value in N-Triples.
fn rows(server: &McpServer, branch: Option<&str>, q: &str) -> Vec<Vec<String>> {
    sparkles::sparql::query(
        dataset(server, branch).store.snapshot(),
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

fn branch(server: &McpServer, name: &str) {
    dataset(server, None)
        .dataset
        .create_branch(name, &Default::default())
        .unwrap();
}

async fn get(app: &axum::Router, path: &str) -> Value {
    let (s, v) = send(app, "GET", path, "").await;
    assert_eq!(s, 200, "{path}: {v}");
    v
}

/// A scan of the maintenance tasks, as the server runs it.
fn scan(server: &McpServer, name: &str, args: Value) -> Value {
    let mut call = Call {
        arrived: std::time::Instant::now(),
        cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        request_id: name.into(),
        principal: crate::auth::Principal::local(),
        headers: None,
        held: None,
        grant: None,
        preparation: None,
        stored_writes: None,
    };
    let out = tokio::task::block_in_place(|| {
        server.run_now(name, args.as_object().unwrap().clone(), &mut call)
    });
    match out {
        Ok(Outcome::Structured(v)) => v,
        Ok(_) => panic!("{name}: not structured"),
        Err(e) => panic!("{name}: {}", e.message),
    }
}

/// The facts of every session of an inbox.
fn inbox_facts(v: &Value) -> Vec<Value> {
    v["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|s| s["facts"].as_array().unwrap().clone())
        .collect()
}

/// `n` graphs with one triple each, named `{prefix}{i}`.
fn graphs(prefix: &str, n: usize) -> String {
    let mut out = String::new();
    for i in 0..n {
        let _ = writeln!(out, "<{prefix}{i}> {{ <urn:s{i}> <urn:p> <urn:o> }}");
    }
    out
}

/// More reviewed graphs than the scans read agent graphs do not hide an agent graph.
#[tokio::test(flavor = "multi_thread")]
async fn reviewed_graphs_do_not_use_up_the_agent_graph_cap() {
    let session = format!("{BASE}kc/sessions/s1");
    let old = "\"2001-01-01T00:00:00Z\"^^<http://www.w3.org/2001/XMLSchema#dateTime>";
    let trig = format!(
        "{TRIG}{}<{session}> {{ {} <urn:r> prov:generatedAtTime {old} }}",
        graphs("urn:reviewed:", 5001),
        reified("urn:r", "<urn:a> <urn:learned> <urn:b>"),
    );
    let (server, app) = writable(&trig).await;
    let v = get(&app, "/api/v1/datasets/org/memory/inbox").await;
    let facts = inbox_facts(&v);
    assert_eq!(facts.len(), 1, "{v}");
    assert_eq!(v["truncated"], false, "{v}");
    let v = scan(
        &server,
        "memory_consolidation_scan",
        json!({"dataset": "org"}),
    );
    assert_eq!(v["agentGraphs"], 1, "{v}");
    assert_eq!(v["scanned"], 1, "{v}");
    assert_eq!(v["truncated"], false, "{v}");
    let v = scan(
        &server,
        "memory_retention_scan",
        json!({"dataset": "org", "after": "1d", "requireConsolidated": false}),
    );
    assert_eq!(v["delete"], json!([session]), "{v}");
    assert_eq!(v["truncated"], false, "{v}");
    // the count of open items reads the same graphs
    let v = memory::pending::review_json(
        &server.state,
        &dataset(&server, None),
        &crate::auth::Principal::local(),
        None,
    )
    .unwrap();
    assert_eq!(v["open"], 1, "{v}");
    assert_eq!(v["truncated"], false, "{v}");
}

/// More agent graphs than a scan reads are reported.
#[tokio::test(flavor = "multi_thread")]
async fn too_many_agent_graphs_are_reported() {
    let sessions = format!("{BASE}kc/sessions/s");
    let (server, _) = writable(&graphs(&sessions, 5001)).await;
    let v = scan(
        &server,
        "memory_retention_scan",
        json!({"dataset": "org", "after": "1d"}),
    );
    assert_eq!(v["graphs"].as_array().unwrap().len(), 5000);
    assert_eq!(v["truncated"], true);
}

/// The patterns of `agentGraphs` match in the query as they do everywhere else: `*` is
/// any text and every other character is itself.
#[tokio::test(flavor = "multi_thread")]
async fn agent_graph_patterns_are_literal_but_for_the_star() {
    let mut trig = String::from(TRIG);
    for g in [
        "http://e.org/a.b/x+y/1?q=(z)",
        "http://e.org/aXb/x+y/1?q=(z)",
        "http://e.org/a.b/xxy/1?q=(z)",
        "http://e.org/exact",
        "http://e.org/exact/below",
    ] {
        let fact = reified(&format!("{g}#r"), &format!("<{g}#s> <urn:p> <urn:o>"));
        let _ = writeln!(trig, "<{g}> {{ {fact} }}");
    }
    let (_, app) = writable(&trig).await;
    let (s, v) = send(
        &app,
        "PUT",
        "/api/v1/datasets/org/settings/memory",
        &json!({"agentGraphs": ["http://e.org/a.b/x+y/*?q=(z)", "http://e.org/exact"]}).to_string(),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    let v = get(&app, "/api/v1/datasets/org/memory/inbox").await;
    let mut found: Vec<&str> = v["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["graph"].as_str().unwrap())
        .collect();
    found.sort_unstable();
    assert_eq!(
        found,
        ["http://e.org/a.b/x+y/1?q=(z)", "http://e.org/exact"],
        "{v}"
    );
}

/// Retention keeps a graph whose facts it could not read in full, however few distinct
/// facts the rows it read describe.
#[tokio::test(flavor = "multi_thread")]
async fn retention_keeps_a_graph_it_did_not_read_in_full() {
    let session = format!("{BASE}kc/sessions/s1");
    let mut facts = String::new();
    // 1,000 reviewed facts with 21 reifiers each take more rows than the scan reads
    let mut reviewed = String::new();
    for i in 0..1000 {
        let _ = writeln!(reviewed, "<urn:s{i}> <urn:p> <urn:o> .");
        let _ = writeln!(facts, "<urn:s{i}> <urn:p> <urn:o> .");
        for j in 0..21 {
            let _ = writeln!(
                facts,
                "<urn:r{i}-{j}> rdf:reifies <<( <urn:s{i}> <urn:p> <urn:o> )>> ; prov:generatedAtTime \"2001-01-01T00:00:00Z\"^^<http://www.w3.org/2001/XMLSchema#dateTime> ."
            );
        }
    }
    // the newest fact is read last, and no reviewed graph asserts it
    facts += &reified("urn:last", "<urn:open> <urn:p> <urn:o>");
    facts += "<urn:last> prov:generatedAtTime \"2002-01-01T00:00:00Z\"^^<http://www.w3.org/2001/XMLSchema#dateTime> .";
    let (server, _) = writable(&format!(
        "{TRIG}<urn:reviewed> {{ {reviewed} }} <{session}> {{ {facts} }}"
    ))
    .await;
    let v = scan(
        &server,
        "memory_retention_scan",
        json!({"dataset": "org", "after": "1d"}),
    );
    assert_eq!(v["delete"], json!([]), "{v}");
    assert_eq!(v["graphs"][0]["kept"], "too-many-facts", "{v}");
}

/// The import graphs of other projects do not hide those of the brief's project, and a
/// project with more graphs than a brief reads says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_brief_finds_its_project_among_many_import_graphs() {
    let graph = |project: &str, i: usize| {
        let g = format!("{BASE}kc/claude-code/{project}/memory/{i}");
        format!(
            "<{g}> {{ <{g}> spk:contentDigest \"sha256:1\" . <urn:{project}:{i}> <http://schema.org/description> \"note {i}\" }}\n"
        )
    };
    let mut trig = String::from(TRIG);
    for i in 0..8001 {
        trig += &graph("github.com.acme.other", i);
    }
    trig += &graph("github.com.acme.shop", 0);
    // the segment is matched as text and in its place
    trig += &graph("githubXcom.acme.shop", 0);
    trig += &graph("nested/github.com.acme.shop", 0);
    let (_, app) = writable(&trig).await;
    let brief = |key: &str| {
        json!({"scope": "project", "projectKey": key, "includeUnreviewed": true}).to_string()
    };
    let (s, v) = send(
        &app,
        "POST",
        "/api/v1/datasets/org/memory/brief",
        &brief("github.com/acme/shop"),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["matched"], 1, "{v}");
    assert_eq!(v.get("truncated"), None, "{v}");
    let (s, v) = send(
        &app,
        "POST",
        "/api/v1/datasets/org/memory/brief",
        &brief("github.com/acme/other"),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["truncated"], true);
}

/// `needsExtraction` finds a source behind any number of extracted ones.
#[tokio::test(flavor = "multi_thread")]
async fn needs_extraction_is_selected_before_the_limit() {
    let mut data = String::from("<urn:act> a prov:Activity .\n");
    for i in 0..5001 {
        let _ = writeln!(
            data,
            "<urn:a{i}> spk:rendition <urn:rend{i}> . <urn:r{i}> rdf:reifies <<( <urn:s> <urn:p> {i} )>> ; prov:wasDerivedFrom <urn:rend{i}#char=0,1> ; prov:wasGeneratedBy <urn:act> ."
        );
    }
    data += "<urn:gone> spk:rendition <urn:rend-gone> ; prov:invalidatedAtTime \"2026-01-01T00:00:00Z\" .\n";
    for i in 0..3 {
        let _ = writeln!(data, "<urn:z{i}> spk:rendition <urn:rend-z{i}> .");
    }
    let (_, app) = writable(&format!("{TRIG}<urn:g> {{ {data} }}")).await;
    let found = |v: &Value| -> Vec<String> {
        v["sources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["source"].as_str().unwrap().to_string())
            .collect()
    };
    let v = get(
        &app,
        "/api/v1/datasets/org/memory/sources?needsExtraction=true&limit=3",
    )
    .await;
    assert_eq!(found(&v), ["<urn:z0>", "<urn:z1>", "<urn:z2>"], "{v}");
    assert_eq!(v["truncated"], false, "{v}");
    let v = get(
        &app,
        "/api/v1/datasets/org/memory/sources?needsExtraction=true&limit=2",
    )
    .await;
    assert_eq!(found(&v), ["<urn:z0>", "<urn:z1>"], "{v}");
    assert_eq!(v["truncated"], true, "{v}");
}

/// A fact with a blank node is listed by the inbox, counted, and listed by the review of
/// the branch that proposes or retracts it.
#[tokio::test(flavor = "multi_thread")]
async fn facts_with_blank_nodes_are_reviewed() {
    let session = format!("{BASE}kc/sessions/s1");
    let (server, app) = writable(&format!(
        "{TRIG}<{session}> {{ {} {} }} <urn:reviewed> {{ {} }}",
        reified("urn:r1", "<urn:a> <urn:open> _:b"),
        reified("urn:r2", "_:c <urn:known> <urn:a>"),
        "_:c <urn:known> <urn:a> .",
    ))
    .await;
    let v = get(&app, "/api/v1/datasets/org/memory/inbox").await;
    let facts = inbox_facts(&v);
    // the reviewed graph asserts the other fact of the very same node
    assert_eq!(facts.len(), 1, "{v}");
    assert_eq!(facts[0]["p"], "<urn:open>", "{v}");

    branch(&server, "review.x");
    update(
        &server,
        Some("review.x"),
        "INSERT DATA { GRAPH <urn:g> { <urn:a> <urn:p> _:n . <urn:new> rdf:reifies <<( <urn:a> <urn:p> _:n )>> } }",
    );
    update(
        &server,
        Some("review.x"),
        &format!(
            "DELETE {{ GRAPH <{session}> {{ <urn:a> <urn:open> ?b }} }} INSERT {{ GRAPH <{session}> {{ <urn:r1> prov:wasInvalidatedBy <urn:act> }} }} WHERE {{ GRAPH <{session}> {{ <urn:a> <urn:open> ?b }} }}"
        ),
    );
    let v = get(&app, "/api/v1/datasets/org/memory/review/review.x").await;
    assert_eq!(v["facts"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["facts"][0]["p"], "<urn:p>", "{v}");
    assert_eq!(v["facts"][0]["signals"]["corroboration"], "none", "{v}");
    assert_eq!(v["retracts"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["retracts"][0]["p"], "<urn:open>", "{v}");
    assert_eq!(v["truncated"], false, "{v}");
}

async fn relink(app: &axum::Router) -> (u16, Value) {
    send(
        app,
        "POST",
        "/api/v1/datasets/org/memory/relink",
        &json!({"branch": "review.x", "from": "urn:from", "to": "urn:to"}).to_string(),
    )
    .await
}

/// Relinking moves the reifier of a fact behind any number of other reifiers.
#[tokio::test(flavor = "multi_thread")]
async fn relink_moves_the_reifiers_behind_many_others() {
    let mut others = String::new();
    for i in 0..10_001 {
        let _ = writeln!(
            others,
            "<urn:r{i}> rdf:reifies <<( <urn:s{i}> <urn:p> <urn:o> )>> ."
        );
    }
    let (server, app) = writable(&format!(
        "{TRIG}<urn:g> {{ {others} <urn:to> <urn:p> <urn:o> }}"
    ))
    .await;
    branch(&server, "review.x");
    update(
        &server,
        Some("review.x"),
        &format!(
            "INSERT DATA {{ GRAPH <urn:g> {{ {} {} }} }}",
            reified("urn:new1", "<urn:from> <urn:q> <urn:o>"),
            reified("urn:new2", "<urn:s> <urn:q> <urn:from>"),
        ),
    );
    let (s, v) = relink(&app).await;
    assert_eq!(s, 200, "{v}");
    let mut named = rows(
        &server,
        Some("review.x"),
        "SELECT ?r ?t { GRAPH <urn:g> { ?r rdf:reifies ?t FILTER(?r IN (<urn:new1>, <urn:new2>)) } }",
    );
    named.sort();
    assert_eq!(
        named,
        [
            ["<urn:new1>", "<<( <urn:to> <urn:q> <urn:o> )>>"],
            ["<urn:new2>", "<<( <urn:s> <urn:q> <urn:to> )>>"],
        ]
    );
}

/// Relinking an entity with more triples than one call moves changes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn relink_refuses_more_triples_than_it_moves() {
    let mut data = String::from("<urn:to> <urn:p> <urn:o> .\n");
    for i in 0..10_001 {
        let _ = writeln!(data, "<urn:from> <urn:p> {i} .");
    }
    let (server, app) = writable(&format!("<urn:g> {{ {data} }}")).await;
    branch(&server, "review.x");
    let (s, v) = relink(&app).await;
    assert_eq!(s, 422, "{v}");
    assert_eq!(v["code"], "too-many-triples", "{v}");
    let left = rows(
        &server,
        Some("review.x"),
        "SELECT (COUNT(*) AS ?n) { GRAPH <urn:g> { <urn:from> ?p ?o } }",
    );
    assert!(left[0][0].starts_with("\"10001\""), "{left:?}");
}

/// Relinking an entity that blank nodes refer to keeps those very nodes.
#[tokio::test(flavor = "multi_thread")]
async fn relink_keeps_the_blank_nodes_around_the_entity() {
    let (server, app) = writable(&format!(
        "{TRIG}<urn:g> {{ {} {} _:n <urn:name> \"n\" . _:m <urn:name> \"m\" . _:m <urn:p> <urn:x> . <urn:to> <urn:p> <urn:o> }}",
        reified("urn:r1", "_:n <urn:p> <urn:from>"),
        reified("urn:r2", "<urn:from> <urn:q> _:n"),
    ))
    .await;
    branch(&server, "review.x");
    let (s, v) = relink(&app).await;
    assert_eq!(s, 200, "{v}");
    let q = "SELECT ?name { GRAPH <urn:g> {
        ?n <urn:p> <urn:to> . <urn:to> <urn:q> ?n . ?n <urn:name> ?name .
        <urn:r1> rdf:reifies <<( ?n <urn:p> <urn:to> )>> .
        <urn:r2> rdf:reifies <<( <urn:to> <urn:q> ?n )>> } }";
    assert_eq!(rows(&server, Some("review.x"), q), [["\"n\""]]);
    let left = "SELECT ?s { GRAPH <urn:g> { { ?s ?p <urn:from> } UNION { <urn:from> ?p ?s } UNION { ?s rdf:reifies ?t FILTER(SUBJECT(?t) = <urn:from> || OBJECT(?t) = <urn:from>) } } }";
    assert!(rows(&server, Some("review.x"), left).is_empty());
    let other = "SELECT ?name { GRAPH <urn:g> { ?m <urn:p> <urn:x> ; <urn:name> ?name } }";
    assert_eq!(rows(&server, Some("review.x"), other), [["\"m\""]]);
}

/// Re-anchoring moves the citation of a fact with a blank node to the new text, retracts
/// one whose quote is gone, and copies one to another source, naming the stored nodes.
#[tokio::test(flavor = "multi_thread")]
async fn reanchoring_keeps_stored_blank_nodes() {
    let (server, app) = writable("").await;
    let register = |graph: &str, text: &str, extra: Value| {
        let mut body = json!({"graph": graph, "iri": graph, "format": "text/plain", "text": text});
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        body.to_string()
    };
    let g = "http://example.org/notes";
    let (s, v) = send(
        &app,
        "POST",
        "/api/v1/datasets/org/memory/sources",
        &register(g, "Ana moved. Kai left.", json!({})),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    let rend = v["rendition"].as_str().unwrap().trim_matches(['<', '>']);
    update(
        &server,
        None,
        &format!(
            "INSERT DATA {{ GRAPH <{g}> {{ {} {}
               <urn:r1> prov:wasDerivedFrom <{rend}#char=0,9> ; spk:quote \"Ana moved\" .
               <urn:r2> prov:wasDerivedFrom <{rend}#char=11,19> ; spk:quote \"Kai left\" .
               _:other <urn:left> <urn:x> . _:ana <urn:name> \"Ana\" . _:kai <urn:name> \"Kai\" }} }}",
            reified("urn:r1", "_:ana <urn:moved> _:team"),
            reified("urn:r2", "_:kai <urn:left> _:team"),
        ),
    );
    let (s, v) = send(
        &app,
        "POST",
        "/api/v1/datasets/org/memory/sources",
        &register(g, "News. Ana moved.", json!({"reanchor": true})),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["reanchored"], 1, "{v}");
    assert_eq!(v["retracted"], 1, "{v}");
    // both reifiers of the kept fact name its nodes
    let kept = format!(
        "SELECT ?name (COUNT(?r) AS ?n) {{ GRAPH <{g}> {{ ?s <urn:moved> ?o ; <urn:name> ?name . ?r rdf:reifies <<( ?s <urn:moved> ?o )>> }} }} GROUP BY ?name"
    );
    let kept = rows(&server, None, &kept);
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(kept[0][0], "\"Ana\"");
    assert!(kept[0][1].starts_with("\"2\""), "{kept:?}");
    // only the retracted triple is gone
    let left = format!("SELECT ?o {{ GRAPH <{g}> {{ ?s <urn:left> ?o }} }}");
    assert_eq!(rows(&server, None, &left), [["<urn:x>"]]);
    // a copy into another source names the same nodes
    let g2 = "http://example.org/renamed";
    let (s, v) = send(
        &app,
        "POST",
        "/api/v1/datasets/org/memory/sources",
        &register(g2, "News. Ana moved.", json!({"reanchorFrom": g})),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["copied"], 1, "{v}");
    let copied = format!(
        "SELECT ?name {{ GRAPH <{g2}> {{ ?s <urn:moved> ?o . ?r rdf:reifies <<( ?s <urn:moved> ?o )>> }} GRAPH <{g}> {{ ?s <urn:name> ?name ; <urn:moved> ?o }} }}"
    );
    assert_eq!(rows(&server, None, &copied), [["\"Ana\""]]);
}

/// Relinking counts a triple that names the entity twice once.
#[tokio::test(flavor = "multi_thread")]
async fn relink_counts_a_self_reference_once() {
    let mut data = String::from("<urn:to> <urn:p> <urn:o> .\n");
    for i in 0..5001 {
        let _ = writeln!(data, "<urn:from> <urn:p{i}> <urn:from> .");
    }
    let (server, app) = writable(&format!("<urn:g> {{ {data} }}")).await;
    branch(&server, "review.x");
    let (s, v) = relink(&app).await;
    assert_eq!(s, 200, "{v}");
    let on = Some("review.x");
    let moved = "SELECT ?p { GRAPH <urn:g> { <urn:to> ?p <urn:to> } }";
    assert_eq!(rows(&server, on, moved).len(), 5001);
    let left = "SELECT ?p { GRAPH <urn:g> { { <urn:from> ?p ?o } UNION { ?s ?p <urn:from> } } }";
    assert!(rows(&server, on, left).is_empty());
}

/// Retention keeps every old session with a fact no reviewed graph asserts, also when no
/// live reifier describes the fact, when the fact is about something that provenance
/// names, and when more graphs are reviewed than it reads.
#[tokio::test(flavor = "multi_thread")]
async fn retention_keeps_unconsolidated_facts_without_a_live_reifier() {
    let old = "\"2001-01-01T00:00:00Z\"^^<http://www.w3.org/2001/XMLSchema#dateTime>";
    let session = |name: &str, fact: &str| {
        format!(
            "<{BASE}kc/sessions/{name}> {{ {fact} . <urn:act-{name}> a prov:Activity ; prov:startedAtTime {old} }}\n"
        )
    };
    let label = "<http://www.w3.org/2000/01/rdf-schema#label>";
    let nested = "<urn:a> <urn:says> <<( <urn:x> <urn:y> <urn:z> )>>";
    let invalidated = "<urn:a> <urn:was> <urn:b> . <urn:r> rdf:reifies <<( <urn:a> <urn:was> <urn:b> )>> ; prov:wasInvalidatedBy <urn:act>";
    let trig = format!(
        "{TRIG}{}<urn:consolidated> {{ <urn:a> <urn:known> <urn:b> }}\n{}{}{}{}{}{}{}{}{}",
        graphs("urn:reviewed:", 5001),
        session("known", "<urn:a> <urn:known> <urn:b>"),
        // a book that a translation derives from, a reifier with a comment, and a meeting
        // are not records of the server
        session(
            "derived",
            &format!(
                "<urn:translation> prov:wasDerivedFrom <urn:book> . <urn:book> {label} \"Book\""
            )
        ),
        session(
            "commented",
            &format!(
                "{} <urn:r2> {label} \"doubtful\"",
                reified("urn:r2", "<urn:a> <urn:known> <urn:b>")
            )
        ),
        session(
            "meeting",
            &format!(
                "<urn:meeting> a prov:Activity ; prov:wasAssociatedWith <urn:ana> ; {label} \"Meeting\""
            )
        ),
        session(
            "described",
            "<urn:book> spk:note \"n\" ; <http://purl.org/dc/terms/title> \"t\""
        ),
        session("plain", "<urn:a> <urn:open> <urn:b>"),
        session(
            "titled",
            "<urn:book> <http://purl.org/dc/terms/title> \"t\""
        ),
        session("nested", nested),
        session("invalidated", invalidated),
    );
    let (server, _) = writable(&trig).await;
    let v = scan(
        &server,
        "memory_retention_scan",
        json!({"dataset": "org", "after": "1d"}),
    );
    assert_eq!(
        v["delete"],
        json!([format!("{BASE}kc/sessions/known")]),
        "{v}"
    );
    let kept = v["graphs"].as_array().unwrap();
    assert_eq!(kept.len(), 9, "{v}");
    let open = kept.iter().filter(|g| g["kept"] == "unconsolidated");
    assert_eq!(open.count(), 8, "{v}");
}

/// The inbox lists the facts no reifier describes, and not what memory records about its
/// own sources, activities and agents.
#[tokio::test(flavor = "multi_thread")]
async fn the_inbox_lists_plain_facts_without_bookkeeping() {
    let g = format!("{BASE}kc/sessions/s1");
    let trig = format!(
        "{TRIG}@prefix dct: <http://purl.org/dc/terms/> . @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
        <{g}> {{
          <{g}> dct:title \"session\" ; rdfs:label \"session\" .
          <urn:src> a prov:Entity ; spk:contentDigest \"d\" ; spk:rendition <urn:rend> ; dct:title \"source\" ; dct:format \"text/plain\" .
          <urn:rend> a spk:TextRendition ; prov:wasDerivedFrom <urn:src> .
          <urn:act> a prov:Activity ; prov:wasAssociatedWith <urn:x-sparkles:principal:ana> ; rdfs:label \"a commit\" ; <urn:decided> \"yes\" .
          <urn:agent> a prov:SoftwareAgent ; prov:actedOnBehalfOf <urn:x-sparkles:principal:ana> ; rdfs:label \"agent\" .
          <urn:book> a <urn:Book> ; dct:title \"book\" ; rdfs:label \"book\"
        }}"
    );
    let (_, app) = writable(&trig).await;
    let v = get(&app, "/api/v1/datasets/org/memory/inbox").await;
    let mut found: Vec<String> = inbox_facts(&v)
        .iter()
        .map(|f| format!("{} {}", f["s"].as_str().unwrap(), f["p"].as_str().unwrap()))
        .collect();
    found.sort();
    assert_eq!(
        found,
        [
            "<urn:act> <urn:decided>",
            "<urn:book> <http://purl.org/dc/terms/title>",
            "<urn:book> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type>",
            "<urn:book> <http://www.w3.org/2000/01/rdf-schema#label>",
        ],
        "{v}"
    );
}

/// The guard's dry run would write another blank node than the one a fact names, so the
/// fact shows `unchecked` and does not pass.
#[tokio::test(flavor = "multi_thread")]
async fn the_guard_signal_of_a_blank_node_is_unchecked() {
    let session = format!("{BASE}kc/sessions/s1");
    let (_, app) = writable(&format!(
        "{TRIG}<{session}> {{ {} <urn:a> <urn:object> _:b . <urn:a> <urn:iri> <urn:b> }}",
        reified("urn:r", "_:b <urn:subject> <urn:a>"),
    ))
    .await;
    let (s, v) = send(
        &app,
        "PUT",
        "/api/v1/datasets/org/settings/memory",
        &json!({"agentGraphs": [format!("{BASE}*")], "consolidatedGraph": "urn:consolidated"})
            .to_string(),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    let v = get(&app, "/api/v1/datasets/org/memory/inbox").await;
    let mut found: Vec<(String, String)> = inbox_facts(&v)
        .iter()
        .map(|f| {
            (
                f["p"].as_str().unwrap().to_string(),
                f["signals"]["guard"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    found.sort();
    let expected = [
        ("<urn:iri>", "pass"),
        ("<urn:object>", "unchecked"),
        ("<urn:subject>", "unchecked"),
    ]
    .map(|(p, s)| (p.to_string(), s.to_string()));
    assert_eq!(found, expected, "{v}");
    for f in inbox_facts(&v) {
        if f["signals"]["guard"] == "unchecked" {
            assert_eq!(f["passes"], false, "{f}");
        }
    }
}

/// The lines above the facts of a brief fit `maxChars` too, whatever the length of the
/// scope and the number of open reviews.
#[tokio::test(flavor = "multi_thread")]
async fn a_brief_without_facts_fits_its_bound() {
    let (server, app) = writable("").await;
    let brief = |key: &str| {
        json!({"scope": "project", "projectKey": key, "includeUnreviewed": true, "maxChars": 500})
            .to_string()
    };
    // the second key doubles when it is escaped
    for key in ["k".repeat(500), "\"".repeat(500)] {
        let (s, v) = send(
            &app,
            "POST",
            "/api/v1/datasets/org/memory/brief",
            &brief(&key),
        )
        .await;
        assert_eq!(s, 200, "{v}");
        let text = v["text"].as_str().unwrap();
        let chars = text.chars().count();
        assert!(chars <= 500, "{chars} chars: {text}");
        assert!(
            text.contains("… with-unreviewed facts=0 shown=0\n"),
            "{text}"
        );
        assert_eq!(v["scope"], format!("project:{key}"));
    }
    for i in 0..5 {
        let name = format!("review.{}{i}", "x".repeat(50));
        branch(&server, &name);
        update(
            &server,
            Some(&name),
            &format!(
                "INSERT DATA {{ GRAPH <urn:g> {{ {} }} }}",
                reified(&format!("urn:r{i}"), &format!("<urn:s{i}> <urn:p> <urn:o>")),
            ),
        );
    }
    let (s, v) = send(
        &app,
        "POST",
        "/api/v1/datasets/org/memory/brief",
        &brief("shop"),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    let text = v["text"].as_str().unwrap();
    let chars = text.chars().count();
    assert!(chars <= 500, "{chars} chars: {text}");
    // whole lines only, and the count says what the text leaves out
    assert!(
        text.contains("# review: ") && text.ends_with('\n'),
        "{text}"
    );
    assert_eq!(v["review"]["branches"].as_array().unwrap().len(), 5, "{v}");
}
