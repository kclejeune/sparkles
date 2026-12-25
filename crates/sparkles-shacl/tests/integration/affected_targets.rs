//! Exact SHACL target semantics during bounded affected-target admission.

use oxrdf::{NamedNode, Term};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_shacl::incremental::{AffectedLimits, validate_affected};
use sparkles_shacl::{Shapes, ValidateOptions, ValidationReport};

fn rows(report: &ValidationReport) -> Vec<(String, String, String)> {
    let mut rows: Vec<_> = report
        .results
        .iter()
        .map(|r| {
            (
                r.focus_node.to_string(),
                r.source_shape.to_string(),
                r.source_constraint_component.to_string(),
            )
        })
        .collect();
    rows.sort();
    rows
}

#[test]
fn a_shared_focus_expression_keeps_each_owning_shapes_identity() {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"<urn:A> <urn:required> 1 . <urn:B> <urn:other> 1 .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let shapes = Shapes::parse(
        r#"
        @prefix sh: <http://www.w3.org/ns/shacl#> .
        @prefix shnex: <http://www.w3.org/ns/shacl-node-expr#> .
        _:self shnex:var "focusNode" .
        <urn:A> a sh:NodeShape ; sh:targetNode _:self ;
            sh:property [ sh:path <urn:required> ; sh:minCount 1 ] .
        <urn:B> a sh:NodeShape ; sh:targetNode _:self ;
            sh:property [ sh:path <urn:required> ; sh:minCount 1 ] .
    "#,
        RdfFormat::Turtle,
        None,
    )
    .unwrap();
    let nodes: Vec<Term> = ["urn:A", "urn:B"]
        .into_iter()
        .map(|iri| NamedNode::new(iri).unwrap().into())
        .collect();
    let opts = ValidateOptions {
        parallel: false,
        ..Default::default()
    };
    let snapshot = store.snapshot();
    let expected = sparkles_shacl::validate_nodes(&snapshot, &shapes, &nodes, &opts).unwrap();
    assert_eq!(expected.results.len(), 1);
    assert_eq!(expected.results[0].focus_node, nodes[1]);
    let actual = validate_affected(
        &snapshot,
        &snapshot,
        &shapes,
        &[],
        &nodes,
        &opts,
        AffectedLimits::default(),
    )
    .unwrap();
    assert_eq!(
        rows(&actual),
        rows(&expected),
        "a cached target expression must keep its owning shape focus"
    );
}

#[test]
fn node_local_target_filters_keep_ordinary_target_membership() {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"<urn:A> <urn:required> 1 . <urn:B> <urn:other> 1 .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let shapes = Shapes::parse(
        r#"
        @prefix sh: <http://www.w3.org/ns/shacl#> .
        <urn:S> a sh:NodeShape ; sh:targetWhere [ sh:nodeKind sh:IRI ] ;
            sh:property [ sh:path <urn:required> ; sh:minCount 1 ] .
    "#,
        RdfFormat::Turtle,
        None,
    )
    .unwrap();
    let nodes: Vec<Term> = ["urn:A", "urn:B"]
        .into_iter()
        .map(|iri| NamedNode::new(iri).unwrap().into())
        .collect();
    let opts = ValidateOptions {
        parallel: false,
        ..Default::default()
    };
    let snapshot = store.snapshot();
    let expected = sparkles_shacl::validate_nodes(&snapshot, &shapes, &nodes, &opts).unwrap();
    let actual = validate_affected(
        &snapshot,
        &snapshot,
        &shapes,
        &[],
        &nodes,
        &opts,
        AffectedLimits::default(),
    )
    .unwrap();
    assert_eq!(rows(&actual), rows(&expected));
    assert_eq!(actual.results.len(), 1);
    assert_eq!(actual.results[0].focus_node, nodes[1]);
}

