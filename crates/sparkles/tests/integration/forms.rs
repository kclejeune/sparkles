//! Editing forms generated from SHACL shapes (spec U02): the form model, checks and saves
//! with conflicts, over the shapes of a write guard and of shapes graphs.

use oxrdf::{Literal, NamedNode, Term};
use serde_json::{Value, json};
use sparkles::Dataset;
use sparkles::forms::{
    FieldChange, FormChange, FormRequest, FormSaved, FormSettings, ShapesSource,
};
use std::collections::BTreeMap;

const SHAPES: &str = r#"
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix ex: <http://example.org/> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:Work a sh:PropertyGroup ; rdfs:label "Work" ; sh:order 2 .
ex:PersonShape a sh:NodeShape ; sh:targetClass ex:Person ;
  sh:property [ sh:path ex:name ; sh:name "Name" ; sh:minCount 1 ; sh:datatype xsd:string ; sh:order 1 ] ;
  sh:property [ sh:path ex:email ; sh:name "Email" ; sh:maxCount 1 ;
                sh:pattern "^[^@]+@[^@]+\\.[a-z]+$" ; sh:order 2 ] ;
  sh:property [ sh:path ex:worksFor ; sh:name "Works for" ; sh:class ex:Org ; sh:minCount 1 ;
                sh:group ex:Work ] ;
  sh:property [ sh:path ex:role ; sh:in ( "Engineer" "Manager" "Other" ) ; sh:group ex:Work ] ;
  sh:property [ sh:path [ sh:inversePath ex:member ] ; sh:name "Teams" ] ;
  sh:property [ sh:path ( ex:worksFor ex:name ) ; sh:name "Employer name" ] .
"#;

const DATA: &str = r#"
PREFIX ex: <http://example.org/>
INSERT DATA {
  ex:alice a ex:Person ; ex:name "Alice Lima" ; ex:email "alice@example.org" ;
    ex:worksFor ex:acme ; ex:role "Engineer" ; ex:nickname "Al" .
  ex:acme a ex:Org ; ex:name "Acme Corp" .
  ex:bob a ex:Person ; ex:name "Bob" ; ex:worksFor ex:acme .
  ex:core ex:member ex:alice .
}"#;

const EX: &str = "http://example.org/";

fn ex(s: &str) -> String {
    format!("{EX}{s}")
}

fn lit(s: &str) -> Term {
    Literal::new_simple_literal(s).into()
}

fn iri(s: &str) -> Term {
    NamedNode::new(ex(s)).unwrap().into()
}

/// A dataset whose shapes sit in a shapes graph.
fn dataset() -> (Dataset, FormSettings) {
    let ds = Dataset::memory();
    ds.update(DATA).unwrap();
    ds.load_str_into(SHAPES, sparkles::io::RdfFormat::Turtle, "urn:shapes")
        .unwrap();
    let settings = FormSettings {
        shapes: ShapesSource::Graphs,
        graphs: vec!["urn:shapes".into()],
        ..Default::default()
    };
    (ds, settings)
}

fn model(ds: &Dataset, settings: &FormSettings, focus: &str) -> Value {
    let req = FormRequest::new(ex(focus), settings.clone());
    serde_json::to_value(ds.forms().model(&req, &Default::default()).unwrap()).unwrap()
}

fn field<'a>(m: &'a Value, label: &str) -> &'a Value {
    m["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["label"] == label)
        .unwrap_or_else(|| panic!("no field {label}: {m}"))
}

