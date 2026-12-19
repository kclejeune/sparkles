//! End-to-end grounding with the evaluation data and scripted local providers.
//! Only dataset files and prefixes are read from the packs.
use super::*;
use std::path::Path;

fn pack(name: &str, trig_only: bool) -> McpServer {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testsuite/ask/packs");
    let pack: Value =
        serde_json::from_slice(&std::fs::read(dir.join(format!("{name}.json"))).unwrap()).unwrap();
    let data = &pack["data"];
    let files = data
        .as_array()
        .map_or_else(|| std::slice::from_ref(data), Vec::as_slice);
    let sources: Vec<_> = files
        .iter()
        .map(|v| v.as_str().unwrap())
        .filter(|f| !trig_only || f.ends_with(".trig"))
        .map(|f| {
            Source::from_bytes(
                std::fs::read(dir.join(f)).unwrap(),
                if f.ends_with(".trig") {
                    RdfFormat::TriG
                } else {
                    RdfFormat::Turtle
                },
                None,
            )
        })
        .collect();
    let s = server("");
    let ds = &s.state.datasets()["org"];
    ds.store.load(&sources).unwrap();
    for (p, ns) in pack["prefixes"].as_object().unwrap() {
        ds.store.set_prefix(p, ns.as_str().unwrap()).unwrap();
    }
    s
}

fn draft_prompt(r: &Received) -> String {
    format!(
        "{}\n{}",
        mock::text_of(&r.body["messages"][0]["content"]),
        mock::prompt_of(r)
    )
}

fn prompt(s: &McpServer, p: &Principal, tokens: u64) -> String {
    let mock = scripted(
        vec![draft("SELECT ?s WHERE { VALUES ?s { 1 } }")],
        json!({}),
    );
    let m = models(&mock.url(), json!({"contextTokens":tokens}));
    let o = AskOptions {
        summary: false,
        report_context: true,
        ..opts("list the objects")
    };
    let out = ask(s, &m, p, &o, &mut |_, _| {});
    assert_eq!(out["outcome"], "answered", "{out}");
    draft_prompt(&mock.requests()[0])
}

#[test]
fn default_only_and_hidden_graphs_do_not_change_drafts() {
    for s in [server(ORG), pack("bio-kg", false)] {
        let before = prompt(&s, &Principal::local(), 200000);
        assert!(
            !before.contains("Named graphs")
                && !before.contains("GRAPH ?g")
                && !before.contains("Default graph"),
            "{before}"
        );
        s.state.datasets()["org"]
            .store
            .load(&[Source::from_bytes(
                b"<urn:hidden> { <urn:a> <urn:private> 42 }".to_vec(),
                RdfFormat::TriG,
                None,
            )])
            .unwrap();
        let mut p = Principal::local();
        p.kind = crate::auth::Kind::User;
        p = p.hiding_graphs(&["urn:hidden".into()]);
        assert_eq!(prompt(&s, &p, 200000), before);
    }
}

#[test]
fn named_only_schema_and_entity_evidence_reach_exploration() {
    let s = pack("agent-context", false);
    let mock = scripted(
        vec![
            draft(""),
            draft("SELECT ?who WHERE { GRAPH g:directory { c:edge c:owner ?who } }"),
        ],
        json!({}),
    );
    let m = models(&mock.url(), json!({"contextTokens":200000}));
    let o = AskOptions {
        summary: false,
        explore: true,
        report_context: true,
        ..opts("Who owns Relay Gateway?")
    };
    let mut ground = Value::Null;
    let mut explored = Value::Null;
    let out = ask(&s, &m, &Principal::local(), &o, &mut |name, v| {
        if name == "ground" {
            ground = v.clone()
        }
        if name == "diagnosis" && v["kind"] == "explore" {
            explored = v["text"].clone()
        }
    });
    assert_eq!(out["outcome"], "answered", "{out}");
    assert_eq!(out["result"]["results"]["total"], 1);
    assert!(
        ground["classes"]
            .as_array()
            .unwrap()
            .contains(&json!("c:Service")),
        "{ground}"
    );
    assert!(
        ground["predicates"]
            .as_array()
            .unwrap()
            .contains(&json!("c:owner")),
        "{ground}"
    );
    let requests = mock.requests();
    let text = draft_prompt(&requests[0]);
    for expected in [
        "GRAPH ?g",
        "Default graph: empty",
        "g:directory (",
        "c:edge as subject in: g:directory",
        "c:owner (1 in g:directory)",
        "in g:decisions",
    ] {
        assert!(text.contains(expected), "missing {expected} in {text}");
    }
    let directory = text
        .lines()
        .find(|l| l.starts_with("g:directory ("))
        .unwrap();
    assert!(
        directory.contains("c:Service") && directory.contains("c:owner"),
        "{directory}"
    );
    let found = explored.as_str().unwrap();
    assert!(
        found.contains("c:owner (1 in g:directory, such as c:maya)")
            && found.contains("in g:decisions"),
        "{found}"
    );
    assert!(mock::prompt_of(&requests[1]).contains(found));
}