fn query_fixture(query: &str) -> (Store, Shapes, Vec<Term>) {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"<urn:Alice> <urn:name> \"Alice\" . <urn:Bob> <urn:bad> true .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let text = format!(
        r#"@prefix sh: <http://www.w3.org/ns/shacl#> . <urn:S> a sh:NodeShape ; sh:targetNode <urn:Alice>, <urn:Bob> ; sh:sparql [ sh:select "{query}" ] ."#
    );
    let shapes = Shapes::parse(&text, RdfFormat::Turtle, None).unwrap();
    let nodes = ["urn:Alice", "urn:Bob"]
        .into_iter()
        .map(|iri| NamedNode::new(iri).unwrap().into())
        .collect();
    (store, shapes, nodes)
}

#[test]
fn local_query_dependencies_do_not_report_an_unrelated_existing_violation() {
    use oxrdf::{GraphName, Literal, Quad};
    use sparkles_core::sparql::{QueryOptions, update};
    let (store, shapes, nodes) = query_fixture("SELECT $this WHERE { $this <urn:bad> true }");
    let before = store.snapshot();
    update::update(
        &store,
        "INSERT DATA { <urn:Alice> <urn:name> \"Alicia\" }",
        &QueryOptions::default(),
    )
    .unwrap();
    let after = store.snapshot();
    let changes = [Quad::new(
        NamedNode::new("urn:Alice").unwrap(),
        NamedNode::new("urn:name").unwrap(),
        Literal::new_simple_literal("Alicia"),
        GraphName::DefaultGraph,
    )];
    let opts = ValidateOptions {
        parallel: false,
        ..Default::default()
    };
    let expected = sparkles_shacl::validate_nodes(&after, &shapes, &nodes[..1], &opts).unwrap();
    assert!(expected.conforms);
    let actual = validate_affected(
        &before,
        &after,
        &shapes,
        &changes,
        &nodes[..1],
        &opts,
        AffectedLimits::default(),
    )
    .unwrap();
    assert_eq!(
        rows(&actual),
        rows(&expected),
        "unavailable localization must not broaden a local query to Bob"
    );
}

#[test]
fn genuinely_global_query_dependencies_still_enumerate_actual_targets() {
    let (store, shapes, nodes) = query_fixture("SELECT $this WHERE { ?other <urn:bad> true }");
    let snapshot = store.snapshot();
    let opts = ValidateOptions {
        parallel: false,
        ..Default::default()
    };
    let expected = sparkles_shacl::validate_nodes(&snapshot, &shapes, &nodes, &opts).unwrap();
    let actual = validate_affected(
        &snapshot,
        &snapshot,
        &shapes,
        &[],
        &nodes[..1],
        &opts,
        AffectedLimits::default(),
    )
    .unwrap();
    assert_eq!(rows(&actual), rows(&expected));
    assert_eq!(actual.results.len(), 2);
}

const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";

/// Apply `gone` and `new` (each `subject predicate object` in N-Triples) to `data` and
/// check the affected report against the full one: it holds only results of the full
/// report, and all those that the state before the change did not have. Returns the focus
/// nodes it reports.
fn edited(data: &str, shapes: &str, gone: &[&str], new: &[&str]) -> Vec<String> {
    use oxrdf::Quad;
    use sparkles_core::sparql::{QueryOptions, update};
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            data.as_bytes().to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let shapes = Shapes::parse(
        &format!(
            "@prefix sh: <http://www.w3.org/ns/shacl#> . \
             @prefix shnex: <http://www.w3.org/ns/shacl-node-expr#> . {shapes}"
        ),
        RdfFormat::Turtle,
        None,
    )
    .unwrap();
    let opts = ValidateOptions {
        parallel: false,
        ..Default::default()
    };
    let before = store.snapshot();
    let earlier = rows(&sparkles_shacl::validate(&before, &shapes, &opts).unwrap());
    let text = format!(
        "DELETE DATA {{ {} }} ; INSERT DATA {{ {} }}",
        gone.join(" . "),
        new.join(" . ")
    );
    update::update(&store, &text, &QueryOptions::default()).unwrap();
    let after = store.snapshot();
    let changes: Vec<Quad> = [gone, new]
        .concat()
        .iter()
        .map(|t| format!("{t} .").parse().unwrap())
        .collect();
    let mut touched: Vec<Term> = changes.iter().map(|q| q.subject.clone().into()).collect();
    touched.dedup();
    let full = rows(&sparkles_shacl::validate(&after, &shapes, &opts).unwrap());
    let actual = rows(
        &validate_affected(
            &before,
            &after,
            &shapes,
            &changes,
            &touched,
            &opts,
            AffectedLimits::default(),
        )
        .unwrap(),
    );
    for r in &actual {
        assert!(full.contains(r), "{r:?} is not in the full report {full:?}");
    }
    for r in &full {
        assert!(
            earlier.contains(r) || actual.contains(r),
            "the change brings {r:?}, which the report misses: {actual:?}"
        );
    }
    let mut focus: Vec<String> = actual.into_iter().map(|r| r.0).collect();
    focus.dedup();
    focus
}