#[test]
fn a1_the_form_lists_the_fields_in_order_with_groups_and_values() {
    let (ds, settings) = dataset();
    let m = model(&ds, &settings, "alice");
    assert_eq!(m["formFormat"], 1);
    assert_eq!(m["types"], json!([ex("Person")]));
    assert_eq!(m["shapes"]["nodeShapes"], json!([ex("PersonShape")]));
    let labels: Vec<&str> = m["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["label"].as_str().unwrap())
        .collect();
    // ungrouped first by sh:order then label, then the Work group
    assert_eq!(
        labels,
        [
            "Name",
            "Email",
            "Employer name",
            "Teams",
            "Works for",
            "ex:role"
        ]
    );
    assert_eq!(
        m["groups"],
        json!([{ "iri": ex("Work"), "label": "Work", "order": 2.0 }])
    );
    let name = field(&m, "Name");
    assert_eq!(name["id"], format!("<{}>", ex("name")));
    assert_eq!(name["constraints"]["minCount"], 1);
    assert_eq!(name["widget"], "text");
    assert_eq!(
        name["values"][0]["term"],
        json!({ "type": "literal", "value": "Alice Lima" })
    );
    assert_eq!(name["values"][0]["graph"], Value::Null);
    assert_eq!(field(&m, "ex:role")["widget"], "radio");
    let works = field(&m, "Works for");
    assert_eq!(works["widget"], "entity");
    assert_eq!(works["values"][0]["term"]["value"], ex("acme"));
    let teams = field(&m, "Teams");
    assert_eq!(teams["inverse"], true);
    assert_eq!(teams["path"], format!("^<{}>", ex("member")));
    assert_eq!(teams["values"][0]["term"]["value"], ex("core"));
    let complex = field(&m, "Employer name");
    assert_eq!(complex["editable"], true);
    assert_eq!(
        complex["values"][0]["term"],
        json!({ "type": "literal", "value": "Acme Corp" })
    );
    // A7: other properties
    assert_eq!(
        m["other"],
        json!([{ "predicate": ex("nickname"), "values": [
            { "term": { "type": "literal", "value": "Al" }, "graph": null, "readOnly": true }
        ] }])
    );
    assert_eq!(m["editable"], true);
}

#[test]
fn a_focus_no_shape_targets_has_no_fields() {
    let (ds, settings) = dataset();
    let m = model(&ds, &settings, "acme");
    assert_eq!(m["fields"], json!([]));
    assert_eq!(m["shapes"]["nodeShapes"], json!([]));
    assert_eq!(m["editable"], false);
}

fn change(field: &str, remove: Vec<Term>, add: Vec<Term>, expect: Vec<Term>) -> FormChange {
    let id = format!("<{}>", ex(field));
    FormChange {
        focus: ex("alice"),
        changes: vec![FieldChange {
            field: id.clone(),
            remove,
            add,
            list: None,
        }],
        expect: BTreeMap::from([(id, expect)]),
        message: Some("fix email".into()),
        ..Default::default()
    }
}

#[test]
fn a3_the_server_check_maps_results_to_fields_and_previews_the_commit() {
    let (ds, settings) = dataset();
    let mut c = change(
        "worksFor",
        vec![iri("acme")],
        vec![iri("bob")],
        vec![iri("acme")],
    );
    c.settings = settings;
    let head = ds.snapshot().commit;
    let check = ds.forms().check(&c, &Default::default()).unwrap();
    assert!(!check.withheld);
    assert_eq!(check.conforms, Some(false));
    let results = check.results.unwrap();
    let class = results
        .iter()
        .find(|r| {
            r["sourceConstraintComponent"]["value"]
                == "http://www.w3.org/ns/shacl#ClassConstraintComponent"
        })
        .expect("an sh:class result");
    assert_eq!(class["field"], format!("<{}>", ex("worksFor")));
    assert!(check.preview.commit.is_some());
    assert_eq!(check.preview.graphs[0].inserted, 1);
    assert_eq!(check.preview.graphs[0].deleted, 1);
    assert!(check.update.contains("DELETE DATA"), "{}", check.update);
    // nothing was written
    assert_eq!(ds.snapshot().commit, head);
}

#[test]
fn a5_a_save_commits_once_and_a_stale_form_gets_the_conflict() {
    let (ds, settings) = dataset();
    let old = lit("alice@example.org");
    let mut first = change(
        "email",
        vec![old.clone()],
        vec![lit("al@example.org")],
        vec![old.clone()],
    );
    first.settings = settings.clone();
    let FormSaved::Saved(receipt) = ds.forms().save(&first, &Default::default()).unwrap() else {
        panic!("the first save conflicts");
    };
    assert!(receipt.committed);
    assert_eq!(receipt.annotation.message.as_deref(), Some("fix email"));
    let m = model(&ds, &settings, "alice");
    assert_eq!(
        field(&m, "Email")["values"][0]["term"]["value"],
        "al@example.org"
    );
    // the second page loaded the old email
    let mut second = change(
        "email",
        vec![old.clone()],
        vec![lit("x@example.org")],
        vec![old],
    );
    second.settings = settings.clone();
    match ds.forms().save(&second, &Default::default()).unwrap() {
        FormSaved::Conflict(c) => {
            assert_eq!(c.len(), 1);
            assert_eq!(c[0].id, format!("<{}>", ex("email")));
            assert_eq!(c[0].now, vec![lit("al@example.org")]);
        }
        FormSaved::Saved(_) => panic!("a stale save went through"),
    }
    // a change to another field from the same stale page saves
    let mut role = change(
        "role",
        vec![lit("Engineer")],
        vec![lit("Manager")],
        vec![lit("Engineer")],
    );
    role.settings = settings;
    assert!(matches!(
        ds.forms().save(&role, &Default::default()).unwrap(),
        FormSaved::Saved(_)
    ));
}

#[test]
fn a_save_needs_the_loaded_values_of_every_kind_of_path() {
    let (ds, settings) = dataset();
    let mut c = change("email", vec![], vec![lit("y@example.org")], vec![]);
    c.expect.clear();
    c.settings = settings.clone();
    let e = ds.forms().save(&c, &Default::default()).unwrap_err();
    assert!(e.to_string().contains("expect"), "{e}");
    let id = format!("<{}>/<{}>", ex("worksFor"), ex("name"));
    let c = FormChange {
        focus: ex("alice"),
        changes: vec![FieldChange {
            field: id.clone(),
            add: vec![lit("x")],
            ..Default::default()
        }],
        expect: BTreeMap::from([(id, vec![])]),
        settings,
        ..Default::default()
    };
    let FormSaved::Conflict(conflicts) = ds.forms().save(&c, &Default::default()).unwrap() else {
        panic!("the form did not load the stored value of the path");
    };
    assert_eq!(conflicts[0].now, vec![lit("Acme Corp")]);
}

#[test]
fn inverse_fields_write_the_focus_as_object() {
    let (ds, settings) = dataset();
    let id = format!("^<{}>", ex("member"));
    let c = FormChange {
        focus: ex("alice"),
        changes: vec![FieldChange {
            field: id.clone(),
            add: vec![iri("platform")],
            ..Default::default()
        }],
        expect: BTreeMap::from([(id, vec![iri("core")])]),
        settings,
        ..Default::default()
    };
    assert!(matches!(
        ds.forms().save(&c, &Default::default()).unwrap(),
        FormSaved::Saved(_)
    ));
    let q = format!(
        "ASK {{ <{}> <{}> <{}> }}",
        ex("platform"),
        ex("member"),
        ex("alice")
    );
    assert!(ds.ask(&q).unwrap());
}

#[test]
fn guard_shapes_and_their_rejections() {
    let ds = Dataset::memory();
    ds.update(DATA).unwrap();
    let cfg = json!({ "mode": "reject", "shapes": { "inline": SHAPES } });
    ds.validation()
        .guard()
        .set_shacl(serde_json::from_value(cfg).unwrap())
        .unwrap();
    let settings = FormSettings::default();
    let m = model(&ds, &settings, "alice");
    assert_eq!(m["shapes"]["source"], "guard");
    assert_eq!(field(&m, "Name")["constraints"]["minCount"], 1);
    // removing the only name: the check and the guard both refuse
    let mut c = change(
        "name",
        vec![lit("Alice Lima")],
        vec![],
        vec![lit("Alice Lima")],
    );
    c.settings = settings.clone();
    let check = ds.forms().check(&c, &Default::default()).unwrap();
    assert!(check.preview.rejected());
    assert_eq!(check.conforms, Some(false));
    let e = ds.forms().save(&c, &Default::default()).unwrap_err();
    assert!(matches!(e, sparkles::Error::Rejected(_)), "{e}");
    // without a guard, the guard source says so
    let plain = Dataset::memory();
    plain.update(DATA).unwrap();
    let m = model(&plain, &settings, "alice");
    assert_eq!(m["fields"], json!([]));
    assert!(
        m["shapes"]["missing"]
            .as_str()
            .unwrap()
            .contains("no write-time")
    );
}

#[test]
fn drafted_shapes_describe_the_types_of_the_data() {
    let (ds, _) = dataset();
    let settings = FormSettings {
        shapes: ShapesSource::Drafted,
        ..Default::default()
    };
    let m = model(&ds, &settings, "alice");
    assert_eq!(m["shapes"]["source"], "drafted");
    assert!(
        !m["shapes"]["nodeShapes"].as_array().unwrap().is_empty(),
        "{m}"
    );
    let paths: Vec<&str> = m["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert!(paths.contains(&ex("name").as_str()), "{paths:?}");
}

#[test]
fn settings_are_checked() {
    let mut s = FormSettings::default();
    assert!(s.validate().is_ok());
    s.shapes = ShapesSource::Graphs;
    assert!(s.validate().unwrap_err().contains("graphs"));
    s.graphs = vec!["urn:shapes".into()];
    assert!(s.validate().is_ok());
    s.branch_template = "edits/{user}".into();
    assert!(s.validate().is_err());
    s.branch_template = "edits.{user}.{date}".into();
    assert_eq!(
        s.session_branch("ana@x.org", "20261012"),
        "edits.ana-x.org.20261012"
    );
    s.target_graph = "nope".into();
    assert!(s.validate().is_err());
    s.target_graph = "urn:g".into();
    s.new_iri = "http://example.org/person/{uuid}".into();
    assert!(s.validate().is_ok());
    let j: FormSettings = serde_json::from_value(json!({})).unwrap();
    assert_eq!(j, FormSettings::default());
    assert!(serde_json::from_value::<FormSettings>(json!({ "x": 1 })).is_err());
}

#[test]
fn a_new_instance_takes_a_minted_iri_its_type_and_its_values() {
    let (ds, settings) = dataset();
    // the form of a new Person: the class's shapes, no values and no focus
    let mut req = FormRequest::new(settings.mint_iri(), settings.clone());
    req.class = Some(ex("Person"));
    let m = serde_json::to_value(ds.forms().model(&req, &Default::default()).unwrap()).unwrap();
    assert_eq!(m["focus"], Value::Null);
    assert_eq!(m["types"], json!([ex("Person")]));
    assert_eq!(field(&m, "Name")["values"], json!([]));
    assert!(m["editable"].as_bool().unwrap());
    // a subclass of Person gets the same shape
    ds.update(&format!(
        "INSERT DATA {{ <{EX}Manager> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <{EX}Person> }}"
    ))
    .unwrap();
    req.class = Some(ex("Manager"));
    let m = serde_json::to_value(ds.forms().model(&req, &Default::default()).unwrap()).unwrap();
    assert_eq!(m["shapes"]["nodeShapes"], json!([ex("PersonShape")]));
    // a class no shape targets has no fields
    req.class = Some(ex("Org"));
    let m = serde_json::to_value(ds.forms().model(&req, &Default::default()).unwrap()).unwrap();
    assert_eq!(m["fields"], json!([]));

    let focus = settings.mint_iri();
    assert!(focus.starts_with("urn:uuid:"), "{focus}");
    let mut c = change("name", vec![], vec![lit("Carol")], vec![]);
    c.focus = focus.clone();
    c.class = Some(ex("Person"));
    c.settings = settings.clone();
    c.changes.push(FieldChange {
        field: format!("<{EX}worksFor>"),
        remove: vec![],
        add: vec![iri("acme")],
        list: None,
    });
    c.expect.insert(format!("<{EX}worksFor>"), vec![]);
    let check = ds.forms().check(&c, &Default::default()).unwrap();
    assert_eq!(check.conforms, Some(true), "{:?}", check.results);
    assert!(
        check
            .update
            .contains("<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>")
    );
    let FormSaved::Saved(_) = ds.forms().save(&c, &Default::default()).unwrap() else {
        panic!("the new instance was not saved");
    };
    assert!(
        ds.ask(&format!(
            "ASK {{ <{focus}> a <{EX}Person> ; <{EX}name> \"Carol\" ; <{EX}worksFor> <{EX}acme> }}"
        ))
        .unwrap()
    );
    // the same IRI again: it describes a resource now
    let e = ds.forms().save(&c, &Default::default()).unwrap_err();
    assert!(e.to_string().contains("already describes"), "{e}");
    // a template mints under its namespace
    let t = FormSettings {
        new_iri: format!("{EX}person/{{uuid}}"),
        ..settings
    };
    assert!(t.mint_iri().starts_with(&ex("person/")));
}

#[cfg(feature = "failpoints")]
#[test]
fn a_save_plans_again_when_a_value_moves_graph_while_it_waits() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let (ds, settings) = dataset();
    // another writer moves the name into a named graph while the save waits for the lock
    let other = ds.clone();
    let fired = Arc::new(AtomicBool::new(false));
    let f = fired.clone();
    ds.store().set_failpoint(
        "writer-acquiring",
        Some(Arc::new(move |_| {
            if !f.swap(true, Ordering::SeqCst) {
                other
                    .update(&format!(
                        "DELETE DATA {{ <{EX}alice> <{EX}name> \"Alice Lima\" }} ;
                         INSERT DATA {{ GRAPH <urn:g> {{ <{EX}alice> <{EX}name> \"Alice Lima\" }} }}"
                    ))
                    .unwrap();
            }
        })),
    );
    let mut c = change(
        "name",
        vec![lit("Alice Lima")],
        vec![lit("Z")],
        vec![lit("Alice Lima")],
    );
    c.settings = settings;
    let saved = ds.forms().save(&c, &Default::default());
    ds.store().set_failpoint("writer-acquiring", None);
    assert!(fired.load(Ordering::SeqCst));
    let FormSaved::Saved(_) = saved.unwrap() else {
        panic!("the save found a conflict");
    };
    // the value was removed from the graph it moved to, not left beside the new one
    assert!(
        !ds.ask(&format!(
            "ASK {{ GRAPH ?g {{ <{EX}alice> <{EX}name> \"Alice Lima\" }} }}"
        ))
        .unwrap()
    );
    assert!(
        ds.ask(&format!("ASK {{ <{EX}alice> <{EX}name> \"Z\" }}"))
            .unwrap()
    );
}

#[test]
fn a_check_that_fails_leaves_no_terms_behind() {
    let (ds, settings) = dataset();
    ds.load_str_into(
        r#"@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix ex: <http://example.org/> .
ex:Failing a sh:NodeShape ; sh:targetClass ex:Person ;
  sh:sparql [ sh:select "SELECT $this ?failure WHERE { BIND(true AS ?failure) }" ] ."#,
        sparkles::io::RdfFormat::Turtle,
        "urn:shapes",
    )
    .unwrap();
    let before = ds.stats(&Default::default()).unwrap().terms;
    let mut c = change(
        "name",
        vec![lit("Alice Lima")],
        vec![lit("a term nothing else has")],
        vec![lit("Alice Lima")],
    );
    c.settings = settings;
    assert!(ds.forms().check(&c, &Default::default()).is_err());
    assert_eq!(ds.stats(&Default::default()).unwrap().terms, before);
}

#[test]
fn a_check_validates_the_nodes_whose_shapes_reach_the_focus() {
    let (ds, settings) = dataset();
    ds.load_str_into(
        r#"@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix ex: <http://example.org/> .
ex:TeamShape a sh:NodeShape ; sh:targetClass ex:Team ;
  sh:property [ sh:path ex:member ; sh:node ex:Named ] .
ex:Named a sh:NodeShape ; sh:property [ sh:path ex:nickname ; sh:minCount 1 ] ."#,
        sparkles::io::RdfFormat::Turtle,
        "urn:shapes",
    )
    .unwrap();
    ds.update(&format!("INSERT DATA {{ <{EX}core> a <{EX}Team> }}"))
        .unwrap();
    // removing the nickname of Alice, a member of the team, breaks the team's shape
    let mut c = change(
        "name",
        vec![],
        vec![lit("Alice L.")],
        vec![lit("Alice Lima")],
    );
    c.settings = settings.clone();
    let check = ds.forms().check(&c, &Default::default()).unwrap();
    assert_eq!(check.conforms, Some(true), "{:?}", check.results);
    ds.update(&format!(
        "DELETE DATA {{ <{EX}alice> <{EX}nickname> \"Al\" }}"
    ))
    .unwrap();
    let check = ds.forms().check(&c, &Default::default()).unwrap();
    let results = check.results.unwrap();
    assert!(
        results
            .iter()
            .any(|r| r["focusNode"]["value"] == ex("core")),
        "{results:?}"
    );
}

#[test]
fn a_cancelled_model_request_is_refused() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    let (ds, settings) = dataset();
    let req = FormRequest::new(ex("alice"), settings);
    let opts = sparkles::sparql::QueryOptions {
        cancel: Some(Arc::new(AtomicBool::new(true))),
        ..Default::default()
    };
    let e = ds.forms().model(&req, &opts).unwrap_err();
    assert!(matches!(e, sparkles::Error::Cancelled), "{e}");
}

#[cfg(feature = "failpoints")]
#[test]
fn a_new_instance_whose_iri_is_taken_while_it_waits_is_refused() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let (ds, settings) = dataset();
    let focus = settings.mint_iri();
    let other = ds.clone();
    let fired = Arc::new(AtomicBool::new(false));
    let (f, taken) = (fired.clone(), focus.clone());
    ds.store().set_failpoint(
        "writer-acquiring",
        Some(Arc::new(move |_| {
            if !f.swap(true, Ordering::SeqCst) {
                other
                    .update(&format!("INSERT DATA {{ <{taken}> <{EX}other> \"x\" }}"))
                    .unwrap();
            }
        })),
    );
    let mut c = change("name", vec![], vec![lit("Carol")], vec![]);
    c.focus = focus.clone();
    c.class = Some(ex("Person"));
    c.settings = settings;
    let saved = ds.forms().save(&c, &Default::default());
    ds.store().set_failpoint("writer-acquiring", None);
    assert!(fired.load(Ordering::SeqCst));
    let Err(e) = saved else {
        panic!("the save went ahead on a resource that exists");
    };
    assert!(e.to_string().contains("already describes"), "{e}");
    assert!(!ds.ask(&format!("ASK {{ <{focus}> a ?c }}")).unwrap());
}

#[test]
fn a_check_validates_nodes_that_read_the_focus_along_an_inverse_path() {
    let (ds, settings) = dataset();
    ds.load_str_into(
        r#"@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix ex: <http://example.org/> .
ex:LinkedShape a sh:NodeShape ; sh:targetNode ex:target ;
  sh:property [ sh:path ( [ sh:inversePath ex:link ] ex:name ) ; sh:minLength 3 ] ."#,
        sparkles::io::RdfFormat::Turtle,
        "urn:shapes",
    )
    .unwrap();
    ds.update(&format!(
        "INSERT DATA {{ <{EX}alice> <{EX}link> <{EX}target> }}"
    ))
    .unwrap();
    let mut c = change(
        "name",
        vec![lit("Alice Lima")],
        vec![lit("x")],
        vec![lit("Alice Lima")],
    );
    c.settings = settings;
    let check = ds.forms().check(&c, &Default::default()).unwrap();
    let results = check.results.unwrap();
    assert!(
        results
            .iter()
            .any(|r| r["focusNode"]["value"] == ex("target")),
        "{results:?}"
    );
}

fn add_check_shape(ds: &Dataset, shape: &str) {
    ds.load_str_into(&format!("@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://example.org/> . {shape}"),
        sparkles::io::RdfFormat::Turtle, "urn:shapes").unwrap();
}

fn name_check(settings: FormSettings, replacement: &str) -> FormChange {
    let mut c = change(
        "name",
        vec![lit("Alice Lima")],
        vec![lit(replacement)],
        vec![lit("Alice Lima")],
    );
    c.settings = settings;
    c
}

#[test]
fn checks_follow_shape_dependencies_beyond_two_hops() {
    let (ds, settings) = dataset();
    ds.update(&format!("PREFIX ex: <{EX}> INSERT DATA {{ ex:far ex:p ex:middle . ex:middle ex:q ex:near . ex:near ex:r ex:alice }}")).unwrap();
    add_check_shape(
        &ds,
        "ex:Far a sh:NodeShape ; sh:targetNode ex:far ; sh:property [ sh:path (ex:p ex:q ex:r ex:name) ; sh:minLength 3 ] .",
    );
    let before = ds.snapshot();
    let check = ds
        .forms()
        .check(&name_check(settings, "x"), &Default::default())
        .unwrap();
    assert_eq!(
        check.conforms,
        Some(false),
        "a far affected target must not be missed by a fixed graph radius"
    );
    let results = check.results.unwrap();
    assert!(
        results.iter().any(|r| r["focusNode"]["value"] == ex("far")),
        "{results:?}"
    );
    assert_eq!(ds.snapshot().commit, before.commit);
    assert_eq!(
        ds.snapshot().lookup_term(&lit("x")),
        before.lookup_term(&lit("x"))
    );
}

#[test]
fn checks_exclude_unrelated_preexisting_violations_but_keep_direct_ones() {
    let (ds, settings) = dataset();
    ds.update(&format!(
        "PREFIX ex: <{EX}> INSERT DATA {{ ex:alice ex:unrelatedLink ex:unrelated }}"
    ))
    .unwrap();
    add_check_shape(
        &ds,
        "ex:Unrelated a sh:NodeShape ; sh:targetNode ex:unrelated ; sh:property [ sh:path ex:missing ; sh:minCount 1 ] .",
    );
    let c = name_check(settings.clone(), "Alice");
    let check = ds.forms().check(&c, &Default::default()).unwrap();
    assert_eq!(
        check.conforms,
        Some(true),
        "unrelated nearby violations are outside the shape-aware affected target set"
    );
    assert!(check.results.unwrap().is_empty());
    ds.update(&format!(r#"PREFIX ex: <{EX}> DELETE DATA {{ ex:alice ex:email "alice@example.org" }} ; INSERT DATA {{ ex:alice ex:email "invalid" }}"#)).unwrap();
    let check = ds.forms().check(&c, &Default::default()).unwrap();
    assert_eq!(
        check.conforms,
        Some(false),
        "existing violations at a directly touched target remain visible"
    );
    assert!(
        check
            .results
            .unwrap()
            .iter()
            .any(|r| r["focusNode"]["value"] == ex("alice"))
    );
}

#[test]
fn checks_admit_bounded_global_shape_targets_and_keep_their_current_violations() {
    let (ds, settings) = dataset();
    ds.update(&format!(
        "PREFIX ex: <{EX}> INSERT DATA {{ ex:source ex:flag true }}"
    ))
    .unwrap();
    add_check_shape(
        &ds,
        &format!(
            r#"ex:Global a sh:NodeShape ; sh:targetNode ex:bob ; sh:sparql [ sh:select "SELECT $this WHERE {{ ?other <{EX}flag> true }}" ] ."#
        ),
    );
    let check = ds
        .forms()
        .check(&name_check(settings, "Alice"), &Default::default())
        .unwrap();
    assert_eq!(check.conforms, Some(false));
    assert!(
        check
            .results
            .unwrap()
            .iter()
            .any(|r| r["focusNode"]["value"] == ex("bob"))
    );
}

#[test]
fn checks_accept_exactly_five_hundred_additional_targets_and_refuse_the_next() {
    let (ds, settings) = dataset();
    add_check_shape(
        &ds,
        "ex:Readers a sh:NodeShape ; sh:targetSubjectsOf ex:reads ; sh:property [ sh:path (ex:reads ex:name) ; sh:minLength 3 ] .",
    );
    let mut update = format!("PREFIX ex: <{EX}> INSERT DATA {{ ");
    for n in 0..500 {
        update.push_str(&format!("ex:reader{n} ex:reads ex:alice . "));
    }
    update.push('}');
    ds.update(&update).unwrap();
    let c = name_check(settings, "x");
    let check = ds.forms().check(&c, &Default::default()).unwrap();
    assert_eq!(check.conforms, Some(false));
    assert_eq!(check.results.unwrap().len(), 500);
    ds.update(&format!(
        "PREFIX ex: <{EX}> INSERT DATA {{ ex:reader500 ex:reads ex:alice }}"
    ))
    .unwrap();
    let before = ds.snapshot();
    let error = ds.forms().check(&c, &Default::default()).unwrap_err();
    assert!(
        matches!(
            error,
            sparkles::Error::BudgetExceeded(sparkles::Budget {
                kind: sparkles::BudgetKind::ValidationWork,
                limit: 500,
                requested: 501,
            })
        ),
        "the 501st target must refuse, not return a silently truncated conformance result: {error:?}"
    );
    assert_eq!(ds.snapshot().commit, before.commit);
    assert_eq!(
        ds.snapshot().lookup_term(&lit("x")),
        before.lookup_term(&lit("x"))
    );
}

#[test]
fn checks_share_target_admission_across_shapes_without_double_charging_the_same_node() {
    for shared in [false, true] {
        let (ds, settings) = dataset();
        for (shape, predicate) in [("First", "readsA"), ("Second", "readsB")] {
            add_check_shape(
                &ds,
                &format!(
                    "ex:{shape} a sh:NodeShape ; sh:targetSubjectsOf ex:{predicate} ; sh:property [ sh:path (ex:{predicate} ex:name) ; sh:minLength 3 ] ."
                ),
            );
        }
        let mut update = format!("PREFIX ex: <{EX}> INSERT DATA {{ ");
        for (kind, count) in [
            ("A", if shared { 500 } else { 300 }),
            ("B", if shared { 500 } else { 250 }),
        ] {
            for n in 0..count {
                let stem = if shared { "shared" } else { kind };
                update.push_str(&format!("ex:{stem}{n} ex:reads{kind} ex:alice . "));
            }
        }
        update.push('}');
        ds.update(&update).unwrap();
        let result = ds
            .forms()
            .check(&name_check(settings, "x"), &Default::default());
        if shared {
            assert_eq!(result.unwrap().results.unwrap().len(), 1000);
        } else {
            assert!(
                matches!(result, Err(sparkles::Error::BudgetExceeded(_))),
                "a new shape must not reset the shared500-target allowance"
            );
        }
    }
}

#[test]
fn forms_check_shapes_whose_target_expressions_are_static_or_read_the_data() {
    let (ds, settings) = dataset();
    add_check_shape(
        &ds,
        "@prefix shnex: <http://www.w3.org/ns/shacl-node-expr#> . ex:Static a sh:NodeShape ; sh:targetNode [ shnex:concat (ex:alice ex:bob) ] ; sh:property [ sh:path ex:name ; sh:minLength 3 ] .",
    );
    assert!(
        !model(&ds, &settings, "alice")["fields"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let check = ds
        .forms()
        .check(&name_check(settings.clone(), "x"), &Default::default())
        .unwrap();
    assert_eq!(check.conforms, Some(false));
    ds.update(&format!(
        "PREFIX ex: <{EX}> INSERT DATA {{ ex:source ex:targets ex:alice }}"
    ))
    .unwrap();
    add_check_shape(
        &ds,
        "@prefix shnex: <http://www.w3.org/ns/shacl-node-expr#> . ex:Dynamic a sh:NodeShape ; sh:targetNode [ shnex:pathValues ex:targets ; shnex:focusNode ex:source ] ; sh:property [ sh:path ex:name ; sh:minCount 1 ] .",
    );
    // A class model does not evaluate other kinds of targets.
    let mut request = FormRequest::new(settings.mint_iri(), settings.clone());
    request.class = Some(ex("Person"));
    assert!(
        !ds.forms()
            .model(&request, &Default::default())
            .unwrap()
            .fields
            .is_empty()
    );
    // a data-reading target applies to the resource the data names, and to no other
    let shapes_of = |focus: &str| model(&ds, &settings, focus)["shapes"]["nodeShapes"].to_string();
    assert!(shapes_of("alice").contains(&ex("Dynamic")));
    assert!(!shapes_of("bob").contains(&ex("Dynamic")));
    let before = ds.snapshot();
    let mut change = name_check(settings, "x");
    change.changes[0].add.clear();
    let check = ds.forms().check(&change, &Default::default()).unwrap();
    assert_eq!(check.conforms, Some(false));
    assert!(
        check
            .results
            .unwrap()
            .iter()
            .any(|r| r["sourceConstraintComponent"]["value"]
                == "http://www.w3.org/ns/shacl#MinCountConstraintComponent"),
    );
    assert_eq!(ds.snapshot().commit, before.commit);
}

#[test]
fn data_reading_targets_keep_to_the_graphs_the_caller_reads() {
    use sparkles::access::{GraphAccess, GraphRule, Graphs};
    use sparkles::sparql::QueryOptions;
    use std::sync::Arc;
    let (ds, settings) = dataset();
    ds.update(&format!(
        "PREFIX ex: <{EX}> INSERT DATA {{ GRAPH <urn:hidden> {{ ex:source ex:targets ex:alice }} }}"
    ))
    .unwrap();
    add_check_shape(
        &ds,
        "ex:Named a sh:NodeShape ; sh:targetNode [ sh:select \"SELECT ?t WHERE { GRAPH <urn:hidden> { ?s <http://example.org/targets> ?t } }\" ] ; sh:property [ sh:path ex:name ] . \
         ex:Any a sh:NodeShape ; sh:targetNode [ sh:select \"SELECT ?t WHERE { GRAPH ?g { ?s <http://example.org/targets> ?t } }\" ] ; sh:property [ sh:path ex:name ] . \
         ex:Plain a sh:NodeShape ; sh:targetSubjectsOf ex:nickname ; sh:property [ sh:path ex:name ] .",
    );
    let shapes_for = |graphs: &[&str]| {
        let opts = QueryOptions {
            graphs: Some(Arc::new(GraphAccess::graphs(
                Graphs::Only(GraphRule::new(graphs, &[])),
                Graphs::All,
            ))),
            ..Default::default()
        };
        let request = FormRequest::new(ex("alice"), settings.clone());
        let model = ds.forms().model(&request, &opts).unwrap();
        let json = serde_json::to_value(model).unwrap();
        ["Named", "Any", "Plain"].map(|s| {
            let nodes = json["shapes"]["nodeShapes"].as_array().unwrap();
            nodes.contains(&json!(ex(s)))
        })
    };
    assert_eq!(
        shapes_for(&["default", "urn:shapes", "urn:hidden"]),
        [true, true, true]
    );
    assert_eq!(
        shapes_for(&["default", "urn:shapes"]),
        [false, false, true],
        "a target query read a graph the caller cannot read"
    );
    // a caller without the default graph gets no targets from it either
    assert_eq!(
        shapes_for(&["urn:shapes", "urn:hidden"]),
        [true, true, false]
    );
}

#[test]
fn targets_of_a_union_leave_out_graphs_named_by_blank_nodes_without_a_grant() {
    use oxrdf::{BlankNode, GraphName, Quad};
    use sparkles::access::{GraphAccess, GraphRule, Graphs};
    use sparkles::sparql::QueryOptions;
    use std::sync::Arc;
    let store = sparkles::store::Store::in_memory(sparkles::store::StoreOptions {
        union_default_graph: true,
        ..Default::default()
    });
    let ds = Dataset::from_store(store);
    ds.update(&format!(
        "PREFIX ex: <{EX}> INSERT DATA {{ GRAPH <urn:data> {{ ex:alice ex:name \"Alice\" }} }}"
    ))
    .unwrap();
    ds.transaction(|txn| {
        txn.insert(
            Quad::new(
                NamedNode::new(ex("alice")).unwrap(),
                NamedNode::new(ex("secret")).unwrap(),
                lit("x"),
                GraphName::BlankNode(BlankNode::new("graph").unwrap()),
            )
            .as_ref(),
        )
        .map(|_| ())
    })
    .unwrap();
    add_check_shape(
        &ds,
        "ex:Where a sh:NodeShape ; sh:targetWhere [ sh:property [ sh:path ex:secret ; sh:minCount 1 ] ] ; sh:property [ sh:path ex:name ] . \
         ex:Subjects a sh:NodeShape ; sh:targetSubjectsOf ex:secret ; sh:property [ sh:path ex:name ] . \
         ex:Open a sh:NodeShape ; sh:targetSubjectsOf ex:name ; sh:property [ sh:path ex:name ] .",
    );
    let settings = FormSettings {
        shapes: ShapesSource::Graphs,
        graphs: vec!["urn:shapes".into()],
        ..Default::default()
    };
    let shapes_for = |blank_nodes: bool| {
        let rule = GraphRule {
            blank_nodes,
            ..GraphRule::new(["urn:data", "urn:shapes"], &[])
        };
        let opts = QueryOptions {
            graphs: Some(Arc::new(GraphAccess::graphs(
                Graphs::Only(rule),
                Graphs::none(),
            ))),
            ..Default::default()
        };
        let request = FormRequest::new(ex("alice"), settings.clone());
        let model = ds.forms().model(&request, &opts).unwrap();
        let json = serde_json::to_value(model).unwrap();
        ["Where", "Subjects", "Open"].map(|s| {
            let nodes = json["shapes"]["nodeShapes"].as_array().unwrap();
            nodes.contains(&json!(ex(s)))
        })
    };
    assert_eq!(shapes_for(true), [true, true, true]);
    assert_eq!(shapes_for(false), [false, false, true]);
}
