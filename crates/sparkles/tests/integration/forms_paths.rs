//! Editing the values of sequence, alternative and repeated paths in forms (spec U02
//! §2.3.2): which values one triple names, where a new value goes, and the changes a save
//! refuses because it could not say what they do to the other values.

use oxrdf::{BlankNode, Literal, NamedNode, Term};
use serde_json::{Value, json};
use sparkles::Dataset;
use sparkles::forms::{
    FieldChange, FormChange, FormRequest, FormSaved, FormSettings, MAX_PATH_ROWS, NodeChange,
    ShapesSource,
};
use std::collections::BTreeMap;

const PREFIXES: &str = "@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex/> . ";

fn lit(s: &str) -> Term {
    Literal::new_simple_literal(s).into()
}

fn iri(s: &str) -> Term {
    NamedNode::new(format!("http://ex/{s}")).unwrap().into()
}

fn settings() -> FormSettings {
    FormSettings {
        shapes: ShapesSource::Graphs,
        graphs: vec!["urn:shapes".into()],
        ..Default::default()
    }
}

/// A dataset whose shape targets `ex:root` with one field on `path`.
fn dataset(path: &str, more: &str, data: &str) -> Dataset {
    let ds = Dataset::memory();
    ds.load_str_into(
        &format!(
            "{PREFIXES} ex:S a sh:NodeShape ; sh:targetNode ex:root ; \
             sh:property [ sh:path {path} ; sh:name \"P\" {more} ] ."
        ),
        sparkles::io::RdfFormat::Turtle,
        "urn:shapes",
    )
    .unwrap();
    ds.update(&format!("PREFIX ex: <http://ex/> INSERT DATA {{ {data} }}"))
        .unwrap();
    ds
}

/// The field on the path, as the form answers it.
fn field(ds: &Dataset) -> Value {
    let request = FormRequest::new("http://ex/root", settings());
    let model = ds.forms().model(&request, &Default::default()).unwrap();
    let model = serde_json::to_value(model).unwrap();
    let fields = model["fields"].as_array().unwrap();
    fields.iter().find(|f| f["label"] == "P").unwrap().clone()
}

/// The values of the field: its lexical form, and whether a change can name it.
fn values(ds: &Dataset) -> Vec<(String, bool)> {
    let field = field(ds);
    let values = field["values"].as_array().unwrap();
    values
        .iter()
        .map(|v| {
            assert_eq!(
                v.get("reason"),
                (v["readOnly"] == true).then_some(&json!("complex-path"))
            );
            let text = v["term"]["value"].as_str().unwrap();
            (text.replace("http://ex/", ""), v["readOnly"] != true)
        })
        .collect()
}

fn change(ds: &Dataset, remove: &[Term], add: &[Term], expect: &[Term]) -> FormChange {
    let id = field(ds)["id"].as_str().unwrap().to_owned();
    FormChange {
        focus: "http://ex/root".into(),
        changes: vec![FieldChange {
            field: id.clone(),
            remove: remove.to_vec(),
            add: add.to_vec(),
            list: None,
        }],
        expect: BTreeMap::from([(id, expect.to_vec())]),
        settings: settings(),
        ..Default::default()
    }
}

fn save(ds: &Dataset, change: &FormChange) {
    match ds.forms().save(change, &Default::default()).unwrap() {
        FormSaved::Saved(receipt) => assert!(receipt.committed),
        FormSaved::Conflict(c) => panic!("the save conflicts: {c:?}"),
    }
}

fn refused(ds: &Dataset, change: &FormChange) -> String {
    let head = ds.snapshot().commit;
    let error = ds
        .forms()
        .save(change, &Default::default())
        .expect_err("the change must be refused");
    assert_eq!(ds.snapshot().commit, head);
    error.to_string()
}

fn holds(ds: &Dataset, pattern: &str) -> bool {
    ds.ask(&format!("PREFIX ex: <http://ex/> ASK {{ {pattern} }}"))
        .unwrap()
}

#[test]
fn a_sequence_with_one_end_takes_replacements_and_new_values_there() {
    let ds = dataset(
        "( ex:worksFor ex:name )",
        "",
        "ex:root ex:worksFor ex:acme . ex:acme ex:name \"Acme\" . ex:other ex:name \"Acme\" .",
    );
    let f = field(&ds);
    assert_eq!(f["editable"], true);
    assert_eq!(f.get("addable"), None);
    assert_eq!(values(&ds), [("Acme".into(), true)]);
    save(
        &ds,
        &change(
            &ds,
            &[lit("Acme")],
            &[lit("Acme Ltd"), lit("ACME")],
            &[lit("Acme")],
        ),
    );
    assert!(holds(
        &ds,
        "ex:acme ex:name \"Acme Ltd\" , \"ACME\" . ex:other ex:name \"Acme\" \
         FILTER NOT EXISTS { ex:acme ex:name \"Acme\" } \
         FILTER NOT EXISTS { ex:root ex:name ?n }"
    ));
}