/// A shape on `targets` with a `sh:select` query.
fn query_shape(targets: &str, query: &str) -> String {
    format!("<urn:S> a sh:NodeShape ; {targets} ; sh:sparql [ sh:select \"\"\"{query}\"\"\" ] .")
}

#[test]
fn indirect_query_dependencies_reach_the_changed_focus_nodes_only() {
    let shapes = query_shape(
        "sh:targetSubjectsOf <urn:friend>",
        "SELECT $this WHERE { $this <urn:friend> ?f . ?f <urn:bad> true }",
    );
    let bad = "\"true\"^^<http://www.w3.org/2001/XMLSchema#boolean>";
    let data = format!(
        "<urn:a> <urn:friend> <urn:x> . <urn:b> <urn:friend> <urn:y> . <urn:c> <urn:friend> <urn:z> . \
         <urn:z> <urn:bad> {bad} ."
    );
    // `urn:c` was in violation before the change, which does not concern it
    assert_eq!(
        edited(&data, &shapes, &[], &[&format!("<urn:x> <urn:bad> {bad}")]),
        ["<urn:a>"]
    );
    assert_eq!(
        edited(&data, &shapes, &[], &["<urn:b> <urn:friend> <urn:z>"]),
        ["<urn:b>"]
    );
}

#[test]
fn an_exists_of_a_joined_group_reads_more_than_the_nodes_of_the_other_operand() {
    // the inner group decides its EXISTS before the join gives ?x a value, so any
    // <urn:q> triple brings a result for every target
    let shapes = query_shape(
        "sh:targetSubjectsOf <urn:p>",
        "SELECT $this WHERE { $this <urn:p> ?x . \
         { $this <urn:flag> ?f FILTER EXISTS { ?x <urn:q> ?v } } }",
    );
    assert_eq!(
        edited(
            "<urn:a> <urn:p> <urn:x> ; <urn:flag> 1 . <urn:b> <urn:p> <urn:y> ; <urn:flag> 1 .",
            &shapes,
            &[],
            &["<urn:z> <urn:q> <urn:v>"],
        ),
        ["<urn:a>", "<urn:b>"]
    );
}

#[test]
fn a_query_joined_through_a_filter_revalidates_the_actual_targets() {
    // no triple pattern connects the two parts, so every actual target is checked again
    let shapes = query_shape(
        "sh:targetSubjectsOf <urn:limit>",
        "SELECT $this WHERE { $this <urn:limit> ?l . ?o <urn:size> ?s FILTER(?s > ?l) }",
    );
    assert_eq!(
        edited(
            "<urn:a> <urn:limit> 1 . <urn:b> <urn:limit> 9 .",
            &shapes,
            &[],
            &["<urn:o> <urn:size> \"5\"^^<http://www.w3.org/2001/XMLSchema#integer>"],
        ),
        ["<urn:a>"]
    );
}

