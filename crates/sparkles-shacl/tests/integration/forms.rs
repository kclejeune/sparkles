//! The fields of editing forms (`sparkles_shacl::form`, spec U02): the non-validating
//! characteristics the parser keeps, the shapes that apply to a node, and the fields of
//! their property shapes merged by path.

use oxrdf::{NamedNode, Term};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_shacl::form::{FieldGroup, FieldPath, form_layout, form_layout_with, pick_lang};
use sparkles_shacl::shapes::Constraint;
use sparkles_shacl::{Shapes, ValidateOptions, shapes_for_node};
use std::fmt::Write;

const SHAPES: &str = r#"
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix ex: <http://ex.org/> .
@prefix dash: <http://datashapes.org/dash#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .

ex:Identity a sh:PropertyGroup ; rdfs:label "Identity"@en, "Identité"@fr ; sh:order 1 .

ex:PersonShape a sh:NodeShape ; sh:targetClass ex:Person ;
  sh:property [ sh:path ex:name ; sh:name "Name"@en, "Nom"@fr ; sh:minCount 1 ;
                sh:datatype xsd:string ; sh:order 1 ; sh:group ex:Identity ;
                sh:description "The full name" ] ;
  sh:property [ sh:path ex:email ; sh:maxCount 1 ; sh:pattern "^[^@]+@[^@]+$" ; sh:order 2 ] ;
  sh:property [ sh:path ex:worksFor ; sh:class ex:Org ; sh:minCount 1 ] ;
  sh:property [ sh:path ex:role ; sh:in ( "Engineer" "Manager" "Other" ) ] ;
  sh:property [ sh:path [ sh:inversePath ex:member ] ; sh:class ex:Team ] ;
  sh:property [ sh:path ( ex:worksFor ex:name ) ; sh:maxCount 1 ] ;
  sh:property [ sh:path ex:bio ; sh:datatype xsd:string ; dash:singleLine false ;
                dash:editor dash:TextAreaEditor ] ;
  sh:property [ sh:path ex:id ; dash:readOnly true ; sh:defaultValue "x" ] ;
  sh:node ex:Aged .

ex:Aged a sh:NodeShape ; sh:name "Age facts" ;
  sh:property [ sh:path ex:age ; sh:datatype xsd:integer ; sh:minInclusive 0 ; sh:maxInclusive 150 ] .

ex:EmployeeShape a sh:NodeShape ; sh:targetClass ex:Employee ;
  sh:property [ sh:path ex:name ; sh:minCount 2 ; sh:maxLength 40 ] ;
  sh:property [ sh:path ex:age ; sh:minInclusive 18 ; sh:maxInclusive 200 ] .

ex:Off a sh:NodeShape ; sh:targetClass ex:Person ; sh:deactivated true ;
  sh:property [ sh:path ex:zzz ; sh:minCount 1 ] .

ex:OrgShape a sh:NodeShape ; sh:targetClass ex:Org ;
  sh:property [ sh:path ex:name ; sh:minCount 1 ] .
"#;

const DATA: &str = r#"
@prefix ex: <http://ex.org/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:Employee rdfs:subClassOf ex:Person .
ex:alice a ex:Employee ; ex:name "Alice" .
ex:bob a ex:Person .
ex:acme a ex:Org .
"#;

fn ex(s: &str) -> NamedNode {
    NamedNode::new(format!("http://ex.org/{s}")).unwrap()
}

fn store() -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        DATA.as_bytes().to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s
}

fn shapes() -> Shapes {
    Shapes::parse(SHAPES, RdfFormat::Turtle, None).unwrap()
}

#[test]
fn controlled_layout_keeps_merged_fields_and_uses_one_shared_allowance() {
    let shapes = shapes();
    let selected =
        ["PersonShape", "EmployeeShape"].map(|name| shapes.shape_id(&ex(name).into()).unwrap());
    let ordinary = form_layout(&shapes, &selected);
    let mut spent = 0;
    let mut check = || {
        spent += 1;
        anyhow::ensure!(spent <= 10_000, "layout allowance exhausted");
        Ok(())
    };
    let controlled = form_layout_with(&shapes, &selected, &mut check).unwrap();
    assert_eq!(format!("{controlled:?}"), format!("{ordinary:?}"));
    let first = spent;
    let mut check = || {
        spent += 1;
        anyhow::ensure!(spent < first * 2, "layout allowance exhausted");
        Ok(())
    };
    let failure = form_layout_with(&shapes, &selected, &mut check).unwrap_err();
    assert_eq!(failure.to_string(), "layout allowance exhausted");
}