#[test]
fn a_sequence_with_several_ends_replaces_each_value_in_its_place() {
    let ds = dataset(
        "( ex:knows ex:name )",
        "",
        "ex:root ex:knows ex:a , ex:b , ex:c . ex:a ex:name \"A\" , \"Same\" . \
         ex:b ex:name \"B\" , \"Same\" . ex:c ex:name \"C\" .",
    );
    let f = field(&ds);
    assert_eq!(f["editable"], true);
    assert_eq!(f["addable"], false);
    // two triples hold `Same`, so no change can name one of them
    assert_eq!(
        values(&ds),
        [
            ("A".into(), true),
            ("B".into(), true),
            ("C".into(), true),
            ("Same".into(), false),
        ]
    );
    let loaded = ["A", "B", "C", "Same"].map(lit);
    let e = refused(&ds, &change(&ds, &[], &[lit("N")], &loaded));
    assert!(e.contains("take the place"), "{e}");
    let e = refused(&ds, &change(&ds, &[lit("Same")], &[], &loaded));
    assert!(e.contains("does not name one triple"), "{e}");
    // `C` is replaced where it stood, and `A` goes without a replacement
    save(
        &ds,
        &change(&ds, &[lit("C"), lit("A")], &[lit("C2")], &loaded),
    );
    assert!(holds(
        &ds,
        "ex:c ex:name \"C2\" . ex:b ex:name \"B\" FILTER NOT EXISTS { ex:c ex:name \"C\" } \
         FILTER NOT EXISTS { ex:a ex:name \"A\" }"
    ));
}

#[test]
fn a_value_can_move_to_the_place_of_another_replaced_value() {
    let ds = dataset(
        "( ex:p ex:name )",
        "",
        "ex:root ex:p ex:a , ex:b . ex:a ex:name \"A\" . ex:b ex:name \"B\" .",
    );
    let loaded = ["A", "B"].map(lit);
    save(&ds, &change(&ds, &loaded, &[lit("B"), lit("C")], &loaded));
    assert!(holds(
        &ds,
        "ex:a ex:name \"B\" . ex:b ex:name \"C\" \
         FILTER NOT EXISTS { ex:a ex:name \"A\" } FILTER NOT EXISTS { ex:b ex:name \"B\" }"
    ));
}

#[test]
fn an_alternative_path_keeps_the_predicate_of_a_replaced_value() {
    let ds = dataset(
        "[ sh:alternativePath ( ex:nick ex:alias ) ]",
        "",
        "ex:root ex:nick \"n\" ; ex:alias \"a\" .",
    );
    assert_eq!(field(&ds)["addable"], false);
    save(
        &ds,
        &change(&ds, &[lit("a")], &[lit("a2")], &[lit("a"), lit("n")]),
    );
    assert!(holds(
        &ds,
        "ex:root ex:alias \"a2\" ; ex:nick \"n\" FILTER NOT EXISTS { ex:root ex:nick \"a2\" }"
    ));
}

#[test]
fn a_repeated_path_edits_the_value_that_leads_to_no_other() {
    let ds = dataset(
        "[ sh:oneOrMorePath ex:broader ]",
        "",
        "ex:root ex:broader ex:mid . ex:mid ex:broader ex:top .",
    );
    // without `root broader mid` the path loses `top` too
    assert_eq!(values(&ds), [("mid".into(), false), ("top".into(), true)]);
    let loaded = [iri("mid"), iri("top")];
    save(&ds, &change(&ds, &[iri("top")], &[iri("peak")], &loaded));
    assert!(holds(
        &ds,
        "ex:mid ex:broader ex:peak FILTER NOT EXISTS { ex:mid ex:broader ex:top }"
    ));
    // a resource without values has one place for the first
    let empty = dataset("[ sh:oneOrMorePath ex:broader ]", "", "ex:root ex:x 1 .");
    assert_eq!(field(&empty).get("addable"), None);
    save(&empty, &change(&empty, &[], &[iri("mid")], &[]));
    assert!(holds(&empty, "ex:root ex:broader ex:mid"));
}

