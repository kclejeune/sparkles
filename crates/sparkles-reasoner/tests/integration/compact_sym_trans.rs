//! Differential and edge-case test suite for compact symmetric+transitive OWL 2 RL
//! equivalence components (Wave RL-1a).
//!
//! Every fixture compares three evaluation modes byte-for-byte on canonical sorted
//! N-Triples:
//!   1. Compact components (`closure_operators = true, compact_sym_trans = true`)
//!   2. Explicit Wave C closure (`closure_operators = true, compact_sym_trans = false`)
//!   3. Generic joins (`closure_operators = false, same_as_compression = false`)
//!
//! Each test also explicitly asserts whether each symmetric+transitive predicate took the compact
//! path vs. fallback.

use oxrdf::{NamedNode, Term, Triple};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::Store;
use sparkles_reasoner::{
    InferredLimitExceeded, MemoryLimitExceeded, Profile, ReasonOptions, infer, infer_compressed,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const PREFIXES: &str = r#"
@prefix rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix owl:  <http://www.w3.org/2002/07/owl#> .
@prefix xsd:  <http://www.w3.org/2001/XMLSchema#> .
@prefix ex:   <http://ex.org/> .
"#;

fn store_from_ttl(body: &str) -> Store {
    let s = Store::in_memory(Default::default());
    let ttl = format!("{PREFIXES}\n{body}");
    s.load(&[Source::from_bytes(
        ttl.into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .expect("load fixture turtle");
    s
}

fn ex(local: &str) -> NamedNode {
    NamedNode::new_unchecked(format!("http://ex.org/{local}"))
}

fn ex_term(local: &str) -> Term {
    Term::NamedNode(ex(local))
}

fn opts_compact(same_as: bool) -> ReasonOptions {
    ReasonOptions {
        threads: Some(1),
        closure_operators: true,
        same_as_compression: same_as,
        compact_sym_trans: true,
        ..Default::default()
    }
}

fn opts_wave_c(same_as: bool) -> ReasonOptions {
    ReasonOptions {
        threads: Some(1),
        closure_operators: true,
        same_as_compression: same_as,
        compact_sym_trans: false,
        ..Default::default()
    }
}

fn opts_joins() -> ReasonOptions {
    ReasonOptions {
        threads: Some(1),
        closure_operators: false,
        same_as_compression: false,
        compact_sym_trans: false,
        ..Default::default()
    }
}

fn canonical_sorted_nt(triples: &[Triple]) -> String {
    let mut lines: Vec<String> = Vec::with_capacity(triples.len());
    for t in triples {
        let mut buf = Vec::new();
        {
            let mut ser = oxttl::NTriplesSerializer::new().for_writer(&mut buf);
            ser.serialize_triple(t.as_ref()).unwrap();
        }
        lines.push(String::from_utf8(buf).unwrap());
    }
    lines.sort();
    lines.concat()
}

fn canonical_sorted_nt_from_bytes(bytes: &[u8]) -> String {
    let mut lines: Vec<&str> = std::str::from_utf8(bytes)
        .expect("utf8 ntriples")
        .lines()
        .collect();
    lines.sort_unstable();
    let mut out = String::with_capacity(bytes.len());
    for l in lines {
        out.push_str(l);
        out.push('\n');
    }
    out
}

/// Assert byte-for-byte N-Triples parity across compact components (both `infer`,
/// `infer_compressed::expand_derived`, `stream_derived`, and `write_derived_ntriples`),
/// Wave C explicit closure, and generic joins, plus exact predicate compact/fallback
/// classification.
fn assert_three_way_parity(
    label: &str,
    ttl: &str,
    expected_compact: &[&str],
    expected_fallback: &[&str],
) {
    let s = store_from_ttl(ttl);
    let snap = s.snapshot();

    let (joins_triples, _) = infer(snap.clone(), &Profile::OwlRl, &opts_joins())
        .unwrap_or_else(|e| panic!("{label}: joins failed: {e:#}"));
    let joins_nt = canonical_sorted_nt(&joins_triples);

    for same_as in [true, false] {
        let (wave_c_triples, _) = infer(snap.clone(), &Profile::OwlRl, &opts_wave_c(same_as))
            .unwrap_or_else(|e| panic!("{label} (same_as={same_as}): wave_c failed: {e:#}"));
        let wave_c_nt = canonical_sorted_nt(&wave_c_triples);
        assert_eq!(
            wave_c_nt, joins_nt,
            "{label} (same_as={same_as}): wave_c != joins"
        );

        let (compact_triples, _) = infer(snap.clone(), &Profile::OwlRl, &opts_compact(same_as))
            .unwrap_or_else(|e| panic!("{label} (same_as={same_as}): compact infer failed: {e:#}"));
        let compact_nt = canonical_sorted_nt(&compact_triples);
        assert_eq!(
            compact_nt, joins_nt,
            "{label} (same_as={same_as}): compact infer != joins"
        );

        let closed = infer_compressed(snap.clone(), &Profile::OwlRl, &opts_compact(same_as))
            .unwrap_or_else(|e| {
                panic!("{label} (same_as={same_as}): infer_compressed failed: {e:#}")
            });

        // Verify exact derived count matches materialized valid-RDF count.
        let exact = closed.exact_derived_count().unwrap();
        assert_eq!(
            exact,
            joins_triples.len() as u128,
            "{label} (same_as={same_as}): exact_derived_count mismatch"
        );

        // Verify expand_derived matches byte-for-byte.
        let expanded = closed.expand_derived().unwrap();
        assert_eq!(
            canonical_sorted_nt(&expanded),
            joins_nt,
            "{label} (same_as={same_as}): expand_derived != joins"
        );

        // Verify stream_derived matches byte-for-byte.
        let mut streamed = Vec::new();
        let streamed_count = closed
            .stream_derived(|t| {
                streamed.push(t);
                Ok(true)
            })
            .unwrap();
        assert_eq!(streamed_count as usize, streamed.len());
        assert_eq!(
            canonical_sorted_nt(&streamed),
            joins_nt,
            "{label} (same_as={same_as}): stream_derived != joins"
        );

        // Verify write_derived_ntriples matches byte-for-byte.
        let mut nt_buf = Vec::new();
        let written = closed.write_derived_ntriples(&mut nt_buf).unwrap();
        assert_eq!(written as usize, joins_triples.len());
        assert_eq!(
            canonical_sorted_nt_from_bytes(&nt_buf),
            joins_nt,
            "{label} (same_as={same_as}): write_derived_ntriples != joins"
        );

        // Verify compact vs fallback path observability.
        let compact_preds = closed.compact_component_predicates();
        let fallback_preds = closed.compact_fallback_predicates();
        for &p in expected_compact {
            let term = ex_term(p);
            assert!(
                compact_preds.contains(&term),
                "{label} (same_as={same_as}): expected ex:{p} on compact path; compact={compact_preds:?}, fallback={fallback_preds:?}"
            );
        }
        for &p in expected_fallback {
            let term = ex_term(p);
            assert!(
                !compact_preds.contains(&term),
                "{label} (same_as={same_as}): expected ex:{p} NOT on compact path; compact={compact_preds:?}"
            );
            assert!(
                fallback_preds.iter().any(|(t, _)| t == &term),
                "{label} (same_as={same_as}): expected ex:{p} recorded in fallback_predicates; got {fallback_preds:?}"
            );
        }
    }
}

#[test]
fn compact_empty_isolated_self_loop_and_multiple_components() {
    assert_three_way_parity(
        "empty predicate",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty ;
            rdfs:domain ex:Dom ;
            rdfs:range ex:Rng .
        "#,
        &["p"],
        &[],
    );

    assert_three_way_parity(
        "isolated mentioned term not activated",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:R a owl:Restriction ;
            owl:onProperty ex:p ;
            owl:hasValue ex:ghost .
        ex:ghost a ex:Person .
        ex:a ex:p ex:b .
        "#,
        &["p"],
        &[],
    );

    assert_three_way_parity(
        "asserted self-loop activates singleton",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty ;
            rdfs:domain ex:Dom ;
            rdfs:range ex:Rng .
        ex:R a owl:Restriction ;
            owl:onProperty ex:p ;
            owl:hasValue ex:solo .
        ex:S a owl:Restriction ;
            owl:onProperty ex:p ;
            owl:someValuesFrom owl:Thing .
        ex:solo ex:p ex:solo .
        "#,
        &["p"],
        &[],
    );

    assert_three_way_parity(
        "derived self-loop via incoming subPropertyOf",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty ;
            rdfs:domain ex:Dom .
        ex:sub rdfs:subPropertyOf ex:p .
        ex:solo ex:sub ex:solo .
        "#,
        &["p"],
        &[],
    );

    assert_three_way_parity(
        "multiple disjoint components plus blank node endpoints",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:a ex:p ex:b .
        ex:b ex:p ex:c .
        ex:d ex:p _:bn1 .
        _:bn1 ex:p ex:e .
        ex:solo ex:p ex:solo .
        "#,
        &["p"],
        &[],
    );
}

#[test]
fn compact_component_rules_dom_rng_svf_avf_hv_and_late_bridge_merge() {
    assert_three_way_parity(
        "prp-dom and prp-rng including late-derived domain/range",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:sup rdfs:domain ex:SupDom ;
               rdfs:range ex:SupRng .
        ex:p rdfs:domain ex:Dom1 .
        ex:Dom1 rdfs:subClassOf ex:Dom2 .
        ex:p rdfs:range ex:Rng1 .
        ex:Rng1 rdfs:subClassOf ex:Rng2 .
        ex:a ex:p ex:b .
        ex:b ex:p ex:c .
        "#,
        &["p"],
        &[],
    );

    assert_three_way_parity(
        "cls-svf1, cls-svf2, cls-svf1-dt, cls-avf, cls-hv1, cls-hv2",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:Rsvf1 a owl:Restriction ;
            owl:onProperty ex:p ;
            owl:someValuesFrom ex:Special .
        ex:RsvfDt a owl:Restriction ;
            owl:onProperty ex:p ;
            owl:someValuesFrom xsd:integer .
        ex:Rsvf2 a owl:Restriction ;
            owl:onProperty ex:p ;
            owl:someValuesFrom owl:Thing .
        ex:Ravf a owl:Restriction ;
            owl:onProperty ex:p ;
            owl:allValuesFrom ex:Propagated .
        ex:Rhv a owl:Restriction ;
            owl:onProperty ex:p ;
            owl:hasValue ex:anchor .
        ex:a ex:p ex:b .
        ex:a a ex:Special .
        ex:b a ex:Ravf .
        ex:c ex:p ex:d .
        ex:c a ex:Rhv .
        ex:anchor ex:p ex:e .
        "#,
        &["p"],
        &[],
    );

    assert_three_way_parity(
        "late Sym+Trans promotion via subclass of owl:SymmetricProperty and owl:TransitiveProperty",
        r#"
        ex:EquivProp rdfs:subClassOf owl:SymmetricProperty, owl:TransitiveProperty .
        ex:p a ex:EquivProp ;
            rdfs:domain ex:Node .
        ex:a ex:p ex:b .
        ex:b ex:p ex:c .
        "#,
        &["p"],
        &[],
    );

    // Late bridge merge: `ex:c` gets `ex:BridgeRestr` via subclass chain, `cls-hv1`
    // emits `(ex:c, ex:p, ex:b)` which merges `{ex:a, ex:b}` with `{ex:c, ex:d}` WITHOUT
    // adding any ordinary graph rows for `(ex:c, ex:p, ex:b)`. That merge must propagate
    // `ex:Tag` (`cls-svf1`) and `ex:AvfTarget` (`cls-avf`) across the whole merged component!
    assert_three_way_parity(
        "late bridge merge with no ordinary graph growth",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:Rsvf a owl:Restriction ;
            owl:onProperty ex:p ;
            owl:someValuesFrom ex:Tag .
        ex:Ravf a owl:Restriction ;
            owl:onProperty ex:p ;
            owl:allValuesFrom ex:AvfTarget .
        ex:BridgeRestr a owl:Restriction ;
            owl:onProperty ex:p ;
            owl:hasValue ex:b .
        ex:TriggerSub rdfs:subClassOf ex:TriggerMid .
        ex:TriggerMid rdfs:subClassOf ex:BridgeRestr .

        ex:a ex:p ex:b .
        ex:a a ex:Tag, ex:Ravf .
        ex:c ex:p ex:d .
        ex:c a ex:TriggerSub .
        "#,
        &["p"],
        &[],
    );

    // Incoming `r ⊑ p`, incoming property chain producing `p`, self-subproperty,
    // self-equivalence, and self-inverse are all admitted on the compact path!
    assert_three_way_parity(
        "incoming subproperty, incoming chain, self-subproperty/equiv/inverse",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty ;
            rdfs:subPropertyOf ex:p ;
            owl:equivalentProperty ex:p ;
            owl:inverseOf ex:p ;
            owl:propertyChainAxiom ( ex:step1 ex:step2 ) ;
            rdfs:domain ex:Linked .
        ex:sub rdfs:subPropertyOf ex:p .
        ex:a ex:sub ex:b .
        ex:b ex:step1 ex:m .
        ex:m ex:step2 ex:c .
        ex:d ex:p ex:e .
        "#,
        &["p"],
        &[],
    );

    // Mix of one compact predicate `ex:p` alongside ordinary symmetric-only `ex:symOnly`
    // and transitive-only `ex:transOnly` (verifies variable-predicate rules are NOT
    // globally suppressed).
    assert_three_way_parity(
        "compact predicate alongside symmetric-only and transitive-only predicates",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty ;
            rdfs:domain ex:PDom .
        ex:symOnly a owl:SymmetricProperty ;
            rdfs:domain ex:SDom .
        ex:transOnly a owl:TransitiveProperty ;
            rdfs:range ex:TRng .
        ex:a ex:p ex:b .
        ex:b ex:p ex:c .
        ex:x ex:symOnly ex:y .
        ex:u ex:transOnly ex:v .
        ex:v ex:transOnly ex:w .
        "#,
        &["p"],
        &[],
    );
}

#[test]
fn fallback_subproperty_inverse_chain_key_fp_ifp_max_one() {
    assert_three_way_parity(
        "outgoing subPropertyOf fallback",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty ;
            rdfs:subPropertyOf ex:q .
        ex:a ex:p ex:b .
        ex:b ex:p ex:c .
        "#,
        &[],
        &["p"],
    );

    assert_three_way_parity(
        "derived outgoing subPropertyOf fallback via equivalentProperty",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:q owl:equivalentProperty ex:p .
        ex:a ex:p ex:b .
        ex:b ex:p ex:c .
        "#,
        &[],
        &["p"],
    );

    assert_three_way_parity(
        "inverseOf fallback (p inverseOf q)",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty ;
            owl:inverseOf ex:q .
        ex:a ex:p ex:b .
        ex:b ex:p ex:c .
        "#,
        &[],
        &["p"],
    );

    assert_three_way_parity(
        "inverseOf fallback (q inverseOf p)",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:q owl:inverseOf ex:p .
        ex:a ex:p ex:b .
        ex:b ex:p ex:c .
        "#,
        &[],
        &["p"],
    );

    assert_three_way_parity(
        "property chain body fallback",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:out owl:propertyChainAxiom ( ex:p ex:r ) .
        ex:a ex:p ex:b .
        ex:b ex:r ex:c .
        "#,
        &[],
        &["p"],
    );

    assert_three_way_parity(
        "hasKey fallback",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:C owl:hasKey ( ex:p ) .
        ex:a a ex:C ; ex:p ex:v .
        ex:b a ex:C ; ex:p ex:v .
        "#,
        &[],
        &["p"],
    );

    assert_three_way_parity(
        "FunctionalProperty fallback",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty, owl:FunctionalProperty .
        ex:a ex:p ex:b .
        ex:b ex:p ex:c .
        "#,
        &[],
        &["p"],
    );

    assert_three_way_parity(
        "InverseFunctionalProperty fallback",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty, owl:InverseFunctionalProperty .
        ex:a ex:p ex:b .
        ex:b ex:p ex:c .
        "#,
        &[],
        &["p"],
    );

    assert_three_way_parity(
        "cls-maxc2 maxCardinality 1 fallback",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:R a owl:Restriction ;
            owl:onProperty ex:p ;
            owl:maxCardinality "1"^^xsd:nonNegativeInteger .
        ex:a a ex:R ; ex:p ex:b .
        ex:b ex:p ex:c .
        "#,
        &[],
        &["p"],
    );

    assert_three_way_parity(
        "cls-maxqc3/4 maxQualifiedCardinality 1 fallback",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:R a owl:Restriction ;
            owl:onProperty ex:p ;
            owl:maxQualifiedCardinality "1"^^xsd:integer ;
            owl:onClass owl:Thing .
        ex:a a ex:R ; ex:p ex:b .
        ex:b ex:p ex:c .
        "#,
        &[],
        &["p"],
    );
}

#[test]
fn fallback_sameas_both_arrival_orders_and_literals_first_and_last() {
    // 1. sameAs on endpoint already present in base.
    assert_three_way_parity(
        "sameAs endpoint asserted before p edges",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:a owl:sameAs ex:a2 .
        ex:a ex:p ex:b .
        ex:b ex:p ex:c .
        "#,
        &[],
        &["p"],
    );

    // 2. sameAs on endpoint derived LATER (via FunctionalProperty `ex:fp`).
    assert_three_way_parity(
        "sameAs endpoint derived after p admitted",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:fp a owl:FunctionalProperty .
        ex:a ex:p ex:b .
        ex:b ex:p ex:c .
        ex:u ex:fp ex:a, ex:a2 .
        "#,
        &[],
        &["p"],
    );

    // 3. sameAs on predicate `p` asserted in base.
    assert_three_way_parity(
        "sameAs predicate alias asserted in base",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty ;
            owl:sameAs ex:p2 .
        ex:a ex:p ex:b .
        ex:b ex:p ex:c .
        "#,
        &[],
        &["p"],
    );

    // 4. sameAs on predicate `p` derived LATER (via FunctionalProperty `ex:metaFp`).
    assert_three_way_parity(
        "sameAs predicate alias derived after p admitted",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:metaFp a owl:FunctionalProperty .
        ex:s ex:metaFp ex:p, ex:p2 .
        ex:a ex:p ex:b .
        ex:b ex:p ex:c .
        "#,
        &[],
        &["p"],
    );

    // 5. Literal endpoint FIRST (already in base): must never join subjects through literal!
    assert_three_way_parity(
        "literal endpoint in base",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:a ex:p "lit" .
        ex:b ex:p "lit" .
        ex:a ex:p ex:c .
        "#,
        &[],
        &["p"],
    );

    // 6. Literal endpoint LAST (derived later via cls-hv1 after p was admitted!):
    assert_three_way_parity(
        "literal endpoint derived late via cls-hv1",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:R a owl:Restriction ;
            owl:onProperty ex:p ;
            owl:hasValue "late_lit" .
        ex:Sub rdfs:subClassOf ex:R .
        ex:a ex:p ex:b .
        ex:b a ex:Sub .
        "#,
        &[],
        &["p"],
    );

    // 7. Unrelated sameAs elsewhere in the graph does NOT disqualify `ex:p`!
    assert_three_way_parity(
        "unrelated sameAs keeps p on compact path",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:a ex:p ex:b .
        ex:b ex:p ex:c .
        ex:other1 owl:sameAs ex:other2 .
        ex:other1 a ex:OtherClass .
        "#,
        &["p"],
        &[],
    );
}

#[test]
fn entails_query_pattern_max_inferred_cancellation_and_tight_budget() {
    let ttl = r#"
    ex:p a owl:SymmetricProperty, owl:TransitiveProperty ;
        rdfs:domain ex:Person .
    ex:a ex:p ex:b .
    ex:b ex:p ex:c .
    ex:d ex:p ex:d .
    ex:ghost a ex:Person .
    "#;
    let s = store_from_ttl(ttl);
    let snap = s.snapshot();

    let closed = infer_compressed(snap.clone(), &Profile::OwlRl, &opts_compact(true)).unwrap();
    assert!(closed.has_compact_components());
    assert_eq!(closed.compact_component_predicates(), vec![ex_term("p")]);
    assert_eq!(closed.compact_component_count(), 2); // {a,b,c} and {d}
    assert_eq!(closed.compact_member_count(), 4);

    // entails: transitive, symmetric, diagonal, active singleton, negative cases
    assert!(
        closed
            .entails(&Triple::new(ex("a"), ex("p"), ex("c")))
            .unwrap()
    );
    assert!(
        closed
            .entails(&Triple::new(ex("c"), ex("p"), ex("a")))
            .unwrap()
    );
    assert!(
        closed
            .entails(&Triple::new(ex("a"), ex("p"), ex("a")))
            .unwrap()
    );
    assert!(
        closed
            .entails(&Triple::new(ex("d"), ex("p"), ex("d")))
            .unwrap()
    );
    assert!(
        !closed
            .entails(&Triple::new(ex("a"), ex("p"), ex("d")))
            .unwrap()
    );
    assert!(
        !closed
            .entails(&Triple::new(ex("ghost"), ex("p"), ex("ghost")))
            .unwrap()
    );

    // query_pattern: compare all 8 (s?, p?, o?) masks against explicit closure
    let explicit = infer_compressed(snap.clone(), &Profile::OwlRl, &opts_joins()).unwrap();
    let a = ex_term("a");
    let p = ex_term("p");
    let c = ex_term("c");
    for (sq, pq, oq) in [
        (None, None, None),
        (Some(&a), None, None),
        (None, Some(&p), None),
        (None, None, Some(&c)),
        (Some(&a), Some(&p), None),
        (None, Some(&p), Some(&c)),
        (Some(&a), None, Some(&c)),
        (Some(&a), Some(&p), Some(&c)),
    ] {
        let got = canonical_sorted_nt(&closed.query_pattern(sq, pq, oq).unwrap());
        let exp = canonical_sorted_nt(&explicit.query_pattern(sq, pq, oq).unwrap());
        assert_eq!(
            got, exp,
            "query_pattern mismatch for ({sq:?}, {pq:?}, {oq:?})"
        );
    }

    // --max-inferred exact - 1 / exact / unlimited
    let exact = closed.exact_derived_count().unwrap() as usize;
    let err = infer(
        snap.clone(),
        &Profile::OwlRl,
        &ReasonOptions {
            max_inferred: exact - 1,
            ..opts_compact(true)
        },
    )
    .expect_err("exact - 1 must fail");
    assert!(
        err.downcast_ref::<InferredLimitExceeded>().is_some(),
        "{err:#}"
    );

    let (ok_exact, _) = infer(
        snap.clone(),
        &Profile::OwlRl,
        &ReasonOptions {
            max_inferred: exact,
            ..opts_compact(true)
        },
    )
    .expect("exact max_inferred must succeed");
    assert_eq!(ok_exact.len(), exact);

    let (ok_unlim, _) = infer(
        snap.clone(),
        &Profile::OwlRl,
        &ReasonOptions {
            max_inferred: usize::MAX,
            ..opts_compact(true)
        },
    )
    .expect("unlimited max_inferred must succeed");
    assert_eq!(ok_unlim.len(), exact);

    // write_derived_ntriples preflight: zero bytes written when over max_inferred
    let closed_limited = infer_compressed(
        snap.clone(),
        &Profile::OwlRl,
        &ReasonOptions {
            max_inferred: exact - 1,
            ..opts_compact(true)
        },
    )
    .unwrap();
    let mut buf = Vec::new();
    let err = closed_limited
        .write_derived_ntriples(&mut buf)
        .expect_err("export preflight must reject exact - 1");
    assert!(
        err.downcast_ref::<InferredLimitExceeded>().is_some(),
        "{err:#}"
    );
    assert!(
        buf.is_empty(),
        "must not emit a single byte before preflight fails"
    );

    // Cancellation
    let cancel = Arc::new(AtomicBool::new(true));
    let err = infer_compressed(
        snap.clone(),
        &Profile::OwlRl,
        &ReasonOptions {
            cancel: Some(cancel),
            ..opts_compact(true)
        },
    )
    .err()
    .expect("pre-cancelled run must fail");
    assert!(err.to_string().contains("cancelled"), "{err:#}");

    // Tight budget refusal: build a 400-node clique (160,000 derived pairs).
    // Compact saturation fits easily in 32 MiB, while explicit `infer` / `expand_derived`
    // under a tight budget that cannot hold 160k `Triple` structs fails fast cleanly!
    let mut big_ttl = String::from("ex:p a owl:SymmetricProperty, owl:TransitiveProperty .\n");
    for i in 0..399 {
        big_ttl.push_str(&format!("ex:n{i} ex:p ex:n{} .\n", i + 1));
    }
    let big_store = store_from_ttl(&big_ttl);
    let big_snap = big_store.snapshot();
    // 160,000 * size_of::<Triple>() > 12 MiB; give 4 MiB so saturation succeeds in O(N)
    // and explicit expansion fails fast via Budget::check_fit_after!
    let tight_opts = ReasonOptions {
        max_memory: Some(4 * 1024 * 1024),
        max_inferred: usize::MAX,
        ..opts_compact(true)
    };
    let big_closed = infer_compressed(big_snap.clone(), &Profile::OwlRl, &tight_opts)
        .expect("compact saturation of 400-node clique must fit in 4 MiB");
    assert_eq!(
        big_closed.compact_component_predicates(),
        vec![ex_term("p")]
    );
    // 400^2 - 399 asserted = 159,601 derived `ex:p` triples + ordinary schema triples.
    assert!(big_closed.exact_derived_count().unwrap() >= 159_601);

    let err = big_closed
        .expand_derived()
        .expect_err("expand_derived must refuse oversized explicit Vec under 4 MiB budget");
    assert!(
        err.downcast_ref::<MemoryLimitExceeded>().is_some(),
        "expected MemoryLimitExceeded, got {err:#}"
    );

    let err = infer(big_snap, &Profile::OwlRl, &tight_opts)
        .expect_err("infer must refuse oversized explicit Vec under 4 MiB budget");
    assert!(
        err.downcast_ref::<MemoryLimitExceeded>().is_some(),
        "expected MemoryLimitExceeded, got {err:#}"
    );
}

#[test]
fn unresolved_rdf_first_fallback_midstream_cancel_and_multigraph_asserted_dedup() {
    // Unresolved chain list + `rdf:first ex:p` must fall back cleanly.
    assert_three_way_parity(
        "unresolved chain list with rdf:first p fallback",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:out owl:propertyChainAxiom ex:l1 .
        ex:l1 rdf:first ex:other .
        ex:l2 rdf:first ex:p ; rdf:rest rdf:nil .
        ex:a ex:p ex:b .
        ex:b ex:p ex:c .
        "#,
        &[],
        &["p"],
    );

    // Mid-stream cancellation inside `stream_derived` on a large component.
    let mut ttl = String::from("ex:p a owl:SymmetricProperty, owl:TransitiveProperty .\n");
    for i in 0..150 {
        ttl.push_str(&format!("ex:n{i} ex:p ex:n{} .\n", i + 1));
    }
    let s = store_from_ttl(&ttl);
    let cancel = Arc::new(AtomicBool::new(false));
    let closed = infer_compressed(
        s.snapshot(),
        &Profile::OwlRl,
        &ReasonOptions {
            cancel: Some(cancel.clone()),
            max_inferred: usize::MAX,
            ..opts_compact(true)
        },
    )
    .unwrap();
    let mut seen = 0usize;
    let err = closed
        .stream_derived(|_| {
            seen += 1;
            if seen == 5_000 {
                cancel.store(true, Ordering::Relaxed);
            }
            Ok(true)
        })
        .expect_err("mid-stream cancellation must propagate");
    assert!(err.to_string().contains("cancelled"), "{err:#}");
    assert!(
        seen < 22_000,
        "stream should stop early after cancel, saw {seen}"
    );

    // Multi-graph input union: duplicate asserted triple `(ex:a, ex:p, ex:b)` across two
    // input graphs must only be subtracted ONCE from Σ |C|^2 and emitted zero times!
    let ms = Store::in_memory(Default::default());
    let trig = format!(
        r#"{PREFIXES}
        ex:g1 {{
            ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
            ex:a ex:p ex:b .
            ex:b ex:p ex:c .
        }}
        ex:g2 {{
            ex:a ex:p ex:b .
            ex:c ex:p ex:d .
        }}
        "#
    );
    ms.load(&[Source::from_bytes(trig.into_bytes(), RdfFormat::TriG, None)])
        .unwrap();
    let inputs = sparkles_reasoner::Inputs {
        data_graphs: vec![
            sparkles_reasoner::GraphRef::Named("http://ex.org/g1".into()),
            sparkles_reasoner::GraphRef::Named("http://ex.org/g2".into()),
        ],
        ..Default::default()
    };
    let (joins_t, _) = infer(
        ms.snapshot(),
        &Profile::OwlRl,
        &ReasonOptions {
            inputs: inputs.clone(),
            ..opts_joins()
        },
    )
    .unwrap();
    let closed = infer_compressed(
        ms.snapshot(),
        &Profile::OwlRl,
        &ReasonOptions {
            inputs,
            ..opts_compact(true)
        },
    )
    .unwrap();
    assert_eq!(closed.compact_component_predicates(), vec![ex_term("p")]);
    assert_eq!(closed.exact_derived_count().unwrap(), joins_t.len() as u128);
    let mut nt = Vec::new();
    let written = closed.write_derived_ntriples(&mut nt).unwrap();
    assert_eq!(written as usize, joins_t.len());
    assert_eq!(
        canonical_sorted_nt_from_bytes(&nt),
        canonical_sorted_nt(&joins_t)
    );
}

#[test]
fn rdf_nil_explicit_chain_and_key_cells_trigger_fallback_with_exact_parity() {
    // 1. `owl:propertyChainAxiom rdf:nil` where `rdf:nil` heads explicit `rdf:first`/`rdf:rest`
    //    cells matching `prp-spo2-2`.
    assert_three_way_parity(
        "rdf:nil head in propertyChainAxiom",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:out owl:propertyChainAxiom rdf:nil .
        rdf:nil rdf:first ex:p ; rdf:rest rdf:nil .
        ex:a ex:p ex:b .
        ex:b ex:p ex:c .
        "#,
        &[],
        &["p"],
    );

    // 2. `rdf:nil` as a successor cell in a property chain with explicit `rdf:first`/`rdf:rest`.
    assert_three_way_parity(
        "rdf:nil successor in propertyChainAxiom",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:out owl:propertyChainAxiom ex:l1 .
        ex:l1 rdf:first ex:q ; rdf:rest rdf:nil .
        rdf:nil rdf:first ex:p ; rdf:rest rdf:nil .
        ex:a ex:q ex:b .
        ex:b ex:p ex:c .
        ex:c ex:p ex:d .
        "#,
        &[],
        &["p"],
    );

    // 3. `owl:hasKey rdf:nil` where `rdf:nil` heads explicit `rdf:first`/`rdf:rest` cells
    //    matching `prp-key-1`.
    assert_three_way_parity(
        "rdf:nil head in hasKey",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:KeyClass owl:hasKey rdf:nil .
        rdf:nil rdf:first ex:p ; rdf:rest rdf:nil .
        ex:x a ex:KeyClass .
        ex:y a ex:KeyClass .
        ex:x ex:p ex:k .
        ex:k ex:p ex:y .
        "#,
        &[],
        &["p"],
    );

    // 4. Normal well-formed chain ending in empty `rdf:nil` must NOT falsely mark lists
    //    unresolved when `ex:p` only appears in an unrelated `rdf:first`.
    assert_three_way_parity(
        "well-formed empty rdf:nil terminator keeps unrelated predicate compact",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:out owl:propertyChainAxiom ex:l1 .
        ex:l1 rdf:first ex:q ; rdf:rest ex:l2 .
        ex:l2 rdf:first ex:r ; rdf:rest rdf:nil .
        ex:unrelated rdf:first ex:p ; rdf:rest rdf:nil .
        ex:a ex:p ex:b .
        ex:b ex:p ex:c .
        "#,
        &["p"],
        &[],
    );
}

#[test]
fn large_sameas_chain_arithmetic_count_and_instant_max_inferred_rejection() {
    // 5,001 aliases -> 5,001 * 5,000 = 25,005,000 total non-reflexive owl:sameAs pairs
    // minus 5,000 asserted chain edges = 25,000,000 derived owl:sameAs triples!
    let n = 5_000usize;
    let mut ttl = String::with_capacity(n * 48);
    for i in 0..n {
        ttl.push_str(&format!("ex:a{i} owl:sameAs ex:a{} .\n", i + 1));
    }
    let store = store_from_ttl(&ttl);
    let snap = store.snapshot();

    let t0 = std::time::Instant::now();
    let closed = infer_compressed(
        snap.clone(),
        &Profile::OwlRl,
        &ReasonOptions {
            threads: Some(1),
            max_inferred: usize::MAX,
            ..opts_compact(true)
        },
    )
    .expect("compressed saturation of 5,000-alias sameAs chain must succeed");
    let counts = closed
        .exact_derived_counts()
        .expect("arithmetic exact_derived_counts must succeed without quadratic enumeration");
    let elapsed = t0.elapsed();
    let expected_same_as: u128 = ((n + 1) as u128) * (n as u128) - (n as u128);
    assert!(
        counts.valid_rdf >= expected_same_as,
        "expected >= {expected_same_as} derived triples, got {}",
        counts.valid_rdf
    );
    assert!(
        elapsed.as_secs() < 15,
        "arithmetic counting of 5,000-alias sameAs chain took too long: {elapsed:?}"
    );
    // Repeated call reuses cached counts immediately.
    assert_eq!(closed.exact_derived_counts().unwrap(), counts);

    // Instant rejection under --max-inferred 1000 without quadratic enumeration.
    let t_rej = std::time::Instant::now();
    let err = infer(
        snap.clone(),
        &Profile::OwlRl,
        &ReasonOptions {
            threads: Some(1),
            max_inferred: 1_000,
            ..opts_compact(true)
        },
    )
    .expect_err("infer must reject 25M sameAs closure under max_inferred=1000");
    assert!(
        err.downcast_ref::<InferredLimitExceeded>().is_some(),
        "expected InferredLimitExceeded, got {err:#}"
    );
    assert!(
        t_rej.elapsed().as_secs() < 15,
        "max_inferred=1000 rejection took too long: {:?}",
        t_rej.elapsed()
    );

    let closed_limited = infer_compressed(
        snap,
        &Profile::OwlRl,
        &ReasonOptions {
            threads: Some(1),
            max_inferred: 1_000,
            ..opts_compact(true)
        },
    )
    .unwrap();
    let err = closed_limited
        .expand_derived()
        .expect_err("expand_derived must reject under max_inferred=1000");
    assert!(
        err.downcast_ref::<InferredLimitExceeded>().is_some(),
        "{err:#}"
    );
    let mut out = Vec::new();
    let err = closed_limited
        .write_derived_ntriples(&mut out)
        .expect_err("write_derived_ntriples must reject under max_inferred=1000");
    assert!(
        err.downcast_ref::<InferredLimitExceeded>().is_some(),
        "{err:#}"
    );
    assert!(out.is_empty());

    // Exact arithmetic parity with BNodes in owl:sameAs classes (valid in s/o, invalid in p),
    // mixed base assertions (canonical + non-canonical), and compact components together.
    assert_three_way_parity(
        "sameAs arithmetic count parity with bnodes and base overlap",
        r#"
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .
        ex:x1 ex:p ex:x2 .
        ex:x2 ex:p ex:x3 .
        ex:a owl:sameAs ex:b .
        ex:b owl:sameAs _:bn1 .
        ex:a ex:rel ex:obj .
        ex:b ex:rel ex:obj .
        _:bn1 ex:other ex:val .
        ex:a owl:sameAs ex:a .
        ex:s1 ex:tag "hello" .
        ex:s2 ex:tag "world" .
        ex:s3 ex:tag "extra" .
        ex:s4 ex:tag "more" .
        ex:s5 ex:tag "pad1" .
        ex:s6 ex:tag "pad2" .
        ex:s7 ex:tag "pad3" .
        ex:s8 ex:tag "pad4" .
        ex:s9 ex:tag "pad5" .
        ex:s10 ex:tag "pad6" .
        ex:s11 ex:tag "pad7" .
        ex:s12 ex:tag "pad8" .
        ex:s13 ex:tag "pad9" .
        ex:s14 ex:tag "pad10" .
        ex:s15 ex:tag "pad11" .
        ex:s16 ex:tag "pad12" .
        ex:s17 ex:tag "pad13" .
        ex:s18 ex:tag "pad14" .
        ex:s19 ex:tag "pad15" .
        ex:s20 ex:tag "pad16" .
        ex:s21 ex:tag "pad17" .
        ex:s22 ex:tag "pad18" .
        ex:s23 ex:tag "pad19" .
        ex:s24 ex:tag "pad20" .
        ex:s25 ex:tag "pad21" .
        "#,
        &["p"],
        &[],
    );
}

#[test]
fn long_iri_decoding_and_vec_growth_enforced_in_expand_derived_and_query_pattern() {
    // 60 nodes with ~4 KiB IRIs each -> 3,600 component triples.
    // `3600 * size_of::<Triple>()` is only ~288 KiB (well inside a 2 MiB budget),
    // whereas decoding 3,600 triples with two 4 KiB IRIs each requires > 28 MiB of owned
    // `Term` strings! Both `expand_derived` and `query_pattern`'s component branch must
    // charge decoded term bytes and refuse cleanly with `MemoryLimitExceeded`.
    let pad = "x".repeat(4_096);
    let mut ttl = String::from("ex:p a owl:SymmetricProperty, owl:TransitiveProperty .\n");
    for i in 0..59 {
        ttl.push_str(&format!(
            "<http://ex.org/long/{pad}/{i}> ex:p <http://ex.org/long/{pad}/{}> .\n",
            i + 1
        ));
    }
    let store = store_from_ttl(&ttl);
    let snap = store.snapshot();

    let tight_opts = ReasonOptions {
        max_memory: Some(2 * 1024 * 1024),
        max_inferred: usize::MAX,
        ..opts_compact(true)
    };
    let closed = infer_compressed(snap, &Profile::OwlRl, &tight_opts)
        .expect("compact saturation of 60 long-IRI nodes must fit in 2 MiB");
    assert_eq!(closed.compact_component_predicates(), vec![ex_term("p")]);
    assert!(closed.exact_derived_count().unwrap() >= 60 * 60 - 59);

    let err = closed
        .expand_derived()
        .expect_err("expand_derived must refuse long-IRI expansion exceeding 2 MiB budget");
    assert!(
        err.downcast_ref::<MemoryLimitExceeded>().is_some(),
        "expected MemoryLimitExceeded from expand_derived, got {err:#}"
    );

    let err = closed
        .query_pattern(None, Some(&ex_term("p")), None)
        .expect_err(
            "query_pattern component branch must refuse long-IRI results exceeding 2 MiB budget",
        );
    assert!(
        err.downcast_ref::<MemoryLimitExceeded>().is_some(),
        "expected MemoryLimitExceeded from query_pattern, got {err:#}"
    );
}