#[test]
fn controlled_layout_stops_before_copying_one_large_label_or_path() {
    for predicate in [false, true] {
        let large = "x".repeat(1024 * 1024);
        let property = if predicate {
            format!("sh:path <http://ex.org/{large}>")
        } else {
            format!("sh:path ex:p ; sh:name \"{large}\"")
        };
        let text = format!(
            "@prefix sh: <http://www.w3.org/ns/shacl#> .\n\
             @prefix ex: <http://ex.org/> .\n\
             ex:S a sh:NodeShape ; sh:property [ {property} ] ."
        );
        let shapes = Shapes::parse(&text, RdfFormat::Turtle, None).unwrap();
        let root = shapes.shape_id(&ex("S").into()).unwrap();
        let mut spent = 0;
        let failure = form_layout_with(&shapes, &[root], &mut || {
            spent += 1;
            anyhow::ensure!(spent <= 20, "layout allowance exhausted");
            Ok(())
        })
        .unwrap_err();
        assert_eq!(failure.to_string(), "layout allowance exhausted");
        assert_eq!(spent, 21);
    }
}

#[test]
fn controlled_layout_preserves_cancellation_and_rejects_deep_expansion() {
    let shapes = shapes();
    let root = shapes.shape_id(&ex("PersonShape").into()).unwrap();
    let failure =
        form_layout_with(&shapes, &[root], &mut || anyhow::bail!("cancelled")).unwrap_err();
    assert_eq!(failure.to_string(), "cancelled");

    let mut text = String::from(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .\n\
         @prefix ex: <http://ex.org/> .\n",
    );
    for n in 0..80 {
        text.push_str(&format!("ex:S{n} sh:node ex:S{} .\n", n + 1));
    }
    text.push_str("ex:S80 sh:property [ sh:path ex:p ] .");
    let shapes = Shapes::parse(&text, RdfFormat::Turtle, None).unwrap();
    let root = shapes.shape_id(&ex("S0").into()).unwrap();
    let failure = form_layout_with(&shapes, &[root], &mut || Ok(())).unwrap_err();
    assert!(failure.to_string().contains("nesting exceeds"));
}

fn shape_chain(edges: usize) -> String {
    let mut text = String::from(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .\n\
         @prefix ex: <http://ex.org/> .\n\
         ex:S0 a sh:NodeShape .\n",
    );
    for node in 0..edges {
        writeln!(text, "ex:S{node} sh:node ex:S{} .", node + 1).unwrap();
    }
    text
}

#[test]
fn parser_keeps_long_cyclic_shape_chains() {
    let edges = 256;
    let mut text = shape_chain(edges);
    writeln!(text, "ex:S{edges} sh:node ex:S0 .").unwrap();
    let shapes = Shapes::parse(&text, RdfFormat::Turtle, None).unwrap();
    assert_eq!(shapes.shapes().len(), edges + 1);
    for node in 0..=edges {
        let current = shapes.shape_id(&ex(&format!("S{node}")).into()).unwrap();
        let next = shapes
            .shape_id(&ex(&format!("S{}", (node + 1) % (edges + 1))).into())
            .unwrap();
        assert!(matches!(
            shapes.shapes()[current].constraints.as_slice(),
            [Constraint::Node(id)] if *id == next
        ));
    }
}