#[test]
fn a_path_that_ends_with_an_inverse_step_writes_the_value_as_subject() {
    let ds = dataset(
        "( ex:team [ sh:inversePath ex:member ] )",
        "",
        "ex:root ex:team ex:t . ex:bob ex:member ex:t .",
    );
    let loaded = [iri("bob")];
    save(&ds, &change(&ds, &[iri("bob")], &[iri("ann")], &loaded));
    assert!(holds(
        &ds,
        "ex:ann ex:member ex:t FILTER NOT EXISTS { ex:bob ex:member ex:t }"
    ));
    let e = refused(&ds, &change(&ds, &[], &[lit("x")], &[iri("ann")]));
    assert!(e.contains("inverse step"), "{e}");
}

#[test]
fn a_path_without_an_end_or_past_its_allowance_is_read_only() {
    let ds = dataset("( ex:p ex:q )", "", "ex:root ex:x 1 .");
    let f = field(&ds);
    assert_eq!(
        (&f["editable"], &f["reason"]),
        (&json!(false), &json!("complex-path"))
    );
    assert!(
        ds.forms()
            .save(&change(&ds, &[], &[lit("x")], &[]), &Default::default())
            .is_err()
    );

    let mut data = String::new();
    for n in 0..=MAX_PATH_ROWS {
        data.push_str(&format!("ex:root ex:p ex:n{n} . "));
    }
    data.push_str("ex:n0 ex:q \"v\" .");
    let ds = dataset("( ex:p ex:q )", "", &data);
    let f = field(&ds);
    assert_eq!(
        (&f["editable"], &f["reason"]),
        (&json!(false), &json!("complex-path"))
    );
    assert_eq!((&f["truncated"], &f["values"]), (&json!(true), &json!([])));
    let e = refused(&ds, &change(&ds, &[], &[lit("x")], &[]));
    assert!(e.contains("index rows"), "{e}");
}

#[test]
fn a_stale_path_conflicts_and_a_change_to_a_followed_edge_is_refused() {
    let ds = dataset(
        "( ex:worksFor ex:name )",
        "] ; sh:property [ sh:path ex:worksFor ; sh:name \"Employer\"",
        "ex:root ex:worksFor ex:acme . ex:acme ex:name \"Acme\" . ex:zeta ex:name \"Zeta\" .",
    );
    let stale = change(&ds, &[lit("Acme")], &[lit("New")], &[lit("Acme")]);
    // the same save cannot move the path and edit what it leads to
    let mut both = stale.clone();
    both.changes.push(FieldChange {
        field: "<http://ex/worksFor>".into(),
        remove: vec![iri("acme")],
        add: vec![iri("zeta")],
        list: None,
    });
    both.expect
        .insert("<http://ex/worksFor>".into(), vec![iri("acme")]);
    let e = refused(&ds, &both);
    assert!(e.contains("one after the other"), "{e}");
    ds.update(
        "PREFIX ex: <http://ex/> DELETE DATA { ex:root ex:worksFor ex:acme } ; \
         INSERT DATA { ex:root ex:worksFor ex:zeta }",
    )
    .unwrap();
    let FormSaved::Conflict(conflicts) = ds.forms().save(&stale, &Default::default()).unwrap()
    else {
        panic!("the path leads elsewhere now");
    };
    assert_eq!(conflicts[0].now, [lit("Zeta")]);
    assert!(holds(
        &ds,
        "ex:acme ex:name \"Acme\" . ex:zeta ex:name \"Zeta\""
    ));
}

#[test]
fn nested_children_at_the_end_of_a_path_are_edited_and_added() {
    let ds = dataset(
        "( ex:site ex:address )",
        "; sh:node ex:Address ] . ex:Address sh:property [ sh:path ex:city",
        "ex:root ex:site ex:hq . ex:hq ex:address [ ex:city \"Lima\" ] .",
    );
    let request = FormRequest::new("http://ex/root", settings());
    let nested = ds
        .forms()
        .nested_model(&request, &Default::default())
        .unwrap();
    let Term::BlankNode(stored) = nested.nested_nodes[0].term.clone() else {
        panic!("the child is a blank node");
    };
    let id = field(&ds)["id"].as_str().unwrap().to_owned();
    let new = BlankNode::new("new1").unwrap();
    let city = |node: &BlankNode, remove: &[&str], add: &str, expect: &[&str]| NodeChange {
        node: node.clone(),
        parent: None,
        field: id.clone(),
        changes: vec![FieldChange {
            field: "<http://ex/city>".into(),
            remove: remove.iter().map(|v| lit(v)).collect(),
            add: vec![lit(add)],
            list: None,
        }],
        expect: if expect.is_empty() {
            BTreeMap::new()
        } else {
            BTreeMap::from([(
                "<http://ex/city>".into(),
                expect.iter().map(|v| lit(v)).collect(),
            )])
        },
    };
    let mut c = change(&ds, &[], &[new.clone().into()], &[stored.clone().into()]);
    c.nested = vec![
        city(&stored, &["Lima"], "Cusco", &["Lima"]),
        city(&new, &[], "Quito", &[]),
    ];
    save(&ds, &c);
    assert!(holds(
        &ds,
        "ex:hq ex:address [ ex:city \"Cusco\" ] , [ ex:city \"Quito\" ] \
         FILTER NOT EXISTS { ?x ex:city \"Lima\" }"
    ));
}