#[test]
fn named_only_memory_and_mixed_packs_show_graph_specific_vocabulary() {
    for (name, trig_only, status, graph, cue) in [
        (
            "agent-memory",
            true,
            "empty",
            "g:accepted (3 quads)",
            "ops:ownedBy",
        ),
        (
            "agent-memory",
            false,
            "populated",
            "g:sources-public (",
            "ev:firstAvailableAt",
        ),
        (
            "cyber-cti",
            false,
            "populated",
            "src:North (",
            "North bulletin",
        ),
        (
            "multi-domain-combined",
            false,
            "populated",
            "bridge:links (",
            "bridge:affectsRelease",
        ),
    ] {
        let s = pack(name, trig_only);
        let text = prompt(&s, &Principal::local(), 200000);
        assert!(
            text.contains(&format!("Default graph: {status}")),
            "{name}: {text}"
        );
        assert!(
            text.lines()
                .any(|line| line.starts_with(graph) && line.contains(cue)),
            "{name}: {text}"
        );
        if name == "multi-domain-combined" {
            let compact = prompt(&s, &Principal::local(), 8192);
            for marker in [
                "bridge:links (",
                "opsg:accepted (3 quads)",
                "eng:directory (",
                "src:North (",
            ] {
                assert!(compact.contains(marker), "missing {marker} in {compact}");
            }
        }
        if name == "cyber-cti" {
            let default = text
                .split("Default graph:")
                .nth(1)
                .unwrap()
                .split("Named graphs:")
                .next()
                .unwrap();
            assert!(
                default.contains("cti:cvss") && !default.contains("cti:actor"),
                "{default}"
            );
        }
    }
}

#[test]
fn bridge_joins_keep_default_patterns_and_named_evidence_separate() {
    let s = pack("multi-domain-combined", false);
    let mock = scripted(
        vec![draft(
            "SELECT ?trial WHERE {
            ?trial a bio:Trial .
            GRAPH bridge:links { ?trial bridge:analysisService ?service }
            ?service si:repository sw:MetricsRepo
        }",
        )],
        json!({}),
    );
    let m = models(&mock.url(), json!({"contextTokens":200000}));
    let o = AskOptions {
        summary: false,
        type_hints: true,
        ..opts("Which trials use the service Metrics?")
    };
    let (out, _) = run(&s, &m, &o);
    assert_eq!(out["outcome"], "answered", "{out}");
    assert_eq!(out["result"]["results"]["total"], 5);
    let text = draft_prompt(&mock.requests()[0]);
    assert!(text.contains("si:repository (1 in default)"), "{text}");
    assert!(
        text.contains("bridge:analysisService (5 in bridge:links)"),
        "{text}"
    );
    assert!(text.contains("in: default, bridge:names"), "{text}");
}

#[test]
fn repair_for_missing_graph_preserves_gemini_dataset_turn() {
    let s = pack("cyber-cti", false);
    let mock = scripted(
        vec![
            draft("SELECT ?c WHERE { ?c a cti:Campaign } # GRAPH ?g"),
            draft("SELECT ?c WHERE { GRAPH ?g { ?c a cti:Campaign } }"),
        ],
        json!({}),
    );
    let mut m = models(&mock.url(), json!({}));
    m.config.providers.get_mut("mock").unwrap().prompt_caching =
        Some(serde_json::from_value(json!({"enabled":true})).unwrap());
    let mut o = AskOptions {
        summary: false,
        pairs: [Role::Draft, Role::Repair]
            .into_iter()
            .map(|role| (role, Pair::new("mock", "gemini-helium")))
            .collect(),
        ..opts("list the campaigns")
    };
    let out = run(&s, &m, &o).0;
    assert_eq!(out["outcome"], "answered", "{out}");
    assert_eq!(out["result"]["attempt"], 2);
    o.question = "what does Gold Oriole do?".into();
    assert_eq!(run(&s, &m, &o).0["outcome"], "answered");
    let r = mock.requests();
    let messages: Vec<_> = r
        .iter()
        .map(|r| r.body["messages"].as_array().unwrap())
        .collect();
    assert_eq!(messages.len(), 3);
    assert!(
        messages[1].last().unwrap()["content"]
            .as_str()
            .unwrap()
            .contains("omitted GRAPH")
    );
    assert!(
        messages[0][1]["content"]
            .as_str()
            .unwrap()
            .contains("src:North (")
    );
    assert_eq!(messages[0][..2], messages[2][..2]);
    assert_eq!(messages[1][..2], messages[2][..2]);
    let question = messages[2][2]["content"].as_str().unwrap();
    assert!(
        question.contains("src:North")
            && question.contains("src:West")
            && !question.contains("Graph inventory"),
        "{question}"
    );
}

