//! The `shacl-af` profile: SHACL Advanced Features rules and SPIN rules (roadmap item
//! 838). TopBraid's rule tests are vendored in `tests/shacl-af/topbraid` (see its
//! README), and the other tests cover the order groups, one pass against a fixed point,
//! the round cap, conditions, blank nodes, SPIN and incremental runs.

use oxrdf::{Graph, NamedNode, Term, Triple};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_reasoner::shacl_af::ShaclAf;
use sparkles_reasoner::{
    Cache, Extras, GraphRef, INFERRED_GRAPH, Incremental, Method, Profile, ReasonOptions,
    ReasonReport, materialize_incremental, materialize_with,
};
use std::collections::BTreeSet;
use std::path::Path;

const PREFIXES: &str = "@prefix ex: <http://example.org/> .
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
@prefix spin: <http://spinrdf.org/spin#> .
@prefix sp: <http://spinrdf.org/sp#> .
@prefix spl: <http://spinrdf.org/spl#> .
@prefix shnex: <http://www.w3.org/ns/shacl-node-expr#> .
";

fn store_of(ttl: &str) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        format!("{PREFIXES}{ttl}").into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s
}

fn run(s: &Store, cfg: ShaclAf) -> anyhow::Result<ReasonReport> {
    materialize_with(
        s,
        &Profile::ShaclAf(cfg),
        &Extras::default(),
        &ReasonOptions::default(),
    )
}

/// The inferred graph, with `ex:` IRIs as local names.
fn inferred(s: &Store) -> BTreeSet<String> {
    let snap = s.snapshot();
    let mut out = BTreeSet::new();
    let Some(g) = snap.lookup_iri(INFERRED_GRAPH) else {
        return out;
    };
    snap.for_each_quad(|q| {
        if q[3] == g {
            let t = snap.quad_to_terms(q).unwrap();
            let short = |t: String| {
                t.replace("http://www.w3.org/1999/02/22-rdf-syntax-ns#type", "a")
                    .replace("http://example.org/", "")
                    .replace(['<', '>'], "")
            };
            out.insert(format!(
                "{} {} {}",
                short(t.subject.to_string()),
                short(t.predicate.to_string()),
                short(t.object.to_string())
            ));
        }
        Ok(())
    })
    .unwrap();
    out
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

#[test]
fn a_triple_rule_infers_from_its_targets() {
    let s = store_of(
        "ex:S a sh:NodeShape ; sh:targetClass ex:Person ;
           sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate rdf:type ;
                     sh:object ex:Agent ] .
         ex:Student rdfs:subClassOf ex:Person .
         ex:a a ex:Person . ex:b a ex:Student . ex:c a ex:Other .",
    );
    let r = run(&s, ShaclAf::default()).unwrap();
    assert_eq!(r.profile, "shacl-af");
    assert_eq!(inferred(&s), set(&["a a Agent", "b a Agent"]));
}

#[test]
fn rules_of_one_order_reach_a_fixed_point_and_one_pass_does_not() {
    // the second rule reads what the first infers, and they share an order
    let data = "ex:S a sh:NodeShape ; sh:targetClass ex:A ;
           sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate rdf:type ;
                     sh:object ex:B ] .
         ex:T a sh:NodeShape ; sh:targetClass ex:B ;
           sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate ex:flag ;
                     sh:object true ] .
         ex:x a ex:A .";
    let s = store_of(data);
    let r = run(&s, ShaclAf::default()).unwrap();
    assert!(
        inferred(&s).iter().any(|t| t.starts_with("x flag")),
        "{:?}",
        inferred(&s)
    );
    assert_eq!(
        r.iterations, 3,
        "two rounds that add, one that adds nothing"
    );
    let s = store_of(data);
    run(
        &s,
        ShaclAf {
            one_pass: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        !inferred(&s).iter().any(|t| t.starts_with("x flag")),
        "{:?}",
        inferred(&s)
    );
}

#[test]
fn a_later_order_sees_the_facts_of_an_earlier_one_in_one_pass() {
    let s = store_of(
        "ex:S a sh:NodeShape ; sh:targetClass ex:A ;
           sh:rule [ a sh:TripleRule ; sh:order 2 ; sh:subject sh:this ; sh:predicate ex:flag ;
                     sh:object true ; sh:condition [ sh:class ex:B ] ] ;
           sh:rule [ a sh:TripleRule ; sh:order 1 ; sh:subject sh:this ; sh:predicate rdf:type ;
                     sh:object ex:B ] .
         ex:x a ex:A .",
    );
    run(
        &s,
        ShaclAf {
            one_pass: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        inferred(&s).iter().any(|t| t.starts_with("x flag")),
        "{:?}",
        inferred(&s)
    );
}

#[test]
fn a_condition_that_becomes_true_in_a_later_round_fires_its_rule() {
    // the condition needs ex:width, which a SPARQL rule of the same order infers first
    let s = store_of(
        "ex:S a sh:NodeShape ; sh:targetClass ex:Box ;
           sh:rule [ a sh:SPARQLRule ;
             sh:construct \"CONSTRUCT { $this <http://example.org/width> ?h } WHERE { $this <http://example.org/height> ?h }\" ] ;
           sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate rdf:type ;
                     sh:object ex:Square ;
                     sh:condition [ sh:property [ sh:path ex:width ; sh:minCount 1 ;
                                                  sh:equals ex:height ] ] ] .
         ex:b a ex:Box ; ex:height 3 .",
    );
    run(&s, ShaclAf::default()).unwrap();
    let got = inferred(&s);
    assert!(got.iter().any(|t| t.ends_with("Square")), "{got:?}");
}

#[test]
fn deactivated_rules_and_shapes_do_not_run() {
    let s = store_of(
        "ex:S a sh:NodeShape ; sh:targetClass ex:A ;
           sh:rule [ a sh:TripleRule ; sh:deactivated true ; sh:subject sh:this ;
                     sh:predicate ex:p ; sh:object 1 ] .
         ex:T a sh:NodeShape ; sh:targetClass ex:A ; sh:deactivated true ;
           sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate ex:q ; sh:object 1 ] .
         ex:x a ex:A .",
    );
    run(&s, ShaclAf::default()).unwrap();
    assert!(inferred(&s).is_empty(), "{:?}", inferred(&s));
}

#[test]
fn the_round_cap_ends_a_run_that_keeps_growing_with_an_error_naming_the_order() {
    // each round makes a new literal from the previous one
    let s = store_of(
        "ex:S a sh:NodeShape ; sh:targetNode ex:x ; sh:rule [ a sh:SPARQLRule ; sh:order 5 ;
           sh:construct \"CONSTRUCT { $this <http://example.org/n> ?m } WHERE { $this <http://example.org/n> ?k BIND(?k + 1 AS ?m) }\" ] .
         ex:x ex:n 0 .",
    );
    let e = run(
        &s,
        ShaclAf {
            max_rounds: 4,
            ..Default::default()
        },
    )
    .unwrap_err();
    let m = format!("{e:#}");
    assert!(m.contains("order 5") && m.contains("4 rounds"), "{m}");
    assert!(inferred(&s).is_empty(), "a failed run writes nothing");
}

#[test]
fn template_blank_nodes_are_stable_so_the_rule_reaches_a_fixed_point() {
    let s = store_of(
        "ex:S a sh:NodeShape ; sh:targetClass ex:Person ; sh:rule [ a sh:SPARQLRule ;
           sh:construct \"CONSTRUCT { $this <http://example.org/address> _:a . _:a <http://example.org/city> ?c } WHERE { $this <http://example.org/city> ?c }\" ] .
         ex:p a ex:Person ; ex:city \"Paris\" .",
    );
    run(&s, ShaclAf::default()).unwrap();
    let got = inferred(&s);
    assert_eq!(got.len(), 2, "{got:?}");
}