#[test]
fn the_check_follows_a_change_at_the_end_of_a_path() {
    let ds = dataset(
        "( ex:worksFor ex:name )",
        "; sh:minLength 3",
        "ex:root ex:worksFor ex:acme . ex:acme ex:name \"Acme\" .",
    );
    let c = change(&ds, &[lit("Acme")], &[lit("A")], &[lit("Acme")]);
    let check = ds.forms().check(&c, &Default::default()).unwrap();
    assert_eq!(check.conforms, Some(false));
    let results = check.results.unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["field"], field(&ds)["id"]);
}

#[test]
fn rows_of_other_graphs_count_against_the_allowance_of_a_path() {
    let ds = dataset(
        "( ex:p ex:q )",
        "",
        "GRAPH <urn:g> { ex:root ex:p ex:n0 . ex:n0 ex:q \"v\" }",
    );
    let scoped = || {
        let forms = ds.forms().in_graph("urn:g").unwrap();
        let request = FormRequest::new("http://ex/root", settings());
        let model = forms.model(&request, &Default::default()).unwrap();
        serde_json::to_value(model).unwrap()["fields"][0].clone()
    };
    assert_eq!(scoped()["values"][0]["term"]["value"], "v");
    let mut data = String::new();
    for n in 0..=MAX_PATH_ROWS {
        data.push_str(&format!("ex:root ex:p ex:n{n} . "));
    }
    ds.update(&format!(
        "PREFIX ex: <http://ex/> INSERT DATA {{ GRAPH <urn:other> {{ {data} }} }}"
    ))
    .unwrap();
    let f = scoped();
    assert_eq!((&f["truncated"], &f["values"]), (&json!(true), &json!([])));
}

#[test]
fn a_field_with_more_values_than_a_form_lists_refuses_direct_changes() {
    let mut data = String::from("ex:root ex:worksFor ex:acme . ");
    for n in 0..=sparkles::forms::MAX_FIELD_VALUES {
        data.push_str(&format!(
            "ex:root ex:name \"{n}\" . ex:acme ex:name \"{n}\" . "
        ));
    }
    for path in ["( ex:worksFor ex:name )", "ex:name"] {
        let ds = dataset(path, "", &data);
        let f = field(&ds);
        assert_eq!(
            (&f["editable"], &f["reason"], &f["truncated"]),
            (&json!(false), &json!("too-many"), &json!(true)),
            "{path}"
        );
        for c in [
            change(&ds, &[], &[lit("new")], &[]),
            change(&ds, &[lit("7")], &[], &[]),
        ] {
            let e = refused(&ds, &c);
            assert!(e.contains("more than 200 values"), "{path}: {e}");
        }
    }
}

#[test]
fn a_removed_child_takes_no_edge_that_another_changed_path_follows() {
    // the name is reached through the child, whose own quads go when it is removed
    let ds = dataset(
        "( [ sh:inversePath ex:link ] ex:name )",
        "] ; sh:property [ sh:path ex:child ; sh:node ex:Child ] . \
         ex:Child sh:property [ sh:path ex:city",
        "ex:root ex:child _:c . _:c ex:link ex:root ; ex:name \"N\" .",
    );
    let request = FormRequest::new("http://ex/root", settings());
    let nested = ds
        .forms()
        .nested_model(&request, &Default::default())
        .unwrap();
    let child = nested.nested_nodes[0].term.clone();
    let mut c = change(&ds, &[lit("N")], &[lit("M")], &[lit("N")]);
    save(&ds, &c);
    c = change(&ds, &[lit("M")], &[lit("N")], &[lit("M")]);
    c.changes.push(FieldChange {
        field: "<http://ex/child>".into(),
        remove: vec![child.clone()],
        add: vec![],
        list: None,
    });
    c.expect.insert("<http://ex/child>".into(), vec![child]);
    let e = refused(&ds, &c);
    assert!(e.contains("one after the other"), "{e}");
    assert!(holds(&ds, "ex:root ex:child ?c . ?c ex:name \"M\""));
}