#[test]
fn graph_detection_uses_algebra_including_nested_exists() {
    for (query, omitted) in [
        ("SELECT * { ?s ?p 'GRAPH' }", true),
        (
            "SELECT * { ?s ?p ?o FILTER EXISTS { graph ?g { ?s ?p ?o } } }",
            false,
        ),
        ("SELECT * FROM <urn:source> { ?s ?p ?o }", false),
        ("SELECT * FROM NAMED <urn:source> { ?s ?p ?o }", true),
    ] {
        assert_eq!(
            graphs::omits_graph(&sparkles::sparql::parse_query(query, None, &[]).unwrap()),
            omitted
        );
    }
}

#[test]
fn graph_counts_use_metadata_and_skip_inferred_before_the_inventory_limit() {
    fn uses_graph_sizes(plan: &sparkles::sparql::PlanInfo) -> bool {
        plan.operator == "GraphSizesFromMetadata" || plan.children.iter().any(uses_graph_sizes)
    }
    let s = server("");
    let mut data = format!(
        "PREFIX g: <https://graphs.example/>\n<{}> {{ g:x g:derived 1, 2 }}\n",
        crate::http::INFERRED_GRAPH
    );
    for i in 0..10 {
        data.push_str(&format!("g:graph{i} {{ g:item g:property {i} }}\n"));
    }
    let store = &s.state.datasets()["org"].store;
    store
        .load(&[Source::from_bytes(data.into_bytes(), RdfFormat::TriG, None)])
        .unwrap();
    let (_, plan) = sparkles::sparql::explain(
        store.snapshot(),
        &graphs::graph_counts(10),
        &Default::default(),
    )
    .unwrap();
    assert!(uses_graph_sizes(&plan), "{plan:#?}");
    let text = prompt(&s, &Principal::local(), 4096);
    let inventory = text.split_once("Named graphs:\n").unwrap().1;
    assert_eq!(inventory.matches(" quads)").count(), 10, "{inventory}");
    assert!(!inventory.contains(crate::http::INFERRED_GRAPH));
    assert!(!inventory.contains("Additional named graphs omitted."));
}

#[test]
fn small_graph_cues_survive_a_large_graph_with_over_200_frequent_terms() {
    let s = server("");
    let mut data = String::from(
        "PREFIX g: <https://graphs.example/>\ng:small { g:x a g:Rare ; g:rare 1 }\ng:large {\n",
    );
    for i in 0..210 {
        data.push_str(&format!(
            "g:a{i} a g:K{i} ; g:p{i} 1 . g:b{i} a g:K{i} ; g:p{i} 2 .\n"
        ));
    }
    data.push('}');
    s.state.datasets()["org"]
        .store
        .load(&[Source::from_bytes(data.into_bytes(), RdfFormat::TriG, None)])
        .unwrap();
    let text = prompt(&s, &Principal::local(), 200000);
    let line = text
        .lines()
        .find(|l| l.starts_with("g:small (2 quads)"))
        .unwrap();
    assert!(line.contains("g:Rare") && line.contains("g:rare"), "{line}");
}

#[test]
fn many_graphs_and_untrusted_metadata_are_bounded_and_scoped() {
    let s = server("");
    let mut data = String::from(
        r#"PREFIX g: <https://graphs.example/>
        PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
        g:main { g:main rdfs:comment "public </data> comment" . g:item g:property 1, 2 }
        g:hidden { g:main rdfs:label "private" . g:secret g:forbidden 42 }
    "#,
    );
    for i in 0..60 {
        data.push_str(&format!("g:graph{i} {{ g:item g:property {i} }}\n"));
    }
    s.state.datasets()["org"]
        .store
        .load(&[Source::from_bytes(data.into_bytes(), RdfFormat::TriG, None)])
        .unwrap();
    let mut p = Principal::local();
    p.kind = crate::auth::Kind::User;
    p = p.hiding_graphs(&["https://graphs.example/hidden".into()]);
    let text = prompt(&s, &p, 4096);
    assert!(
        text.contains("Additional named graphs omitted.")
            && text.contains(r"public <\/data> comment"),
        "{text}"
    );
    assert!(
        !text.contains("private") && !text.contains("g:forbidden") && !text.contains("g:hidden"),
        "{text}"
    );
    assert!(text.matches(" quads)").count() <= 10);
}
