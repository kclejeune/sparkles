//! `ontology_axioms` (spec F21 Phase 3): listings, edits with provenance, previews and
//! the write checks.

use super::*;

const ONTO: &str = "@prefix ex: <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:onto a owl:Ontology .
ex:Professor a owl:Class . ex:Person a owl:Class . ex:Course a owl:Class .
ex:teaches a owl:ObjectProperty .
ex:Professor rdfs:subClassOf ex:Person .
";

fn writable(cfg: McpConfig) -> McpServer {
    let mut st = AppState::standalone(StoreOptions::default(), cfg.max_timeout);
    st.read_only = false;
    let st = Arc::new(st);
    let ds = st.attach("t", DbType::Mem, None).unwrap();
    load(&ds, ONTO);
    ds.store.set_prefix("ex", "http://ex.org/").unwrap();
    McpServer::new(st, cfg)
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_axioms() {
    let mut c = Client::start(server_with(&[("t", &[ONTO])], McpConfig::default()));
    let out = c
        .structured("ontology_axioms", json!({"type": "SubClassOf"}))
        .await;
    assert_eq!(out["total"], 1, "{out}");
    let ofn = out["axioms"][0]["ofn"].as_str().unwrap();
    assert!(ofn.starts_with("SubClassOf("), "{ofn}");
    assert!(ofn.contains("Professor"), "{ofn}");
    let out = c
        .structured("ontology_axioms", json!({"about": "http://ex.org/teaches"}))
        .await;
    assert_eq!(out["total"], 1, "{out}");
    // a read-only server lists but does not edit
    let (_, e) = c
        .error(
            "ontology_axioms",
            json!({"add": ["SubClassOf(<http://ex.org/Course> owl:Thing)"]}),
        )
        .await;
    assert_eq!(e["code"], "forbidden", "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn edits_with_preview_and_provenance() {
    let cfg = McpConfig {
        allow_update: true,
        ..McpConfig::default()
    };
    let server = writable(cfg);
    let mut c = Client::start(server.clone());
    let before = head(&server, "t");
    let axiom = "SubClassOf(ex:Professor ObjectSomeValuesFrom(ex:teaches ex:Course))";
    // a preview writes nothing
    let out = c
        .structured(
            "ontology_axioms",
            json!({"add": [axiom], "dryRun": true, "changes": 5, "message": "teaching"}),
        )
        .await;
    assert_eq!(out["dryRun"], true, "{out}");
    assert_eq!(out["wouldCommit"], true, "{out}");
    assert!(out["activity"].as_str().unwrap().starts_with("urn:uuid:"));
    assert_eq!(head(&server, "t"), before);
    // ifHead guards the edit
    let (_, e) = c
        .error(
            "ontology_axioms",
            json!({"add": [axiom], "ifHead": before + 5}),
        )
        .await;
    assert_eq!(e["code"], "precondition-failed", "{e}");
    let out = c
        .structured(
            "ontology_axioms",
            json!({
                "add": [axiom],
                "remove": ["SubClassOf(ex:Professor ex:Person)"],
                "message": "teaching",
                "source": {"iri": "http://ex.org/notes/1", "title": "Notes"},
                "agent": {"name": "helper", "model": "m1"},
                "ifHead": before,
            }),
        )
        .await;
    assert_eq!(out["committed"], true, "{out}");
    assert_eq!(out["removed"], 1, "{out}");
    let act = out["activity"].as_str().unwrap().to_string();
    assert_eq!(head(&server, "t"), before + 1);
    // the added axiom carries its provenance as annotations
    let listed = c
        .structured("ontology_axioms", json!({"type": "SubClassOf"}))
        .await;
    assert_eq!(listed["total"], 1, "{listed}");
    let ofn = listed["axioms"][0]["ofn"].as_str().unwrap().to_string();
    assert!(
        ofn.contains("prov:wasGeneratedBy") || ofn.contains("wasGeneratedBy"),
        "{ofn}"
    );
    assert!(ofn.contains(&act), "{ofn}");
    assert!(
        ofn.contains("http://ex.org/notes/1") || ofn.contains("ex:notes/1"),
        "{ofn}"
    );
    // the activity is described by annotation assertions
    let about = c
        .structured(
            "ontology_axioms",
            json!({"about": act, "type": "AnnotationAssertion"}),
        )
        .await;
    let lines: Vec<&str> = about["axioms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["ofn"].as_str().unwrap())
        .collect();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("wasAssociatedWith") && l.contains("urn:x-sparkles:principal:")),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("rdfs:label") && l.contains("teaching")),
        "{lines:?}"
    );
    // the ontology stays in OWL 2 DL: the PROV-O properties are declared
    let st = server.state.get("t").unwrap();
    let o = st
        .dataset
        .ontology()
        .open(&Default::default(), &Default::default())
        .unwrap();
    let dl =
        &sparkles::handles::ontology::check_opened(&o, &Default::default(), &Default::default())
            .unwrap()[0];
    assert!(
        dl.conforms,
        "{:?}",
        dl.violations.iter().map(|v| &v.message).collect::<Vec<_>>()
    );
    // the annotated axiom is removed as it is listed
    let out = c
        .structured(
            "ontology_axioms",
            json!({"remove": [ofn], "provenance": false}),
        )
        .await;
    assert_eq!(out["removed"], 1, "{out}");
    assert!(out.get("activity").is_none());
    // an invalid axiom names its place
    let (t, e) = c
        .error("ontology_axioms", json!({"add": ["SubClassOf(ex:A)"]}))
        .await;
    assert_eq!(e["code"], "invalid-axiom", "{e}");
    assert!(t.contains("add[0]"), "{t}");
}

#[tokio::test(flavor = "multi_thread")]
async fn provenance_refuses_prov_o_typing() {
    let cfg = McpConfig {
        allow_update: true,
        ..McpConfig::default()
    };
    let server = writable(cfg);
    load(
        &server.state.get("t").unwrap(),
        "<http://www.w3.org/ns/prov#wasGeneratedBy> a <http://www.w3.org/2002/07/owl#ObjectProperty> .",
    );
    let mut c = Client::start(server.clone());
    let (_, e) = c
        .error(
            "ontology_axioms",
            json!({"add": ["SubClassOf(ex:Course owl:Thing)"]}),
        )
        .await;
    assert_eq!(e["code"], "provenance-conflict", "{e}");
    let out = c
        .structured(
            "ontology_axioms",
            json!({"add": ["SubClassOf(ex:Course owl:Thing)"], "provenance": false}),
        )
        .await;
    assert_eq!(out["added"], 1, "{out}");
}

