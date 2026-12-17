//! DL-safe RDF rules use the same OWL RL program in both execution paths.
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::{QueryOptions, query};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_reasoner::query::QueryReasoner;
use sparkles_reasoner::{Extras, INFERRED_GRAPH, Inputs, Profile, ReasonOptions, materialize};

const PREFIXES: &str = r#"
@prefix : <urn:ex:> .
@prefix swrl: <http://www.w3.org/2003/11/swrl#> .
@prefix swrlb: <http://www.w3.org/2003/11/swrlb#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
:x a swrl:Variable . :y a swrl:Variable . :r a swrl:Variable .
"#;

const CONNECTIONS: &str = r#"
:forward a swrl:Imp ;
 swrl:body ( [ a swrl:ClassAtom ; swrl:classPredicate :Link ; swrl:argument1 :r ]
             [ a swrl:IndividualPropertyAtom ; swrl:propertyPredicate :hasSource ; swrl:argument1 :r ; swrl:argument2 :x ]
             [ a swrl:IndividualPropertyAtom ; swrl:propertyPredicate :hasTarget ; swrl:argument1 :r ; swrl:argument2 :y ] ) ;
 swrl:head ( [ a swrl:IndividualPropertyAtom ; swrl:propertyPredicate :connects ; swrl:argument1 :x ; swrl:argument2 :y ] ) .
:back a swrl:Imp ;
 swrl:body ( [ a swrl:IndividualPropertyAtom ; swrl:propertyPredicate [ owl:inverseOf :connects ] ; swrl:argument1 :x ; swrl:argument2 :y ] ) ;
 swrl:head ( [ a swrl:IndividualPropertyAtom ; swrl:propertyPredicate :connectedFrom ; swrl:argument1 :x ; swrl:argument2 :y ] ) .
:wire a :Link ; :hasSource :source ; :hasTarget :target .
[] a :Link ; :hasSource :hidden ; :hasTarget :target .
"#;

fn store(input: &str) -> Store {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            format!("{PREFIXES}{input}").into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    store
}

fn demand() -> QueryOptions {
    QueryOptions {
        reasoning: Some(
            QueryReasoner::new(Profile::OwlRl, &Extras::default(), Inputs::default())
                .unwrap()
                .provider(),
        ),
        ..Default::default()
    }
}