#[test]
fn property_functions_that_read_the_graph_reach_their_subjects() {
    let first = format!("<{RDF}first>");
    let tail = format!(
        "<urn:h> {first} 1 ; <{RDF}rest> <urn:t> . <urn:t> {first} \"ok\" ; <{RDF}rest> <{RDF}nil> ."
    );
    // the head hangs from the focus node, and the edit is in the list's last cell
    for call in [
        "?l <http://jena.apache.org/ARQ/list#member> \"bad\"",
        "?l <http://jena.apache.org/ARQ/list#index> (?i \"bad\")",
    ] {
        let shapes = query_shape(
            "sh:targetSubjectsOf <urn:list>",
            &format!("SELECT $this WHERE {{ $this <urn:list> ?l . {call} }}"),
        );
        assert_eq!(
            edited(
                &format!("{tail} <urn:a> <urn:list> <urn:h> . <urn:b> <urn:list> <urn:other> ."),
                &shapes,
                &[&format!("<urn:t> {first} \"ok\"")],
                &[&format!("<urn:t> {first} \"bad\"")],
            ),
            ["<urn:a>"],
            "{call}"
        );
    }
    let member = query_shape(
        "sh:targetSubjectsOf <urn:bag>",
        "SELECT $this WHERE { $this <urn:bag> ?b . ?b <http://www.w3.org/2000/01/rdf-schema#member> \"bad\" }",
    );
    // a container is a typed resource, so a new member and a new type both bring one
    let data = format!(
        "<urn:a> <urn:bag> <urn:g> . <urn:b> <urn:bag> <urn:k> . \
         <urn:g> a <{RDF}Bag> ; <{RDF}_1> \"ok\" . <urn:k> <{RDF}_1> \"bad\" ."
    );
    assert_eq!(
        edited(
            &data,
            &member,
            &[],
            &[&format!("<urn:g> <{RDF}_2> \"bad\"")]
        ),
        ["<urn:a>"]
    );
    assert_eq!(
        edited(
            &data,
            &member,
            &[],
            &[&format!("<urn:k> <{RDF}type> <{RDF}Seq>")]
        ),
        ["<urn:b>"]
    );
}

#[test]
fn target_expressions_that_read_the_data_find_the_nodes_a_change_selects() {
    // the targets are the values of `urn:member` at a node, whatever the change touches
    let shapes = "<urn:S> a sh:NodeShape ; \
        sh:targetNode [ shnex:pathValues <urn:member> ; shnex:focusNode <urn:team> ] ; \
        sh:property [ sh:path <urn:name> ; sh:minCount 1 ] .";
    let data = "<urn:team> <urn:member> <urn:a> , <urn:b> . <urn:a> <urn:name> \"A\" .";
    assert_eq!(
        edited(data, shapes, &[], &["<urn:team> <urn:member> <urn:c>"]),
        ["<urn:c>"],
        "the new target is checked, and the old violation of `urn:b` is not reported"
    );
    assert_eq!(
        edited(
            data,
            shapes,
            &["<urn:a> <urn:name> \"A\""],
            &["<urn:a> <urn:nick> \"a\""]
        ),
        ["<urn:a>"]
    );
}

#[test]
fn target_filters_that_read_the_data_find_the_nodes_a_change_selects() {
    let shapes = "<urn:S> a sh:NodeShape ; \
        sh:targetWhere [ sh:property [ sh:path ( <urn:unit> <urn:active> ) ; sh:hasValue \"yes\" ] ] ; \
        sh:property [ sh:path <urn:name> ; sh:minCount 1 ] .";
    let data = "<urn:a> <urn:unit> <urn:u> . <urn:b> <urn:unit> <urn:v> . \
        <urn:v> <urn:active> \"yes\" . <urn:u> <urn:code> 1 .";
    // a change to the unit makes `urn:a` a target
    assert_eq!(
        edited(data, shapes, &[], &["<urn:u> <urn:active> \"yes\""]),
        ["<urn:a>"]
    );
}

