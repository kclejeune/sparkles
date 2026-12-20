#[test]
fn gate_property_constraint_polls_wide_sparql_path_rendering() {
    use crate::path::ObservePathRender;
    use crate::shapes::{Constraint, Shapes};
    use crate::vocab::SH_NS;
    use sparkles_core::io::RdfFormat;
    use std::time::{Duration, Instant};

    let list = vec!["<urn:p>"; 128].join(" ");
    let input = format!(
        "@prefix sh: <{SH_NS}> .
         <urn:S> sh:targetNode <urn:x> ; sh:path ({list}) ;
             sh:sparql [ sh:select 'SELECT $this WHERE {{ $this $PATH ?o }}' ] ."
    );
    let deadline = Instant::now().checked_add(Duration::from_secs(60));
    let shapes = Shapes::parse_for_gate(&input, RdfFormat::Turtle, None, deadline).unwrap();
    assert!(
        shapes
            .shapes
            .iter()
            .any(|shape| shape.constraints.iter().any(|c| {
                matches!(c, Constraint::Sparql(c) if c.query.matches("<urn:p>").count() == 128)
            }))
    );
    let observed = ObservePathRender::start(true);
    let result = Shapes::parse_for_gate(&input, RdfFormat::Turtle, None, deadline);
    let visited = observed.count();
    assert!(
        matches!(
            result.as_ref().err().and_then(|e| e.downcast_ref()),
            Some(sparkles_core::Error::Timeout)
        ) && (5..=6).contains(&visited),
        "wide SPARQL substitution rendered {visited} predicates before returning"
    );
}

#[test]
fn wide_component_path_is_polled_and_reused_for_repeated_tokens() {
    use crate::path::ObservePathRender;
    use crate::shapes::{Constraint, Shapes};
    use crate::vocab::SH_NS;
    use sparkles_core::io::RdfFormat;

    let list = vec!["<urn:p>"; 128].join(" ");
    let input = format!(
        "@prefix sh: <{SH_NS}> .
         <urn:Component> a sh:ConstraintComponent ;
             sh:parameter [ sh:path <urn:parameter> ] ;
             sh:propertyValidator [
                 sh:select '''SELECT $this ?value WHERE {{
                     $this $PATH ?value . $this $PATH ?other
                 }}'''
             ] .
         <urn:shape> sh:targetNode <urn:x> ; sh:path ({list}) ;
             <urn:parameter> true ."
    );
    let normal = ObservePathRender::start(false);
    let shapes = Shapes::parse(&input, RdfFormat::Turtle, None).unwrap();
    assert!(shapes.shapes.iter().any(|shape| {
        shape
            .constraints
            .iter()
            .any(|c| matches!(c, Constraint::Component(_)))
    }));
    assert_eq!(normal.count(), 128);
    drop(normal);
    let observed = ObservePathRender::start(true);
    let result = Shapes::parse(&input, RdfFormat::Turtle, None);
    assert!(matches!(
        result.as_ref().err().and_then(|e| e.downcast_ref()),
        Some(sparkles_core::Error::Timeout)
    ));
    assert_eq!(observed.count(), 5);
}

#[test]
fn sparql_without_a_real_path_token_never_renders_the_path() {
    use crate::path::ObservePathRender;
    let p = PropertyPath::Sequence(vec![
        PropertyPath::Predicate(NamedNode::new_unchecked(
            "urn:p"
        ),);
        1024
    ]);
    let text = "SELECT ?PATH ?value { BIND('$PATH' AS ?value) # $PATH\n FILTER(?value = <urn:$PATH> || $PATHsuffix = $PATHé || $PATH\u{0301} = $PATH\u{203F}) }";
    let observed = ObservePathRender::start(false);
    assert_eq!(substitute_path(text, Some(&p), None).unwrap(), text);
    assert_eq!(observed.count(), 0, "rendered a path with no actual token");
}

use super::substitute_path;
use crate::path::PropertyPath;
use oxrdf::NamedNode;