#[test]
fn controlled_layout_keeps_the_shape_depth_boundary() {
    let mut text = shape_chain(65);
    text.push_str("ex:S65 sh:property [ sh:path ex:p ] .");
    let shapes = Shapes::parse(&text, RdfFormat::Turtle, None).unwrap();
    let within = shapes.shape_id(&ex("S1").into()).unwrap();
    let layout = form_layout_with(&shapes, &[within], &mut || Ok(())).unwrap();
    assert_eq!(layout.fields.len(), 1);
    assert_eq!(layout.fields[0].path, FieldPath::Predicate(ex("p")));
    let beyond = shapes.shape_id(&ex("S0").into()).unwrap();
    let failure = form_layout_with(&shapes, &[beyond], &mut || Ok(())).unwrap_err();
    assert_eq!(
        failure.to_string(),
        "form shape nesting exceeds the preparation limit"
    );
}

#[test]
fn parser_keeps_the_path_depth_boundary_after_shape_descent() {
    for depth in [64, 65] {
        let mut text = shape_chain(192);
        text.push_str("ex:S192 sh:property ex:Terminal .\nex:Terminal sh:path _:path0 .\n");
        for step in 0..depth - 1 {
            writeln!(text, "_:path{step} sh:inversePath _:path{} .", step + 1).unwrap();
        }
        writeln!(text, "_:path{} sh:inversePath ex:p .", depth - 1).unwrap();
        match depth {
            64 => {
                let shapes = Shapes::parse(&text, RdfFormat::Turtle, None).unwrap();
                assert!(shapes.shape(&ex("Terminal").into()).unwrap().path.is_some());
            }
            65 => {
                let error = Shapes::parse(&text, RdfFormat::Turtle, None).err().unwrap();
                assert!(format!("{error:#}").contains("property path nested too deeply"));
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn controlled_layout_handles_cycles_and_repeated_allowed_value_intersections() {
    let text = r#"
        @prefix sh: <http://www.w3.org/ns/shacl#> .
        @prefix ex: <http://ex.org/> .
        ex:A sh:node ex:B ; sh:property [ sh:path ex:p ; sh:in ("a" "b" "c") ] .
        ex:B sh:node ex:A ; sh:property [ sh:path ex:p ; sh:in ("b" "c") ; sh:in ("c" "d") ] .
    "#;
    let shapes = Shapes::parse(text, RdfFormat::Turtle, None).unwrap();
    let root = shapes.shape_id(&ex("A").into()).unwrap();
    let ordinary = form_layout(&shapes, &[root]);
    let controlled = form_layout_with(&shapes, &[root], &mut || Ok(())).unwrap();
    assert_eq!(format!("{controlled:?}"), format!("{ordinary:?}"));
    assert_eq!(controlled.fields.len(), 1);
    assert_eq!(
        controlled.fields[0].constraints.allowed.as_ref().unwrap(),
        &vec![Term::Literal(oxrdf::Literal::new_simple_literal("c"))]
    );
}

fn controlled_with_allowance(
    shapes: &Shapes,
    selected: &[sparkles_shacl::shapes::ShapeId],
    allowance: usize,
) -> anyhow::Result<sparkles_shacl::form::FormLayout> {
    let mut work = 0;
    form_layout_with(shapes, selected, &mut || {
        work += 1;
        anyhow::ensure!(work <= allowance, "layout allowance exhausted");
        Ok(())
    })
}

#[test]
fn controlled_layout_admits_node_constraint_comparisons() {
    let mut text = String::from(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .\n@prefix ex: <http://ex.org/> .\n",
    );
    for n in 0..80 {
        text.push_str(&format!(
            "ex:S sh:property ex:P{n} . ex:P{n} sh:path ex:p ; sh:node ex:N{n} .\n"
        ));
    }
    let shapes = Shapes::parse(&text, RdfFormat::Turtle, None).unwrap();
    let root = shapes.shape_id(&ex("S").into()).unwrap();
    let failure = controlled_with_allowance(&shapes, &[root], 4_000).unwrap_err();
    assert_eq!(failure.to_string(), "layout allowance exhausted");
    let ordinary = form_layout(&shapes, &[root]);
    let controlled = controlled_with_allowance(&shapes, &[root], 100_000).unwrap();
    assert_eq!(format!("{controlled:?}"), format!("{ordinary:?}"));
    assert_eq!(controlled.fields[0].constraints.node.len(), 80);
}

fn repeated_intersection(language: bool) {
    let predicate = if language { "sh:languageIn" } else { "sh:in" };
    let mut text = format!(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .\n@prefix ex: <http://ex.org/> .\n\
         ex:A sh:property [ sh:path ex:p ; {predicate} ( {} ) ] .\n\
         ex:B sh:property ex:P . ex:P sh:path ex:p .\n",
        "\"en\" ".repeat(128),
    );
    // Distinct list identities preserve every repeated intersection constraint.
    for _ in 0..64 {
        text.push_str(&format!("ex:P {predicate} ( \"en\" ) .\n"));
    }
    let shapes = Shapes::parse(&text, RdfFormat::Turtle, None).unwrap();
    let selected = ["A", "B"].map(|name| shapes.shape_id(&ex(name).into()).unwrap());
    let failure = controlled_with_allowance(&shapes, &selected, 4_000).unwrap_err();
    assert_eq!(failure.to_string(), "layout allowance exhausted");
    let ordinary = form_layout(&shapes, &selected);
    let controlled = controlled_with_allowance(&shapes, &selected, 200_000).unwrap();
    assert_eq!(format!("{controlled:?}"), format!("{ordinary:?}"));
    let constraints = &controlled.fields[0].constraints;
    let retained = if language {
        constraints.language_in.as_ref().unwrap().len()
    } else {
        constraints.allowed.as_ref().unwrap().len()
    };
    assert_eq!(
        retained, 128,
        "legacy intersections retain matching duplicates"
    );
}

#[test]
fn controlled_layout_admits_retained_allowed_value_multiplicity() {
    repeated_intersection(false);
}

#[test]
fn controlled_layout_admits_retained_language_multiplicity() {
    repeated_intersection(true);
}

#[test]
fn controlled_layout_refuses_uncontrolled_composite_range_comparisons() {
    let datatype = sparkles_core::sparql::cdt::LIST;
    let large = format!("[{}0]", "0,".repeat(4_096));
    let nested = format!("{}0{}", "[".repeat(32), "]".repeat(32));
    for predicate in [
        "minInclusive",
        "minExclusive",
        "maxInclusive",
        "maxExclusive",
    ] {
        for lexical in [&large, &nested] {
            assert!(sparkles_core::sparql::cdt::parse_list(lexical).is_some());
            let text = format!(
                "@prefix sh: <http://www.w3.org/ns/shacl#> .\n@prefix ex: <http://ex.org/> .\n\
                 ex:A sh:property [ sh:path ex:p ; sh:{predicate} \"{lexical}\"^^<{datatype}> ] .\n\
                 ex:B sh:property [ sh:path ex:p ; sh:{predicate} \"[1]\"^^<{datatype}> ] ."
            );
            let shapes = Shapes::parse(&text, RdfFormat::Turtle, None).unwrap();
            let selected = ["A", "B"].map(|name| shapes.shape_id(&ex(name).into()).unwrap());
            // A first bound only stores admitted metadata, with no CDT parser call.
            let first = controlled_with_allowance(&shapes, &selected[..1], 1_000).unwrap();
            assert_eq!(
                format!("{first:?}"),
                format!("{:?}", form_layout(&shapes, &selected[..1]))
            );
            let failure = controlled_with_allowance(&shapes, &selected, 1_000).unwrap_err();
            assert!(failure.to_string().contains("composite range comparison"));
        }
    }
}

#[test]
fn controlled_layout_keeps_incomparable_composite_bound_kinds() {
    let list = sparkles_core::sparql::cdt::LIST;
    let map = sparkles_core::sparql::cdt::MAP;
    for first in ["0".to_owned(), format!("\"[0]\"^^<{list}>")] {
        let text = format!(
            "@prefix sh: <http://www.w3.org/ns/shacl#> .\n@prefix ex: <http://ex.org/> .\n\
             ex:A sh:property [ sh:path ex:p ; sh:minInclusive {first} ] .\n\
             ex:B sh:property [ sh:path ex:p ; sh:minInclusive \"{{}}\"^^<{map}> ] .\n\
             ex:C sh:property [ sh:path ex:p ; sh:minInclusive \"{{}}\"^^<{map}> ] ."
        );
        let shapes = Shapes::parse(&text, RdfFormat::Turtle, None).unwrap();
        let selected = ["A", "B", "C"].map(|name| shapes.shape_id(&ex(name).into()).unwrap());
        let controlled = controlled_with_allowance(&shapes, &selected, 1_000).unwrap();
        assert_eq!(
            format!("{controlled:?}"),
            format!("{:?}", form_layout(&shapes, &selected))
        );
    }
}

#[test]
fn the_parser_keeps_names_orders_groups_and_dash_hints() {
    let shapes = shapes();
    let name = shapes
        .shapes()
        .iter()
        .find(|s| s.info().description_is("The full name"))
        .expect("the name shape");
    let info = name.info();
    assert_eq!(info.order, Some(1.0));
    assert_eq!(info.names.len(), 2);
    let g = info.group.clone().unwrap();
    assert_eq!(g, Term::from(ex("Identity")));
    let group = shapes.group(&g).unwrap();
    assert_eq!(group.order, Some(1.0));
    assert_eq!(
        pick_lang(&group.labels, Some("fr")).unwrap().value(),
        "Identité"
    );
    assert_eq!(
        pick_lang(&group.labels, Some("de")).unwrap().value(),
        "Identity"
    );
    assert_eq!(pick_lang(&info.names, None).unwrap().value(), "Name");
    let bio = shapes
        .shapes()
        .iter()
        .find(|s| s.info().single_line == Some(false))
        .unwrap();
    assert_eq!(
        bio.info().editor.as_ref().unwrap().as_str(),
        "http://datashapes.org/dash#TextAreaEditor"
    );
    let id = shapes.shapes().iter().find(|s| s.info().read_only).unwrap();
    assert_eq!(
        id.info().default_value,
        Some(Term::from(oxrdf::Literal::new_simple_literal("x")))
    );
    // shapes without any keep no box
    let org = shapes.shape(&ex("OrgShape").into()).unwrap();
    assert!(org.info.is_none());
}

trait Described {
    fn description_is(&self, s: &str) -> bool;
}

impl Described for sparkles_shacl::ShapeInfo {
    fn description_is(&self, s: &str) -> bool {
        self.descriptions.iter().any(|d| d.value() == s)
    }
}

#[test]
fn shapes_apply_by_class_with_subclasses_and_skip_deactivated_ones() {
    let store = store();
    let snap = store.snapshot();
    let shapes = shapes();
    let names = |node: &str| -> Vec<String> {
        let mut v: Vec<String> = shapes_for_node(
            &snap,
            &shapes,
            &ex(node).into(),
            &ValidateOptions::default(),
        )
        .unwrap()
        .into_iter()
        .map(|si| shapes.shapes()[si].node.to_string())
        .collect();
        v.sort();
        v
    };
    assert_eq!(
        names("alice"),
        vec![
            "<http://ex.org/EmployeeShape>",
            "<http://ex.org/PersonShape>"
        ]
    );
    assert_eq!(names("bob"), vec!["<http://ex.org/PersonShape>"]);
    assert_eq!(names("acme"), vec!["<http://ex.org/OrgShape>"]);
    assert!(names("nobody").is_empty());
}

#[test]
fn fields_merge_by_path_and_keep_the_stricter_constraints() {
    let store = store();
    let snap = store.snapshot();
    let shapes = shapes();
    let applying = shapes_for_node(
        &snap,
        &shapes,
        &ex("alice").into(),
        &ValidateOptions::default(),
    )
    .unwrap();
    let layout = form_layout(&shapes, &applying);
    let mut ids: Vec<String> = layout.fields.iter().map(|f| f.id()).collect();
    ids.sort();
    assert_eq!(
        ids,
        vec![
            "<http://ex.org/age>",
            "<http://ex.org/bio>",
            "<http://ex.org/email>",
            "<http://ex.org/id>",
            "<http://ex.org/name>",
            "<http://ex.org/role>",
            "<http://ex.org/worksFor>",
            "<http://ex.org/worksFor>/<http://ex.org/name>",
            "^<http://ex.org/member>",
        ]
    );
    let field = |id: &str| layout.fields.iter().find(|f| f.id() == id).unwrap();
    let name = field("<http://ex.org/name>");
    assert_eq!(name.sources.len(), 2);
    assert_eq!(name.constraints.min_count, Some(2));
    assert_eq!(name.constraints.max_length, Some(40));
    assert_eq!(name.widget(), "text");
    assert_eq!(name.group, Some(FieldGroup::Group(ex("Identity").into())));
    let age = field("<http://ex.org/age>");
    // reached through sh:node: grouped under the node shape
    assert_eq!(age.group, Some(FieldGroup::Shape(ex("Aged").into())));
    assert_eq!(
        age.constraints
            .min_inclusive
            .as_ref()
            .unwrap()
            .term
            .to_string(),
        "\"18\"^^<http://www.w3.org/2001/XMLSchema#integer>"
    );
    assert_eq!(
        age.constraints
            .max_inclusive
            .as_ref()
            .unwrap()
            .term
            .to_string(),
        "\"150\"^^<http://www.w3.org/2001/XMLSchema#integer>"
    );
    assert_eq!(age.widget(), "number");
    assert_eq!(field("<http://ex.org/role>").widget(), "radio");
    assert_eq!(field("<http://ex.org/worksFor>").widget(), "entity");
    assert_eq!(field("<http://ex.org/bio>").widget(), "textarea");
    assert_eq!(field("<http://ex.org/email>").widget(), "text");
    assert!(field("<http://ex.org/id>").read_only);
    assert!(matches!(
        field("^<http://ex.org/member>").path,
        FieldPath::Inverse(_)
    ));
    assert!(matches!(
        field("<http://ex.org/worksFor>/<http://ex.org/name>").path,
        FieldPath::Complex(_)
    ));
    assert!(!layout.closed);
}

#[test]
fn value_alternatives_and_list_constraints_reach_the_layout_in_both_builders() {
    let text = r#"
@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex.org/> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
ex:S a sh:NodeShape ; sh:targetNode ex:a ;
  sh:property [ sh:path ex:v ; sh:xone ( [ sh:datatype xsd:string ; sh:name "Text" ]
                                         [ sh:class ex:Org ] ) ] ;
  sh:property [ sh:path ex:w ; sh:or ( [ sh:property [ sh:path ex:x ] ] [ sh:class ex:Org ] ) ] ;
  sh:property [ sh:path ex:l ; sh:memberShape [ sh:datatype xsd:integer ] ;
                sh:minListLength 1 ; sh:maxListLength 4 ; sh:uniqueMembers true ] .
"#;
    let shapes = Shapes::parse(text, RdfFormat::Turtle, None).unwrap();
    let s = shapes
        .shape_id(&Term::NamedNode(ex("S")))
        .expect("the node shape");
    let mut units = 0usize;
    for layout in [
        form_layout(&shapes, &[s]),
        form_layout_with(&shapes, &[s], &mut || {
            units += 1;
            Ok(())
        })
        .unwrap(),
    ] {
        let field = |p: &str| {
            layout
                .fields
                .iter()
                .find(|f| f.path == FieldPath::Predicate(ex(p)))
                .unwrap()
        };
        let v = field("v");
        let alt = v.constraints.alternatives.as_ref().expect("value options");
        assert_eq!(alt.kind.name(), "xone");
        assert_eq!(alt.options.len(), 2);
        assert_eq!(alt.options[0].names[0].value(), "Text");
        assert_eq!(alt.options[1].constraints.classes, vec![ex("Org")]);
        assert!(
            v.constraints.server.is_empty(),
            "{:?}",
            v.constraints.server
        );
        // an option with property shapes is the server's
        let w = field("w");
        assert!(w.constraints.alternatives.is_none());
        assert!(
            w.constraints
                .server
                .iter()
                .any(|c| c.ends_with("OrConstraintComponent"))
        );
        let l = field("l");
        assert_eq!(l.widget(), "list");
        let list = l.constraints.list.as_ref().unwrap();
        assert_eq!(
            (list.min_length, list.max_length, list.unique),
            (Some(1), Some(4), true)
        );
        assert_eq!(
            list.member.datatype.as_ref().map(|d| d.as_str()),
            Some("http://www.w3.org/2001/XMLSchema#integer")
        );
    }
    assert!(units > 0);
}

#[test]
fn a_member_shape_that_names_itself_ends_at_one_level() {
    let text = r#"
@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex.org/> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
ex:S a sh:NodeShape ; sh:targetNode ex:a ;
  sh:property [ sh:path ex:l ; sh:memberShape ex:M ] .
ex:M sh:memberShape ex:M ; sh:minListLength 1 ; sh:datatype xsd:integer .
"#;
    let shapes = Shapes::parse(text, RdfFormat::Turtle, None).unwrap();
    let s = shapes
        .shape_id(&Term::NamedNode(ex("S")))
        .expect("the node shape");
    for layout in [
        form_layout(&shapes, &[s]),
        form_layout_with(&shapes, &[s], &mut || Ok(())).unwrap(),
    ] {
        let l = &layout.fields[0];
        let list = l.constraints.list.as_ref().expect("a list field");
        assert!(list.member.list.is_none());
        assert_eq!(
            list.member.datatype.as_ref().map(|d| d.as_str()),
            Some("http://www.w3.org/2001/XMLSchema#integer")
        );
        assert!(
            list.member
                .server
                .iter()
                .any(|c| c.ends_with("MemberShapeConstraintComponent"))
        );
    }
}

#[test]
fn node_choices_keep_shared_paths_and_branch_constraints_separate() {
    let text = r#"
@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex.org/> .
ex:S a sh:NodeShape ; sh:property [ sh:path ex:p ; sh:maxCount 2 ] ;
  sh:xone ( [ sh:property [ sh:path ex:p ; sh:minCount 1 ] ]
            [ sh:property [ sh:path ex:p ; sh:maxCount 0 ] ] ) .
"#;
    let shapes = Shapes::parse(text, RdfFormat::Turtle, None).unwrap();
    let s = shapes.shape_id(&Term::NamedNode(ex("S"))).unwrap();
    let mut units = 0;
    let controlled = form_layout_with(&shapes, &[s], &mut || {
        units += 1;
        Ok(())
    })
    .unwrap();
    for layout in [form_layout(&shapes, &[s]), controlled] {
        assert_eq!(layout.fields.len(), 1);
        assert_eq!(layout.common_fields, 1);
        assert_eq!(layout.fields[0].constraints.max_count, Some(2));
        assert_eq!(layout.fields[0].constraints.min_count, None);
        let choice = &layout.choices[0];
        assert_eq!(choice.kind.name(), "xone");
        let first = &choice.options[0].fields[0].constraints;
        let second = &choice.options[1].fields[0].constraints;
        assert_eq!((first.min_count, first.max_count), (Some(1), None));
        assert_eq!((second.min_count, second.max_count), (None, Some(0)));
    }
    assert!(controlled_with_allowance(&shapes, &[s], units - 1).is_err());
}

#[test]
fn repeated_node_options_share_one_expansion_allowance() {
    for (count, properties, bound) in [(65, 1, "node"), (48, 12, "field")] {
        let branches = "ex:Shared ".repeat(count);
        let fields: String = (0..properties)
            .map(|i| format!("sh:property [ sh:path ex:p{i} ] ; "))
            .collect();
        let text = format!(
            "@prefix sh: <http://www.w3.org/ns/shacl#> .
            @prefix ex: <http://ex.org/> .
            ex:S sh:property [ sh:path ex:base ] ; sh:xone ( {branches} ) .
            ex:Shared {fields} a sh:NodeShape ."
        );
        let shapes = Shapes::parse(&text, RdfFormat::Turtle, None).unwrap();
        let s = shapes.shape_id(&Term::NamedNode(ex("S"))).unwrap();
        let error = form_layout_with(&shapes, &[s], &mut || Ok(())).unwrap_err();
        assert!(
            error.to_string().contains(&format!("{bound} allowance")),
            "{error}"
        );
        let ordinary = form_layout(&shapes, &[s]);
        assert!(ordinary.choices.is_empty());
        assert_eq!(ordinary.fields.len(), 1);
        assert_eq!(ordinary.fields[0].path, FieldPath::Predicate(ex("base")));
    }
}
