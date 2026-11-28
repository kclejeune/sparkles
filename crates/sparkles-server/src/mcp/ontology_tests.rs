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

    // real taxonomy write commits into target graph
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
    assert_eq!(written["written"]["committed"], true, "{written}");
    assert!(
        written["written"]["added"].as_u64().unwrap_or(0) > 0,
        "{written}"
    );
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