#[test]
fn gate_component_conversion_polls_after_expansion() {
    use super::{G, INSTANCE_CONVERSIONS_LEFT, Parameter, SparqlComponent, Validator};
    use oxrdf::{Graph, Triple};
    use sparkles_core::Error;
    use std::sync::Arc;

    let node = NamedNode::new_unchecked("urn:shape");
    let parameter = NamedNode::new_unchecked("urn:value");
    let mut graph = Graph::new();
    for value in [1, 2, 3] {
        graph.insert(&Triple::new(
            node.clone(),
            parameter.clone(),
            oxrdf::Literal::from(value),
        ));
    }
    let component = Arc::new(SparqlComponent {
        iri: NamedNode::new_unchecked("urn:component"),
        params: vec![Parameter {
            path: parameter,
            var: "value".into(),
            optional: false,
        }],
        validator: Some(Validator {
            ask: false,
            text: "SELECT $this WHERE { FILTER(?value = 1) }".into(),
            prefixes: Vec::new(),
            messages: Vec::new(),
        }),
        node_validator: None,
        property_validator: None,
        messages: vec![oxrdf::Literal::new_simple_literal("message")],
    });
    INSTANCE_CONVERSIONS_LEFT.set(Some(1));
    let result = component.instances(&G { g: &graph }, &node.into(), None, None, None);
    INSTANCE_CONVERSIONS_LEFT.set(None);
    crate::data::set_deadline_checks_left(None);
    assert!(matches!(
        result.err().and_then(|e| e.downcast::<Error>().ok()),
        Some(Error::Timeout)
    ));
}

#[test]
fn path_placeholder_is_replaced_only_as_a_token() {
    let p = PropertyPath::Predicate(NamedNode::new_unchecked("http://ex.org/p"));
    let text = r#"SELECT $this WHERE {
  $this $PATH ?v .   # $PATH in a comment
  FILTER(STRLEN("$PATH") = 5 && ?v != '$PATH' && ?v != """a "$PATH" b""")
  FILTER(?v != <http://ex.org/$PATH>) FILTER(?x<$PATH)
  ?v $PATHS ?w . ?v ?PATH ?u .
}"#;
    let out = substitute_path(text, Some(&p), None).unwrap();
    assert_eq!(
        out,
        r#"SELECT $this WHERE {
  $this <http://ex.org/p> ?v .   # $PATH in a comment
  FILTER(STRLEN("$PATH") = 5 && ?v != '$PATH' && ?v != """a "$PATH" b""")
  FILTER(?v != <http://ex.org/$PATH>) FILTER(?x<<http://ex.org/p>)
  ?v $PATHS ?w . ?v ?PATH ?u .
}"#
    );
    assert_eq!(substitute_path(text, None, None).unwrap(), text);
}

#[test]
fn authoring_consult_extension_algebra_cannot_hide_service() {
    use super::{check_pattern, query_pattern};
    use spargebra::algebra::{
        AggregateExpression as A, Expression as E, GraphPattern as G, OrderExpression as O,
    };
    let q = sparkles_core::sparql::parse_query(
        "SELECT ?s WHERE { SERVICE <http://127.0.0.1:1/never-contact> { ?s ?p ?o } }",
        None,
        &[],
    )
    .unwrap();
    let service = query_pattern(&q).clone();
    let empty = || Box::new(G::Bgp { patterns: vec![] });
    let exists = || E::Exists(Box::new(service.clone()));
    let var = || oxrdf::Variable::new_unchecked("x");
    let cases = [
        G::SemiJoin {
            left: empty(),
            right: Box::new(service.clone()),
        },
        G::AntiJoin {
            left: empty(),
            right: Box::new(service.clone()),
        },
        G::Assign {
            inner: empty(),
            variable: var(),
            expression: exists(),
        },
        G::Unfold {
            inner: empty(),
            variable: var(),
            second: None,
            expression: exists(),
        },
        G::Group {
            inner: empty(),
            variables: vec![],
            aggregates: vec![(
                var(),
                A::Fold {
                    expr: exists(),
                    value: None,
                    distinct: false,
                    order: vec![],
                },
            )],
        },
        G::Group {
            inner: empty(),
            variables: vec![],
            aggregates: vec![(
                var(),
                A::Fold {
                    expr: E::Literal(1.into()),
                    value: Some(exists()),
                    distinct: false,
                    order: vec![],
                },
            )],
        },
        G::Group {
            inner: empty(),
            variables: vec![],
            aggregates: vec![(
                var(),
                A::Fold {
                    expr: E::Literal(1.into()),
                    value: None,
                    distinct: false,
                    order: vec![O::Desc(exists())],
                },
            )],
        },
    ];
    for pattern in cases {
        let error = check_pattern(&pattern, None).unwrap_err();
        assert!(
            error.to_string().contains("SERVICE is not allowed"),
            "{error:#}"
        );
    }
}

