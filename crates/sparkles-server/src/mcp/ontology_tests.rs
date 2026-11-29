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