#[test]
fn applicability_reads_the_data_within_its_allowance() {
    use sparkles_shacl::incremental::shapes_for_node_bounded;
    let mut data = String::from("<urn:n> <urn:kind> <urn:K> . ");
    for n in 0..4_000 {
        data.push_str(&format!("<urn:n> <urn:many> {n} . "));
    }
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snapshot = store.snapshot();
    let node: Term = NamedNode::new("urn:n").unwrap().into();
    let opts = ValidateOptions::default();
    let shapes = |filter: &str| {
        Shapes::parse(
            &format!(
                "@prefix sh: <http://www.w3.org/ns/shacl#> . \
                 <urn:S> a sh:NodeShape ; sh:targetWhere [ {filter} ] . \
                 <urn:T> a sh:NodeShape ; sh:targetNode <urn:other> ."
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap()
    };
    let small = shapes("sh:property [ sh:path <urn:kind> ; sh:hasValue <urn:K> ]");
    let found = shapes_for_node_bounded(&snapshot, &small, &node, &opts, 1_000).unwrap();
    assert_eq!(
        found,
        sparkles_shacl::shapes_for_node(&snapshot, &small, &node, &opts).unwrap()
    );
    assert_eq!(found.len(), 1);
    let large = shapes("sh:property [ sh:path <urn:many> ; sh:minCount 4000 ]");
    let error = shapes_for_node_bounded(&snapshot, &large, &node, &opts, 1_000)
        .expect_err("the filter reads more than the allowance");
    assert!(
        matches!(
            error.downcast_ref::<sparkles_core::Error>(),
            Some(sparkles_core::Error::BudgetExceeded(_))
        ),
        "{error:#}"
    );
}

const LIST_QUERY_SHAPES: &str = r#"
    @prefix sh: <http://www.w3.org/ns/shacl#> .
    <urn:S> a sh:NodeShape ; sh:targetNode <urn:head> ;
      sh:sparql [ sh:select 'SELECT $this WHERE { $this <http://jena.apache.org/ARQ/list#member> "bad" }' ] .
"#;

fn list_store() -> Store {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            br#"@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
        <urn:head> rdf:first "one" ; rdf:rest <urn:tail> .
        <urn:tail> rdf:first "two" ; rdf:rest rdf:nil ."#
                .to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    store
}

const BAD_LIST_EDIT: &str = r#"DELETE DATA { <urn:tail> <http://www.w3.org/1999/02/22-rdf-syntax-ns#first> "two" } ;
    INSERT DATA { <urn:tail> <http://www.w3.org/1999/02/22-rdf-syntax-ns#first> "bad" }"#;

#[test]
fn graph_reading_property_functions_do_not_miss_a_downstream_list_edit() {
    use oxrdf::{GraphName, Literal, Quad};
    use sparkles_core::sparql::{QueryOptions, update};
    let store = list_store();
    let shapes = Shapes::parse(LIST_QUERY_SHAPES, RdfFormat::Turtle, None).unwrap();
    let before = store.snapshot();
    update::update(&store, BAD_LIST_EDIT, &QueryOptions::default()).unwrap();
    let after = store.snapshot();
    let full = sparkles_shacl::validate(&after, &shapes, &ValidateOptions::default()).unwrap();
    assert!(!full.conforms);
    assert_eq!(full.results.len(), 1);
    assert_eq!(
        full.results[0].focus_node,
        Term::NamedNode(NamedNode::new("urn:head").unwrap())
    );
    let changes = [Quad::new(
        NamedNode::new("urn:tail").unwrap(),
        NamedNode::new("http://www.w3.org/1999/02/22-rdf-syntax-ns#first").unwrap(),
        Literal::new_simple_literal("bad"),
        GraphName::DefaultGraph,
    )];
    let touched = [Term::NamedNode(NamedNode::new("urn:tail").unwrap())];
    let report = validate_affected(
        &before,
        &after,
        &shapes,
        &changes,
        &touched,
        &ValidateOptions::default(),
        AffectedLimits::default(),
    )
    .unwrap();
    assert_eq!(rows(&report), rows(&full));
}

#[test]
fn a_strict_write_guard_rejects_a_property_function_downstream_violation() {
    use sparkles_core::{
        Error,
        guard::{GuardMode, Severity},
        sparql::{QueryOptions, update},
    };
    use sparkles_shacl::guard::{
        self, BaselinePolicy, DataGraphSel, SetOutcome, ShapesSource, ValidationConfig,
    };
    let store = list_store();
    let config = ValidationConfig {
        format: 2,
        language: None,
        mode: GuardMode::Reject,
        shapes: ShapesSource {
            inline: Some(LIST_QUERY_SHAPES.into()),
            ..Default::default()
        },
        data_graph: DataGraphSel::Named("default".into()),
        include_inferences: false,
        threshold: Severity::Violation,
        baseline: BaselinePolicy::Strict,
        timeout_seconds: 60.0,
        report_limit: 100,
        record: true,
        updated: None,
    };
    assert!(matches!(
        guard::set_config(&store, Some(config)).unwrap(),
        SetOutcome::Installed(..)
    ));
    // Prime any unknown-head baseline before testing dependency-based admission.
    update::update(
        &store,
        "INSERT DATA { <urn:other> <urn:unrelated> 1 }",
        &QueryOptions::default(),
    )
    .unwrap();
    let result = update::update(&store, BAD_LIST_EDIT, &QueryOptions::default());
    assert!(
        matches!(result, Err(Error::Rejected(_))),
        "guard accepted a downstream synthetic-predicate violation: {result:?}"
    );
    let shapes = Shapes::parse(LIST_QUERY_SHAPES, RdfFormat::Turtle, None).unwrap();
    assert!(
        sparkles_shacl::validate(&store.snapshot(), &shapes, &ValidateOptions::default())
            .unwrap()
            .conforms
    );
}

#[test]
fn touched_inverse_readers_keep_prior_violations_and_refuse_partial_reports() {
    use oxrdf::{GraphName, Literal, Quad};
    use sparkles_core::error::{BudgetKind, Error};
    use sparkles_core::sparql::{QueryOptions, update};
    let store = Store::in_memory(Default::default());
    update::update(
        &store,
        "INSERT DATA { <urn:k> <urn:owner> <urn:root> }",
        &Default::default(),
    )
    .unwrap();
    let before = store.snapshot();
    let shapes = Shapes::parse(r#"
        @prefix sh: <http://www.w3.org/ns/shacl#> .
        <urn:S> a sh:NodeShape ; sh:targetNode <urn:root> ;
          sh:property [ sh:path ( [ sh:inversePath <urn:owner> ] <urn:required> ) ; sh:minCount 1 ] .
    "#, RdfFormat::Turtle, None).unwrap();
    update::update(
        &store,
        "INSERT DATA { <urn:k> <urn:note> 1 }",
        &QueryOptions::default(),
    )
    .unwrap();
    let after = store.snapshot();
    let k = NamedNode::new("urn:k").unwrap();
    let changes = [Quad::new(
        k.clone(),
        NamedNode::new("urn:note").unwrap(),
        Literal::from(1),
        GraphName::DefaultGraph,
    )];
    let opts = ValidateOptions::default();
    let full = sparkles_shacl::validate(&after, &shapes, &opts).unwrap();
    assert_eq!(full.results.len(), 1);
    let touched = [k.into()];
    let check = |nodes: &[Term], additional_focus| {
        validate_affected(
            &before,
            &after,
            &shapes,
            &changes,
            nodes,
            &opts,
            AffectedLimits {
                additional_focus,
                ..Default::default()
            },
        )
    };
    assert!(check(&[], 0).unwrap().conforms);
    assert_eq!(rows(&check(&touched, 1).unwrap()), rows(&full));
    let err = check(&touched, 0).unwrap_err();
    assert!(
        matches!(err.downcast_ref::<Error>(), Some(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ValidationWork)
    );
}

/// A union data graph whose shape is violated at `<urn:root>` in every state, so that a
/// report says whether a change selected that node.
const UNION_SHAPES: &str = r#"
    @prefix sh: <http://www.w3.org/ns/shacl#> .
    <urn:S> a sh:NodeShape ; sh:targetNode <urn:root> ;
      sh:property [ sh:path <urn:p> ; sh:minCount 2 ] .
"#;

fn union_reading(rule: sparkles_core::access::GraphRule) -> ValidateOptions {
    use sparkles_core::access::{GraphAccess, Graphs};
    ValidateOptions {
        data_graph: Some("urn:x-arq:UnionGraph".into()),
        graphs: Some(std::sync::Arc::new(GraphAccess::graphs(
            Graphs::Only(rule),
            Graphs::none(),
        ))),
        parallel: false,
        ..Default::default()
    }
}

#[test]
fn a_change_that_creates_or_empties_an_unreadable_graph_selects_no_target() {
    use oxrdf::{GraphName, Quad};
    use sparkles_core::access::GraphRule;
    use sparkles_core::store::bnode_for;
    let shapes = Shapes::parse(UNION_SHAPES, RdfFormat::Turtle, None).unwrap();
    let node = |iri: &str| NamedNode::new(iri).unwrap();
    for blank in [false, true] {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<urn:other> <urn:q> <urn:value> .".to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let absent = store.snapshot();
        let mut txn = store.write();
        let [s, p, o] =
            ["urn:root", "urn:p", "urn:value"].map(|t| txn.intern(&node(t).into()).unwrap());
        let g = if blank {
            txn.new_bnode()
        } else {
            txn.intern(&node("urn:hidden").into()).unwrap()
        };
        assert!(txn.insert([s, p, o, g]).unwrap());
        txn.commit().unwrap();
        let present = store.snapshot();
        let mut txn = store.write();
        assert!(txn.delete([s, p, o, g]).unwrap());
        txn.commit().unwrap();
        let emptied = store.snapshot();
        let changes = [Quad::new(
            node("urn:root"),
            node("urn:p"),
            node("urn:value"),
            if blank {
                GraphName::BlankNode(bnode_for(g))
            } else {
                node("urn:hidden").into()
            },
        )];
        let found = |before, after, opts: &ValidateOptions| {
            validate_affected(
                before,
                after,
                &shapes,
                &changes,
                &[],
                opts,
                AffectedLimits::default(),
            )
            .unwrap()
            .results
            .len()
        };
        let hidden = union_reading(GraphRule::new(["default"], &[]));
        let granted = union_reading(GraphRule {
            blank_nodes: true,
            ..GraphRule::new(["default", "urn:hidden"], &[])
        });
        for (before, after) in [(&absent, &present), (&present, &emptied)] {
            assert_eq!(found(before, after, &granted), 1, "blank: {blank}");
            assert_eq!(found(before, after, &hidden), 0, "blank: {blank}");
        }
        if !blank {
            // an excluded graph whose name the change brings into the store
            let excluded = ValidateOptions {
                graphs: None,
                exclude_graphs: vec!["urn:hidden".into()],
                ..hidden
            };
            assert_eq!(found(&absent, &present, &excluded), 0);
            assert_eq!(found(&present, &emptied, &excluded), 0);
        }
    }
}

#[test]
fn unreadable_graphs_count_against_the_discovery_allowance() {
    use sparkles_core::access::GraphRule;
    use sparkles_core::error::{BudgetKind, Error};
    use sparkles_shacl::incremental::{shapes_for_class_bounded, shapes_for_node_bounded};
    use std::fmt::Write as _;
    let mut data = String::new();
    for i in 0..300 {
        writeln!(data, "<urn:s> <urn:q> <urn:o> <urn:g{i}> .").unwrap();
    }
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::NQuads,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let shapes = Shapes::parse(UNION_SHAPES, RdfFormat::Turtle, None).unwrap();
    let root: Term = NamedNode::new("urn:root").unwrap().into();
    let opts = union_reading(GraphRule::new(["default"], &[]));
    let check = |opts: &ValidateOptions, work| {
        validate_affected(
            &snap,
            &snap,
            &shapes,
            &[],
            std::slice::from_ref(&root),
            opts,
            AffectedLimits {
                work,
                ..Default::default()
            },
        )
    };
    let select = |work| shapes_for_node_bounded(&snap, &shapes, &root, &opts, work);
    let class = |work| shapes_for_class_bounded(&snap, &shapes, &root, &opts, work);
    for error in [
        check(&opts, 200).unwrap_err(),
        select(200).unwrap_err(),
        class(200).unwrap_err(),
    ] {
        assert!(
            matches!(
                error.downcast_ref::<Error>(),
                Some(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ValidationWork
            ),
            "{error:#}"
        );
    }
    assert_eq!(check(&opts, 10_000).unwrap().results.len(), 1);
    assert_eq!(select(10_000).unwrap().len(), 1);
    assert!(class(10_000).unwrap().is_empty());
    // without grants no graph is listed, so the same allowance is enough
    let open = ValidateOptions {
        graphs: None,
        ..opts.clone()
    };
    assert_eq!(check(&open, 200).unwrap().results.len(), 1);
}