#[test]
fn authoring_consult_engine_context_always_disables_service() {
    let store = sparkles_core::store::Store::in_memory(Default::default());
    let shapes = crate::Shapes::default();
    let (data, ids) =
        crate::data::DataGraph::new(store.snapshot(), None, &[], &[], &shapes).unwrap();
    let engine =
        crate::validate::Engine::new(&shapes, &data, ids, &crate::ValidateOptions::default())
            .unwrap();
    let query =
        sparkles_core::sparql::parse_query("SELECT ?x WHERE { BIND(1 AS ?x) }", None, &[]).unwrap();
    let (_, ctx) = engine.run_query(&query, &[]).unwrap();
    assert!(!ctx.allow_service);
    assert!(ctx.forbid_service);
}

#[test]
fn collected_columns_stay_charged_through_result_decoding() {
    let store = sparkles_core::store::Store::in_memory(Default::default());
    let shapes = crate::Shapes::default();
    let (data, ids) =
        crate::data::DataGraph::new(store.snapshot(), None, &[], &[], &shapes).unwrap();
    let options = crate::ValidateOptions {
        query_memory: Some(1 << 20),
        ..Default::default()
    };
    let engine = crate::validate::Engine::new(&shapes, &data, ids, &options).unwrap();
    let query =
        sparkles_core::sparql::parse_query("SELECT ?x WHERE { VALUES ?x { 1 2 3 4 } }", None, &[])
            .unwrap();
    let (table, ctx) = engine.run_query(&query, &[]).unwrap();
    let rows = table.len();
    assert_eq!(rows, 4);
    assert!(
        crate::validate::Engine::fresh_result_term(&ctx, table.get(0, 0), "q1")
            .unwrap()
            .is_some()
    );
    let remaining = ctx.rows_within_budget(1);
    drop(table);
    assert!(ctx.rows_within_budget(1) >= remaining + rows);
}

#[test]
fn a_query_result_keeps_the_blank_nodes_it_was_given_and_renames_its_own() {
    let store = sparkles_core::store::Store::in_memory(Default::default());
    let shapes = crate::Shapes::default();
    let (data, ids) =
        crate::data::DataGraph::new(store.snapshot(), None, &[], &[], &shapes).unwrap();
    let engine =
        crate::validate::Engine::new(&shapes, &data, ids, &crate::ValidateOptions::default())
            .unwrap();
    let query = sparkles_core::sparql::parse_query(
        "SELECT ?given ?made WHERE { BIND($a AS ?given) BIND(BNODE() AS ?made) }",
        None,
        &[],
    )
    .unwrap();
    let given = oxrdf::Term::BlankNode(oxrdf::BlankNode::new_unchecked("q3xq0"));
    let (table, ctx) = engine.run_query(&query, &[("a", given.clone())]).unwrap();
    let col = |name: &str| {
        (0..table.width())
            .find(|&c| ctx.var_name(table.vars[c]) == name)
            .unwrap()
    };
    let term = |c: usize| {
        crate::validate::Engine::fresh_result_term(&ctx, table.get(0, c), "q9")
            .unwrap()
            .unwrap()
    };
    assert_eq!(term(col("given")), given);
    let oxrdf::Term::BlankNode(made) = term(col("made")) else {
        panic!("not a blank node")
    };
    assert!(made.as_str().starts_with("q9x"), "{made}");

    // and so do the blank nodes inside triple terms
    let query = sparkles_core::sparql::parse_query(
        "SELECT ?given ?made WHERE { BIND($t AS ?given) \
         BIND(TRIPLE(BNODE(), <http://x/p>, 1) AS ?made) }",
        None,
        &[],
    )
    .unwrap();
    let triple = oxrdf::Term::Triple(Box::new(oxrdf::Triple::new(
        oxrdf::BlankNode::new_unchecked("q3xq0"),
        oxrdf::NamedNode::new_unchecked("http://x/p"),
        oxrdf::BlankNode::new_unchecked("q3xq1"),
    )));
    let (table, ctx) = engine.run_query(&query, &[("t", triple.clone())]).unwrap();
    let col = |name: &str| {
        (0..table.width())
            .find(|&c| ctx.var_name(table.vars[c]) == name)
            .unwrap()
    };
    let term = |c: usize| {
        crate::validate::Engine::fresh_result_term(&ctx, table.get(0, c), "q9")
            .unwrap()
            .unwrap()
    };
    assert_eq!(term(col("given")), triple);
    let oxrdf::Term::Triple(made) = term(col("made")) else {
        panic!("not a triple term")
    };
    let oxrdf::NamedOrBlankNode::BlankNode(b) = &made.subject else {
        panic!("not a blank node")
    };
    assert!(b.as_str().starts_with("q9x"), "{b}");
}