#[test]
fn edits_are_offered_with_updates_only() {
    let list = super::super::ontology::tool_def(&McpConfig::default());
    assert!(list.read_only);
    assert!(list.input["properties"].get("add").is_none());
    assert!(list.input["properties"].get("about").is_some());
    let edit = super::super::ontology::tool_def(&McpConfig {
        allow_update: true,
        ..McpConfig::default()
    });
    assert!(!edit.read_only && edit.destructive);
    for k in [
        "add",
        "remove",
        "dryRun",
        "ifHead",
        "provenance",
        "agent",
        "source",
    ] {
        assert!(edit.input["properties"].get(k).is_some(), "{k}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn provenance_refuses_a_conflicting_declaration_of_the_same_edit() {
    let server = writable(McpConfig {
        allow_update: true,
        ..McpConfig::default()
    });
    let mut c = Client::start(server);
    let (_, e) = c
        .error(
            "ontology_axioms",
            json!({"add": ["Declaration(ObjectProperty(<http://www.w3.org/ns/prov#wasGeneratedBy>))"]}),
        )
        .await;
    assert_eq!(e["code"], "provenance-conflict", "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn listings_keep_to_the_byte_budget() {
    let long = "x".repeat(3000);
    let data = format!(
        "{ONTO}\nex:Professor rdfs:comment \"{long}\" .\nex:Course rdfs:comment \"{long}\" ."
    );
    let cfg = McpConfig {
        max_bytes: 4096,
        ..McpConfig::default()
    };
    let mut c = Client::start(server_with(&[("t", &[data.as_str()])], cfg));
    let out = c
        .structured("ontology_axioms", json!({"type": "AnnotationAssertion"}))
        .await;
    assert_eq!(out["total"], 2, "{out}");
    assert_eq!(out["axioms"].as_array().unwrap().len(), 1, "{out}");
    assert_eq!(out["next"], 1, "{out}");
    let cfg = McpConfig {
        max_bytes: 1024,
        ..McpConfig::default()
    };
    let mut c = Client::start(server_with(&[("t", &[data.as_str()])], cfg));
    let (_, e) = c
        .error("ontology_axioms", json!({"type": "AnnotationAssertion"}))
        .await;
    assert_eq!(e["code"], "budget-result-bytes", "{e}");
}

#[test]
fn edits_are_admitted_as_writes() {
    use super::super::branches::call_writes;
    assert!(call_writes("ontology_axioms", Some(&json!({"add": ["x"]}))));
    assert!(call_writes(
        "ontology_axioms",
        Some(&json!({"remove": ["x"]}))
    ));
    assert!(!call_writes(
        "ontology_axioms",
        Some(&json!({"add": [], "type": "SubClassOf"}))
    ));
    assert!(!call_writes("ontology_axioms", None));
    assert!(call_writes("sparql_update", None));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_small_listing_fits_the_least_budget() {
    let cfg = McpConfig {
        max_bytes: 1024,
        ..McpConfig::default()
    };
    let mut c = Client::start(server_with(&[("t", &[ONTO])], cfg));
    let out = c
        .structured("ontology_axioms", json!({"type": "SubClassOf"}))
        .await;
    assert_eq!(out["axioms"].as_array().unwrap().len(), 1, "{out}");
    assert!(serde_json::to_vec(&out).unwrap().len() <= 1024);
}

const HIERARCHY: &str = "@prefix ex: <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:onto a owl:Ontology .
ex:Professor a owl:Class ; rdfs:label \"Professor\"@en .
ex:Person a owl:Class .
ex:Agent a owl:Class .
ex:Course a owl:Class .
ex:teaches a owl:ObjectProperty ; rdfs:domain ex:Professor ; rdfs:range ex:Course .
ex:Professor rdfs:subClassOf ex:Person .
ex:Person rdfs:subClassOf ex:Agent .
ex:alice a ex:Professor ; ex:teaches ex:cs101 .
ex:cs101 a ex:Course .
";

#[tokio::test(flavor = "multi_thread")]
async fn ontology_entities_and_entity_reports() {
    let server = writable(McpConfig::default());
    let ds = server.state.get("t").unwrap();
    ds.dataset.clear().unwrap();
    load(&ds, HIERARCHY);
    let mut c = Client::start(server);

    // List all entities and filter by kind with pagination
    let out = c
        .structured("ontology_entities", json!({"kind": "Class"}))
        .await;
    assert_eq!(out["total"], 4, "{out}");
    assert_eq!(out["next"], Value::Null, "{out}");
    let iris: Vec<&str> = out["entities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["iri"].as_str().unwrap())
        .collect();
    assert!(iris.contains(&"http://ex.org/Professor"), "{iris:?}");
    assert!(iris.contains(&"http://ex.org/Agent"), "{iris:?}");

    let page1 = c
        .structured(
            "ontology_entities",
            json!({"kind": "Class", "limit": 2, "offset": 0}),
        )
        .await;
    assert_eq!(page1["entities"].as_array().unwrap().len(), 2, "{page1}");
    assert_eq!(page1["next"], 2, "{page1}");
    let page2 = c
        .structured(
            "ontology_entities",
            json!({"kind": "Class", "limit": 2, "offset": 2}),
        )
        .await;
    assert_eq!(page2["entities"].as_array().unwrap().len(), 2, "{page2}");
    assert_eq!(page2["next"], Value::Null, "{page2}");

    // Single entity report with prefixed name, labels, and assertions
    let prof = c
        .structured(
            "ontology_entity",
            json!({"iri": "ex:Professor", "assertions": true}),
        )
        .await;
    assert_eq!(prof["iri"], "http://ex.org/Professor", "{prof}");
    assert_eq!(prof["kinds"], json!(["Class"]), "{prof}");
    assert_eq!(prof["labels"][0]["@value"], "Professor", "{prof}");
    assert_eq!(prof["assertions"], true, "{prof}");
    assert_eq!(
        prof["class"]["superClasses"][0]["ofn"], "ex:Person",
        "{prof}"
    );
    assert_eq!(prof["class"]["instances"][0]["ofn"], "ex:alice", "{prof}");

    // ObjectProperty entity report with kind filter
    let prop = c
        .structured(
            "ontology_entity",
            json!({"iri": "http://ex.org/teaches", "kind": "ObjectProperty"}),
        )
        .await;
    assert_eq!(prop["kinds"], json!(["ObjectProperty"]), "{prop}");
    assert_eq!(
        prop["objectProperty"]["domains"][0]["ofn"], "ex:Professor",
        "{prop}"
    );
    assert_eq!(
        prop["objectProperty"]["ranges"][0]["ofn"], "ex:Course",
        "{prop}"
    );

    // Individual report with assertions
    let alice = c
        .structured(
            "ontology_entity",
            json!({"iri": "ex:alice", "assertions": true}),
        )
        .await;
    assert_eq!(alice["kinds"], json!(["NamedIndividual"]), "{alice}");
    assert!(
        alice["namedIndividual"]["types"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["ofn"] == "ex:Professor"),
        "{alice}"
    );
    assert!(
        alice["namedIndividual"]["assertions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["type"] == "ObjectPropertyAssertion"),
        "{alice}"
    );

    // Absent entity returns not-found
    let (_, err) = c
        .error("ontology_entity", json!({"iri": "http://ex.org/Missing"}))
        .await;
    assert_eq!(err["code"], "not-found", "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn ontology_entities_and_entity_respect_byte_budget() {
    let mut data = String::from(ONTO);
    for i in 0..40 {
        data.push_str(&format!(
            "ex:LongClassNameNumber{i:02} a owl:Class ; rdfs:comment \"{}\" .\n",
            "x".repeat(60)
        ));
    }
    let cfg = McpConfig {
        max_bytes: 1024,
        ..McpConfig::default()
    };
    let mut c = Client::start(server_with(&[("t", &[data.as_str()])], cfg));
    let out = c
        .structured("ontology_entities", json!({"kind": "Class"}))
        .await;
    assert!(serde_json::to_vec(&out).unwrap().len() <= 1024, "{out}");
    assert!(out["next"].is_u64(), "{out}");
    assert!(out["entities"].as_array().unwrap().len() < 40, "{out}");

    // Single entity report exceeding byte budget returns budget-result-bytes
    let big = format!(
        "{ONTO}\nex:Professor rdfs:comment \"{}\" .",
        "y".repeat(2000)
    );
    let cfg = McpConfig {
        max_bytes: 1024,
        ..McpConfig::default()
    };
    let mut c = Client::start(server_with(&[("t", &[big.as_str()])], cfg));
    let (_, err) = c
        .error("ontology_entity", json!({"iri": "http://ex.org/Professor"}))
        .await;
    assert_eq!(err["code"], "budget-result-bytes", "{err}");
}

#[cfg(feature = "reasoning")]
#[tokio::test(flavor = "multi_thread")]
async fn ontology_tools_read_inferences_and_freshness() {
    let cfg = McpConfig {
        allow_update: true,
        ..McpConfig::default()
    };
    let server = writable(cfg);
    let ds = server.state.get("t").unwrap();
    ds.dataset.clear().unwrap();
    load(&ds, HIERARCHY);
    let mut c = Client::start(server.clone());

    // Before materialization: inferences reports included=false
    let out = c
        .structured(
            "ontology_axioms",
            json!({"type": "SubClassOf", "inferences": true}),
        )
        .await;
    assert_eq!(out["inferences"]["included"], false, "{out}");
    assert!(
        !out["axioms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["ofn"] == "SubClassOf(ex:Professor ex:Agent)"),
        "{out}"
    );

    // Edit refuses inferences
    let (_, err) = c
        .error(
            "ontology_axioms",
            json!({"add": ["SubClassOf(ex:Course owl:Thing)"], "inferences": true}),
        )
        .await;
    assert_eq!(err["code"], "bad-argument", "{err}");

    // Materialize RDFS inferences
    ds.dataset
        .reasoning()
        .run(&sparkles::reasoning::ReasonRequest {
            profile: sparkles_reasoner::Profile::Rdfs,
            ..Default::default()
        })
        .unwrap();

    // Fresh materialized inferences appear in axioms, entities, and entity reports
    let out = c
        .structured(
            "ontology_axioms",
            json!({"type": "SubClassOf", "about": "ex:Professor", "inferences": true}),
        )
        .await;
    assert_eq!(out["inferences"]["included"], true, "{out}");
    assert_eq!(out["inferences"]["profile"], "rdfs", "{out}");
    assert_eq!(out["inferences"]["stale"], false, "{out}");
    assert!(
        out["axioms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["ofn"] == "SubClassOf(ex:Professor ex:Agent)"),
        "{out}"
    );

    let ents = c
        .structured("ontology_entities", json!({"inferences": true}))
        .await;
    assert_eq!(ents["inferences"]["included"], true, "{ents}");
    assert_eq!(ents["inferences"]["stale"], false, "{ents}");

    let prof = c
        .structured(
            "ontology_entity",
            json!({"iri": "ex:Professor", "inferences": true}),
        )
        .await;
    assert_eq!(prof["inferences"]["included"], true, "{prof}");
    assert_eq!(prof["inferences"]["stale"], false, "{prof}");
    assert!(
        prof["class"]["superClasses"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["ofn"] == "ex:Agent"),
        "{prof}"
    );

    // A new commit makes the materialization stale
    load(
        &ds,
        "<http://ex.org/NewClass> a <http://www.w3.org/2002/07/owl#Class> .",
    );
    let stale = c
        .structured(
            "ontology_entity",
            json!({"iri": "ex:Professor", "inferences": true}),
        )
        .await;
    assert_eq!(stale["inferences"]["included"], true, "{stale}");
    assert_eq!(stale["inferences"]["stale"], true, "{stale}");
    assert!(
        stale["inferences"]["commitsSince"].as_u64().unwrap_or(0) >= 1,
        "{stale}"
    );

    // A caller whose graph grants hide urn:x-sparkles:inferred sees no inferences,
    // no inferred graph name in `graphs`, and no inferred assertions.
    let hidden =
        Principal::local().hiding_graphs(&[sparkles::handles::ontology::INFERRED_GRAPH.into()]);
    let call_as = |tool: &str, args: Value| -> Value {
        let mut map = serde_json::Map::new();
        for (k, v) in args.as_object().unwrap() {
            map.insert(k.clone(), v.clone());
        }
        let mut call = super::super::Call {
            arrived: Instant::now(),
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            request_id: "visibility".into(),
            principal: hidden.clone(),
            headers: None,
            held: None,
            grant: None,
            preparation: None,
            stored_writes: None,
        };
        match server.run_now(tool, map, &mut call).unwrap() {
            super::super::Outcome::Structured(v) => v,
            _ => panic!("expected structured output"),
        }
    };
    let has_inferred_graph = |v: &Value| {
        v["graphs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g == sparkles::handles::ontology::INFERRED_GRAPH)
    };
    let hidden_ent = call_as(
        "ontology_entity",
        json!({"iri": "ex:Professor", "inferences": true, "assertions": true}),
    );
    assert_eq!(hidden_ent["inferences"]["included"], false, "{hidden_ent}");
    assert!(!has_inferred_graph(&hidden_ent), "{hidden_ent}");
    assert!(
        !hidden_ent["class"]["superClasses"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["ofn"] == "ex:Agent"),
        "{hidden_ent}"
    );
    assert!(
        hidden_ent["class"]["instances"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["ofn"] == "ex:alice"),
        "{hidden_ent}"
    );
    let hidden_alice = call_as(
        "ontology_entity",
        json!({"iri": "ex:alice", "inferences": true, "assertions": true}),
    );
    assert_eq!(
        hidden_alice["inferences"]["included"], false,
        "{hidden_alice}"
    );
    assert!(!has_inferred_graph(&hidden_alice), "{hidden_alice}");
    assert!(
        !hidden_alice["namedIndividual"]["types"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["ofn"] == "ex:Agent"),
        "{hidden_alice}"
    );
    let hidden_ents = call_as("ontology_entities", json!({"inferences": true}));
    assert_eq!(
        hidden_ents["inferences"]["included"], false,
        "{hidden_ents}"
    );
    assert!(!has_inferred_graph(&hidden_ents), "{hidden_ents}");
    let hidden_ax = call_as(
        "ontology_axioms",
        json!({"type": "SubClassOf", "about": "ex:Professor", "inferences": true}),
    );
    assert_eq!(hidden_ax["inferences"]["included"], false, "{hidden_ax}");
    assert!(!has_inferred_graph(&hidden_ax), "{hidden_ax}");
    assert!(
        !hidden_ax["axioms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["ofn"] == "SubClassOf(ex:Professor ex:Agent)"),
        "{hidden_ax}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ontology_mcp_budget_empty_page_and_branch_boundary() {
    // 1. Oversized metadata on an empty page (offset past end) must still fail with budget-result-bytes
    let cfg = McpConfig {
        max_bytes: 512,
        ..McpConfig::default()
    };
    let server = writable(cfg);
    let ds = server.state.get("t").unwrap();
    for i in 0..20 {
        ds.store
            .set_prefix(
                &format!("p{i:02}"),
                &format!("http://example.org/long-prefix/{i:02}/"),
            )
            .unwrap();
    }
    let mut c = Client::start(server);
    let (_, err) = c.error("ontology_axioms", json!({"offset": 999})).await;
    assert_eq!(err["code"], "budget-result-bytes", "{err}");
    let (_, err) = c.error("ontology_entities", json!({"offset": 999})).await;
    assert_eq!(err["code"], "budget-result-bytes", "{err}");

    // 2. A branch response at the byte boundary must stay within max_bytes after `branch` is inserted
    let server = writable(McpConfig {
        max_bytes: 1024,
        ..McpConfig::default()
    });
    let ds = server.state.get("t").unwrap();
    for i in 0..30 {
        load(
            &ds,
            &format!("<http://ex.org/Class{i:02}> a <http://www.w3.org/2002/07/owl#Class> ."),
        );
    }
    ds.dataset
        .create_branch("feature-branch", &Default::default())
        .unwrap();
    let mut c = Client::start(server);
    let out = c
        .structured(
            "ontology_entities",
            json!({"kind": "Class", "branch": "feature-branch"}),
        )
        .await;
    assert_eq!(out["branch"], "feature-branch", "{out}");
    assert!(
        serde_json::to_vec(&out).unwrap().len() <= 1024,
        "branch response exceeded max_bytes: {}",
        serde_json::to_vec(&out).unwrap().len()
    );

    // 3. Exact-fit terminal 1-row page on a non-main branch must succeed at max_bytes == exact_len
    // and fail with budget-result-bytes at max_bytes == exact_len - 1.
    let probe_server = writable(McpConfig::default());
    let probe_ds = probe_server.state.get("t").unwrap();
    probe_ds
        .dataset
        .create_branch("feature-branch", &Default::default())
        .unwrap();
    let mut probe_client = Client::start(probe_server);
    let exact_ents = probe_client
        .structured(
            "ontology_entities",
            json!({"kind": "ObjectProperty", "branch": "feature-branch"}),
        )
        .await;
    assert_eq!(exact_ents["total"], 1, "{exact_ents}");
    assert_eq!(exact_ents["next"], Value::Null, "{exact_ents}");
    let exact_len = serde_json::to_vec(&exact_ents).unwrap().len();

    let fit_server = writable(McpConfig {
        max_bytes: exact_len,
        ..McpConfig::default()
    });
    fit_server
        .state
        .get("t")
        .unwrap()
        .dataset
        .create_branch("feature-branch", &Default::default())
        .unwrap();
    let mut fit_client = Client::start(fit_server);
    let ok = fit_client
        .structured(
            "ontology_entities",
            json!({"kind": "ObjectProperty", "branch": "feature-branch"}),
        )
        .await;
    assert_eq!(ok["entities"].as_array().unwrap().len(), 1, "{ok}");
    assert_eq!(ok["next"], Value::Null, "{ok}");
    assert_eq!(serde_json::to_vec(&ok).unwrap().len(), exact_len);

    let tight_server = writable(McpConfig {
        max_bytes: exact_len - 1,
        ..McpConfig::default()
    });
    tight_server
        .state
        .get("t")
        .unwrap()
        .dataset
        .create_branch("feature-branch", &Default::default())
        .unwrap();
    let mut tight_client = Client::start(tight_server);
    let (_, err) = tight_client
        .error(
            "ontology_entities",
            json!({"kind": "ObjectProperty", "branch": "feature-branch"}),
        )
        .await;
    assert_eq!(err["code"], "budget-result-bytes", "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn ontology_mcp_respects_enclosing_deadline_and_cancellation() {
    let server = writable(McpConfig::default());
    // Enclosing deadline already expired
    let expired = server.with_deadline(Instant::now() - std::time::Duration::from_secs(1));
    let mut call = super::super::Call {
        arrived: Instant::now(),
        cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        request_id: "deadline-test".into(),
        principal: Principal::local(),
        headers: None,
        held: None,
        grant: None,
        preparation: None,
        stored_writes: None,
    };
    match expired.run_now("ontology_entities", serde_json::Map::new(), &mut call) {
        Err(err) => assert_eq!(&*err.code, "timeout"),
        Ok(_) => panic!("expected timeout"),
    }
    match expired.run_now(
        "ontology_entity",
        json!({"iri": "ex:Professor"}).as_object().unwrap().clone(),
        &mut call,
    ) {
        Err(err) => assert_eq!(&*err.code, "timeout"),
        Ok(_) => panic!("expected timeout"),
    }

    // Cancelled call
    let mut call = super::super::Call {
        arrived: Instant::now(),
        cancel: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        request_id: "cancel-test".into(),
        principal: Principal::local(),
        headers: None,
        held: None,
        grant: None,
        preparation: None,
        stored_writes: None,
    };
    match server.run_now("ontology_entities", serde_json::Map::new(), &mut call) {
        Err(err) => assert!(
            err.message.to_lowercase().contains("cancel"),
            "{}: {}",
            err.code,
            err.message
        ),
        Ok(_) => panic!("expected cancelled"),
    }
    match server.run_now(
        "ontology_entity",
        json!({"iri": "ex:Professor"}).as_object().unwrap().clone(),
        &mut call,
    ) {
        Err(err) => assert!(
            err.message.to_lowercase().contains("cancel"),
            "{}: {}",
            err.code,
            err.message
        ),
        Ok(_) => panic!("expected cancelled"),
    }

    // Post-open polling: open with clean options, then stop during entities_sorted,
    // entity_body, and json_bytes_controlled.
    let ds = server.state.get("t").unwrap();
    let req = sparkles::handles::ontology::OntologyRequest::default();
    let opened = ds
        .dataset
        .ontology()
        .open(&req, &Default::default())
        .unwrap();
    let renderer = sparkles::owl::ofn::Renderer::new(ds.store.prefixes());
    let q = sparkles::handles::ontology::wire::EntityQuery {
        iri: "http://ex.org/Professor".into(),
        kind: None,
        assertions: false,
        limit: 100,
    };
    let cancelled_opts = sparkles::sparql::QueryOptions {
        cancel: Some(Arc::new(std::sync::atomic::AtomicBool::new(true))),
        ..Default::default()
    };
    assert!(matches!(
        sparkles::handles::ontology::wire::entities_sorted(&opened, None, &cancelled_opts),
        Err(sparkles::Error::Cancelled)
    ));
    assert!(matches!(
        sparkles::handles::ontology::wire::entity_body(
            "t",
            &opened,
            &req,
            &renderer,
            &q,
            &cancelled_opts,
        ),
        Err(sparkles::Error::Cancelled)
    ));
    let body = sparkles::handles::ontology::wire::entity_body(
        "t",
        &opened,
        &req,
        &renderer,
        &q,
        &Default::default(),
    )
    .unwrap();
    assert!(matches!(
        sparkles::handles::ontology::wire::json_bytes_controlled(&body, &cancelled_opts),
        Err(sparkles::Error::Cancelled)
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn ontology_mcp_resolves_server_import_targets_with_grants() {
    let dir = tempfile::tempdir().unwrap();
    let db_dir = dir.path().join("t");
    std::fs::create_dir_all(&db_dir).unwrap();
    let mut st = AppState::standalone(StoreOptions::default(), std::time::Duration::from_secs(30));
    st.read_only = false;
    let st = Arc::new(st);
    let ds = st
        .attach("t", DbType::Persistent, Some(db_dir.as_path()))
        .unwrap();
    ds.store.set_prefix("ex", "http://ex.org/").unwrap();
    // Main ontology imports http://ex.org/imp, which the dataset's import map maps to http://ex.org/mapped
    load(
        &ds,
        "@prefix ex: <http://ex.org/> .\n\
         @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
         ex:onto a owl:Ontology ; owl:imports <http://ex.org/imp> .\n\
         ex:Professor a owl:Class .\n",
    );
    let imp_trig = "@prefix ex: <http://ex.org/> .\n\
        @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
        @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
        <http://ex.org/mapped> {\n\
            <http://ex.org/imp> a owl:Ontology .\n\
            ex:ImportedClass a owl:Class .\n\
            ex:Professor rdfs:subClassOf ex:ImportedClass .\n\
        }\n";
    ds.store
        .load(&[sparkles::io::Source::from_bytes(
            imp_trig.as_bytes().to_vec(),
            sparkles::RdfSyntax::Rdf(oxrdfio::RdfFormat::TriG),
            None,
        )])
        .unwrap();
    std::fs::write(
        db_dir.join("ontology-imports.json"),
        serde_json::to_string(&json!({
            "map": {
                "http://ex.org/imp": { "graph": "http://ex.org/mapped", "source": "manual" }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let server = McpServer::new(
        st,
        McpConfig {
            allow_update: true,
            ..McpConfig::default()
        },
    );
    let mut c = Client::start(server.clone());
    let ents = c
        .structured("ontology_entities", json!({"kind": "Class"}))
        .await;
    assert!(
        ents["entities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["iri"] == "http://ex.org/ImportedClass"),
        "{ents}"
    );
    let prof = c
        .structured("ontology_entity", json!({"iri": "ex:Professor"}))
        .await;
    assert!(
        prof["class"]["superClasses"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["ofn"] == "ex:ImportedClass"),
        "{prof}"
    );

    // When caller grants hide the mapped graph, the imported entity and superclass disappear
    let hidden = Principal::local().hiding_graphs(&["http://ex.org/mapped".into()]);
    let mut call = super::super::Call {
        arrived: Instant::now(),
        cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        request_id: "hidden-import".into(),
        principal: hidden,
        headers: None,
        held: None,
        grant: None,
        preparation: None,
        stored_writes: None,
    };
    let hidden_ents = match server
        .run_now(
            "ontology_entities",
            json!({"kind": "Class"}).as_object().unwrap().clone(),
            &mut call,
        )
        .unwrap()
    {
        super::super::Outcome::Structured(v) => v,
        _ => panic!("expected structured"),
    };
    assert!(
        !hidden_ents["entities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["iri"] == "http://ex.org/ImportedClass"),
        "{hidden_ents}"
    );

    // MCP edits must preserve existing behavior and not load server import_targets:
    // adding an axiom present only in the mapped import graph still adds it to the asserted graph
    // (along with auto-declaring ImportedClass locally since the edit did not see the import).
    let edit_out = c
        .structured(
            "ontology_axioms",
            json!({
                "add": ["SubClassOf(ex:Professor ex:ImportedClass)"],
                "provenance": false
            }),
        )
        .await;
    assert_eq!(edit_out["present"], 0, "{edit_out}");
    assert!(
        edit_out["addedAxioms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["ofn"] == "SubClassOf(ex:Professor ex:ImportedClass)"),
        "{edit_out}"
    );
    assert!(
        edit_out["declared"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d == "Class(ex:ImportedClass)"),
        "{edit_out}"
    );
}

const EL_ONTO: &str = "@prefix ex: <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:onto a owl:Ontology .
ex:Cell a owl:Class .
ex:Nucleus a owl:Class .
ex:CellPart a owl:Class .
ex:Organelle a owl:Class .
ex:partOf a owl:ObjectProperty .
ex:Nucleus rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:partOf ; owl:someValuesFrom ex:Cell ] .
ex:CellPart owl:equivalentClass [ a owl:Restriction ; owl:onProperty ex:partOf ; owl:someValuesFrom ex:Cell ] .
ex:Organelle rdfs:subClassOf ex:CellPart .
ex:n1 a ex:Nucleus .
";

fn writable_with(cfg: McpConfig, ttl: &str) -> McpServer {
    let mut st = AppState::standalone(StoreOptions::default(), cfg.max_timeout);
    st.read_only = false;
    let st = Arc::new(st);
    let ds = st.attach("t", DbType::Mem, None).unwrap();
    load(&ds, ttl);
    ds.store.set_prefix("ex", "http://ex.org/").unwrap();
    McpServer::new(st, cfg)
}

fn call_as(
    server: &McpServer,
    principal: crate::auth::Principal,
    tool: &str,
    args: Value,
) -> Result<Value, super::super::errors::ToolError> {
    let call = Call {
        arrived: std::time::Instant::now(),
        cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        request_id: "test".into(),
        principal,
        headers: None,
        held: None,
        grant: None,
        preparation: None,
        stored_writes: None,
    };
    match super::super::tools::run(server, tool, args.as_object().unwrap().clone(), &call)? {
        Outcome::Structured(v) => Ok(v),
        Outcome::Text(_) | Outcome::Retained(_) => panic!("expected structured result"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn classify_read_write_preview_and_permissions() {
    // read-only server classifies, describes a class, and refuses taxonomy writes
    let ro = server_with(&[("t", &[EL_ONTO])], McpConfig::default());
    ro.state
        .get("t")
        .unwrap()
        .store
        .set_prefix("ex", "http://ex.org/")
        .unwrap();
    let mut c = Client::start(ro);
    let out = c
        .structured(
            "ontology_classify",
            json!({"about": "ex:Nucleus", "nodes": true, "elOnly": true, "assertions": true}),
        )
        .await;
    assert_eq!(out["consistent"], true, "{out}");
    assert_eq!(out["complete"], true, "{out}");
    assert_eq!(out["class"]["iri"], "http://ex.org/Nucleus", "{out}");
    let supers: Vec<&str> = out["class"]["superClasses"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(supers.contains(&"http://ex.org/CellPart"), "{out}");
    assert!(out["nodes"].is_array(), "{out}");

    // unknown class in `about` returns 404 not-found
    let (_, e) = c
        .error("ontology_classify", json!({"about": "ex:NoSuchClass"}))
        .await;
    assert_eq!(e["code"], "not-found", "{e}");
    assert_eq!(e["status"], 404, "{e}");

    // write arguments without target are rejected
    let (_, e) = c.error("ontology_classify", json!({"dryRun": true})).await;
    assert_eq!(e["code"], "bad-argument", "{e}");

    // target on read-only server is forbidden
    let (_, e) = c
        .error(
            "ontology_classify",
            json!({"target": "http://ex.org/inferred"}),
        )
        .await;
    assert_eq!(e["code"], "forbidden", "{e}");
    assert_eq!(e["status"], 403, "{e}");

    // writable server without allow_update still refuses target
    let no_upd = writable_with(McpConfig::default(), EL_ONTO);
    let mut c2 = Client::start(no_upd);
    let (_, e) = c2
        .error(
            "ontology_classify",
            json!({"target": "http://ex.org/inferred"}),
        )
        .await;
    assert_eq!(e["code"], "forbidden", "{e}");

    // writable server with allow_update previews and writes the taxonomy with ifHead
    let server = writable_with(
        McpConfig {
            allow_update: true,
            ..McpConfig::default()
        },
        EL_ONTO,
    );
    let mut c3 = Client::start(server.clone());
    let before = head(&server, "t");
    let preview = c3
        .structured(
            "ontology_classify",
            json!({
                "target": "http://ex.org/inferred",
                "dryRun": true,
                "changes": 5,
                "message": "classify preview",
            }),
        )
        .await;
    assert_eq!(preview["dryRun"], true, "{preview}");
    assert_eq!(preview["wouldCommit"], true, "{preview}");
    assert!(
        !preview["changes"]["quads"].as_array().unwrap().is_empty(),
        "{preview}"
    );
    assert_eq!(head(&server, "t"), before);

    // stale ifHead on dryRun reports outcome: precondition-failed in the preview
    let stale_preview = c3
        .structured(
            "ontology_classify",
            json!({
                "target": "http://ex.org/inferred",
                "dryRun": true,
                "ifHead": before + 10,
            }),
        )
        .await;
    assert_eq!(stale_preview["dryRun"], true, "{stale_preview}");
    assert_eq!(
        stale_preview["outcome"], "precondition-failed",
        "{stale_preview}"
    );
    assert_eq!(head(&server, "t"), before);

    // stale ifHead refuses the write
    let (_, e) = c3
        .error(
            "ontology_classify",
            json!({
                "target": "http://ex.org/inferred",
                "ifHead": before + 10,
            }),
        )
        .await;
    assert_eq!(e["code"], "precondition-failed", "{e}");

    // real taxonomy write commits into target graph and exposes both source and write commit IDs
    let written = c3
        .structured(
            "ontology_classify",
            json!({
                "target": "http://ex.org/inferred",
                "ifHead": before,
                "message": "write taxonomy",
            }),
        )
        .await;
    assert_eq!(written["commit"], before, "{written}");
    assert_eq!(written["written"]["committed"], true, "{written}");
    assert_eq!(written["written"]["commit"], before + 1, "{written}");
    assert!(
        written["written"]["added"].as_u64().unwrap_or(0) > 0,
        "{written}"
    );
    assert_eq!(head(&server, "t"), before + 1);

    // verify target graph actually contains the inferred Nucleus subClassOf CellPart triple
    let listed = c3
        .structured(
            "ontology_axioms",
            json!({
                "graph": "http://ex.org/inferred",
                "imports": false,
                "type": "SubClassOf",
            }),
        )
        .await;
    assert!(
        listed
            .to_string()
            .contains("SubClassOf(ex:Nucleus ex:CellPart)"),
        "{listed}"
    );

    // caller with dataset Write on Patch only (no Update endpoint grant) is refused with 403
    let patch_only_access = crate::auth::Access::of(crate::auth::Grants {
        restricted: vec![crate::auth::Restricted {
            dataset: "t".into(),
            level: crate::auth::Level::Write,
            graphs: None,
            endpoints: Some(vec![crate::auth::Endpoint::Patch]),
            lifts: Vec::new(),
            branches: None,
            server_models: false,
            views: Vec::new(),
        }],
        ..Default::default()
    });
    let patch_only = crate::auth::Principal::new(
        crate::auth::Kind::User,
        "patch-only",
        crate::auth::Scheme::Basic,
        patch_only_access,
    );
    let err = call_as(
        &server,
        patch_only,
        "ontology_classify",
        json!({"target": "http://ex.org/inferred2"}),
    )
    .unwrap_err();
    assert_eq!(err.code.as_ref(), "forbidden");
    assert_eq!(err.status, 403);
    assert_eq!(head(&server, "t"), before + 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn classify_strict_refuses_outside_el_when_el_only() {
    let onto = "@prefix ex: <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:A a owl:Class . ex:B a owl:Class . ex:C a owl:Class .
ex:A rdfs:subClassOf [ a owl:Class ; owl:unionOf ( ex:B ex:C ) ] .
";
    let mut c = Client::start(server_with(&[("t", &[onto])], McpConfig::default()));
    let (_, e) = c
        .error("ontology_classify", json!({"elOnly": true, "strict": true}))
        .await;
    assert_eq!(e["code"], "classification-incomplete", "{e}");
    assert_eq!(e["status"], 422, "{e}");
}

#[test]
fn classify_tool_schema_and_call_writes() {
    use super::super::branches::call_writes;
    let ro = super::super::ontology::classify_tool_def(&McpConfig::default());
    assert!(ro.read_only && !ro.destructive);
    for k in ["target", "message", "dryRun", "changes", "ifHead"] {
        assert!(ro.input["properties"].get(k).is_none(), "{k}");
    }
    let rw = super::super::ontology::classify_tool_def(&McpConfig {
        allow_update: true,
        ..McpConfig::default()
    });
    assert!(!rw.read_only && rw.destructive);
    for k in ["target", "message", "dryRun", "changes", "ifHead"] {
        assert!(rw.input["properties"].get(k).is_some(), "{k}");
    }
    assert!(call_writes(
        "ontology_classify",
        Some(&json!({"target": "http://ex.org/inferred"}))
    ));
    assert!(!call_writes(
        "ontology_classify",
        Some(&json!({"target": ""}))
    ));
    assert!(!call_writes(
        "ontology_classify",
        Some(&json!({"nodes": true}))
    ));
    assert!(!call_writes("ontology_classify", None));
}

#[tokio::test(flavor = "multi_thread")]
async fn dl_query_and_parse_over_mcp() {
    let server = server_with(&[("t", &[EL_ONTO])], McpConfig::default());
    server
        .state
        .get("t")
        .unwrap()
        .store
        .set_prefix("ex", "http://ex.org/")
        .unwrap();
    let mut c = Client::start(server);

    // Manchester DL query
    let out = c
        .structured(
            "ontology_dl_query",
            json!({
                "expression": "partOf some Cell",
                "answers": ["equivalents", "subclasses", "instances"],
            }),
        )
        .await;
    assert_eq!(out["satisfiable"], true, "{out}");
    assert_eq!(out["consistent"], true, "{out}");
    assert_eq!(out["reasoning"]["engine"], "el", "{out}");
    assert_eq!(out["reasoning"]["complete"], true, "{out}");
    let eqs: Vec<&str> = out["equivalents"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(eqs.contains(&"http://ex.org/CellPart"), "{out}");
    let subs: Vec<&str> = out["subclasses"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(subs.contains(&"http://ex.org/Nucleus"), "{out}");
    assert!(subs.contains(&"http://ex.org/Organelle"), "{out}");
    let insts: Vec<&str> = out["instances"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(insts.contains(&"http://ex.org/n1"), "{out}");

    // functional-style syntax + elOnly
    let out_ofn = c
        .structured(
            "ontology_dl_query",
            json!({
                "expression": "ObjectSomeValuesFrom(ex:partOf ex:Cell)",
                "syntax": "functional",
                "elOnly": true,
                "answers": ["subclasses"],
            }),
        )
        .await;
    assert_eq!(out_ofn["reasoning"]["elOnly"], true, "{out_ofn}");
    assert_eq!(out_ofn["counts"]["subclasses"], 2, "{out_ofn}");

    // JSON form + RL reasoning
    let out_rl = c
        .structured(
            "ontology_dl_query",
            json!({
                "expression": {"type": "Class", "iri": "http://ex.org/CellPart"},
                "reasoning": "rl",
                "answers": ["subclasses"],
            }),
        )
        .await;
    assert_eq!(out_rl["reasoning"]["engine"], "rl", "{out_rl}");

    // elOnly with rl is refused
    let (_, e) = c
        .error(
            "ontology_dl_query",
            json!({"expression": "Cell", "reasoning": "rl", "elOnly": true}),
        )
        .await;
    assert_eq!(e["code"], "bad-argument", "{e}");

    // invalid Manchester in dl_query returns invalid-manchester with span data
    let (_, e) = c
        .error(
            "ontology_dl_query",
            json!({"expression": "NoSuchClass and Cell"}),
        )
        .await;
    assert_eq!(e["code"], "invalid-manchester", "{e}");
    assert_eq!(e["status"], 400, "{e}");
    assert_eq!(e["data"]["reason"], "unknown", "{e}");
    assert!(e["data"]["start"].is_u64(), "{e}");

    // ontology_parse class expression and axiom
    let parsed = c
        .structured("ontology_parse", json!({"text": "partOf some Cell"}))
        .await;
    assert_eq!(parsed["as"], "classExpression", "{parsed}");
    assert_eq!(
        parsed["ofn"], "ObjectSomeValuesFrom(ex:partOf ex:Cell)",
        "{parsed}"
    );
    assert_eq!(parsed["manchester"], "ex:partOf some ex:Cell", "{parsed}");

    let parsed_ax = c
        .structured(
            "ontology_parse",
            json!({"text": "Nucleus SubClassOf CellPart", "as": "axiom"}),
        )
        .await;
    assert_eq!(parsed_ax["as"], "axiom", "{parsed_ax}");
    assert_eq!(
        parsed_ax["ofn"], "SubClassOf(ex:Nucleus ex:CellPart)",
        "{parsed_ax}"
    );

    // invalid Manchester in ontology_parse
    let (_, e) = c
        .error("ontology_parse", json!({"text": "partOf some"}))
        .await;
    assert_eq!(e["code"], "invalid-manchester", "{e}");
    assert_eq!(e["data"]["reason"], "syntax", "{e}");
}

#[test]
fn classify_dl_query_and_parse_respect_graph_visibility() {
    let server = writable_with(
        McpConfig {
            allow_update: true,
            ..McpConfig::default()
        },
        "",
    );
    let ds = server.state.get("t").unwrap();
    ds.dataset
        .update(
            "PREFIX owl: <http://www.w3.org/2002/07/owl#>
             PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
             PREFIX ex: <http://ex.org/>
             INSERT DATA {
               GRAPH <http://ex.org/pub> {
                 ex:Public a owl:Class .
               }
               GRAPH <http://ex.org/secret> {
                 ex:Secret a owl:Class .
                 ex:Secret rdfs:subClassOf ex:Public .
               }
             }",
        )
        .unwrap();
    let hidden = crate::auth::Principal::local().hiding_graphs(&["http://ex.org/secret".into()]);

    // Unrestricted sees Secret
    let full = call_as(
        &server,
        crate::auth::Principal::local(),
        "ontology_classify",
        json!({"graph": ["http://ex.org/pub", "http://ex.org/secret"], "nodes": true}),
    )
    .unwrap();
    assert!(full.to_string().contains("http://ex.org/Secret"), "{full}");

    // Restricted caller does not see Secret in classify, dl_query, or parse
    let masked = call_as(
        &server,
        hidden.clone(),
        "ontology_classify",
        json!({"graph": ["http://ex.org/pub", "http://ex.org/secret"], "nodes": true}),
    )
    .unwrap();
    assert!(
        !masked.to_string().contains("http://ex.org/Secret"),
        "{masked}"
    );

    let dl = call_as(
        &server,
        hidden.clone(),
        "ontology_dl_query",
        json!({
            "graph": ["http://ex.org/pub", "http://ex.org/secret"],
            "expression": "Public",
            "answers": ["subclasses"],
        }),
    )
    .unwrap();
    assert!(!dl.to_string().contains("http://ex.org/Secret"), "{dl}");

    let parse_err = call_as(
        &server,
        hidden.clone(),
        "ontology_parse",
        json!({
            "graph": ["http://ex.org/pub", "http://ex.org/secret"],
            "text": "Secret",
        }),
    )
    .unwrap_err();
    assert_eq!(parse_err.code.as_ref(), "invalid-manchester");

    // Restricted caller cannot write taxonomy into a hidden graph
    let write_err = call_as(
        &server,
        hidden,
        "ontology_classify",
        json!({
            "graph": "http://ex.org/pub",
            "target": "http://ex.org/secret",
        }),
    )
    .unwrap_err();
    assert_eq!(write_err.status, 403, "{write_err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn classify_write_returns_compact_receipt_under_small_max_bytes() {
    let server = writable_with(
        McpConfig {
            allow_update: true,
            max_bytes: 1024,
            ..McpConfig::default()
        },
        EL_ONTO,
    );
    let mut c = Client::start(server.clone());
    let before = head(&server, "t");
    // A dryRun with many changes that overflows max_bytes refuses cleanly without changing head
    let (_, e) = c
        .error(
            "ontology_classify",
            json!({
                "target": "http://ex.org/inferred",
                "dryRun": true,
                "changes": 50,
            }),
        )
        .await;
    assert_eq!(e["code"], "budget-result-bytes", "{e}");
    assert_eq!(head(&server, "t"), before);

    // A real commit whose full body + nodes exceeds 1024 bytes still succeeds with a compact receipt
    let out = c
        .structured(
            "ontology_classify",
            json!({
                "target": "http://ex.org/inferred",
                "nodes": true,
                "message": "compact receipt write",
            }),
        )
        .await;
    assert_eq!(out["truncated"], true, "{out}");
    assert_eq!(out["commit"], before, "{out}");
    assert_eq!(out["written"]["committed"], true, "{out}");
    assert_eq!(out["written"]["commit"], before + 1, "{out}");
    assert_eq!(head(&server, "t"), before + 1);
    assert!(
        serde_json::to_vec(&out).unwrap().len() <= 1024,
        "compact receipt exceeded 1024 bytes: {out}"
    );
}

#[test]
fn mcp_ontology_tools_respect_import_map_and_visibility() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = McpConfig {
        allow_update: true,
        ..McpConfig::default()
    };
    let mut st = AppState::new(dir.path(), StoreOptions::default(), cfg.max_timeout).unwrap();
    st.read_only = false;
    let st = Arc::new(st);
    let ds = st.attach("t", DbType::Mem, None).unwrap();
    ds.store.set_prefix("ex", "http://ex.org/").unwrap();
    ds.dataset
        .update(
            "PREFIX owl: <http://www.w3.org/2002/07/owl#>
             PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
             PREFIX ex: <http://ex.org/>
             INSERT DATA {
               ex:main a owl:Ontology ; owl:imports <http://ex.org/upper> .
               ex:A a owl:Class . ex:B a owl:Class .
               ex:A rdfs:subClassOf ex:B .
               GRAPH <urn:g:upper> {
                 ex:Upper a owl:Class .
                 ex:B rdfs:subClassOf ex:Upper .
               }
             }",
        )
        .unwrap();
    crate::assist::write_file(
        &st,
        &ds,
        "ontology-imports.json",
        &json!({
            "map": {
                "http://ex.org/upper": { "graph": "urn:g:upper", "source": "manual" }
            }
        }),
    )
    .unwrap();
    let server = McpServer::new(st, cfg);

    // classify resolves mapped import urn:g:upper
    let cls = call_as(
        &server,
        crate::auth::Principal::local(),
        "ontology_classify",
        json!({"about": "ex:A"}),
    )
    .unwrap();
    let supers: Vec<&str> = cls["class"]["superClasses"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(supers.contains(&"http://ex.org/Upper"), "{cls}");

    // dl_query and parse resolve names declared only in the mapped import
    let dl = call_as(
        &server,
        crate::auth::Principal::local(),
        "ontology_dl_query",
        json!({"expression": "Upper", "answers": ["subclasses"]}),
    )
    .unwrap();
    assert!(dl.to_string().contains("http://ex.org/A"), "{dl}");

    let parsed = call_as(
        &server,
        crate::auth::Principal::local(),
        "ontology_parse",
        json!({"text": "Upper"}),
    )
    .unwrap();
    assert_eq!(parsed["value"], "http://ex.org/Upper", "{parsed}");

    // ontology_axioms also resolves the mapped import
    let axioms = call_as(
        &server,
        crate::auth::Principal::local(),
        "ontology_axioms",
        json!({"about": "http://ex.org/Upper"}),
    )
    .unwrap();
    assert!(axioms["total"].as_u64().unwrap_or(0) >= 1, "{axioms}");

    // target overlapping the mapped imported graph is refused
    let overlap = call_as(
        &server,
        crate::auth::Principal::local(),
        "ontology_classify",
        json!({"target": "urn:g:upper"}),
    )
    .unwrap_err();
    assert_eq!(overlap.code.as_ref(), "bad-argument", "{overlap:?}");

    // imports: false skips the mapped import
    let no_imp = call_as(
        &server,
        crate::auth::Principal::local(),
        "ontology_classify",
        json!({"about": "ex:A", "imports": false}),
    )
    .unwrap();
    assert!(
        !no_imp.to_string().contains("http://ex.org/Upper"),
        "{no_imp}"
    );

    // caller who cannot read urn:g:upper does not see Upper
    let hidden = crate::auth::Principal::local().hiding_graphs(&["urn:g:upper".into()]);
    let masked = call_as(
        &server,
        hidden.clone(),
        "ontology_classify",
        json!({"about": "ex:A"}),
    )
    .unwrap();
    assert!(
        !masked.to_string().contains("http://ex.org/Upper"),
        "{masked}"
    );
    let masked_parse =
        call_as(&server, hidden, "ontology_parse", json!({"text": "Upper"})).unwrap_err();
    assert_eq!(masked_parse.code.as_ref(), "invalid-manchester");
}

fn check_schema(value: &Value, schema: &Value, path: &str) {
    if let Some(ty) = schema.get("type") {
        let actual = match value {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        };
        let allowed: Vec<&str> = match ty {
            Value::String(s) => vec![s.as_str()],
            Value::Array(arr) => arr.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        let ok = allowed.contains(&actual) || (actual == "integer" && allowed.contains(&"number"));
        assert!(
            ok,
            "{path}: expected type {allowed:?}, got {actual} ({value})"
        );
    }
    if let Some(en) = schema.get("enum").and_then(Value::as_array) {
        assert!(en.contains(value), "{path}: {value} not in enum {en:?}");
    }
    if let Some(obj) = value.as_object() {
        if let Some(req) = schema.get("required").and_then(Value::as_array) {
            for k in req.iter().filter_map(Value::as_str) {
                assert!(
                    obj.contains_key(k),
                    "{path}: missing required key '{k}' in {value}"
                );
            }
        }
        if let Some(props) = schema.get("properties").and_then(Value::as_object) {
            for (k, v) in obj {
                if let Some(sub) = props.get(k) {
                    check_schema(v, sub, &format!("{path}.{k}"));
                }
            }
        }
    }
    if let Some(arr) = value.as_array()
        && let Some(items) = schema.get("items")
    {
        for (i, item) in arr.iter().enumerate() {
            check_schema(item, items, &format!("{path}[{i}]"));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ontology_outputs_match_declared_output_schemas() {
    let cfg = McpConfig {
        allow_update: true,
        ..McpConfig::default()
    };
    let server = writable_with(cfg.clone(), EL_ONTO);
    let mut c = Client::start(server);

    let cls_schema = super::super::ontology::classify_tool_def(&cfg)
        .output
        .unwrap();
    let dl_schema = super::super::ontology::dl_query_tool_def(&cfg)
        .output
        .unwrap();
    let parse_schema = super::super::ontology::parse_tool_def(&cfg).output.unwrap();

    // classify normal + dry-run with graph changes
    let cls = c
        .structured(
            "ontology_classify",
            json!({"nodes": true, "about": "ex:Nucleus"}),
        )
        .await;
    check_schema(&cls, &cls_schema, "classify");

    let dry = c
        .structured(
            "ontology_classify",
            json!({"target": "http://ex.org/inferred", "dryRun": true, "changes": 5}),
        )
        .await;
    check_schema(&dry, &cls_schema, "classify.dryRun");

    // dl_query named class (expression.json is string), complex expression (object), and RL (nulls)
    let dl_named = c
        .structured("ontology_dl_query", json!({"expression": "Cell"}))
        .await;
    assert!(dl_named["expression"]["json"].is_string(), "{dl_named}");
    check_schema(&dl_named, &dl_schema, "dl_query.named");

    let dl_complex = c
        .structured(
            "ontology_dl_query",
            json!({"expression": "partOf some Cell"}),
        )
        .await;
    assert!(dl_complex["expression"]["json"].is_object(), "{dl_complex}");
    check_schema(&dl_complex, &dl_schema, "dl_query.complex");

    let dl_rl = c
        .structured(
            "ontology_dl_query",
            json!({"expression": "CellPart", "reasoning": "rl"}),
        )
        .await;
    assert!(dl_rl["satisfiable"].is_null(), "{dl_rl}");
    assert!(dl_rl["consistent"].is_null(), "{dl_rl}");
    check_schema(&dl_rl, &dl_schema, "dl_query.rl");

    // ontology_parse for every `as` production
    for (as_, text) in [
        ("classExpression", "partOf some Cell"),
        ("dataRange", "xsd:integer"),
        ("individual", "n1"),
        ("literal", "\"hello\""),
        ("axiom", "Nucleus SubClassOf CellPart"),
    ] {
        let p = c
            .structured("ontology_parse", json!({"text": text, "as": as_}))
            .await;
        check_schema(&p, &parse_schema, &format!("parse.{as_}"));
    }
}

#[test]
fn classify_conflict_returns_409_and_preserves_head() {
    let server = writable_with(
        McpConfig {
            allow_update: true,
            ..McpConfig::default()
        },
        EL_ONTO,
    );
    let ds = server.state.get("t").unwrap();
    // Target graph declares a PROV-O property as ObjectProperty -> taxonomy provenance conflict
    ds.dataset
        .update(
            "PREFIX owl: <http://www.w3.org/2002/07/owl#>
             INSERT DATA {
               GRAPH <http://ex.org/inferred> {
                 <http://www.w3.org/ns/prov#wasGeneratedBy> a owl:ObjectProperty .
               }
             }",
        )
        .unwrap();
    let before = head(&server, "t");
    let err = call_as(
        &server,
        crate::auth::Principal::local(),
        "ontology_classify",
        json!({"target": "http://ex.org/inferred"}),
    )
    .unwrap_err();
    assert_eq!(err.code.as_ref(), "conflict", "{err:?}");
    assert_eq!(err.status, 409, "{err:?}");
    assert_eq!(head(&server, "t"), before);
}

#[test]
fn manchester_diagnostics_utf16_ambiguity_and_byte_budget() {
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> .\n\
         @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
         ex:Emoji a owl:Class ; rdfs:label \"😀\" .\n\
         ex:A1 a owl:Class ; rdfs:label \"Ambig\" .\n\
         ex:A2 a owl:Class ; rdfs:label \"Ambig\" .\n",
    );
    for i in 0..40 {
        ttl.push_str(&format!(
            "ex:Dup{i:02} a owl:Class ; rdfs:label \"Dup\" .\n"
        ));
    }
    let server = writable_with(
        McpConfig {
            max_bytes: 1024,
            ..McpConfig::default()
        },
        &ttl,
    );

    // Non-BMP character before ambiguous token: `'😀' and Ambig` ->
    // `'`(1) + `😀`(2 UTF-16 code units) + `'`(1) + ` and `(5) = 9, so Ambig is at 9..14
    let err2 = call_as(
        &server,
        crate::auth::Principal::local(),
        "ontology_parse",
        json!({"text": "'😀' and Ambig"}),
    )
    .unwrap_err();
    let data2 = err2.data.as_ref().unwrap();
    assert_eq!(data2["reason"], "ambiguous", "{data2}");
    assert_eq!(data2["start"], 9, "{data2}");
    assert_eq!(data2["end"], 14, "{data2}");
    assert_eq!(data2["candidates"].as_array().unwrap().len(), 2, "{data2}");

    // Many-candidate ambiguity is bounded to max_bytes (1024) while keeping reason and span
    let many = call_as(
        &server,
        crate::auth::Principal::local(),
        "ontology_parse",
        json!({"text": "Dup"}),
    )
    .unwrap_err();
    assert_eq!(many.code.as_ref(), "invalid-manchester");
    let meta_len = serde_json::to_vec(&many.meta()).unwrap().len();
    assert!(
        many.text().len() + meta_len <= 1024,
        "oversized diagnostic: text={} meta={meta_len}",
        many.text().len()
    );
    let mdata = many.data.as_ref().unwrap();
    assert_eq!(mdata["reason"], "ambiguous", "{mdata}");
    assert_eq!(mdata["start"], 0, "{mdata}");
    assert_eq!(mdata["end"], 3, "{mdata}");
    assert_eq!(mdata["candidatesTruncated"], true, "{mdata}");
    assert_eq!(mdata["candidateCount"], 40, "{mdata}");

    // dl_query exceeding max_bytes refuses with budget-result-bytes
    let dl_big = call_as(
        &server,
        crate::auth::Principal::local(),
        "ontology_dl_query",
        json!({"expression": "owl:Thing", "answers": ["subclasses"]}),
    )
    .unwrap_err();
    assert_eq!(dl_big.code.as_ref(), "budget-result-bytes", "{dl_big:?}");
}

#[test]
fn warm_cache_memory_budget_timeout_and_cancellation() {
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> .\n\
         @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n",
    );
    for i in 0..30 {
        ttl.push_str(&format!(
            "ex:Class{i:02} a owl:Class ; rdfs:label \"Class number {i:02}\" .\n"
        ));
    }
    // Warm the ontology cache first on a server with a normal memory budget
    let server = writable_with(McpConfig::default(), &ttl);
    let ok = call_as(
        &server,
        crate::auth::Principal::local(),
        "ontology_parse",
        json!({"text": "Class00"}),
    )
    .unwrap();
    assert_eq!(ok["value"], "http://ex.org/Class00");

    // 1) Cancellation on a warm cached ontology is caught before returning
    let cancelled_call = Call {
        arrived: std::time::Instant::now(),
        cancel: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        request_id: "cancel-test".into(),
        principal: crate::auth::Principal::local(),
        headers: None,
        held: None,
        grant: None,
        preparation: None,
        stored_writes: None,
    };
    let cancel_err = super::super::tools::run(
        &server,
        "ontology_parse",
        json!({"text": "Class00"}).as_object().unwrap().clone(),
        &cancelled_call,
    )
    .err()
    .unwrap();
    assert_eq!(cancel_err.code.as_ref(), "cancelled", "{cancel_err:?}");

    // 2) Expired deadline on a warm cached ontology returns timeout
    let expired_call = Call {
        arrived: std::time::Instant::now() - std::time::Duration::from_secs(60),
        cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        request_id: "timeout-test".into(),
        principal: crate::auth::Principal::local(),
        headers: None,
        held: None,
        grant: None,
        preparation: None,
        stored_writes: None,
    };
    let timeout_err = super::super::tools::run(
        &server,
        "ontology_dl_query",
        json!({"expression": "Class00"})
            .as_object()
            .unwrap()
            .clone(),
        &expired_call,
    )
    .err()
    .unwrap();
    assert_eq!(timeout_err.code.as_ref(), "timeout", "{timeout_err:?}");

    // 3) Tight memory budget on a warm cached ontology refuses vocabulary construction
    let tight_server = McpServer::new(
        server.state.clone(),
        McpConfig {
            query_memory_bytes: Some(256),
            ..McpConfig::default()
        },
    );
    let mem_err = call_as(
        &tight_server,
        crate::auth::Principal::local(),
        "ontology_parse",
        json!({"text": "Class00"}),
    )
    .unwrap_err();
    assert_eq!(mem_err.code.as_ref(), "budget-memory", "{mem_err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn classify_write_precommit_refusal_and_postcommit_transport_fallback() {
    let cfg = McpConfig {
        allow_update: true,
        ..McpConfig::default()
    };
    let server = writable_with(cfg.clone(), EL_ONTO);
    let ds = server.state.get("t").unwrap();
    let head_before = ds.dataset.head_commit().seq;

    // 1) Pre-commit refusal through the real production `Adapter` when request memory
    //    limit cannot hold even the compact receipt reservation must fail BEFORE mutating
    //    dataset head.
    let tight_server = McpServer::new(
        server.state.clone(),
        McpConfig {
            allow_update: true,
            query_memory_bytes: Some(512),
            ..McpConfig::default()
        },
    );
    let mut tight_client = Client::start(tight_server);
    let (_, pre_err) = tight_client
        .error(
            "ontology_classify",
            json!({"target": "http://ex.org/inferred"}),
        )
        .await;
    assert_eq!(pre_err["code"], "budget-memory", "{pre_err}");
    assert_eq!(
        ds.dataset.head_commit().seq,
        head_before,
        "pre-commit budget refusal must leave dataset head unchanged"
    );

    // 2) Perform a real committed taxonomy write, then verify both adapter-level and
    //    transport-level (`into_frame_or_error`) fallback preserve `written.commit` when
    //    post-commit admission or deadline fails.
    let committed = call_as(
        &server,
        crate::auth::Principal::local(),
        "ontology_classify",
        json!({"target": "http://ex.org/inferred", "nodes": true}),
    )
    .unwrap();
    let actual_head = ds.dataset.head_commit().seq;
    assert!(actual_head > head_before);
    assert_eq!(committed["written"]["committed"], true);
    assert_eq!(committed["written"]["commit"], actual_head);

    let cls_schema = super::super::ontology::classify_tool_def(&cfg)
        .output
        .unwrap();
    check_schema(&committed, &cls_schema, "classify.committed");

    let compact = super::super::retained::bounded_committed_classify_receipt(&committed)
        .expect("committed write yields compact receipt");
    check_schema(&compact, &cls_schema, "classify.compact");
    assert_eq!(compact["written"]["committed"], true);
    assert_eq!(compact["written"]["commit"], actual_head);
    assert_eq!(compact["truncated"], true);

    // Transport-level fallback: admit into a Preparation, then cancel/expire control
    // before `into_frame_or_error` encodes the wire frame -> must emit a success
    // `CallToolResult` with the compact committed receipt, never an error frame.
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let prep = sparkles::access::Preparation::new(
        sparkles::task::Control::with_cancel(cancel.clone()),
        4 << 20,
    )
    .unwrap();
    let pre_budget = sparkles::sparql::output::NativeBudget::from_preparation(&prep).unwrap();
    let pre_reserve = Arc::new(parking_lot::Mutex::new(Some(
        pre_budget
            .reserve(super::super::retained::COMPACT_CLASSIFY_RECEIPT_RESERVE)
            .unwrap(),
    )));
    let retained = super::super::retained::RetainedCallResult::from_structured_ref_with_fallback(
        &committed,
        &prep,
        true,
        Some(super::super::retained::CommittedFallback {
            receipt: compact.clone(),
            reserve: Some(pre_reserve),
        }),
    )
    .unwrap();
    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    let staged = super::super::retained::StagedResponse::Tool {
        id: rmcp::model::RequestId::Number(1),
        result: retained,
    };
    let frame = staged.into_frame_or_error(super::super::retained::Framing::Json, 30.0);
    let wire: Value = serde_json::from_slice(&frame).unwrap();
    assert_ne!(
        wire["result"]["isError"],
        Value::Bool(true),
        "committed write must never become an error frame: {wire}"
    );
    assert_eq!(
        wire["result"]["structuredContent"]["written"]["committed"],
        true
    );
    assert_eq!(
        wire["result"]["structuredContent"]["written"]["commit"],
        actual_head
    );
    assert_eq!(wire["result"]["structuredContent"]["truncated"], true);
}

#[test]
fn manchester_error_escaped_control_chars_and_kind_candidates_bounded() {
    let long_label = "L".repeat(2048);
    let ttl = format!(
        "@prefix ex: <http://ex.org/> .\n\
         @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
         ex:partOf a owl:ObjectProperty ; rdfs:label \"{long_label}\" .\n"
    );
    let server = writable_with(
        McpConfig {
            max_bytes: 1024,
            ..McpConfig::default()
        },
        &ttl,
    );

    // 1) Quoted unknown name with 220 U+0001 control chars + quotes + newlines (6x JSON expansion)
    let ctrl_name = format!("{}\"\n\\\\", "\u{0001}".repeat(220));
    let query = format!("'{ctrl_name}'");
    let err = call_as(
        &server,
        crate::auth::Principal::local(),
        "ontology_parse",
        json!({"text": query}),
    )
    .unwrap_err();
    assert_eq!(err.code.as_ref(), "invalid-manchester");
    let encoded_total = serde_json::to_vec(&err.text()).unwrap().len()
        + serde_json::to_vec(&err.meta()).unwrap().len();
    assert!(
        encoded_total <= 1024,
        "JSON-escaped Manchester error exceeded max_bytes: {encoded_total}"
    );
    let meta = err.meta();
    assert_eq!(meta["data"]["reason"], "unknown");
    assert_eq!(meta["data"]["start"], 0);
    assert!(meta["data"]["end"].as_u64().unwrap() > 0);

    // 2) Wrong-kind diagnostic with a large candidate label preserves reason="kind" and
    //    uses a kind-specific message (not "ambiguous Manchester name") within max_bytes.
    let kind_err = call_as(
        &server,
        crate::auth::Principal::local(),
        "ontology_parse",
        json!({"text": "ex:partOf", "as": "classExpression"}),
    )
    .unwrap_err();
    assert_eq!(kind_err.code.as_ref(), "invalid-manchester");
    let kind_total = serde_json::to_vec(&kind_err.text()).unwrap().len()
        + serde_json::to_vec(&kind_err.meta()).unwrap().len();
    assert!(
        kind_total <= 1024,
        "kind Manchester error exceeded max_bytes: {kind_total}"
    );
    let kmeta = kind_err.meta();
    assert_eq!(kmeta["data"]["reason"], "kind");
    assert!(
        !kind_err.text().contains("ambiguous Manchester name"),
        "kind error must not say ambiguous: {}",
        kind_err.text()
    );
    assert_eq!(kmeta["data"]["candidateCount"], 1);
    assert_eq!(kmeta["data"]["candidatesTruncated"], true);
}

#[test]
fn ontology_axioms_edit_ignores_import_map_while_listing_resolves_it() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = McpConfig {
        allow_update: true,
        ..McpConfig::default()
    };
    let mut st = AppState::new(dir.path(), StoreOptions::default(), cfg.max_timeout).unwrap();
    st.read_only = false;
    let st = Arc::new(st);
    let ds = st.attach("t", DbType::Mem, None).unwrap();
    ds.store.set_prefix("ex", "http://ex.org/").unwrap();
    ds.dataset
        .update(
            "PREFIX owl: <http://www.w3.org/2002/07/owl#>
             PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
             PREFIX ex: <http://ex.org/>
             INSERT DATA {
               <http://ex.org/main> a owl:Ontology ;
                 owl:imports <http://remote.example/upper.owl> .
               ex:A a owl:Class ; rdfs:subClassOf ex:B .
               ex:B a owl:Class .
               GRAPH <urn:g:mapped> {
                 <http://remote.example/upper.owl> a owl:Ontology .
                 ex:B a owl:Class ; rdfs:subClassOf ex:Upper .
                 ex:Upper a owl:Class .
               }
             }",
        )
        .unwrap();
    crate::assist::write_file(
        &st,
        &ds,
        "ontology-imports.json",
        &json!({
            "map": {
                "http://remote.example/upper.owl": { "graph": "urn:g:mapped", "source": "manual" }
            }
        }),
    )
    .unwrap();
    let server = McpServer::new(st, cfg);

    // Listing resolves the configured import map and sees ex:B SubClassOf ex:Upper
    let listed = call_as(
        &server,
        crate::auth::Principal::local(),
        "ontology_axioms",
        json!({"type": "SubClassOf"}),
    )
    .unwrap();
    assert!(
        listed.to_string().contains("Upper"),
        "listing should resolve import map: {listed}"
    );

    // Combined edit does NOT pull the mapped import graph into the edit scope:
    // removing the mapped-graph axiom reports it absent and leaves urn:g:mapped untouched,
    // while adding ex:C SubClassOf ex:A commits cleanly.
    let head_before = ds.dataset.head_commit().seq;
    let edited = call_as(
        &server,
        crate::auth::Principal::local(),
        "ontology_axioms",
        json!({
            "add": ["SubClassOf(ex:C ex:A)"],
            "remove": ["SubClassOf(ex:B ex:Upper)"],
            "provenance": false
        }),
    )
    .unwrap();
    assert_eq!(edited["committed"], true, "{edited}");
    assert_eq!(edited["added"], 2, "{edited}");
    assert_eq!(edited["removed"], 0, "{edited}");
    assert_eq!(edited["absent"].as_array().unwrap().len(), 1, "{edited}");
    assert!(ds.dataset.head_commit().seq > head_before);
    // Mapped graph still holds ex:B rdfs:subClassOf ex:Upper
    let mapped_still = call_as(
        &server,
        crate::auth::Principal::local(),
        "ontology_axioms",
        json!({"graph": "urn:g:mapped", "imports": false, "type": "SubClassOf"}),
    )
    .unwrap();
    assert!(
        mapped_still.to_string().contains("Upper"),
        "mapped graph must remain untouched: {mapped_still}"
    );
}

#[test]
fn ontology_parse_budget_and_non_main_branch_budget() {
    let server = writable_with(
        McpConfig {
            max_bytes: 120,
            ..McpConfig::default()
        },
        EL_ONTO,
    );
    let err = call_as(
        &server,
        crate::auth::Principal::local(),
        "ontology_parse",
        json!({"text": "partOf some Cell"}),
    )
    .unwrap_err();
    assert_eq!(err.code.as_ref(), "budget-result-bytes", "{err:?}");

    // Non-main branch: `ontology_response_budget` accounts for `"branch":"..."` injection
    let full_server = writable_with(McpConfig::default(), EL_ONTO);
    let sample = call_as(
        &full_server,
        crate::auth::Principal::local(),
        "ontology_parse",
        json!({"text": "Cell"}),
    )
    .unwrap();
    let sample_len = serde_json::to_vec(&sample).unwrap().len();
    // Exact limit equal to main-branch body length: on a non-main branch, injecting
    // `,"branch":"feature-branch"` would push it over `max_bytes`, so the budget check
    // must refuse it rather than emit an oversized branched response.
    let branch_server = McpServer::new(
        full_server.state.clone(),
        McpConfig {
            max_bytes: sample_len,
            ..McpConfig::default()
        },
    );
    let ds = branch_server.state.get("t").unwrap();
    ds.dataset
        .create_branch(
            "feature-branch",
            &sparkles::branch::BranchOptions::default(),
        )
        .unwrap();
    let mut principal = crate::auth::Principal::local();
    principal.branch = Some("feature-branch".into());
    let branch_err = call_as(
        &branch_server,
        principal,
        "ontology_parse",
        json!({"text": "Cell"}),
    )
    .unwrap_err();
    assert_eq!(
        branch_err.code.as_ref(),
        "budget-result-bytes",
        "{branch_err:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn classify_write_task_poll_returns_compact_receipt_when_frame_budget_refuses() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let cfg = McpConfig {
        allow_update: true,
        ..McpConfig::default()
    };
    let server = writable_with(cfg.clone(), EL_ONTO);
    let ds = server.state.get("t").unwrap();
    let head_before = ds.dataset.head_commit().seq;

    // Perform a real committed taxonomy write so head advances.
    let committed = call_as(
        &server,
        crate::auth::Principal::local(),
        "ontology_classify",
        json!({"target": "http://ex.org/inferred", "nodes": true}),
    )
    .unwrap();
    let actual_head = ds.dataset.head_commit().seq;
    assert!(actual_head > head_before);
    let compact = super::super::retained::bounded_committed_classify_receipt(&committed)
        .expect("committed write yields compact receipt");

    // Pre-reserve compact receipt credit on `prep` in a one-shot slot, admit the committed
    // result with that slot attached, then consume the remaining headroom so
    // `fresh_frame_budget` refuses when `tasks/get` polls the completed task. The one-shot
    // reservation must be exclusively owned by the live wire frame and returned to the
    // slot on Drop so sequential polls succeed without sharing one reserve concurrently.
    let prep = sparkles::access::Preparation::new(sparkles::task::Control::none(), 65_536).unwrap();
    let pre_budget = sparkles::sparql::output::NativeBudget::from_preparation(&prep).unwrap();
    let pre_reserve_slot = Arc::new(parking_lot::Mutex::new(Some(
        pre_budget
            .reserve(super::super::retained::COMPACT_CLASSIFY_RECEIPT_RESERVE)
            .unwrap(),
    )));
    let retained = super::super::retained::RetainedCallResult::from_structured_ref_with_fallback(
        &committed,
        &prep,
        true,
        Some(super::super::retained::CommittedFallback {
            receipt: compact.clone(),
            reserve: Some(pre_reserve_slot.clone()),
        }),
    )
    .unwrap();
    assert!(
        pre_reserve_slot.lock().is_some(),
        "one-shot pre-commit reservation must sit in the slot until a frame takes it"
    );
    let blocker_budget = sparkles::sparql::output::NativeBudget::from_preparation(&prep).unwrap();
    let mut blockers = Vec::new();
    while let Ok(r) = blocker_budget.reserve(64) {
        blockers.push(r);
    }
    assert!(
        retained
            .fresh_frame_budget(sparkles::task::Control::none())
            .is_err(),
        "precondition: fresh_frame_budget must refuse for this test"
    );

    // Register the completed retained result in the real task registry, then poll it
    // through `Adapter::get_task` over a real stdio transport with `ResponseSlot`.
    // The test keeps its own owner of the retained result, so ending the transport later
    // releases none of its payload credit and fresh admission stays blocked.
    let retained_owner = retained.clone();
    let owner = crate::auth::Principal::local().access_id();
    let work = tokio::spawn(async move { super::super::tasks::TaskOutcome::Retained(retained) });
    let task_id = server
        .shared
        .tasks
        .try_start_retained(
            owner,
            work,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            None,
        )
        .ok()
        .expect("task started")
        .task_id;

    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(server_io);
    let serve_handle = tokio::spawn(super::super::adapter::serve(
        super::super::adapter::Adapter::new(server),
        sr,
        sw,
    ));
    let (cr, mut cw) = tokio::io::split(client_io);
    let mut lines = BufReader::new(cr).lines();

    let mut completed_reply = None;
    for poll_id in 1..=20u64 {
        let req = json!({
            "jsonrpc": "2.0",
            "id": poll_id,
            "method": "tasks/get",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {
                        "extensions": { "io.modelcontextprotocol/tasks": {} }
                    }
                },
                "taskId": task_id
            }
        });
        let mut s = serde_json::to_string(&req).unwrap();
        s.push('\n');
        cw.write_all(s.as_bytes()).await.unwrap();
        cw.flush().await.unwrap();
        let line = lines.next_line().await.unwrap().unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert!(
            reply.get("error").is_none(),
            "tasks/get must never return a protocol error for a committed classify write: {reply}"
        );
        if reply["result"]["status"] == "completed" {
            completed_reply = Some(reply);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let reply = completed_reply.expect("task completed");
    let structured = &reply["result"]["result"]["structuredContent"];
    assert_eq!(structured["written"]["committed"], true, "{reply}");
    assert_eq!(structured["written"]["commit"], actual_head, "{reply}");
    assert_eq!(structured["truncated"], true, "{reply}");

    // Directly exercise concurrent fallback polls while a live frame holds the one-shot
    // reservation slot (fresh admission still blocked by `blockers`):
    // 1) First staged `TaskFallback` takes exclusive ownership of the slot;
    // 2) Concurrent `TaskFallback` while frame #1 is alive MUST fail closed (never emit
    //    an uncredited receipt frame);
    // 3) Dropping frame #1 releases the Vec buffer FIRST and restores the slot;
    // 4) An undersized-slot request (huge request ID exceeding `res.bytes()`) fails closed
    //    without taking the reservation from the slot;
    // 5) A subsequent normal sequential poll reuses the returned reservation and succeeds.
    //
    // The client can read the completed line before the writer task drops its frame, so
    // end the transport first. `serve` returns only after its writer task drains, and the
    // writer drops each frame before it takes the next job or exits.
    drop(cw);
    drop(lines);
    let _ = serve_handle.await.expect("serve task joins");
    assert!(
        pre_reserve_slot.lock().is_some(),
        "slot must be restored once the stdio response frame is written and dropped"
    );
    assert!(
        retained_owner
            .fresh_frame_budget(sparkles::task::Control::none())
            .is_err(),
        "fresh admission must still refuse after the transport ends"
    );
    let make_fallback =
        |req_id: rmcp::model::RequestId| super::super::retained::StagedResponse::TaskFallback {
            id: req_id,
            task: Box::new(rmcp::model::Task::new(
                task_id.clone(),
                rmcp::model::TaskStatus::Completed,
                "2026-01-01T00:00:00Z".to_string(),
                "2026-01-01T00:00:00Z".to_string(),
            )),
            receipt: compact.clone(),
            modern: true,
            control: sparkles::task::Control::none(),
            reserve: Some(pre_reserve_slot.clone()),
            trim_on_drop: prep.clone(),
        };
    let live_frame = make_fallback(rmcp::model::RequestId::Number(101))
        .encode_frame(super::super::retained::Framing::Json)
        .expect("first fallback frame must acquire the one-shot reservation");
    assert!(
        pre_reserve_slot.lock().is_none(),
        "slot must be empty while live_frame owns the reservation"
    );
    let concurrent_err = make_fallback(rmcp::model::RequestId::Number(102))
        .encode_frame(super::super::retained::Framing::Json);
    assert!(
        concurrent_err.is_err(),
        "concurrent fallback poll while slot is occupied must fail closed rather than emit an uncredited frame"
    );
    drop(live_frame);
    assert!(
        pre_reserve_slot.lock().is_some(),
        "dropping live_frame must return the reservation to the slot"
    );
    let oversized_id = rmcp::model::RequestId::String("x".repeat(8192).into());
    let undersized_err =
        make_fallback(oversized_id).encode_frame(super::super::retained::Framing::Json);
    assert!(
        undersized_err.is_err(),
        "fallback poll whose encoded frame exceeds the slot reservation must fail closed"
    );
    assert!(
        pre_reserve_slot.lock().is_some(),
        "rejected undersized poll must leave the reservation intact in the slot"
    );
    // Through the transport entry point, the refused poll answers with a bounded error
    // frame that does not echo the 8 KiB ID it could not admit.
    let emergency = make_fallback(rmcp::model::RequestId::String("x".repeat(8192).into()))
        .into_frame_or_error(super::super::retained::Framing::Json, 30.0);
    assert!(
        emergency.len() <= 1024,
        "an unadmitted error frame must stay bounded: {} bytes",
        emergency.len()
    );
    let emergency: Value = serde_json::from_slice(&emergency).unwrap();
    assert!(emergency["id"].is_null(), "{emergency}");
    assert!(emergency["error"].is_object(), "{emergency}");
    assert!(
        pre_reserve_slot.lock().is_some(),
        "the refused transport poll must leave the reservation intact in the slot"
    );
    let sequential_frame = make_fallback(rmcp::model::RequestId::Number(103))
        .encode_frame(super::super::retained::Framing::Json)
        .expect("sequential fallback poll must succeed once credit is returned");
    assert!(!sequential_frame.is_empty());
    drop(sequential_frame);
    assert!(pre_reserve_slot.lock().is_some());

    drop(blockers);
    drop(retained_owner);
}

#[test]
fn functional_and_json_dl_query_enforce_combined_answer_and_vocab_local_cap() {
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> .\n\
         @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
         ex:partOf a owl:ObjectProperty .\n",
    );
    for i in 0..80 {
        ttl.push_str(&format!(
            "ex:Class{i:03} a owl:Class ; rdfs:label \"Biological entity number {i:03} with descriptive label\" ; rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:partOf ; owl:someValuesFrom ex:Class000 ] .\n"
        ));
    }
    // Pool-free server (`pool: None`) so local `query_memory_bytes` is the sole cap.
    let base_server = writable_with(McpConfig::default(), &ttl);
    let ds = base_server.state.get("t").unwrap();
    let handle = ds.dataset.ontology();
    let req = sparkles::handles::ontology::OntologyRequest::default();
    let probe_pool = sparkles::sparql::pool::QueryPool::new(128 << 20);
    let probe_grant = Arc::new(probe_pool.empty_grant());
    let probe_opts = sparkles::sparql::QueryOptions {
        grant: Some(probe_grant.clone()),
        ..Default::default()
    };
    let opened = handle.open(&req, &probe_opts).unwrap();
    let opened_bytes = probe_grant.used();
    let unrestricted = sparkles::sparql::QueryOptions::default();
    let vocab = handle.vocabulary_admitted(&opened, &unrestricted).unwrap();
    let vocab_bytes = vocab.admitted_bytes();
    let q = sparkles::handles::ontology::dl_query::DlQueryRequest::new(
        sparkles::owl::ClassExpression::some(
            sparkles::owl::ObjectProperty::new("http://ex.org/partOf"),
            sparkles::owl::Class::new("http://ex.org/Class000"),
        ),
    );
    let answer = handle
        .dl_query_opened_admitted(opened.clone(), &req, &q, &unrestricted)
        .unwrap();
    let answer_bytes = answer.admitted_bytes();
    drop(vocab);
    drop(answer);
    drop(opened);
    assert!(vocab_bytes > 0 && answer_bytes > 0);

    // Choose a local cap where `opened + vocab` fits AND `opened + answer` fits,
    // but `opened + answer + vocab` exceeds the cap.
    let single_max = opened_bytes + vocab_bytes.max(answer_bytes);
    let combined = opened_bytes + vocab_bytes + answer_bytes;
    assert!(combined > single_max);
    let cap = single_max + (combined - single_max) / 2;

    let capped_server = McpServer::new(
        base_server.state.clone(),
        McpConfig {
            query_memory_bytes: Some(cap),
            ..McpConfig::default()
        },
    );

    // Functional-style DL query must fail with budget-memory under the combined cap.
    let fn_err = call_as(
        &capped_server,
        crate::auth::Principal::local(),
        "ontology_dl_query",
        json!({
            "expression": "ObjectSomeValuesFrom(ex:partOf ex:Class000)",
            "syntax": "functional"
        }),
    )
    .unwrap_err();
    assert_eq!(fn_err.code.as_ref(), "budget-memory", "{fn_err:?}");

    // JSON-form DL query must also fail with budget-memory under the combined cap.
    let json_err = call_as(
        &capped_server,
        crate::auth::Principal::local(),
        "ontology_dl_query",
        json!({
            "expression": {
                "some": {
                    "property": "http://ex.org/partOf",
                    "filler": "http://ex.org/Class000"
                }
            }
        }),
    )
    .unwrap_err();
    assert_eq!(json_err.code.as_ref(), "budget-memory", "{json_err:?}");
}

#[test]
fn bounded_ambiguity_retains_fitting_candidates_at_1024_bytes() {
    let mut ttl = String::from(
        "@prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n",
    );
    let label_51 = "a".repeat(51);
    for i in 0..5 {
        ttl.push_str(&format!(
            "<http://ex.org/ns{i}/Dup> a owl:Class ; rdfs:label \"{label_51}\" .\n"
        ));
    }
    let server = writable_with(
        McpConfig {
            max_bytes: 1024,
            ..McpConfig::default()
        },
        &ttl,
    );
    let err = call_as(
        &server,
        crate::auth::Principal::local(),
        "ontology_parse",
        json!({"text": "Dup"}),
    )
    .unwrap_err();
    assert_eq!(err.code.as_ref(), "invalid-manchester");
    let encoded_total = serde_json::to_vec(&err.text()).unwrap().len()
        + serde_json::to_vec(&err.meta()).unwrap().len();
    assert!(
        encoded_total <= 1024,
        "bounded ambiguity exceeded 1024 bytes: {encoded_total}"
    );
    let meta = err.meta();
    assert_eq!(meta["data"]["reason"], "ambiguous");
    assert_eq!(meta["data"]["candidateCount"], 5);
    assert_eq!(meta["data"]["candidatesTruncated"], true);
    let kept = meta["data"]["candidates"].as_array().unwrap();
    assert_eq!(
        kept.len(),
        2,
        "must retain the 2 candidates that fit at 1024 bytes (total={encoded_total}): {meta}"
    );
}

#[test]
fn bounded_ambiguity_skips_oversized_candidate_and_caps_long_iri_kind() {
    // 1) Mixed-size ambiguity: earlier IRI has a 2,000-byte label, later IRI has a 5-byte
    //    label. At 1,024 bytes, the mapper must skip the oversized first entry without
    //    stopping early and return the fitting second candidate.
    let huge_label = "x".repeat(2000);
    let ttl_mixed = format!(
        "@prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
         <http://ex.org/a/Dup> a owl:Class ; rdfs:label \"{huge_label}\" .\n\
         <http://ex.org/b/Dup> a owl:Class ; rdfs:label \"short\" .\n"
    );
    let server_mixed = writable_with(
        McpConfig {
            max_bytes: 1024,
            ..McpConfig::default()
        },
        &ttl_mixed,
    );
    let err = call_as(
        &server_mixed,
        crate::auth::Principal::local(),
        "ontology_parse",
        json!({"text": "Dup"}),
    )
    .unwrap_err();
    assert_eq!(err.code.as_ref(), "invalid-manchester");
    let total = serde_json::to_vec(&err.text()).unwrap().len()
        + serde_json::to_vec(&err.meta()).unwrap().len();
    assert!(total <= 1024, "mixed-size ambiguity exceeded 1024: {total}");
    let meta = err.meta();
    assert_eq!(meta["data"]["reason"], "ambiguous");
    assert_eq!(meta["data"]["candidateCount"], 2);
    assert_eq!(meta["data"]["candidatesTruncated"], true);
    let kept = meta["data"]["candidates"].as_array().unwrap();
    assert_eq!(
        kept.len(),
        1,
        "must skip oversized first candidate and keep the fitting second: {meta}"
    );
    assert_eq!(kept[0]["iri"], "http://ex.org/b/Dup");

    // 2) Wrong-kind diagnostic with a 16 KiB resolved IRI stays bounded within 1,024 bytes
    //    without cloning the oversized candidate into `f.json()`.
    let long_iri = format!("http://ex.org/{}/p", "n".repeat(16_384));
    let ttl_long = format!(
        "@prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
         <{long_iri}> a owl:ObjectProperty .\n"
    );
    let server_long = writable_with(
        McpConfig {
            max_bytes: 1024,
            ..McpConfig::default()
        },
        &ttl_long,
    );
    let kerr = call_as(
        &server_long,
        crate::auth::Principal::local(),
        "ontology_parse",
        json!({"text": "p", "as": "classExpression"}),
    )
    .unwrap_err();
    assert_eq!(kerr.code.as_ref(), "invalid-manchester");
    let ktotal = serde_json::to_vec(&kerr.text()).unwrap().len()
        + serde_json::to_vec(&kerr.meta()).unwrap().len();
    assert!(
        ktotal <= 1024,
        "long-IRI wrong-kind diagnostic exceeded 1024: {ktotal}"
    );
    let kmeta = kerr.meta();
    assert_eq!(kmeta["data"]["reason"], "kind");
    assert_eq!(kmeta["data"]["candidateCount"], 1);
    assert_eq!(kmeta["data"]["candidatesTruncated"], true);
    assert!(kmeta["data"]["candidates"].as_array().unwrap().is_empty());

    // 3) Exact near-limit boundary (Sol Round-5 case): two ambiguous `Dup` classes at
    //    1,024 bytes where the first has a 201-byte label (actual 1,026 B > 1,024 B) and
    //    the second has a 5-byte label (actual 634 B <= 1,024 B). Exact 39-byte nested
    //    text overhead skips the 201-byte candidate and retains the 5-byte candidate.
    let label_201 = "b".repeat(201);
    let ttl_boundary = format!(
        "@prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
         <http://ex.org/a/Dup> a owl:Class ; rdfs:label \"{label_201}\" .\n\
         <http://ex.org/b/Dup> a owl:Class ; rdfs:label \"short\" .\n"
    );
    let server_boundary = writable_with(
        McpConfig {
            max_bytes: 1024,
            ..McpConfig::default()
        },
        &ttl_boundary,
    );
    let berr = call_as(
        &server_boundary,
        crate::auth::Principal::local(),
        "ontology_parse",
        json!({"text": "Dup"}),
    )
    .unwrap_err();
    assert_eq!(berr.code.as_ref(), "invalid-manchester");
    let btotal = serde_json::to_vec(&berr.text()).unwrap().len()
        + serde_json::to_vec(&berr.meta()).unwrap().len();
    assert!(
        btotal <= 1024,
        "boundary ambiguity exceeded 1024 bytes: {btotal}"
    );
    let bmeta = berr.meta();
    assert_eq!(bmeta["data"]["reason"], "ambiguous");
    assert_eq!(bmeta["data"]["candidateCount"], 2);
    assert_eq!(bmeta["data"]["candidatesTruncated"], true);
    let bkept = bmeta["data"]["candidates"].as_array().unwrap();
    assert_eq!(
        bkept.len(),
        1,
        "exact 39-byte nested overhead must skip 201-byte candidate and retain 5-byte one: {bmeta}"
    );
    assert_eq!(bkept[0]["iri"], "http://ex.org/b/Dup");

    // 4) Exact full-diagnostic precheck boundary (Sol Round-6 counterexample): declare
    //    `<http://ex.org/p>` as an ObjectProperty with a 230-byte ASCII label and parse `p`
    //    as a class expression at 1,024 bytes. The actual full `f.json()` diagnostic is
    //    1,017 bytes (<= 1,024), so the precheck must keep the full diagnostic and its
    //    candidate instead of overestimating and omitting it.
    let label_230 = "x".repeat(230);
    let ttl_full_fit = format!(
        "@prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
         <http://ex.org/p> a owl:ObjectProperty ; rdfs:label \"{label_230}\" .\n"
    );
    let server_full_fit = writable_with(
        McpConfig {
            max_bytes: 1024,
            ..McpConfig::default()
        },
        &ttl_full_fit,
    );
    let ferr = call_as(
        &server_full_fit,
        crate::auth::Principal::local(),
        "ontology_parse",
        json!({"text": "p"}),
    )
    .unwrap_err();
    assert_eq!(ferr.code.as_ref(), "invalid-manchester");
    let ftotal = serde_json::to_vec(&ferr.text()).unwrap().len()
        + serde_json::to_vec(&ferr.meta()).unwrap().len();
    assert!(
        ftotal <= 1024,
        "full-fit wrong-kind diagnostic exceeded 1024 bytes: {ftotal}"
    );
    let fmeta = ferr.meta();
    assert_eq!(fmeta["data"]["reason"], "kind");
    assert!(
        fmeta["data"].get("candidatesTruncated").is_none(),
        "full diagnostic fits in 1024 bytes and must not be truncated: {fmeta}"
    );
    let fkept = fmeta["data"]["candidates"].as_array().unwrap();
    assert_eq!(
        fkept.len(),
        1,
        "full-diagnostic precheck must keep the fitting 230-byte-label candidate: {fmeta}"
    );
    assert_eq!(fkept[0]["iri"], "http://ex.org/p");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kept_selectors_read_without_starting_a_classification() {
    let mut c = Client::start(server_with(&[("t", &[ONTO])], McpConfig::default()));
    let missing = c
        .structured("ontology_axioms", json!({"classification":"kept"}))
        .await;
    assert_eq!(missing["status"], "unavailable", "{missing}");
    assert!(missing["axioms"].is_null());
    let entity = c
        .structured(
            "ontology_entity",
            json!({
                "classification":"kept", "iri":"http://ex.org/Professor", "at":missing["commit"]
            }),
        )
        .await;
    assert_eq!(
        entity["classification"]["status"], "unavailable",
        "{entity}"
    );
    c.error("ontology_axioms", json!({"resultId":"not-an-id"}))
        .await;
    c.error(
        "ontology_entity",
        json!({"classification":"kept","iri":"http://ex.org/Professor","inferences":true}),
    )
    .await;
}