#[test]
fn a_computed_term_is_read_by_a_later_order() {
    let s = store_of(
        "ex:S a sh:NodeShape ; sh:targetClass ex:R ;
           sh:rule [ a sh:SPARQLRule ; sh:order 1 ;
             sh:construct \"CONSTRUCT { $this <http://example.org/area> ?a } WHERE { $this <http://example.org/w> ?w ; <http://example.org/h> ?h BIND(?w * ?h AS ?a) }\" ] ;
           sh:rule [ a sh:SPARQLRule ; sh:order 2 ;
             sh:construct \"CONSTRUCT { $this a <http://example.org/Big> } WHERE { $this <http://example.org/area> ?a FILTER(?a > 50) }\" ] .
         ex:r a ex:R ; ex:w 7 ; ex:h 8 .",
    );
    run(&s, ShaclAf::default()).unwrap();
    let got = inferred(&s);
    assert!(got.iter().any(|t| t.ends_with("Big")), "{got:?}");
}

#[test]
fn spin_rules_with_their_text_run_as_sparql_rules() {
    let s = store_of(
        "ex:Person spin:rule [ a sp:Construct ;
           sp:text \"CONSTRUCT { ?this a ex:Agent } WHERE { ?this ex:name ?n }\" ] .
         ex:Student rdfs:subClassOf ex:Person .
         ex:a a ex:Student ; ex:name \"A\" . ex:b a ex:Person .",
    );
    let e = run(&s, ShaclAf::default()).unwrap_err();
    assert!(
        format!("{e:#}").contains("ex"),
        "an undeclared prefix fails: {e:#}"
    );
    let s = store_of(
        "ex:Person spin:rule [ a sp:Construct ;
           sp:text \"CONSTRUCT { ?this a <http://example.org/Agent> } WHERE { ?this <http://example.org/name> ?n }\" ] .
         ex:Student rdfs:subClassOf ex:Person .
         ex:a a ex:Student ; ex:name \"A\" . ex:b a ex:Person .",
    );
    run(&s, ShaclAf::default()).unwrap();
    let got = inferred(&s);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got.iter().next().unwrap().starts_with("a "), "{got:?}");
}

#[test]
fn malformed_spin_rdf_rule_missing_templates_is_refused() {
    let s = store_of(
        "ex:Person spin:rule [ a sp:Construct ; sp:where () ] .
         ex:a a ex:Person .",
    );
    let e = run(&s, ShaclAf::default()).unwrap_err();
    assert!(format!("{e:#}").contains("templates"), "{e:#}");
}

#[test]
fn topbraid_spin_rdf_syntax_rules_run_without_sp_text() {
    // Rectangle area via sp:Construct in pure SPIN RDF syntax: spin:_this, sp:Bind,
    // arithmetic, sp:Filter, sp:Optional, sp:NotExists, and a template blank node.
    let s = store_of(
        r#"
        ex:Rectangle spin:rule [
          a sp:Construct ;
          sp:templates (
            [ sp:subject spin:_this ; sp:predicate ex:area ; sp:object [ sp:varName "area" ] ]
            [ sp:subject spin:_this ; sp:predicate ex:summary ; sp:object _:box ]
            [ sp:subject _:box ; sp:predicate ex:label ; sp:object [ sp:varName "lbl" ] ]
          ) ;
          sp:where (
            [ sp:subject spin:_this ; sp:predicate ex:width ; sp:object [ sp:varName "w" ] ]
            [ sp:subject spin:_this ; sp:predicate ex:height ; sp:object [ sp:varName "h" ] ]
            [ a sp:Bind ;
              sp:expression [ a sp:mul ; sp:arg1 [ sp:varName "w" ] ; sp:arg2 [ sp:varName "h" ] ] ;
              sp:variable [ sp:varName "area" ] ]
            [ a sp:Filter ;
              sp:expression [ a sp:gt ; sp:arg1 [ sp:varName "area" ] ; sp:arg2 0 ] ]
            [ a sp:NotExists ;
              sp:elements (
                [ sp:subject spin:_this ; sp:predicate ex:ignored ; sp:object true ]
              ) ]
            [ a sp:Optional ;
              sp:elements (
                [ sp:subject spin:_this ; sp:predicate ex:name ; sp:object [ sp:varName "n" ] ]
              ) ]
            [ a sp:Bind ;
              sp:expression [ a sp:coalesce ; sp:arg1 [ sp:varName "n" ] ; sp:arg2 "unnamed" ] ;
              sp:variable [ sp:varName "lbl" ] ]
          )
        ] .
        ex:r1 a ex:Rectangle ; ex:width 6 ; ex:height 7 ; ex:name "big" .
        ex:r2 a ex:Rectangle ; ex:width 3 ; ex:height 4 ; ex:ignored true .
        ex:r3 a ex:Rectangle ; ex:width 0 ; ex:height 5 .
        "#,
    );
    run(&s, ShaclAf::default()).unwrap();
    let got = inferred(&s);
    assert!(
        got.contains("r1 area \"42\"^^http://www.w3.org/2001/XMLSchema#integer"),
        "{got:?}"
    );
    assert!(got.iter().any(|t| t.ends_with("label \"big\"")), "{got:?}");
    assert!(
        !got.iter()
            .any(|t| t.starts_with("r2 ") || t.starts_with("r3 ")),
        "{got:?}"
    );
}

#[test]
fn spin_rdf_syntax_supports_paths_union_subquery_subproperty_and_global_rules() {
    let s = store_of(
        r#"
        ex:customRule rdfs:subPropertyOf spin:rule .
        ex:Node ex:customRule [
          a sp:Construct ;
          sp:templates (
            [ sp:subject spin:_this ; sp:predicate ex:reaches ; sp:object [ sp:varName "t" ] ]
          ) ;
          sp:where (
            [ a sp:TriplePath ;
              sp:subject spin:_this ;
              sp:path [ a sp:ModPath ;
                        sp:subPath [ a sp:AltPath ; sp:path1 ex:next ; sp:path2 ex:alt ] ;
                        sp:modMin 1 ; sp:modMax -2 ] ;
              sp:object [ sp:varName "t" ] ]
          )
        ] .
        # Global rule (no ?this): counts reachable nodes via SubQuery + Union
        ex:Registry spin:rule [
          a sp:Construct ;
          sp:templates (
            [ sp:subject [ sp:varName "n" ] ; sp:predicate ex:reachCount ; sp:object [ sp:varName "c" ] ]
          ) ;
          sp:where (
            [ a sp:SubQuery ;
              sp:query [
                a sp:Select ;
                sp:resultVariables (
                  [ sp:varName "n" ]
                  [ sp:varName "c" ; sp:expression [ a sp:Count ; sp:distinct true ; sp:expression [ sp:varName "x" ] ] ]
                ) ;
                sp:where (
                  [ a sp:Union ;
                    sp:elements (
                      ( [ sp:subject [ sp:varName "n" ] ; sp:predicate ex:reaches ; sp:object [ sp:varName "x" ] ] )
                      ( [ sp:subject [ sp:varName "n" ] ; sp:predicate ex:direct ; sp:object [ sp:varName "x" ] ] )
                    ) ]
                ) ;
                sp:groupBy ( [ sp:varName "n" ] )
              ] ]
          )
        ] .
        ex:a a ex:Node ; ex:next ex:b .
        ex:b ex:alt ex:c .
        "#,
    );
    run(&s, ShaclAf::default()).unwrap();
    let got = inferred(&s);
    assert!(got.contains("a reaches b"), "{got:?}");
    assert!(got.contains("a reaches c"), "{got:?}");
    assert!(
        got.contains("a reachCount \"2\"^^http://www.w3.org/2001/XMLSchema#integer"),
        "{got:?}"
    );
}

#[test]
fn spin_template_calls_work_with_sp_text_rdf_bodies_defaults_optional_and_inheritance() {
    let s = store_of(
        r#"
        # Base template with sp:text body, default value, and optional argument
        ex:ClassifyByThreshold a spin:ConstructTemplate ;
          spin:constraint [ a spl:Argument ; spl:predicate ex:measure ; spl:valueType rdf:Property ] ;
          spin:constraint [ a spl:Argument ; spl:predicate ex:minValue ; spl:valueType xsd:integer ; spl:defaultValue 10 ] ;
          spin:constraint [ a spl:Argument ; spl:predicate ex:targetClass ; spl:valueType rdfs:Class ] ;
          spin:constraint [ a spl:Argument ; spl:predicate ex:tag ; spl:optional true ; spl:valueType xsd:string ] ;
          spin:body [
            a sp:Construct ;
            sp:text """
              CONSTRUCT {
                ?this a ?targetClass .
                ?this <http://example.org/badge> ?b .
              }
              WHERE {
                ?this ?measure ?v .
                FILTER (?v >= ?minValue)
                BIND (IF(BOUND(?tag), ?tag, "default") AS ?b)
              }
            """
          ] .

        # Inherited template overriding default minValue
        ex:HighThreshold a spin:ConstructTemplate ;
          rdfs:subClassOf ex:ClassifyByThreshold ;
          spin:constraint [ a spl:Argument ; spl:predicate ex:minValue ; spl:defaultValue 100 ] .

        # Template with pure SPIN RDF syntax body (no sp:text)
        ex:CopyProperty a spin:ConstructTemplate ;
          spin:constraint [ a spl:Argument ; spl:predicate ex:fromProp ; spl:valueType rdf:Property ] ;
          spin:constraint [ a spl:Argument ; spl:predicate ex:toProp ; spl:valueType rdf:Property ] ;
          spin:body [
            a sp:Construct ;
            sp:templates (
              [ sp:subject spin:_this ; sp:predicate [ sp:varName "toProp" ] ; sp:object [ sp:varName "val" ] ]
            ) ;
            sp:where (
              [ sp:subject spin:_this ; sp:predicate [ sp:varName "fromProp" ] ; sp:object [ sp:varName "val" ] ]
            )
          ] .

        ex:rawScore a rdf:Property .
        ex:score a rdf:Property .
        ex:TopItem a rdfs:Class .
        ex:PassedItem a rdfs:Class .

        ex:Item spin:rule [
          a ex:CopyProperty ;
          ex:fromProp ex:rawScore ;
          ex:toProp ex:score
        ] .
        ex:Item spin:rule [
          a ex:HighThreshold ;
          ex:measure ex:score ;
          ex:targetClass ex:TopItem ;
          ex:tag "vip"
        ] .
        ex:Item spin:rule [
          a ex:ClassifyByThreshold ;
          ex:measure ex:score ;
          ex:targetClass ex:PassedItem
        ] .

        ex:i1 a ex:Item ; ex:rawScore 150 .
        ex:i2 a ex:Item ; ex:rawScore 25 .
        ex:i3 a ex:Item ; ex:rawScore 5 .
        "#,
    );
    run(&s, ShaclAf::default()).unwrap();
    let got = inferred(&s);
    assert!(got.contains("i1 a TopItem"), "{got:?}");
    assert!(got.contains("i1 badge \"vip\""), "{got:?}");
    assert!(got.contains("i1 a PassedItem"), "{got:?}");
    assert!(got.contains("i2 a PassedItem"), "{got:?}");
    assert!(got.contains("i2 badge \"default\""), "{got:?}");
    assert!(!got.contains("i2 a TopItem"), "{got:?}");
    assert!(!got.contains("i3 a PassedItem"), "{got:?}");
}

#[test]
fn spin_template_missing_arg_and_cycles_are_refused_end_to_end() {
    let missing = store_of(
        r#"
        ex:T a spin:ConstructTemplate ;
          spin:constraint [ a spl:Argument ; spl:predicate ex:cls ] ;
          spin:body [ a sp:Construct ; sp:text "CONSTRUCT { ?this a ?cls } WHERE {}" ] .
        ex:A spin:rule [ a ex:T ] .
        ex:x a ex:A .
        "#,
    );
    let err = run(&missing, ShaclAf::default()).unwrap_err();
    assert!(
        format!("{err:#}").contains("missing required argument"),
        "{err:#}"
    );

    let cyclic_tmpl = store_of(
        r#"
        ex:T1 a spin:ConstructTemplate ; rdfs:subClassOf ex:T2 ;
          spin:body [ a sp:Construct ; sp:text "CONSTRUCT { ?this a <http://example.org/B> } WHERE {}" ] .
        ex:T2 rdfs:subClassOf ex:T1 .
        ex:A spin:rule [ a ex:T1 ] .
        ex:x a ex:A .
        "#,
    );
    let err = run(&cyclic_tmpl, ShaclAf::default()).unwrap_err();
    assert!(format!("{err:#}").contains("cyclic"), "{err:#}");

    let cyclic_rdf = store_of(
        r#"
        ex:A spin:rule [
          a sp:Construct ;
          sp:templates ( [ sp:subject spin:_this ; sp:predicate ex:p ; sp:object 1 ] ) ;
          sp:where ( [ a sp:Filter ; sp:expression ex:e1 ] )
        ] .
        ex:e1 a sp:not ; sp:arg1 ex:e1 .
        ex:x a ex:A .
        "#,
    );
    let err = run(&cyclic_rdf, ShaclAf::default()).unwrap_err();
    assert!(format!("{err:#}").contains("cyclic"), "{err:#}");
}

#[test]
fn spin_upstream_rdf_encodings_match_equivalent_text_rules() {
    let data = r#"
        ex:a a ex:Node ; ex:maybe ex:b ; ex:ok true .
        ex:b ex:tag "t1", "t2" .
        ex:c a ex:Node ; ex:ok true ; ex:blocked true .
    "#;
    let rdf_rules = store_of(&format!(
        r#"
        ex:Node spin:rule [
          a sp:Construct ;
          sp:templates (
            [ sp:subject spin:_this ; sp:predicate ex:count ; sp:object [ sp:varName "n" ] ]
          ) ;
          sp:where (
            [ a sp:SubQuery ;
              sp:query [
                a sp:Select ;
                sp:resultVariables (
                  spin:_this
                  [ a sp:Count ; sp:as [ sp:varName "n" ] ; sp:expression [ sp:varName "t" ] ]
                ) ;
                sp:where (
                  [ a sp:TriplePath ;
                    sp:subject spin:_this ;
                    sp:path [ a sp:ModPath ; sp:subPath ex:maybe ; sp:modMin 0 ; sp:modMax -1 ] ;
                    sp:object [ sp:varName "m" ] ]
                  [ sp:subject [ sp:varName "m" ] ; sp:predicate ex:tag ; sp:object [ sp:varName "t" ] ]
                  [ a sp:Filter ;
                    sp:expression [
                      a sp:and ;
                      sp:arg1 [ a sp:exists ; sp:elements ( [ sp:subject spin:_this ; sp:predicate ex:ok ; sp:object true ] ) ] ;
                      sp:arg2 [ a sp:notExists ; sp:elements ( [ sp:subject spin:_this ; sp:predicate ex:blocked ; sp:object true ] ) ]
                    ] ]
                ) ;
                sp:groupBy ( spin:_this )
              ] ]
          )
        ] .
        {data}
        "#
    ));
    let text_rules = store_of(&format!(
        r#"
        ex:Node spin:rule [
          a sp:Construct ;
          sp:text """
            CONSTRUCT {{ ?this <http://example.org/count> ?n }}
            WHERE {{
              {{
                SELECT ?this (COUNT(?t) AS ?n)
                WHERE {{
                  ?this <http://example.org/maybe>? ?m .
                  ?m <http://example.org/tag> ?t .
                  FILTER (EXISTS {{ ?this <http://example.org/ok> true }} && NOT EXISTS {{ ?this <http://example.org/blocked> true }})
                }}
                GROUP BY ?this
              }}
            }}
          """
        ] .
        {data}
        "#
    ));
    run(&rdf_rules, ShaclAf::default()).unwrap();
    run(&text_rules, ShaclAf::default()).unwrap();
    let got_rdf = inferred(&rdf_rules);
    let got_text = inferred(&text_rules);
    assert_eq!(got_rdf, got_text);
    assert!(
        got_rdf.contains("a count \"2\"^^http://www.w3.org/2001/XMLSchema#integer"),
        "{got_rdf:?}"
    );
}

#[test]
fn spin_dual_form_fallback_anon_subquery_scope_and_named_shapes_value_type() {
    // 1. Dual-form rule falls back to sp:text when RDF uses an unsupported construct,
    //    while SHACL-SPARQL restrictions (e.g. MINUS) are still enforced on the fallback.
    let s_fb = store_of(
        r#"
        ex:A spin:rule [
          a sp:Construct ;
          sp:templates ( [ sp:subject spin:_this ; sp:predicate ex:flag ; sp:object true ] ) ;
          sp:where ( [ a sp:UnsupportedNode ; sp:subject spin:_this ] ) ;
          sp:text "CONSTRUCT { ?this <http://example.org/flag> true } WHERE { ?this <http://example.org/ready> true }"
        ] .
        ex:x a ex:A ; ex:ready true .
        "#,
    );
    run(&s_fb, ShaclAf::default()).unwrap();
    assert!(
        inferred(&s_fb).iter().any(|t| t.starts_with("x flag")),
        "{:?}",
        inferred(&s_fb)
    );

    let s_fb_minus = store_of(
        r#"
        ex:A spin:rule [
          a sp:Construct ;
          sp:templates ( [ sp:subject spin:_this ; sp:predicate ex:flag ; sp:object true ] ) ;
          sp:where ( [ a sp:UnsupportedNode ; sp:subject spin:_this ] ) ;
          sp:text "CONSTRUCT { ?this <http://example.org/flag> true } WHERE { ?this <http://example.org/ready> true MINUS { ?this <http://example.org/skip> true } }"
        ] .
        ex:x a ex:A ; ex:ready true .
        "#,
    );
    assert!(
        run(&s_fb_minus, ShaclAf::default()).is_err(),
        "SHACL-SPARQL must still reject MINUS in fallback sp:text"
    );

    // 2. Mixed RDF + sp:SubQuery sp:text projecting ?_spin_v1 (including after a CR-terminated
    //    comment) does not capture outer WHERE bare blank node, and CONSTRUCT template blank
    //    nodes stay distinct per solution.
    let s_mixed = store_of(
        r#"
        ex:A spin:rule [
          a sp:Construct ;
          sp:templates (
            [ sp:subject spin:_this ; sp:predicate ex:entry ; sp:object _:node ]
            [ sp:subject _:node ; sp:predicate ex:val ; sp:object [ sp:varName "v" ] ]
          ) ;
          sp:where (
            [ sp:subject spin:_this ; sp:predicate ex:link ; sp:object [] ]
            [ a sp:SubQuery ;
              sp:query [
                a sp:Select ;
                sp:text "SELECT # cr comment\r ?_spin_v1 ?v WHERE { ?_spin_v1 <http://example.org/other> ?v } # end"
              ] ]
          )
        ] .
        ex:a a ex:A ; ex:link ex:one .
        ex:different ex:other 10, 20 .
        "#,
    );
    run(&s_mixed, ShaclAf::default()).unwrap();
    let got = inferred(&s_mixed);
    assert_eq!(
        got.len(),
        4,
        "outer blank node must not join with subquery ?_spin_v1, and each solution gets its own blank node: {got:?}"
    );

    // 3. Class-valued spl:valueType validated across separate named shapes and data graphs
    let s_sep = store_of(
        r#"
        ex:Student rdfs:subClassOf ex:Person .
        ex:alice a ex:Student .
        ex:car a ex:Vehicle .
        ex:item a ex:Item .
        "#,
    );
    s_sep
        .load(&[Source::from_bytes(
            format!(
                r#"{PREFIXES}
                ex:AssignOwner a spin:ConstructTemplate ;
                  spin:constraint [ a spl:Argument ; spl:predicate ex:owner ; spl:valueType ex:Person ] ;
                  spin:body [
                    a sp:Construct ;
                    sp:text "CONSTRUCT {{ ?this <http://example.org/ownedBy> ?owner }} WHERE {{ {{ SELECT ?owner WHERE {{ ?owner a ?t }} }} }}"
                  ] .
                ex:Item spin:rule [ a ex:AssignOwner ; ex:owner ex:alice ] .
                "#
            )
            .into_bytes(),
            RdfFormat::Turtle,
            Some(NamedNode::new("urn:x:shapes-ok").unwrap()),
        )])
        .unwrap();
    run(
        &s_sep,
        ShaclAf {
            shapes: vec!["urn:x:shapes-ok".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        inferred(&s_sep).contains("item ownedBy alice"),
        "{:?}",
        inferred(&s_sep)
    );

    s_sep
        .load(&[Source::from_bytes(
            format!(
                r#"{PREFIXES}
                ex:AssignOwner a spin:ConstructTemplate ;
                  spin:constraint [ a spl:Argument ; spl:predicate ex:owner ; spl:valueType ex:Person ] ;
                  spin:body [
                    a sp:Construct ;
                    sp:text "CONSTRUCT {{ ?this <http://example.org/ownedBy> ?owner }} WHERE {{}}"
                  ] .
                ex:Item spin:rule [ a ex:AssignOwner ; ex:owner ex:car ] .
                "#
            )
            .into_bytes(),
            RdfFormat::Turtle,
            Some(NamedNode::new("urn:x:shapes-bad").unwrap()),
        )])
        .unwrap();
    let err = run(
        &s_sep,
        ShaclAf {
            shapes: vec!["urn:x:shapes-bad".into()],
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("expects an instance of"),
        "{err:#}"
    );
}

#[test]
fn spin_round2_nested_select_bound_fallback_focus_and_triple_terms() {
    // 1. FILTER BOUND(?arg) + nested SELECT ?arg in both text and RDF templates, plus
    //    dual-form sp:Select -> CONSTRUCT sp:text fallback and spin:_this sp:varName "this"
    //    on a class with multiple focus nodes.
    let s = store_of(
        r#"
        spin:_this a sp:Variable ; sp:varName "this" .
        ex:TextTmpl a spin:ConstructTemplate ;
          spin:constraint [ a spl:Argument ; spl:predicate ex:tag ] ;
          spin:body [
            a sp:Construct ;
            sp:text """
              CONSTRUCT { ?this <http://example.org/textTag> ?tag }
              WHERE {
                { SELECT ?tag WHERE { { SELECT ?tag WHERE { ?this <http://example.org/seed> ?tag } } } }
                FILTER BOUND(?tag)
              }
            """
          ] .
        ex:RdfTmpl a spin:ConstructTemplate ;
          spin:constraint [ a spl:Argument ; spl:predicate ex:tag ] ;
          spin:body [
            a sp:Construct ;
            sp:templates ( [ sp:subject spin:_this ; sp:predicate ex:rdfTag ; sp:object [ sp:varName "tag" ] ] ) ;
            sp:where (
              [ a sp:SubQuery ;
                sp:query [
                  a sp:Select ;
                  sp:resultVariables ( [ sp:varName "tag" ] ) ;
                  sp:where (
                    [ a sp:SubQuery ;
                      sp:query [
                        a sp:Select ;
                        sp:resultVariables ( [ sp:varName "tag" ] ) ;
                        sp:where ( [ sp:subject spin:_this ; sp:predicate ex:seed ; sp:object [ sp:varName "tag" ] ] )
                      ] ]
                  )
                ] ]
            )
          ] .
        ex:Item spin:rule [ a ex:TextTmpl ; ex:tag ex:Gold ] ;
                spin:rule [ a ex:RdfTmpl ; ex:tag ex:Gold ] ;
                spin:rule [
                  a sp:Select ;
                  sp:where () ;
                  sp:text "CONSTRUCT { ?this <http://example.org/fallback> true } WHERE { ?this <http://example.org/seed> <http://example.org/Gold> }"
                ] .
        ex:i1 a ex:Item ; ex:seed ex:Gold .
        ex:i2 a ex:Item ; ex:seed ex:Gold .
        "#,
    );
    run(&s, ShaclAf::default()).unwrap();
    let got = inferred(&s);
    assert!(got.contains("i1 textTag Gold"), "{got:?}");
    assert!(got.contains("i2 textTag Gold"), "{got:?}");
    assert!(got.contains("i1 rdfTag Gold"), "{got:?}");
    assert!(got.contains("i2 rdfTag Gold"), "{got:?}");
    assert!(got.iter().any(|t| t.starts_with("i1 fallback")), "{got:?}");
    assert!(got.iter().any(|t| t.starts_with("i2 fallback")), "{got:?}");

    // 2. Conflicting spin:_this sp:varName "other" is refused even when ex:other is supplied
    let s_rename = store_of(
        r#"
        spin:_this sp:varName "other" .
        ex:T a spin:ConstructTemplate ;
          spin:constraint [ a spl:Argument ; spl:predicate ex:other ] ;
          spin:body [
            a sp:Construct ;
            sp:templates ( [ sp:subject spin:_this ; sp:predicate ex:hit ; sp:object true ] ) ;
            sp:where ( [ sp:subject spin:_this ; sp:predicate ex:ready ; sp:object true ] )
          ] .
        ex:Item spin:rule [ a ex:T ; ex:other ex:Fake ] .
        ex:i1 a ex:Item ; ex:ready true .
        ex:i2 a ex:Item ; ex:ready true .
        "#,
    );
    assert!(run(&s_rename, ShaclAf::default()).is_err());

    // 3. Embedded RDF 1.2 triple term in an RDF WHERE pattern matches the ground triple term
    //    directly (`<<( s p o )>>`, not a reified blank node), while a triple term in a
    //    CONSTRUCT template is parsed as TermPattern::Triple and cleanly refused by SHACL-AF.
    let s_tt_where = Store::in_memory(StoreOptions::default());
    s_tt_where
        .load(&[Source::from_bytes(
            format!(
                r#"{PREFIXES}
                ex:Item spin:rule [
                  a sp:Construct ;
                  sp:templates ( [ sp:subject spin:_this ; sp:predicate ex:matched ; sp:object true ] ) ;
                  sp:where ( [ sp:subject spin:_this ; sp:predicate ex:claim ; sp:object <<( ex:s ex:p ex:o )>> ] )
                ] .
                ex:i1 a ex:Item ; ex:claim <<( ex:s ex:p ex:o )>> .
                "#
            )
            .into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    run(&s_tt_where, ShaclAf::default()).unwrap();
    let got_tt = inferred(&s_tt_where);
    assert!(
        got_tt.iter().any(|t| t.starts_with("i1 matched")),
        "ground triple term in WHERE must match directly without rdf:reifies expansion: {got_tt:?}"
    );

    let s_tt_head = Store::in_memory(StoreOptions::default());
    s_tt_head
        .load(&[Source::from_bytes(
            format!(
                r#"{PREFIXES}
                ex:Item spin:rule [
                  a sp:Construct ;
                  sp:templates ( [ sp:subject spin:_this ; sp:predicate ex:claim ; sp:object <<( ex:s ex:p ex:o )>> ] ) ;
                  sp:where ( [ sp:subject spin:_this ; sp:predicate ex:ready ; sp:object true ] )
                ] .
                ex:i1 a ex:Item ; ex:ready true .
                "#
            )
            .into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let err = run(&s_tt_head, ShaclAf::default()).unwrap_err();
    assert!(
        format!("{err:#}").contains("triple terms in a rule's template"),
        "{err:#}"
    );
}

#[test]
fn an_unknown_rule_type_is_refused_by_name() {
    let s =
        store_of("ex:S a sh:NodeShape ; sh:targetNode ex:x ; sh:rule ex:r . ex:r a ex:JSRule .");
    let e = run(&s, ShaclAf::default()).unwrap_err();
    let m = format!("{e:#}");
    assert!(m.contains("ex.org/r") || m.contains("example.org/r"), "{m}");
    assert!(m.contains("unsupported rule type"), "{m}");
}

#[test]
fn the_profile_text_round_trips_its_options() {
    let p: Profile = "shacl-af?shapes=urn:x:shapes&mode=one-pass&max-rounds=7"
        .parse()
        .unwrap();
    let Profile::ShaclAf(c) = &p else {
        panic!("{p:?}")
    };
    assert_eq!(c.shapes, vec!["urn:x:shapes".to_string()]);
    assert!(c.one_pass);
    assert_eq!(c.max_rounds, 7);
    assert_eq!(
        c.text(),
        "shacl-af?shapes=urn:x:shapes&mode=one-pass&max-rounds=7"
    );
    assert_eq!(
        "shacl-af".parse::<Profile>().unwrap(),
        Profile::ShaclAf(ShaclAf::default())
    );
    assert!("shacl-af?mode=twice".parse::<Profile>().is_err());
}

#[test]
fn shapes_can_come_from_their_own_graph() {
    let s = store_of("ex:x a ex:A .");
    s.load(&[Source::from_bytes(
        format!(
            "{PREFIXES}ex:S a sh:NodeShape ; sh:targetClass ex:A ;
               sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate ex:p ; sh:object 1 ] ."
        )
        .into_bytes(),
        RdfFormat::Turtle,
        Some(NamedNode::new("urn:x:shapes").unwrap()),
    )])
    .unwrap();
    run(
        &s,
        ShaclAf {
            shapes: vec!["urn:x:shapes".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(inferred(&s).len(), 1, "{:?}", inferred(&s));
}

#[test]
fn an_incremental_run_materializes_in_full_and_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap();
    let shapes = "ex:S a sh:NodeShape ; sh:targetClass ex:A ;
           sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate ex:p ; sh:object 1 ] .
         ex:x a ex:A .";
    s.load(&[Source::from_bytes(
        format!("{PREFIXES}{shapes}").into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let profile = Profile::ShaclAf(ShaclAf::default());
    let cache = Cache::default();
    let opts = ReasonOptions::default();
    let first = materialize_incremental(
        &s,
        &profile,
        &Extras::default(),
        Incremental {
            since: None,
            cache: Some(&cache),
        },
        &opts,
    )
    .unwrap();
    sparkles_core::sparql::update::update(
        &s,
        "INSERT DATA { <http://example.org/y> a <http://example.org/A> }",
        &Default::default(),
    )
    .unwrap();
    let pool = sparkles_core::sparql::pool::QueryPool::new(8 << 20);
    let inspect_pool = pool.clone();
    let opts = ReasonOptions {
        memory_parent: Some(pool.work_parent()),
        inspect: Some(std::sync::Arc::new(move |_| {
            assert_eq!(
                inspect_pool.granted(),
                0,
                "full SHACL-AF must skip incremental staging"
            );
            Ok(Vec::new())
        })),
        ..Default::default()
    };
    let since = first.receipt.as_ref().map(|r| r.commit.seq);
    let second = materialize_incremental(
        &s,
        &profile,
        &Extras::default(),
        Incremental {
            since,
            cache: Some(&cache),
        },
        &opts,
    )
    .unwrap();
    assert_eq!(pool.granted(), 0);
    assert_eq!(second.method, Method::Full);
    assert!(
        second
            .fallback
            .as_deref()
            .is_some_and(|f| f.contains("958")),
        "{:?}",
        second.fallback
    );
    assert_eq!(inferred(&s).len(), 2, "{:?}", inferred(&s));
}

#[test]
fn other_entry_points_refuse_the_profile_cleanly() {
    let s = store_of("ex:x a ex:A .");
    let p = Profile::ShaclAf(ShaclAf::default());
    let e = sparkles_reasoner::infer(s.snapshot(), &p, &ReasonOptions::default()).unwrap_err();
    assert!(format!("{e:#}").contains("materialization"), "{e:#}");
    assert!(p.rules().is_err());
}

// ------------------------------------------------------------------ TopBraid tests ----

const DASH: &str = "http://datashapes.org/dash#";
const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";

fn read_ttl(path: &Path) -> Graph {
    let text = std::fs::read(path).unwrap();
    let (quads, _) =
        sparkles_core::io::parse_to_vec(&Source::from_bytes(text, RdfFormat::Turtle, None))
            .unwrap();
    let mut g = Graph::new();
    for q in quads {
        g.insert(&Triple::new(q.subject, q.predicate, q.object));
    }
    g
}

/// The expected inferences of a `dash:InferencingTestCase`.
fn expected(g: &Graph) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let p = |l: &str| NamedNode::new_unchecked(format!("{RDF}{l}"));
    for t in g.triples_for_predicate(&NamedNode::new_unchecked(format!("{DASH}expectedResult"))) {
        let r: oxrdf::NamedOrBlankNode = match t.object.into_owned() {
            Term::BlankNode(b) => b.into(),
            Term::NamedNode(n) => n.into(),
            _ => continue,
        };
        let one = |pred: &NamedNode| {
            g.object_for_subject_predicate(&r, pred)
                .unwrap()
                .into_owned()
        };
        out.insert(format!(
            "{} {} {}",
            one(&p("subject")),
            one(&p("predicate")),
            one(&p("object"))
        ));
    }
    out
}

fn topbraid(case: &str) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/shacl-af/topbraid");
    let file = dir.join(case);
    let g = read_ttl(&file);
    let s = Store::in_memory(StoreOptions::default());
    let mut sources = vec![Source::from_path(&file, None).unwrap()];
    // an import of a sibling file of the suite, which the store does not fetch
    if std::fs::read_to_string(&file)
        .unwrap()
        .contains("owl:imports <http://datashapes.org/shasf/tests/rules/triple/person>")
    {
        sources.push(Source::from_path(&dir.join("triple/person.ttl"), None).unwrap());
    }
    s.load(&sources).unwrap();
    run(&s, ShaclAf::default()).unwrap_or_else(|e| panic!("{case}: {e:#}"));
    let snap = s.snapshot();
    let gid = snap.lookup_iri(INFERRED_GRAPH).expect("inferences");
    let mut got = BTreeSet::new();
    snap.for_each_quad(|q| {
        if q[3] == gid {
            let t = snap.quad_to_terms(q).unwrap();
            got.insert(format!("{} {} {}", t.subject, t.predicate, t.object));
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(got, expected(&g), "{case}");
}

#[test]
fn topbraid_triple_rectangle() {
    topbraid("triple/rectangle.test.ttl");
}

#[test]
fn topbraid_triple_square() {
    topbraid("triple/square.test.ttl");
}

#[test]
fn topbraid_triple_functions_permutations() {
    topbraid("triple/functions-permutations.test.ttl");
}

#[test]
fn topbraid_triple_person2schema() {
    topbraid("triple/person2schema.test.ttl");
}

#[test]
fn topbraid_triple_schema2person() {
    topbraid("triple/schema2person.test.ttl");
}

#[test]
fn topbraid_sparql_rectangle() {
    topbraid("sparql/rectangle.test.ttl");
}

#[test]
fn topbraid_sparql_classify_square() {
    topbraid("sparql/classify-square.test.ttl");
}

#[test]
fn a_failed_run_leaves_no_computed_terms_in_the_vocabulary() {
    // every round makes a new IRI, so the run passes its round cap and fails
    let s = store_of(
        "ex:S a sh:NodeShape ; sh:targetNode ex:x ; sh:rule [ a sh:SPARQLRule ;
           sh:construct \"CONSTRUCT { $this <http://example.org/n> ?m . $this <http://example.org/link> ?i } WHERE { $this <http://example.org/n> ?k BIND(?k + 1 AS ?m) BIND(IRI(CONCAT('http://example.org/generated-', STR(?m))) AS ?i) }\" ] .
         ex:x ex:n 0 .",
    );
    let e = run(
        &s,
        ShaclAf {
            max_rounds: 3,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(format!("{e:#}").contains("3 rounds"), "{e:#}");
    // a later commit's snapshot reads the whole vocabulary of its generation
    s.load(&[Source::from_bytes(
        format!("{PREFIXES}ex:y ex:p ex:z .").into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let snap = s.snapshot();
    for i in 1..=3 {
        let iri = format!("http://example.org/generated-{i}");
        assert!(
            snap.lookup_iri(&iri).is_none(),
            "{iri} stayed in the vocabulary"
        );
    }
    // and a run that succeeds keeps them
    let s = store_of(
        "ex:S a sh:NodeShape ; sh:targetNode ex:x ; sh:rule [ a sh:SPARQLRule ;
           sh:construct \"CONSTRUCT { $this <http://example.org/link> ?i } WHERE { $this <http://example.org/n> ?k BIND(IRI(CONCAT('http://example.org/generated-', STR(?k))) AS ?i) }\" ] .
         ex:x ex:n 0 .",
    );
    run(&s, ShaclAf::default()).unwrap();
    assert!(
        s.snapshot()
            .lookup_iri("http://example.org/generated-0")
            .is_some()
    );
}

#[test]
fn the_report_gives_the_round_cap_and_each_groups_rounds() {
    let s = store_of(
        "ex:S a sh:NodeShape ; sh:targetClass ex:A ;
           sh:rule [ a sh:TripleRule ; sh:order 1 ; sh:subject sh:this ; sh:predicate rdf:type ;
                     sh:object ex:B ] ;
           sh:rule [ a sh:TripleRule ; sh:order 2 ; sh:subject sh:this ; sh:predicate ex:p ;
                     sh:object 1 ] .
         ex:x a ex:A .",
    );
    let r = run(
        &s,
        ShaclAf {
            max_rounds: 9,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(r.max_rounds, Some(9));
    let groups: Vec<(f64, usize, usize)> = r
        .rule_groups
        .iter()
        .map(|g| (g.order, g.rules, g.rounds))
        .collect();
    assert_eq!(groups, vec![(1.0, 1, 2), (2.0, 1, 2)]);
}

#[test]
fn fresh_blank_nodes_of_two_executions_stay_apart() {
    let s = store_of(
        "ex:S a sh:NodeShape ; sh:targetNode ex:x, ex:y ; sh:rule [ a sh:SPARQLRule ;
           sh:construct \"CONSTRUCT { $this <http://example.org/q> ?b } WHERE { BIND(BNODE() AS ?b) }\" ] .",
    );
    run(
        &s,
        ShaclAf {
            one_pass: true,
            ..Default::default()
        },
    )
    .unwrap();
    let got = inferred(&s);
    let objects: BTreeSet<&str> = got.iter().map(|t| t.rsplit(' ').next().unwrap()).collect();
    assert_eq!(
        objects.len(),
        2,
        "each focus node gets its own node: {got:?}"
    );
}

#[test]
fn fresh_blank_nodes_of_two_function_calls_stay_apart() {
    let s = store_of(
        "ex:fresh a sh:SPARQLFunction ; sh:parameter [ sh:path ex:arg ] ;
           sh:select \"SELECT (BNODE() AS ?result) WHERE { }\" .
         ex:S a sh:NodeShape ; sh:targetNode ex:x, ex:y ; sh:rule [ a sh:TripleRule ;
           sh:subject sh:this ; sh:predicate ex:q ; sh:object [ ex:fresh ( sh:this ) ] ] .",
    );
    run(
        &s,
        ShaclAf {
            one_pass: true,
            ..Default::default()
        },
    )
    .unwrap();
    let got = inferred(&s);
    let objects: BTreeSet<&str> = got.iter().map(|t| t.rsplit(' ').next().unwrap()).collect();
    assert_eq!(objects.len(), 2, "each call gives its own node: {got:?}");
}

#[test]
fn a_variable_named_with_an_underscore_is_read() {
    let s = store_of(
        "ex:S a sh:NodeShape ; sh:targetNode ex:x ; sh:rule [ a sh:SPARQLRule ;
           sh:construct \"CONSTRUCT { $this <http://example.org/q> ?_v } WHERE { $this <http://example.org/v> ?_v }\" ] .
         ex:x ex:v 1 .",
    );
    run(&s, ShaclAf::default()).unwrap();
    assert_eq!(
        inferred(&s),
        set(&["x q \"1\"^^http://www.w3.org/2001/XMLSchema#integer"])
    );
}

#[test]
fn a_path_from_several_nodes_gives_the_values_of_each() {
    let s = store_of(
        "ex:S a sh:NodeShape ; sh:targetNode ex:x ; sh:rule [ a sh:TripleRule ;
           sh:subject sh:this ; sh:predicate ex:friendName ;
           sh:object [ sh:path ex:name ; sh:nodes [ sh:path ex:friend ] ] ] .
         ex:x ex:friend ex:a, ex:b . ex:a ex:name \"A\" . ex:b ex:name \"B\" .",
    );
    run(&s, ShaclAf::default()).unwrap();
    assert_eq!(
        inferred(&s),
        set(&["x friendName \"A\"", "x friendName \"B\""])
    );
}

#[test]
fn a_shacl_1_2_expression_in_a_rule_is_not_a_cycle() {
    let s = store_of(
        "ex:S a sh:NodeShape ; sh:targetNode ex:x ; sh:rule [ a sh:TripleRule ;
           sh:subject sh:this ; sh:predicate ex:friends ;
           sh:object [ shnex:count [ shnex:pathValues ex:friend ] ] ] .
         ex:x ex:friend ex:a, ex:b .",
    );
    run(&s, ShaclAf::default()).unwrap();
    assert_eq!(
        inferred(&s),
        set(&["x friends \"2\"^^http://www.w3.org/2001/XMLSchema#integer"])
    );
}

#[test]
fn an_optional_function_argument_may_be_empty() {
    let s = store_of(
        "ex:plus a sh:SPARQLFunction ;
           sh:parameter [ sh:path ex:a ] ; sh:parameter [ sh:path ex:b ; sh:optional true ] ;
           sh:select \"SELECT ($a + COALESCE($b, 0) AS ?result) WHERE { }\" .
         ex:S a sh:NodeShape ; sh:targetNode ex:x ; sh:rule [ a sh:TripleRule ;
           sh:subject sh:this ; sh:predicate ex:sum ;
           sh:object [ ex:plus ( [ sh:path ex:v ] [ sh:path ex:missing ] ) ] ] .
         ex:x ex:v 2 .",
    );
    run(&s, ShaclAf::default()).unwrap();
    assert_eq!(
        inferred(&s),
        set(&["x sum \"2\"^^http://www.w3.org/2001/XMLSchema#integer"])
    );
}

#[test]
fn a_function_call_gives_its_first_solution_only() {
    let s = store_of(
        "ex:least a sh:SPARQLFunction ; sh:parameter [ sh:path ex:arg ] ;
           sh:select \"SELECT ?result WHERE { $arg <http://example.org/v> ?result } ORDER BY ?result\" .
         ex:S a sh:NodeShape ; sh:targetNode ex:x ; sh:rule [ a sh:TripleRule ;
           sh:subject sh:this ; sh:predicate ex:least ;
           sh:object [ ex:least ( sh:this ) ] ] .
         ex:x ex:v 3, 1, 2 .",
    );
    run(&s, ShaclAf::default()).unwrap();
    assert_eq!(
        inferred(&s),
        set(&["x least \"1\"^^http://www.w3.org/2001/XMLSchema#integer"])
    );
}

#[test]
fn an_unbound_variable_and_an_empty_string_name_different_blank_nodes() {
    let s = store_of(
        "ex:S a sh:NodeShape ; sh:targetNode ex:x ; sh:rule [ a sh:SPARQLRule ;
           sh:construct \"CONSTRUCT { $this <http://example.org/q> _:b } WHERE { { BIND('' AS ?o) } UNION { } }\" ] .",
    );
    run(&s, ShaclAf::default()).unwrap();
    let got = inferred(&s);
    assert_eq!(got.len(), 2, "{got:?}");
}

#[test]
fn a_spin_rule_whose_variable_only_starts_with_this_runs_once() {
    // ?thisOne is not ?this, so the rule is global and runs although ex:Thing has no
    // instances
    let s = store_of(
        "ex:Thing spin:rule [ a sp:Construct ;
           sp:text \"CONSTRUCT { ?thisOne a <http://example.org/Flagged> } WHERE { ?thisOne <http://example.org/p> ?o }\" ] .
         ex:a ex:p 1 .",
    );
    run(&s, ShaclAf::default()).unwrap();
    assert_eq!(inferred(&s), set(&["a a Flagged"]));
}

#[test]
fn a_shapes_graph_iri_with_a_query_string_round_trips() {
    let cfg = ShaclAf {
        shapes: vec!["http://example.org/g?a=1&b=50%25".into()],
        ..Default::default()
    };
    let text = cfg.text();
    assert_eq!(text, "shacl-af?shapes=http://example.org/g?a=1%26b=50%2525");
    assert_eq!(text.parse::<Profile>().unwrap(), Profile::ShaclAf(cfg));
    assert!("shacl-af?shapes=urn:x%2".parse::<Profile>().is_err());
}

#[test]
fn the_shapes_graphs_are_watched_with_the_inputs() {
    let s = store_of("ex:x a ex:A .");
    s.load(&[Source::from_bytes(
        format!(
            "{PREFIXES}ex:S a sh:NodeShape ; sh:targetClass ex:A ;
               sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate ex:p ; sh:object 1 ] ."
        )
        .into_bytes(),
        RdfFormat::Turtle,
        Some(NamedNode::new("urn:x:shapes").unwrap()),
    )])
    .unwrap();
    let r = run(
        &s,
        ShaclAf {
            shapes: vec!["urn:x:shapes".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let inputs = r.inputs.as_ref().unwrap();
    assert!(
        inputs
            .watched()
            .contains(&GraphRef::Named("urn:x:shapes".into())),
        "{inputs:?}"
    );
    assert!(
        !inputs
            .graphs
            .contains(&GraphRef::Named("urn:x:shapes".into()))
    );
}

fn canonical_graph(mut g: Graph) -> Graph {
    use oxrdf::dataset::{CanonicalizationAlgorithm, CanonicalizationHashAlgorithm};
    g.canonicalize(CanonicalizationAlgorithm::Rdfc10 {
        hash_algorithm: CanonicalizationHashAlgorithm::Sha256,
    });
    g
}

fn inferred_graph(s: &Store) -> Graph {
    let snap = s.snapshot();
    let mut out = Graph::new();
    let Some(g) = snap.lookup_iri(INFERRED_GRAPH) else {
        return out;
    };
    snap.for_each_quad(|q| {
        if q[3] == g {
            let t = snap.quad_to_terms(q).unwrap();
            out.insert(&Triple::new(t.subject, t.predicate, t.object));
        }
        Ok(())
    })
    .unwrap();
    out
}

/// Pure per-focus reference execution of `shacl-af` (query_memory below batch threshold
/// disables rule batching) used as a differential oracle modulo blank-node isomorphism.
fn run_per_focus_reference(ttl: &str, cfg: ShaclAf) -> Graph {
    let s = store_of(ttl);
    // Setting max_memory = 48 KiB isn't needed on the reasoner's overlay; instead run
    // `sparkles_shacl::rules::RuleData` directly with `query_memory: Some(32 * 1024)`
    // (which disables SPARQL rule batching) in the exact SHACL-AF order-group loop.
    let snap = {
        let mut s_snap = (*s.snapshot()).clone();
        s_snap.dvocab_len = u64::MAX;
        std::sync::Arc::new(s_snap)
    };
    let mut txn = s.write();
    let default_iri = sparkles_core::sparql::ctx::DEFAULT_GRAPH_IRI.to_string();
    let shapes =
        sparkles_shacl::Shapes::for_rules(&snap, std::slice::from_ref(&default_iri), &[]).unwrap();
    let rules = shapes.rules().unwrap();
    let vopts = sparkles_shacl::ValidateOptions {
        parallel: false,
        query_memory: Some(32 * 1024),
        ..Default::default()
    };
    let mut blanks: rustc_hash::FxHashMap<
        (usize, String, Vec<Option<u64>>),
        sparkles_core::id::Id,
    > = Default::default();
    let mut labels: rustc_hash::FxHashMap<(usize, usize, String), sparkles_core::id::Id> =
        Default::default();
    let mut all_derived: rustc_hash::FxHashSet<[u64; 3]> = Default::default();
    let mut overlay = snap.clone();
    let mut rounds = 0usize;
    let mut at = 0usize;
    while at < rules.len() {
        let key = rules[at].key();
        let end = at + rules[at..].iter().take_while(|r| r.key() == key).count();
        let group = at..end;
        at = end;
        loop {
            let rd = sparkles_shacl::rules::RuleData::new(
                overlay.clone(),
                &shapes,
                Some(&default_iri),
                &[],
                &vopts,
            )
            .unwrap();
            let mut found: Vec<[u64; 3]> = Vec::new();
            let mut found_set: rustc_hash::FxHashSet<[u64; 3]> = Default::default();
            for ri in group.clone() {
                let rule = &rules[ri];
                rd.run(&shapes, rule, &mut |[sn, pn, on]| {
                    fn intern(
                        txn: &mut sparkles_core::store::WriteTxn<'_>,
                        blanks: &mut rustc_hash::FxHashMap<
                            (usize, String, Vec<Option<u64>>),
                            sparkles_core::id::Id,
                        >,
                        labels: &mut rustc_hash::FxHashMap<
                            (usize, usize, String),
                            sparkles_core::id::Id,
                        >,
                        round: usize,
                        rule: usize,
                        n: &sparkles_shacl::rules::Node,
                    ) -> anyhow::Result<u64> {
                        use sparkles_shacl::rules::Node;
                        Ok(match n {
                            Node::Id(id) => id.0,
                            Node::Term(Term::BlankNode(b)) => {
                                match sparkles_core::store::parse_bnode_label(b.as_str()) {
                                    Some(id) => id.0,
                                    None => {
                                        let k = (round, rule, b.as_str().to_string());
                                        labels.entry(k).or_insert_with(|| txn.new_bnode()).0
                                    }
                                }
                            }
                            Node::Term(t) => txn.intern(t)?.0,
                            Node::Blank { label, solution } => {
                                let mut key = Vec::with_capacity(solution.len());
                                for item in solution {
                                    key.push(match item {
                                        Some(v) => {
                                            Some(intern(txn, blanks, labels, round, rule, v)?)
                                        }
                                        None => None,
                                    });
                                }
                                let k = (rule, label.clone(), key);
                                blanks.entry(k).or_insert_with(|| txn.new_bnode()).0
                            }
                        })
                    }
                    let t = [
                        intern(&mut txn, &mut blanks, &mut labels, rounds, ri, &sn)?,
                        intern(&mut txn, &mut blanks, &mut labels, rounds, ri, &pn)?,
                        intern(&mut txn, &mut blanks, &mut labels, rounds, ri, &on)?,
                    ];
                    if !all_derived.contains(&t) && found_set.insert(t) {
                        found.push(t);
                    }
                    Ok(())
                })
                .unwrap();
            }
            drop(rd);
            rounds += 1;
            if !found.is_empty() {
                found.sort_unstable();
                let quads: Vec<[sparkles_core::id::Id; 4]> = found
                    .iter()
                    .map(|t| {
                        all_derived.insert(*t);
                        [
                            sparkles_core::id::Id(t[0]),
                            sparkles_core::id::Id(t[1]),
                            sparkles_core::id::Id(t[2]),
                            sparkles_core::id::Id::DEFAULT_GRAPH,
                        ]
                    })
                    .collect();
                overlay = std::sync::Arc::new(overlay.with_overlay(&quads, false).unwrap());
            }
            if found.is_empty() || cfg.one_pass {
                break;
            }
        }
    }
    let mut out = Graph::new();
    for t in all_derived {
        let q = overlay
            .quad_to_terms(&[
                sparkles_core::id::Id(t[0]),
                sparkles_core::id::Id(t[1]),
                sparkles_core::id::Id(t[2]),
                sparkles_core::id::Id::DEFAULT_GRAPH,
            ])
            .unwrap();
        out.insert(&Triple::new(q.subject, q.predicate, q.object));
    }
    out
}

#[test]
fn batched_shacl_af_sparql_rules_are_isomorphic_to_per_focus_across_modes_orders_and_blanks() {
    use std::fmt::Write;
    let mut data = String::from(
        r#"
        ex:HasCity a sh:NodeShape ;
            sh:property [ sh:path ex:city ; sh:minCount 1 ] .
        ex:HasStage1 a sh:NodeShape ;
            sh:property [ sh:path ex:stage1 ; sh:minCount 1 ] .

        ex:PersonShape a sh:NodeShape ;
            sh:targetClass ex:Person ;
            # Order 1, Rule A: focus-separable with fresh blank node per focus + sh:condition
            sh:rule [
                a sh:SPARQLRule ;
                sh:order 1 ;
                sh:condition ex:HasCity ;
                sh:construct """
                    PREFIX ex: <http://example.org/>
                    CONSTRUCT {
                        $this ex:stage1 true .
                        $this ex:card _:card .
                        _:card ex:inCity ?c .
                        _:card ex:tag ?tag .
                    }
                    WHERE {
                        $this ex:city ?c .
                        OPTIONAL { $this ex:tier ?t }
                        BIND(COALESCE(?t, "standard") AS ?tag)
                    }
                """ ;
            ] ;
            # Order 1, Rule B: tests simultaneous visibility within sh:order 1
            # (does NOT fire in one-pass; DOES fire in round 2 of fixpoint).
            sh:rule [
                a sh:SPARQLRule ;
                sh:order 1 ;
                sh:condition ex:HasStage1 ;
                sh:construct """
                    PREFIX ex: <http://example.org/>
                    CONSTRUCT { $this ex:sameOrderRound2 ?card }
                    WHERE { $this ex:card ?card }
                """ ;
            ] ;
            # Order 2, Rule C: reads order-1 blank nodes across both modes
            sh:rule [
                a sh:SPARQLRule ;
                sh:order 2 ;
                sh:construct """
                    PREFIX ex: <http://example.org/>
                    CONSTRUCT {
                        ?card ex:verified true .
                        $this ex:summary _:sum .
                        _:sum ex:about ?card .
                    }
                    WHERE { $this ex:card ?card }
                """ ;
            ] ;
            # Order 2, Rule D: non-separable fallback (ORDER BY + LIMIT 1) in same graph
            sh:rule [
                a sh:SPARQLRule ;
                sh:order 2 ;
                sh:construct """
                    PREFIX ex: <http://example.org/>
                    CONSTRUCT { $this ex:bestScore ?sc }
                    WHERE { $this ex:score ?sc }
                    ORDER BY DESC(?sc)
                    LIMIT 1
                """ ;
            ] .
        "#,
    );
    for i in 0..36 {
        writeln!(data, "ex:p{i} a ex:Person ; ex:score {} , {} .", i, i + 50).unwrap();
        if i % 3 != 0 {
            // Multiple distinct focus nodes share identical "Paris" city and no tier!
            writeln!(data, "ex:p{i} ex:city \"Paris\" .").unwrap();
        }
        if i % 6 == 0 {
            writeln!(data, "ex:p{i} ex:tier \"vip\" .").unwrap();
        }
    }

    for one_pass in [false, true] {
        let cfg = ShaclAf {
            one_pass,
            ..Default::default()
        };
        let store = store_of(&data);
        run(&store, cfg.clone()).unwrap();
        let batched = inferred_graph(&store);
        let reference = run_per_focus_reference(&data, cfg);

        assert_eq!(
            canonical_graph(batched.clone()),
            canonical_graph(reference),
            "batched shacl-af graph must be isomorphic to per-focus reference (one_pass={one_pass})"
        );

        // Verify simultaneous visibility within order 1:
        let round2_pred = NamedNode::new_unchecked("http://example.org/sameOrderRound2");
        let round2_count = batched.triples_for_predicate(round2_pred.as_ref()).count();
        if one_pass {
            assert_eq!(
                round2_count, 0,
                "rules in the same sh:order group must not see each other's facts in one-pass mode"
            );
        } else {
            assert_eq!(
                round2_count, 24,
                "all 24 conditioned focuses must fire rule B in round 2 of fixpoint mode"
            );
        }

        // Verify fresh blank nodes did NOT merge across focus nodes sharing city "Paris":
        let card_pred = NamedNode::new_unchecked("http://example.org/card");
        let card_nodes: std::collections::HashSet<Term> = batched
            .triples_for_predicate(card_pred.as_ref())
            .map(|t| t.object.into_owned())
            .collect();
        assert_eq!(
            card_nodes.len(),
            24,
            "each of the 24 eligible focuses must get its own distinct _:card blank node"
        );
    }
}