/// A store whose two predicates each hold `side` triples, so a pattern that reads
/// both without a shared variable answers `side * side` rows.
fn product_store(side: usize) -> sparkles_core::store::Store {
    let store = sparkles_core::store::Store::in_memory(Default::default());
    let mut data = String::new();
    for i in 0..side {
        data.push_str(&format!("<urn:a:{i}> <urn:p> <urn:b:{i}> .\n"));
        data.push_str(&format!("<urn:c:{i}> <urn:q> <urn:d:{i}> .\n"));
    }
    store
        .load(&[sparkles_core::io::Source::from_bytes(
            data.into_bytes(),
            sparkles_core::io::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    store
}

/// The rows the operators of `text` produce when the engine runs it as a SHACL-SPARQL
/// query, with `$this` bound to `<urn:a:7>`.
fn produced(store: &sparkles_core::store::Store, text: &str) -> (usize, u64) {
    let shapes = crate::Shapes::default();
    let (data, ids) =
        crate::data::DataGraph::new(store.snapshot(), None, &[], &[], &shapes).unwrap();
    let engine =
        crate::validate::Engine::new(&shapes, &data, ids, &crate::ValidateOptions::default())
            .unwrap();
    let query = sparkles_core::sparql::parse_query(text, None, &[]).unwrap();
    let this = oxrdf::Term::NamedNode(NamedNode::new_unchecked("urn:a:7"));
    let (table, ctx) = engine.run_query(&query, &[("this", this)]).unwrap();
    (table.len(), ctx.rows_produced())
}

// A SHACL-SPARQL ASK, a LIMIT and an EXISTS read their input until they have the rows
// they need, as a query does (items 827 and 980). Each pattern below answers a million
// rows, and the pulled prefix produces far fewer.
const PULLED: u64 = 300_000;

#[test]
fn a_shacl_ask_reads_its_pattern_until_its_first_solution() {
    let store = product_store(1_000);
    let (rows, produced) = produced(&store, "ASK { ?a <urn:p> ?b . ?c <urn:q> ?d }");
    assert_eq!(rows, 1);
    assert!(produced < PULLED, "{produced}");
    let (_, produced) = produced_union(&store);
    assert!(produced < PULLED, "{produced}");
}

fn produced_union(store: &sparkles_core::store::Store) -> (usize, u64) {
    produced(
        store,
        "ASK { { ?a <urn:p> ?b . ?c <urn:q> ?d } UNION { ?a <urn:q> ?b . ?c <urn:p> ?d } }",
    )
}

#[test]
fn a_shacl_limit_reads_its_pattern_until_its_limit() {
    let store = product_store(1_000);
    let (rows, produced) = produced(
        &store,
        "SELECT $this ?c WHERE { $this <urn:p> ?b . ?c <urn:q> ?d . ?e <urn:p> ?f } LIMIT 1",
    );
    assert_eq!(rows, 1);
    assert!(produced < PULLED, "{produced}");
}

#[test]
fn a_shacl_exists_reads_its_pattern_until_its_first_solution() {
    let store = product_store(1_000);
    let (rows, produced) = produced(
        &store,
        "SELECT $this WHERE { FILTER EXISTS { $this <urn:p> ?b . ?c <urn:q> ?d . ?e <urn:p> ?f } }",
    );
    assert_eq!(rows, 1);
    assert!(produced < PULLED, "{produced}");
}

#[test]
fn shacl_sparql_constraint_and_rule_propagate_result_decode_refusal() {
    use crate::vocab::SH_NS;
    use oxrdf::{Literal, Term};
    use sparkles_core::io::{RdfFormat, Source};

    let big = "s".repeat(16 * 1024);
    let data_ttl = format!(
        "@prefix ex: <http://example.org/> .\n\
         ex:s ex:big \"{big}\" ; ex:small \"ok\" .\n"
    );
    let store = sparkles_core::store::Store::in_memory(Default::default());
    store
        .load(&[Source::from_bytes(
            data_ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    store.compact().unwrap();

    // 1. SHACL-SPARQL SELECT constraint projecting an oversized literal without decoding
    //    it during the query itself; result_term hits the budget first and must fail
    //    instead of substituting fallback focus node or unsubstituted template message.
    let constraint_shapes_ttl = format!(
        "@prefix sh: <{SH_NS}> .\n\
         @prefix ex: <http://example.org/> .\n\
         ex:Shape a sh:NodeShape ;\n\
           sh:targetNode ex:s ;\n\
           sh:sparql [\n\
             sh:message \"bad {{$value}}\" ;\n\
             sh:select \"PREFIX ex: <http://example.org/> SELECT $this ?value WHERE {{ $this ex:big ?value }}\" ;\n\
           ] .\n"
    );
    let constraint_shapes =
        crate::Shapes::parse(&constraint_shapes_ttl, RdfFormat::Turtle, None).unwrap();

    let ok_opts = crate::ValidateOptions {
        query_memory: Some(1 << 20),
        ..Default::default()
    };
    let report_ok = crate::validate(&store.snapshot(), &constraint_shapes, &ok_opts).unwrap();
    assert!(!report_ok.conforms);
    assert_eq!(report_ok.results.len(), 1);
    assert_eq!(
        report_ok.results[0].value,
        Some(Term::Literal(Literal::new_simple_literal(&big)))
    );
    assert!(
        report_ok.results[0]
            .messages
            .iter()
            .any(|m| m.value().starts_with("bad ssss")),
        "positive control substitutes $value into message"
    );

    let tight_opts = crate::ValidateOptions {
        query_memory: Some(32 * 1024),
        ..Default::default()
    };
    let err = crate::validate(&store.snapshot(), &constraint_shapes, &tight_opts).expect_err(
        "tight query_memory must fail result_term decode instead of substituting fallbacks",
    );
    assert!(
        matches!(
            err.downcast_ref::<sparkles_core::Error>(),
            Some(sparkles_core::Error::BudgetExceeded(b))
                if matches!(b.kind, sparkles_core::BudgetKind::Memory | sparkles_core::BudgetKind::ServerMemory)
        ),
        "expected Memory BudgetExceeded, got {err:#}"
    );

    // 2. SHACL-SPARQL rule template emitting an oversized literal; fresh_result_term
    //    must propagate the decode refusal instead of silently skipping the triple.
    let rule_shapes_ttl = format!(
        "@prefix sh: <{SH_NS}> .\n\
         @prefix ex: <http://example.org/> .\n\
         ex:RuleShape a sh:NodeShape ;\n\
           sh:targetNode ex:s ;\n\
           sh:rule [\n\
             a sh:SPARQLRule ;\n\
             sh:construct \"PREFIX ex: <http://example.org/> CONSTRUCT {{ $this ex:copy ?v }} WHERE {{ $this ex:big ?v }}\" ;\n\
           ] .\n"
    );
    let rule_shapes = crate::Shapes::parse(&rule_shapes_ttl, RdfFormat::Turtle, None).unwrap();
    let [rule] = rule_shapes.rules().unwrap() else {
        panic!("expected one active SPARQL rule");
    };
    let run_rule = |opts: &crate::ValidateOptions, emitted: &mut Vec<_>| {
        crate::rules::RuleData::new(store.snapshot(), &rule_shapes, None, &[], opts)?.run(
            &rule_shapes,
            rule,
            &mut |triple| {
                emitted.push(triple);
                Ok(())
            },
        )
    };
    let mut inferred = Vec::new();
    run_rule(&ok_opts, &mut inferred).unwrap();
    assert_eq!(inferred.len(), 1);

    let mut inferred = Vec::new();
    let rule_err = run_rule(&tight_opts, &mut inferred)
        .expect_err("tight query memory must refuse decoding the rule result");
    assert!(inferred.is_empty());
    assert!(
        matches!(
            rule_err.downcast_ref::<sparkles_core::Error>(),
            Some(sparkles_core::Error::BudgetExceeded(b))
                if matches!(b.kind, sparkles_core::BudgetKind::Memory | sparkles_core::BudgetKind::ServerMemory)
        ),
        "expected Memory BudgetExceeded from SHACL rule, got {rule_err:#}"
    );
}

#[test]
fn batched_sparql_select_and_ask_compile_once_and_match_per_focus() {
    use crate::vocab::SH_NS;
    use sparkles_core::io::{RdfFormat, Source};
    use std::fmt::Write;

    let mut data = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..120 {
        writeln!(data, "ex:n{i} a ex:Item ; ex:score {} .", i - 50).unwrap();
        writeln!(data, "ex:n{i} ex:tag \"tag_{i}\" , \"bad_{i}\" .").unwrap();
        if i % 3 == 0 {
            writeln!(data, "ex:n{i} ex:extra 1 , 2 .").unwrap();
        }
    }
    let store = sparkles_core::store::Store::in_memory(Default::default());
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();

    let shapes_ttl = format!(
        "@prefix sh: <{SH_NS}> .
         @prefix ex: <http://ex.org/> .
         ex:PrefixComp a sh:ConstraintComponent ;
             sh:parameter [ sh:path ex:prefix ] ;
             sh:validator [
                 sh:message \"tag {{$value}} missing prefix {{$prefix}}\" ;
                 sh:ask \"ASK {{ FILTER (STRSTARTS(STR($value), $prefix)) }}\" ;
             ] .
         ex:ThisAskComp a sh:ConstraintComponent ;
             sh:parameter [ sh:path ex:minScore ] ;
             sh:validator [
                 sh:ask \"PREFIX ex: <http://ex.org/> ASK {{ $this ex:score ?s . FILTER(?s >= $minScore) }}\" ;
             ] .
         ex:ItemShape a sh:NodeShape ;
             sh:targetClass ex:Item ;
             sh:sparql [
                 sh:select \"PREFIX ex: <http://ex.org/> SELECT $this ?value WHERE {{ $this ex:score ?value . FILTER(?value < 0) }}\" ;
             ] ;
             sh:sparql [
                 sh:select \"PREFIX ex: <http://ex.org/> SELECT $this WHERE {{ $this ex:extra ?e }} GROUP BY $this HAVING (COUNT(?e) > 1)\" ;
             ] ;
             sh:sparql [
                 sh:select \"PREFIX ex: <http://ex.org/> SELECT $this ?value WHERE {{ $this ex:score ?value . FILTER(?value < -40) }} ORDER BY ?value LIMIT 1\" ;
             ] ;
             ex:minScore 0 ;
             sh:property [
                 sh:path ex:tag ;
                 ex:prefix \"tag_\" ;
             ] ."
    );
    let shapes = crate::Shapes::parse(&shapes_ttl, RdfFormat::Turtle, None).unwrap();

    super::take_embedded_plans();
    let batched = crate::validate(
        &snap,
        &shapes,
        &crate::ValidateOptions {
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    let batched_plans = super::take_embedded_plans();

    // 4 batchable queries (2 SELECT + 2 ASK) compile 1 time each = 4 plans,
    // plus the 1 ORDER BY/LIMIT fallback query = 120 plans -> 124 total vs 600 per-focus.
    assert_eq!(
        batched_plans, 124,
        "expected 4 batched + 120 fallback plans"
    );

    // Compare against pure per-focus execution (tight memory disables batching).
    // Verify every focus node by running validate_node across all 120 items.
    let mut per_focus_results = Vec::new();
    for i in 0..120 {
        let node = oxrdf::Term::NamedNode(NamedNode::new_unchecked(format!("http://ex.org/n{i}")));
        let r = crate::validate_node(
            &snap,
            &shapes,
            &node,
            &crate::ValidateOptions {
                parallel: false,
                ..Default::default()
            },
        )
        .unwrap();
        per_focus_results.extend(r.results);
    }
    let key = |r: &crate::ValidationResult| {
        (
            r.focus_node.to_string(),
            r.result_path.as_ref().map(|p| p.to_sparql()),
            r.value.as_ref().map(|v| v.to_string()),
            r.source_shape.to_string(),
            r.source_constraint_component.as_str().to_string(),
            r.messages.iter().map(|m| m.to_string()).collect::<Vec<_>>(),
        )
    };
    let mut a: Vec<_> = batched.results.iter().map(key).collect();
    let mut b: Vec<_> = per_focus_results.iter().map(key).collect();
    a.sort();
    b.sort();
    assert_eq!(a, b);
}

#[test]
fn volatile_and_property_function_queries_fall_back_to_per_focus_plans() {
    use crate::vocab::SH_NS;
    use sparkles_core::io::{RdfFormat, Source};
    use std::fmt::Write;

    // 1. Value-only ASK with RAND() over 128 targets sharing one ex:p value must run
    //    once per focus (128 plans), never collapsed into a single batched evaluation.
    let mut data = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..128 {
        writeln!(data, "ex:n{i} a ex:Item ; ex:p \"same\" .").unwrap();
    }
    let store = sparkles_core::store::Store::in_memory(Default::default());
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();

    let rand_shapes = crate::Shapes::parse(
        &format!(
            "@prefix sh: <{SH_NS}> .
             @prefix ex: <http://ex.org/> .
             ex:RandComp a sh:ConstraintComponent ;
                 sh:parameter [ sh:path ex:flag ] ;
                 sh:validator [ sh:ask 'ASK {{ FILTER(RAND() < 0.5) }}' ] .
             ex:S a sh:NodeShape ;
                 sh:targetClass ex:Item ;
                 sh:property [ sh:path ex:p ; ex:flag true ] ."
        ),
        RdfFormat::Turtle,
        None,
    )
    .unwrap();
    super::take_embedded_plans();
    let _ = crate::validate(
        &snap,
        &rand_shapes,
        &crate::ValidateOptions {
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        super::take_embedded_plans(),
        128,
        "RAND() ASK must execute once per focus, not be batched or deduplicated"
    );

    // 2. BNODE() in SELECT must fall back to per-focus so every focus gets its own
    //    query blank-node scope (matching validate_node lexical labels).
    let bnode_shapes = crate::Shapes::parse(
        &format!(
            "@prefix sh: <{SH_NS}> .
             @prefix ex: <http://ex.org/> .
             ex:S a sh:NodeShape ;
                 sh:targetNode ex:n0, ex:n1 ;
                 sh:sparql [
                     sh:message 'blank={{$b}}' ;
                     sh:select 'SELECT $this (BNODE() AS ?b) WHERE {{ }}' ;
                 ] ."
        ),
        RdfFormat::Turtle,
        None,
    )
    .unwrap();
    super::take_embedded_plans();
    let report = crate::validate(
        &snap,
        &bnode_shapes,
        &crate::ValidateOptions {
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(super::take_embedded_plans(), 2);
    assert_eq!(report.results.len(), 2);
    assert_eq!(report.results[0].messages, report.results[1].messages);

    // 3. ARQ property functions (including nested in OPTIONAL / EXISTS / paths) must
    //    be rejected by the batch gate.
    for q in [
        "SELECT $this ?value WHERE { ?value <http://jena.apache.org/ARQ/property#str> $this }",
        "SELECT $this ?value WHERE { OPTIONAL { ?value <http://jena.apache.org/ARQ/property#str> $this } }",
        "SELECT $this WHERE { FILTER EXISTS { ?v <http://jena.apache.org/ARQ/property#str> $this } }",
        "SELECT $this ?value WHERE { ?value <http://jena.apache.org/ARQ/property#str>+ $this }",
    ] {
        let parsed = sparkles_core::sparql::parse_query(q, None, &[]).unwrap();
        assert!(
            super::prepare_batched_select(&parsed).is_none(),
            "expected batch gate to reject: {q}"
        );
    }
    let ask_apf = sparkles_core::sparql::parse_query(
        "ASK { ?text <http://jena.apache.org/ARQ/property#str> $value }",
        None,
        &[],
    )
    .unwrap();
    assert!(super::prepare_batched_ask(&ask_apf).is_none());
}

#[test]
fn bound_query_ids_must_decode_before_validation() {
    use crate::validate::Engine;
    use sparkles_core::id::Id;
    let store = sparkles_core::store::Store::in_memory(Default::default());
    let shapes = crate::Shapes::default();
    let (data, ids) =
        crate::data::DataGraph::new(store.snapshot(), None, &[], &[], &shapes).unwrap();
    let engine = Engine::new(&shapes, &data, ids, &Default::default()).unwrap();
    let query = sparkles_core::sparql::parse_query("SELECT ?x WHERE {}", None, &[]).unwrap();
    let (_, ctx) = engine.run_query(&query, &[]).unwrap();
    assert_eq!(Engine::result_term(&ctx, Id::UNDEF).unwrap(), None);
    for missing in [
        Id(1),
        Id::delta(999),
        Id::local(999),
        Id::new(sparkles_core::id::Tag::Vocab, 999),
    ] {
        assert!(engine.only_true(&[missing]).is_err());
        assert!(Engine::result_term(&ctx, missing).is_err());
        assert!(Engine::fresh_result_term(&ctx, missing, "q").is_err());
    }
}