fn both(input: &str, pattern: &str, expected: &[&str]) {
    let store = store(input);
    let q = format!("PREFIX : <urn:ex:> SELECT DISTINCT ?hit WHERE {{ {pattern} }} ORDER BY ?hit");
    let rows = |opts: QueryOptions| {
        query(store.snapshot(), &q, &opts)
            .unwrap()
            .rows()
            .unwrap()
            .iter()
            .map(|row| row.values()[0].as_ref().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(rows(demand()), expected, "query-time");
    materialize(&store, &Profile::OwlRl, &ReasonOptions::default()).unwrap();
    assert_eq!(
        rows(QueryOptions {
            default_graph_extra: vec![INFERRED_GRAPH.into()],
            ..Default::default()
        }),
        expected,
        "materialized"
    );
}

#[test]
fn oml_forward_relation_and_connections() {
    both(
        CONNECTIONS,
        ":target :connectedFrom ?hit",
        &["<urn:ex:source>"],
    );
}

#[test]
fn late_union_joins_inverse_chain_and_positive_length_cycle() {
    both(
        r#"
:merge a swrl:Imp ;
 swrl:body ( [ a swrl:IndividualPropertyAtom ; swrl:propertyPredicate :alias ; swrl:argument1 :x ; swrl:argument2 :y ] ) ;
 swrl:head ( [ a swrl:SameIndividualAtom ; swrl:argument1 :x ; swrl:argument2 :y ] ) .
:classify a swrl:Imp ;
 swrl:body ( [ a swrl:IndividualPropertyAtom ; swrl:propertyPredicate :path ; swrl:argument1 :x ; swrl:argument2 :x ] ) ;
 swrl:head ( [ a swrl:ClassAtom ; swrl:classPredicate :Cycle ; swrl:argument1 :x ] ) .
:path owl:propertyChainAxiom ( :p :back ) ; a owl:TransitiveProperty .
:back owl:inverseOf :q .
:left :p :mid .
:mid :alias :same .
:right :q :same ; :p :other .
:left :q :other .
:tail :p :mid .
"#,
        "?hit a :Cycle",
        &["<urn:ex:left>", "<urn:ex:right>"],
    );
}

#[test]
fn blank_binding_needs_a_named_alias() {
    let input = format!(
        "{CONNECTIONS}
        _:wire a :Link ; :hasSource :aliasSource ; :hasTarget :target .
        :f a owl:FunctionalProperty . :owner :f _:wire, :wireAlias ."
    );
    both(
        &input,
        ":target :connectedFrom ?hit",
        &["<urn:ex:aliasSource>", "<urn:ex:source>"],
    );
}

#[test]
fn value_joins_preserve_language_and_disjoint_numeric_families() {
    both(
        r#"
:v a swrl:Variable .
:good :a "01"^^xsd:integer ; :b "1.0"^^xsd:decimal ; :label "ok"@EN .
:wrong :a "01"^^xsd:integer ; :b "1.0"^^xsd:double ; :label "ok"@en .
:other :a 1 ; :b 1 ; :label "ok"@fr .
[] a swrl:Imp ;
 swrl:body ( [ a swrl:DatavaluedPropertyAtom ; swrl:propertyPredicate :a ; swrl:argument1 :x ; swrl:argument2 :v ]
             [ a swrl:DatavaluedPropertyAtom ; swrl:propertyPredicate :b ; swrl:argument1 :x ; swrl:argument2 :v ]
             [ a swrl:DatavaluedPropertyAtom ; swrl:propertyPredicate :label ; swrl:argument1 :x ; swrl:argument2 "ok"@en ]
             [ a swrl:DataRangeAtom ; swrl:dataRange xsd:integer ; swrl:argument1 :v ] ) ;
 swrl:head ( [ a swrl:ClassAtom ; swrl:classPredicate :Hit ; swrl:argument1 :x ] ) .
"#,
        "?hit a :Hit",
        &["<urn:ex:good>"],
    );
}

#[test]
fn functional_builtins_use_swrl_output_order_and_exact_division() {
    both(
        r#"
:v a swrl:Variable . :sum a swrl:Variable . :result a swrl:Variable . :label a swrl:Variable .
:good :value 2 . :wrong :value 1 .
[] a swrl:Imp ;
 swrl:body ( [ a swrl:BuiltinAtom ; swrl:builtin swrlb:greaterThanOrEqual ; swrl:arguments ( :result 2.5 ) ]
             [ a swrl:BuiltinAtom ; swrl:builtin swrlb:divide ; swrl:arguments ( :result :sum 2 ) ]
             [ a swrl:BuiltinAtom ; swrl:builtin swrlb:add ; swrl:arguments ( :sum :v 1 2 ) ]
             [ a swrl:BuiltinAtom ; swrl:builtin swrlb:stringConcat ; swrl:arguments ( :label "ok" "!" ) ]
             [ a swrl:DatavaluedPropertyAtom ; swrl:propertyPredicate :value ; swrl:argument1 :x ; swrl:argument2 :v ] ) ;
 swrl:head ( [ a swrl:DatavaluedPropertyAtom ; swrl:propertyPredicate :result ; swrl:argument1 :x ; swrl:argument2 :result ]
             [ a swrl:DatavaluedPropertyAtom ; swrl:propertyPredicate :label ; swrl:argument1 :x ; swrl:argument2 :label ] ) .
"#,
        r#"?hit :result ?n ; :label "ok!" FILTER(?n = 2.5)"#,
        &["<urn:ex:good>"],
    );
}

#[test]
fn refuses_unsafe_malformed_and_unknown_rules_without_committing() {
    for (input, reason) in [
        (":bad a swrl:Imp .", "malformed"),
        (
            ":bad a swrl:Imp ; swrl:body _:list ; swrl:head () . _:list <http://www.w3.org/1999/02/22-rdf-syntax-ns#first> [ a swrl:ClassAtom ; swrl:classPredicate :Input ; swrl:argument1 :x ] ; <http://www.w3.org/1999/02/22-rdf-syntax-ns#rest> _:list .",
            "malformed",
        ),
        (
            r#":bad a swrl:Imp ; swrl:body ( [ a swrl:BuiltinAtom ; swrl:builtin swrlb:equal ; swrl:arguments (1 "1.0"^^xsd:double) ] ) ; swrl:head ( [ a swrl:ClassAtom ; swrl:classPredicate :Hit ; swrl:argument1 :constant ] ) ."#,
            "undecidable",
        ),
        (
            ":bad a swrl:Imp ; swrl:body () ; swrl:head ( [ a swrl:ClassAtom ; swrl:classPredicate :Hit ; swrl:argument1 :x ] ) .",
            "DL-safe",
        ),
        (
            ":bad a swrl:Imp ; swrl:body ( [ a swrl:BuiltinAtom ; swrl:builtin :unknown ; swrl:arguments (1 2) ] ) ; swrl:head ( [ a swrl:ClassAtom ; swrl:classPredicate :Hit ; swrl:argument1 :constant ] ) .",
            "unsupported",
        ),
    ] {
        let s = store(input);
        let before = s.snapshot().commit;
        let error = materialize(&s, &Profile::OwlRl, &ReasonOptions::default()).unwrap_err();
        assert!(format!("{error:#}").contains(reason), "{error:#}");
        assert!(
            !format!("{error:#}").contains("reading the input graphs"),
            "{error:#}"
        );
        assert_eq!(s.snapshot().commit, before);
        assert!(
            query(
                s.snapshot(),
                "SELECT * WHERE { ?s a <urn:ex:Hit> }",
                &demand()
            )
            .is_err()
        );
    }
}

#[test]
fn budget_and_cancel_are_atomic() {
    use std::sync::{Arc, atomic::AtomicBool};
    let s = store(CONNECTIONS);
    let before = s.snapshot().commit;
    for opts in [
        ReasonOptions {
            cancel: Some(Arc::new(AtomicBool::new(true))),
            ..Default::default()
        },
        ReasonOptions {
            max_memory: Some(1024),
            ..Default::default()
        },
        ReasonOptions {
            max_iterations: 1,
            ..Default::default()
        },
        ReasonOptions {
            max_inferred: 1,
            ..Default::default()
        },
    ] {
        assert!(materialize(&s, &Profile::OwlRl, &opts).is_err());
        assert_eq!(s.snapshot().commit, before);
    }
    let provider = QueryReasoner::new(Profile::OwlRl, &Extras::default(), Inputs::default())
        .unwrap()
        .with_max_derived(1);
    let opts = QueryOptions {
        reasoning: Some(provider.provider()),
        ..Default::default()
    };
    assert!(
        query(
            s.snapshot(),
            "SELECT * WHERE { ?s <urn:ex:connectedFrom> ?o }",
            &opts
        )
        .is_err()
    );
}

#[test]
fn rule_graph_selection_removal_and_addition_invalidate_results() {
    use sparkles_core::sparql::update::update;
    use sparkles_reasoner::{Cache, Incremental, Method, materialize_incremental};
    let s = store(":wire a :Link ; :hasSource :source ; :hasTarget :target .");
    let rules = CONNECTIONS.split(":wire a :Link").next().unwrap();
    s.load(&[Source::from_bytes(
        format!("{PREFIXES}{rules}").into_bytes(),
        RdfFormat::Turtle,
        Some(oxrdf::NamedNode::new_unchecked("urn:rules")),
    )])
    .unwrap();
    let q = "SELECT * WHERE { ?s <urn:ex:connectedFrom> ?o }";
    let count = |opts: &QueryOptions| query(s.snapshot(), q, opts).unwrap().rows().unwrap().len();
    let demand = demand();
    assert_eq!(count(&demand), 0);
    update(
        &s,
        "INSERT DATA { <urn:onto> <http://www.w3.org/2002/07/owl#imports> <urn:rules> }",
        &QueryOptions::default(),
    )
    .unwrap();
    assert_eq!(count(&demand), 1);
    let cache = Cache::default();
    let run = |since| {
        materialize_incremental(
            &s,
            &Profile::OwlRl,
            &Extras::default(),
            Incremental {
                since,
                cache: Some(&cache),
            },
            &ReasonOptions::default(),
        )
        .unwrap()
    };
    let materialized = QueryOptions {
        default_graph_extra: vec![INFERRED_GRAPH.into()],
        ..Default::default()
    };
    let since = run(None).receipt.unwrap().commit.seq;
    assert_eq!(count(&materialized), 1);
    update(
        &s,
        "DELETE WHERE { GRAPH <urn:rules> { ?r a <http://www.w3.org/2003/11/swrl#Imp> } }",
        &QueryOptions::default(),
    )
    .unwrap();
    assert_eq!(count(&demand), 0);
    let report = run(Some(since));
    assert_eq!(report.method, Method::Full);
    assert_eq!(count(&materialized), 0);
    // The dictionary still contains swrl:Imp, but neither endpoint of
    // this update has a rule. Static incremental maintenance applies again.
    let since = report.receipt.unwrap().commit.seq;
    update(
        &s,
        "INSERT DATA { <urn:a> <urn:b> <urn:c> }",
        &QueryOptions::default(),
    )
    .unwrap();
    let report = run(Some(since));
    assert_eq!(report.method, Method::Incremental);
    let since = report.receipt.unwrap().commit.seq;
    update(
        &s,
        "PREFIX s: <http://www.w3.org/2003/11/swrl#>
         INSERT DATA { GRAPH <urn:rules> { <urn:ex:forward> a s:Imp . <urn:ex:back> a s:Imp } }",
        &QueryOptions::default(),
    )
    .unwrap();
    assert_eq!(run(Some(since)).method, Method::Full);
    assert_eq!(count(&materialized), 1);
    assert_eq!(count(&demand), 1);
}

#[test]
fn automatic_profile_detects_swrl_without_other_owl_axioms() {
    use sparkles_reasoner::{ProfileRequest, RouteIntent, RouteOptions, inputs, router};
    let s = store(CONNECTIONS.split(":back a swrl:Imp").next().unwrap());
    let snap = s.snapshot();
    let resolved = inputs::resolve(&snap, &Inputs::default());
    for intent in [
        RouteIntent::Materialize,
        RouteIntent::QueryOnly {
            allow_materialized: false,
            fresh_materialized_profile: None,
        },
    ] {
        let decision = router::route_request_with_memory(
            &snap,
            &resolved,
            &resolved.ids(&snap),
            &ProfileRequest::Auto,
            intent,
            &RouteOptions::default(),
            None,
            None,
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!(decision.resolved_profile, Profile::OwlRl);
        assert!(
            decision
                .route_reasons
                .iter()
                .any(|r| r == "swrl-rules-present")
        );
    }
}

#[test]
fn body_equality_includes_the_diagonal_and_difference_needs_evidence() {
    both(
        r#"
:one a :Input ; owl:differentFrom :other .
:two a :Input ; owl:sameAs :alias .
:alias owl:differentFrom :other .
:unknown a :Input .
[] a swrl:Imp ;
 swrl:body ( [ a swrl:ClassAtom ; swrl:classPredicate :Input ; swrl:argument1 :x ]
             [ a swrl:SameIndividualAtom ; swrl:argument1 :x ; swrl:argument2 :y ]
             [ a swrl:DifferentIndividualsAtom ; swrl:argument1 :y ; swrl:argument2 :other ] ) ;
 swrl:head ( [ a swrl:ClassAtom ; swrl:classPredicate :Hit ; swrl:argument1 :x ] ) .
"#,
        "?hit a :Hit",
        &["<urn:ex:alias>", "<urn:ex:one>", "<urn:ex:two>"],
    );
}

#[test]
fn ground_rules_and_prebound_function_results() {
    both(
        r#"
:answer a swrl:Variable .
[] a swrl:Imp ; swrl:body () ;
   swrl:head ( [ a swrl:DatavaluedPropertyAtom ; swrl:propertyPredicate :value ; swrl:argument1 :constant ; swrl:argument2 3.0 ] ) .
:wrong :value 4 .
[] a swrl:Imp ;
   swrl:body ( [ a swrl:DatavaluedPropertyAtom ; swrl:propertyPredicate :value ; swrl:argument1 :x ; swrl:argument2 :answer ]
               [ a swrl:BuiltinAtom ; swrl:builtin swrlb:add ; swrl:arguments ( :answer 1 2 ) ] ) ;
   swrl:head ( [ a swrl:ClassAtom ; swrl:classPredicate :Hit ; swrl:argument1 :x ] ) .
"#,
        "?hit a :Hit",
        &["<urn:ex:constant>"],
    );
}

#[test]
fn oversized_call_refuses_the_whole_program() {
    let store = store(&format!(
        r#"{CONNECTIONS}
        [] a swrl:Imp ;
           swrl:body ( [ a swrl:BuiltinAtom ; swrl:builtin swrlb:add ; swrl:arguments ( 128 {} ) ] ) ;
           swrl:head ( [ a swrl:ClassAtom ; swrl:classPredicate :Hit ; swrl:argument1 :constant ] ) ."#,
        "1 ".repeat(128)
    ));
    let before = store.snapshot().commit;
    let error = materialize(&store, &Profile::OwlRl, &ReasonOptions::default()).unwrap_err();
    assert!(format!("{error:#}").contains("forward engine limit"));
    assert_eq!(store.snapshot().commit, before);
    assert!(
        query(
            store.snapshot(),
            "SELECT * WHERE { ?s <urn:ex:connectedFrom> ?o }",
            &demand()
        )
        .is_err()
    );
}

#[test]
fn swrl_prebound_demand_matches_only_the_computed_term() {
    let input = r#"
:in a swrl:Variable . :out a swrl:Variable .
:one :input 2 .
[] a swrl:Imp ;
   swrl:body ( [ a swrl:DatavaluedPropertyAtom ; swrl:propertyPredicate :input ; swrl:argument1 :x ; swrl:argument2 :in ]
               [ a swrl:BuiltinAtom ; swrl:builtin swrlb:add ; swrl:arguments ( :out :in 1 ) ] ) ;
   swrl:head ( [ a swrl:DatavaluedPropertyAtom ; swrl:propertyPredicate :result ; swrl:argument1 :x ; swrl:argument2 :out ] ) .
"#;
    both(input, "?hit :result 3", &["<urn:ex:one>"]);
    both(input, "?hit :result 3.0", &[]);
    both(
        input,
        r#"?hit :result "3"^^<http://www.w3.org/2001/XMLSchema#double>"#,
        &[],
    );
}

#[test]
fn swrl_ill_typed_literals_cannot_join_even_with_identical_ids() {
    for arg in [":v", r#""bad"^^xsd:integer"#] {
        let s = store(&format!(
            r#"
:v a swrl:Variable .
:item :a "bad"^^xsd:integer ; :b "bad"^^xsd:integer .
[] a swrl:Imp ;
   swrl:body ( [ a swrl:DatavaluedPropertyAtom ; swrl:propertyPredicate :a ; swrl:argument1 :x ; swrl:argument2 :v ]
               [ a swrl:DatavaluedPropertyAtom ; swrl:propertyPredicate :b ; swrl:argument1 :x ; swrl:argument2 {arg} ] ) ;
   swrl:head ( [ a swrl:ClassAtom ; swrl:classPredicate :Hit ; swrl:argument1 :x ] ) .
"#
        ));
        let before = s.snapshot().commit;
        let err = materialize(&s, &Profile::OwlRl, &ReasonOptions::default()).unwrap_err();
        assert!(
            format!("{err:#}").contains("undecidable SWRL literal equality"),
            "{err:#}"
        );
        assert_eq!(before, s.snapshot().commit);
        assert!(
            query(
                s.snapshot(),
                "SELECT * WHERE { ?s a <urn:ex:Hit> }",
                &demand()
            )
            .is_err()
        );
    }
}

#[test]
fn swrl_symmetric_transitive_body_joins_both_directions() {
    both(
        r#"
:near a owl:SymmetricProperty, owl:TransitiveProperty .
:a :near :b . :c :near :b .
[] a swrl:Imp ;
   swrl:body ( [ a swrl:IndividualPropertyAtom ; swrl:propertyPredicate :near ; swrl:argument1 :a ; swrl:argument2 :x ] ) ;
   swrl:head ( [ a swrl:ClassAtom ; swrl:classPredicate :Hit ; swrl:argument1 :x ] ) .
"#,
        "?hit a :Hit",
        &["<urn:ex:a>", "<urn:ex:b>", "<urn:ex:c>"],
    );
}

#[test]
fn repeated_classification_matches_reconstruction_through_alias_and_builtin_changes() {
    use sparkles_owl::classify::{Consistency, Limits, Saturation};
    use sparkles_owl::ofn_read;
    use std::collections::BTreeSet;

    let classify = |sat: &mut Saturation, axioms: &str| {
        let doc = ofn_read::parse(&format!(
            "Prefix(:=<urn:ex:>) Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>)
             Prefix(swrlb:=<http://www.w3.org/2003/11/swrlb#>) Ontology({axioms})"
        ))
        .unwrap();
        let rows: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
        let result = sat.classify(&rows, None, &Limits::default()).unwrap();
        let mut hits = BTreeSet::new();
        let _ = sat.visit_realization(&mut |id, types| {
            for ty in types {
                if ty == "urn:ex:Hit" {
                    hits.insert(id.to_owned());
                    break;
                }
            }
            true
        });
        (result.consistency, result.complete, hits)
    };
    let base = r#"
        SameIndividual(:a :alias)
        FunctionalDataProperty(:d)
        DataPropertyAssertion(:d :alias "1"^^xsd:integer)
        SubClassOf(:Step :Ready)
        DLSafeRule(Body(ClassAtom(:Ready Variable(:x))) Head(ClassAtom(:Hit Variable(:x))))"#;
    let mut reused = Saturation::new();
    for (test, arg, complete, hit) in [
        ("lessThan", "2", true, true),
        ("lessThan", "0", true, false),
        ("unsupported", "0", false, false),
        ("lessThan", "2", true, true),
    ] {
        let body = format!(
            r#"{base} DLSafeRule(Body(DataPropertyAtom(:d :a Variable(:v))
            BuiltInAtom(swrlb:{test} Variable(:v) "{arg}"^^xsd:integer))
            Head(ClassAtom(:Step :a)))"#
        );
        let got = classify(&mut reused, &body);
        assert_eq!(got, classify(&mut Saturation::new(), &body));
        assert_eq!(got.1, complete, "{test} {arg}: {got:?}");
        if complete {
            assert_eq!(got.0, Consistency::Consistent);
            let expected = if hit {
                BTreeSet::from(["urn:ex:a".to_owned(), "urn:ex:alias".to_owned()])
            } else {
                BTreeSet::new()
            };
            assert_eq!(got.2, expected);
        }
    }

    // Numeric promotion alone does not decide equality of the two
    // differently typed values. A denial must leave consistency unknown.
    let unknown = format!(
        r#"{base} DLSafeRule(Body(DataPropertyAtom(:d :a Variable(:v))
            BuiltInAtom(swrlb:equal Variable(:v) "1.0"^^xsd:double)) Head())"#
    );
    let got = classify(&mut reused, &unknown);
    assert_eq!(got, classify(&mut Saturation::new(), &unknown));
    assert_eq!((got.0, got.1), (Consistency::Unknown, false));
}
