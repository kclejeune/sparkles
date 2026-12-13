//! Equivalence, regression, inconsistency, and scale stress tests for Union-Find
//! `owl:sameAs` canonical compression and columnar semi-naive joins.

use oxrdf::{NamedNode, Term, Triple};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_reasoner::diagnostics::{DiagnoseOptions, diagnose};
use sparkles_reasoner::explain::{ExplainInput, ExplainOptions, explain};
use sparkles_reasoner::{
    Cache, Extras, INFERRED_GRAPH, Incremental, InferredLimitExceeded, MemoryLimitExceeded,
    Profile, ReasonOptions, SameAsConflict, infer, infer_compressed, materialize,
    materialize_incremental,
};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

const PREFIXES: &str = "@prefix ex: <http://ex.org/> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
";

fn store(ttl: &str) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        format!("{PREFIXES}{ttl}").into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap_or_else(|e| panic!("failed to load turtle: {e:#}\n{ttl}"));
    s
}

fn ex_iri(local: &str) -> NamedNode {
    NamedNode::new_unchecked(format!("http://ex.org/{local}"))
}

fn ex_term(local: &str) -> Term {
    Term::NamedNode(ex_iri(local))
}

fn opts_explicit() -> ReasonOptions {
    ReasonOptions {
        closure_operators: false,
        same_as_compression: false,
        ..ReasonOptions::default()
    }
}

fn opts_operators_no_uf() -> ReasonOptions {
    ReasonOptions {
        closure_operators: true,
        same_as_compression: false,
        ..ReasonOptions::default()
    }
}

fn opts_compressed() -> ReasonOptions {
    ReasonOptions {
        closure_operators: true,
        same_as_compression: true,
        ..ReasonOptions::default()
    }
}

fn assert_exact_closure_parity(ttl: &str, label: &str) {
    let s = store(ttl);
    let snap = s.snapshot();

    let (explicit, _) = infer(snap.clone(), &Profile::OwlRl, &opts_explicit()).unwrap();
    let (no_uf, _) = infer(snap.clone(), &Profile::OwlRl, &opts_operators_no_uf()).unwrap();
    let (with_uf, _) = infer(snap.clone(), &Profile::OwlRl, &opts_compressed()).unwrap();
    let compressed = infer_compressed(snap, &Profile::OwlRl, &opts_compressed()).unwrap();
    let streamed = compressed.expand_derived().unwrap();

    let set_explicit: BTreeSet<String> = explicit.iter().map(ToString::to_string).collect();
    let set_no_uf: BTreeSet<String> = no_uf.iter().map(ToString::to_string).collect();
    let set_with_uf: BTreeSet<String> = with_uf.iter().map(ToString::to_string).collect();
    let set_streamed: BTreeSet<String> = streamed.iter().map(ToString::to_string).collect();

    assert_eq!(
        set_with_uf, set_explicit,
        "{label}: compressed infer differs from explicit rules"
    );
    assert_eq!(
        set_with_uf, set_no_uf,
        "{label}: compressed infer differs from closure operators without UF"
    );
    assert_eq!(
        set_streamed, set_explicit,
        "{label}: CompressedClosure::expand_derived differs from explicit rules"
    );
    // Verify no duplicates were emitted by zero-dedup streaming expansion.
    assert_eq!(
        streamed.len(),
        set_streamed.len(),
        "{label}: duplicate triples emitted by stream_derived"
    );

    // Every derived triple must also satisfy `compressed.entails(t)`.
    for t in &explicit {
        assert!(
            compressed.entails(t).unwrap(),
            "{label}: CompressedClosure::entails missed {t}"
        );
    }
}

#[test]
fn multi_class_cliques_and_replacement_parity() {
    let ttl = "
        ex:A rdfs:subClassOf ex:B .
        ex:B rdfs:subClassOf ex:C .
        ex:p rdfs:subPropertyOf ex:q .
        ex:p rdfs:domain ex:Dom .
        ex:p rdfs:range ex:Rng .
        ex:q owl:inverseOf ex:qInv .
        ex:tr a owl:TransitiveProperty .
        ex:sym a owl:SymmetricProperty .

        # Clique 1 (individuals)
        ex:a1 owl:sameAs ex:a2 .
        ex:a2 owl:sameAs ex:a3 .
        ex:a3 owl:sameAs ex:a4 .
        ex:a2 a ex:A .
        ex:a3 ex:p ex:b1 .

        # Clique 2 (individuals)
        ex:b1 owl:sameAs ex:b2 .
        ex:b2 owl:sameAs ex:b3 .
        ex:b3 ex:tr ex:c1 .

        # Clique 3 (individuals)
        ex:c1 owl:sameAs ex:c2 .
        ex:a1 ex:tr ex:b2 .
        ex:c2 ex:sym ex:a4 .

        # Predicate equivalence (eq-rep-p)
        ex:p owl:sameAs ex:pAlias .

        # Class equivalence (eq-class & scm-eqc2)
        ex:A a owl:Class .
        ex:A owl:sameAs ex:AAlias .
        ex:D rdfs:subClassOf ex:D .
        ex:D owl:sameAs ex:DAlias .
    ";
    assert_exact_closure_parity(ttl, "multi_class_cliques_and_replacement");
}

#[test]
fn functional_inverse_functional_keys_and_max_cardinality_cascading_merges() {
    let ttl = "
        ex:hasFather a owl:FunctionalProperty .
        ex:ssn a owl:InverseFunctionalProperty .
        ex:Person owl:hasKey ( ex:email ) .
        ex:Pair owl:hasKey ( ex:k1 ex:k2 ) .
        ex:HasOneBoss owl:maxCardinality 1 ; owl:onProperty ex:boss .
        ex:HasOneQual owl:maxQualifiedCardinality 1 ; owl:onProperty ex:mentor ; owl:onClass ex:Senior .

        # FunctionalProperty derives f1 sameAs f2 sameAs f3
        ex:alice ex:hasFather ex:f1 , ex:f2 , ex:f3 .
        ex:f1 ex:ssn ex:ssn1 .
        ex:f4 ex:ssn ex:ssn1 .
        # Cascading merge via InverseFunctionalProperty: f4 merges with {f1, f2, f3}!
        ex:f4 a ex:Parent .
        ex:Parent rdfs:subClassOf ex:Human .

        # Key-1 merges p1 and p2 -> their FunctionalProperty values m1 and m2 also merge!
        ex:p1 a ex:Person ; ex:email \"same@ex.org\" ; ex:hasFather ex:m1 .
        ex:p2 a ex:Person ; ex:email \"same@ex.org\" ; ex:hasFather ex:m2 .
        ex:m2 a ex:VIP .

        # Key-2 merges q1 and q2
        ex:q1 a ex:Pair ; ex:k1 ex:v1 ; ex:k2 ex:v2 ; ex:tag ex:t1 .
        ex:q2 a ex:Pair ; ex:k1 ex:v1 ; ex:k2 ex:v2 ; ex:tag ex:t2 .

        # maxCardinality 1 & maxQualifiedCardinality 1
        ex:emp a ex:HasOneBoss ; ex:boss ex:boss1 , ex:boss2 .
        ex:boss1 ex:dept ex:eng .
        ex:jr a ex:HasOneQual ; ex:mentor ex:men1 , ex:men2 .
        ex:men1 a ex:Senior ; ex:level ex:L6 .
        ex:men2 a ex:Senior .
    ";
    assert_exact_closure_parity(ttl, "cascading_fp_ifp_key_maxc");

    let s = store(ttl);
    let c = infer_compressed(s.snapshot(), &Profile::OwlRl, &opts_compressed()).unwrap();
    assert!(c.is_compressed());
    assert!(c.same_as(&ex_term("f1"), &ex_term("f4")));
    assert!(c.same_as(&ex_term("m1"), &ex_term("m2")));
    assert!(c.same_as(&ex_term("boss1"), &ex_term("boss2")));
    assert!(c.same_as(&ex_term("men1"), &ex_term("men2")));
    // eq-ref: every individual is sameAs itself
    assert!(c.same_as(&ex_term("alice"), &ex_term("alice")));
    assert!(
        c.entails(&Triple::new(
            ex_iri("f2"),
            NamedNode::new_unchecked("http://www.w3.org/1999/02/22-rdf-syntax-ns#type"),
            ex_term("Human"),
        ))
        .unwrap()
    );
    assert!(
        c.entails(&Triple::new(
            ex_iri("m1"),
            NamedNode::new_unchecked("http://www.w3.org/1999/02/22-rdf-syntax-ns#type"),
            ex_term("VIP"),
        ))
        .unwrap()
    );
}

#[test]
fn literal_sameas_falls_back_cleanly_with_exact_parity() {
    let ttl = "
        ex:a owl:sameAs \"1\"^^xsd:integer .
        ex:a owl:sameAs \"01\"^^xsd:integer .
        ex:b owl:sameAs ex:a .
        ex:b ex:p ex:c .
        ex:R owl:someValuesFrom xsd:integer ; owl:onProperty ex:q .
        ex:u ex:q ex:b .
    ";
    assert_exact_closure_parity(ttl, "literal_sameas_fallback");
}

#[test]
fn different_from_and_all_different_inconsistency_detection() {
    let ttl = "
        ex:p a owl:FunctionalProperty .
        # Transitive sameAs chain + FP merge creates one class {x0, x1, x2, x3, x4}
        ex:x0 owl:sameAs ex:x1 .
        ex:x1 owl:sameAs ex:x2 .
        ex:u ex:p ex:x2 , ex:x3 .
        ex:x3 owl:sameAs ex:x4 .

        # eq-diff1 via transitive sameAs
        ex:x0 owl:differentFrom ex:x4 .
        # eq-diff1 via eq-ref (reflexive)
        ex:solo owl:differentFrom ex:solo .

        # eq-diff2 (owl:AllDifferent with owl:members)
        ex:ad1 a owl:AllDifferent ;
               owl:members ( ex:x1 ex:other ex:x3 ) .

        # eq-diff3 (owl:AllDifferent with owl:distinctMembers)
        ex:ad2 a owl:AllDifferent ;
               owl:distinctMembers ( ex:y0 ex:x0 ex:x2 ) .
    ";
    let s = store(ttl);
    let c = infer_compressed(s.snapshot(), &Profile::OwlRl, &opts_compressed()).unwrap();
    assert!(c.is_compressed());
    let conflicts = c.check_sameas_inconsistencies().unwrap();

    assert!(
        conflicts.iter().any(|cf| matches!(
            cf,
            SameAsConflict::DifferentFrom { x, y }
                if *x == ex_term("x0") && *y == ex_term("x4")
        )),
        "expected eq-diff1 conflict for (x0, x4), got {conflicts:#?}"
    );
    assert!(
        conflicts.iter().any(|cf| matches!(
            cf,
            SameAsConflict::DifferentFrom { x, y }
                if *x == ex_term("solo") && *y == ex_term("solo")
        )),
        "expected reflexive eq-diff1 conflict for (solo, solo), got {conflicts:#?}"
    );
    assert!(
        conflicts.iter().any(|cf| matches!(
            cf,
            SameAsConflict::AllDifferent {
                rule: "eq-diff2",
                ..
            }
        )),
        "expected eq-diff2 conflict, got {conflicts:#?}"
    );
    assert!(
        conflicts.iter().any(|cf| matches!(
            cf,
            SameAsConflict::AllDifferent {
                rule: "eq-diff3",
                ..
            }
        )),
        "expected eq-diff3 conflict, got {conflicts:#?}"
    );

    // Also verify full materialization + SPARQL diagnostics agrees on all three rules.
    materialize(&s, &Profile::OwlRl, &opts_compressed()).unwrap();
    let report = diagnose(
        s.snapshot(),
        &DiagnoseOptions {
            inferences: true,
            ..DiagnoseOptions::default()
        },
    )
    .unwrap();
    let same_diff = report
        .checks
        .iter()
        .find(|ch| ch.id == "same-different")
        .unwrap();
    let all_diff = report
        .checks
        .iter()
        .find(|ch| ch.id == "all-different")
        .unwrap();
    assert!(
        same_diff.findings > 0,
        "same-different must report findings"
    );
    assert!(all_diff.findings > 0, "all-different must report findings");
}

#[test]
fn query_pattern_on_compressed_closure_matches_explicit() {
    let ttl = "
        ex:C rdfs:subClassOf ex:D .
        ex:a1 owl:sameAs ex:a2 .
        ex:a2 owl:sameAs ex:a3 .
        ex:a1 a ex:C .
        ex:a2 ex:rel ex:b1 .
        ex:b1 owl:sameAs ex:b2 .
    ";
    let s = store(ttl);
    let c = infer_compressed(s.snapshot(), &Profile::OwlRl, &opts_compressed()).unwrap();
    let rdf_type = Term::NamedNode(NamedNode::new_unchecked(
        "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
    ));
    let same_as = Term::NamedNode(NamedNode::new_unchecked(
        "http://www.w3.org/2002/07/owl#sameAs",
    ));

    // Query (?s, rdf:type, ex:D) -> must return a1, a2, a3
    let hits = c
        .query_pattern(None, Some(&rdf_type), Some(&ex_term("D")))
        .unwrap();
    let subjs: BTreeSet<String> = hits.iter().map(|t| t.subject.to_string()).collect();
    assert_eq!(
        subjs,
        BTreeSet::from([
            "<http://ex.org/a1>".to_string(),
            "<http://ex.org/a2>".to_string(),
            "<http://ex.org/a3>".to_string(),
        ])
    );

    // Query (ex:a3, ex:rel, ?o) -> must return b1, b2
    let rel_hits = c
        .query_pattern(Some(&ex_term("a3")), Some(&ex_term("rel")), None)
        .unwrap();
    let objs: BTreeSet<String> = rel_hits.iter().map(|t| t.object.to_string()).collect();
    assert_eq!(
        objs,
        BTreeSet::from([
            "<http://ex.org/b1>".to_string(),
            "<http://ex.org/b2>".to_string(),
        ])
    );

    // Query (ex:a1, owl:sameAs, ?o) -> must return a2, a3
    let eq_hits = c
        .query_pattern(Some(&ex_term("a1")), Some(&same_as), None)
        .unwrap();
    let eq_objs: BTreeSet<String> = eq_hits.iter().map(|t| t.object.to_string()).collect();
    assert_eq!(
        eq_objs,
        BTreeSet::from([
            "<http://ex.org/a2>".to_string(),
            "<http://ex.org/a3>".to_string(),
        ])
    );
}

#[test]
fn explanation_and_incremental_maintenance_remain_compatible() {
    let ttl = "
        ex:a owl:sameAs ex:b .
        ex:b owl:sameAs ex:c .
        ex:a ex:p ex:v .
        ex:p rdfs:domain ex:Dom .
    ";
    let s = store(ttl);
    let cache = Cache::default();
    let r1 = materialize_incremental(
        &s,
        &Profile::OwlRl,
        &Extras::default(),
        Incremental {
            since: None,
            cache: Some(&cache),
        },
        &opts_compressed(),
    )
    .unwrap();
    let snap = s.snapshot();
    let inferred_id = snap.lookup_iri(INFERRED_GRAPH);
    let target = [
        ex_term("c"),
        Term::NamedNode(NamedNode::new_unchecked(
            "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
        )),
        ex_term("Dom"),
    ];
    let explained = explain(
        &ExplainInput {
            snap: snap.clone(),
            profile: &Profile::OwlRl,
            extras: &Extras::default(),
            inputs: &[sparkles_core::id::Id::DEFAULT_GRAPH],
            inferred: inferred_id,
        },
        &target,
        &ExplainOptions::default(),
    )
    .unwrap();
    match explained {
        sparkles_reasoner::explain::Explained::Found { trees, .. } => {
            assert!(!trees.is_empty(), "expected explanation derivation tree");
        }
        other => panic!("expected Found explanation, got {other:?}"),
    }

    // Incremental update: add another sameAs link and verify exact parity with full run.
    let mut txn = s.write();
    let c_id = txn.intern(&ex_term("c")).unwrap();
    let d_id = txn.intern(&ex_term("d")).unwrap();
    let same_id = txn
        .intern(&Term::NamedNode(NamedNode::new_unchecked(
            "http://www.w3.org/2002/07/owl#sameAs",
        )))
        .unwrap();
    txn.insert([c_id, same_id, d_id, sparkles_core::id::Id::DEFAULT_GRAPH])
        .unwrap();
    txn.commit().unwrap();

    let r2 = materialize_incremental(
        &s,
        &Profile::OwlRl,
        &Extras::default(),
        Incremental {
            since: r1.receipt.as_ref().map(|r| r.commit.seq),
            cache: Some(&cache),
        },
        &opts_compressed(),
    )
    .unwrap();
    assert_eq!(r2.method, sparkles_reasoner::Method::Incremental);

    let (full, _) = infer(s.snapshot(), &Profile::OwlRl, &opts_explicit()).unwrap();
    let full_set: BTreeSet<String> = full.iter().map(ToString::to_string).collect();
    assert_eq!(r2.inferred as usize, full_set.len());
}

/// Large 1,000-member `owl:sameAs` clique stress test proving sub-quadratic memory and time.
///
/// Explicit closure of a 1,200-member `sameAs` clique (1,000 chained + 200 merged via
/// `FunctionalProperty`) plus a self-linked property would require > 2.8 million triples
/// and hundreds of MiB. With Union-Find canonical compression, the derived tier holds O(1)
/// canonical facts and finishes in milliseconds with < 16 MiB peak memory.
#[test]
fn thousand_member_sameas_clique_is_subquadratic() {
    let mut ttl = String::from(
        "ex:Student rdfs:subClassOf ex:Person .
         ex:Person rdfs:subClassOf ex:Agent .
         ex:hasAdvisor a owl:FunctionalProperty .
         ex:knows a owl:SymmetricProperty .
         ex:n0 a ex:Student .
         ex:n0 ex:knows ex:n500 .
         ex:n17 owl:differentFrom ex:n842 .
         ex:allDiff a owl:AllDifferent ; owl:members ( ex:n10 ex:n990 ex:outside ) .\n",
    );
    // 1,000-member transitive chain: n0 sameAs n1 sameAs ... sameAs n999
    for i in 0..999 {
        ttl += &format!("ex:n{i} owl:sameAs ex:n{} .\n", i + 1);
    }
    // Additional 200 members merged dynamically during fixpoint via FunctionalProperty!
    ttl += "ex:hub ex:hasAdvisor ex:n0 .\n";
    for i in 0..200 {
        ttl += &format!("ex:hub ex:hasAdvisor ex:fp{i} .\n");
    }

    let s = store(&ttl);
    let t0 = Instant::now();
    let closed = infer_compressed(
        s.snapshot(),
        &Profile::OwlRl,
        &ReasonOptions {
            max_memory: Some(32 << 20), // tight 32 MiB cap — explicit O(k^2) would blow past this
            ..opts_compressed()
        },
    )
    .unwrap();
    let elapsed = t0.elapsed();

    assert!(closed.is_compressed());
    assert_eq!(closed.equiv_class_count(), 1);
    assert_eq!(closed.equiv_member_count(), 1200);
    // Canonical derived tier has O(1) facts (under 500 including OWL axioms), vs > 2.8M explicit!
    assert!(
        closed.canonical_derived_len() < 500,
        "canonical derived tier should be O(1), got {}",
        closed.canonical_derived_len()
    );
    // Peak memory stays strictly sub-quadratic (well under 16 MiB for 1,200 members).
    assert!(
        closed.peak_bytes() < 16 << 20,
        "peak_bytes={} exceeded 16 MiB",
        closed.peak_bytes()
    );
    // Should complete in well under 5 seconds even in unoptimized debug builds.
    assert!(
        elapsed.as_secs() < 10,
        "1,200-member compressed closure took {elapsed:?}"
    );

    // Verify exact entailment across the entire 1,200-member clique in O(1).
    assert!(closed.same_as(&ex_term("n0"), &ex_term("n999")));
    assert!(closed.same_as(&ex_term("n0"), &ex_term("fp199")));
    assert!(closed.same_as(&ex_term("fp0"), &ex_term("n500")));
    assert!(!closed.same_as(&ex_term("n0"), &ex_term("outside")));
    assert_eq!(closed.equiv_class(&ex_term("n42")).len(), 1200);

    let rdf_type = NamedNode::new_unchecked("http://www.w3.org/1999/02/22-rdf-syntax-ns#type");
    assert!(
        closed
            .entails(&Triple::new(
                ex_iri("fp199"),
                rdf_type.clone(),
                ex_term("Agent")
            ))
            .unwrap()
    );
    assert!(
        closed
            .entails(&Triple::new(
                ex_iri("n999"),
                ex_iri("knows"),
                ex_term("fp150")
            ))
            .unwrap()
    );
    assert!(
        !closed
            .entails(&Triple::new(ex_iri("outside"), rdf_type, ex_term("Agent")))
            .unwrap()
    );

    // Verify O(N) inconsistency detection finds both eq-diff1 and eq-diff2 instantly.
    let conflicts = closed.check_sameas_inconsistencies().unwrap();
    assert_eq!(
        conflicts.len(),
        2,
        "expected eq-diff1 and eq-diff2, got {conflicts:#?}"
    );
    assert!(
        conflicts
            .iter()
            .any(|c| matches!(c, SameAsConflict::DifferentFrom { .. }))
    );
    assert!(conflicts.iter().any(|c| matches!(
        c,
        SameAsConflict::AllDifferent {
            rule: "eq-diff2",
            ..
        }
    )));
}

#[test]
fn cancellation_stops_compressed_and_streaming_expansion() {
    let mut ttl = String::new();
    for i in 0..100 {
        ttl += &format!("ex:n{i} owl:sameAs ex:n{} .\n", i + 1);
    }
    let s = store(&ttl);
    let cancel = Arc::new(AtomicBool::new(true));
    let opts = ReasonOptions {
        cancel: Some(cancel),
        ..opts_compressed()
    };
    let err = infer_compressed(s.snapshot(), &Profile::OwlRl, &opts)
        .err()
        .expect("pre-cancelled run must fail");
    assert!(err.to_string().contains("cancelled"), "{err:#}");
}

// ================================================== Sol review r1 regressions ===

const FIVE_EQ_RULES: &str = "
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix ex: <http://ex.org/> .
[eq-sym: (?x owl:sameAs ?y), notEqual(?x, ?y) -> (?y owl:sameAs ?x)]
[eq-trans: (?x owl:sameAs ?y), (?y owl:sameAs ?z), notEqual(?x, ?z) -> (?x owl:sameAs ?z)]
[eq-rep-s: (?s owl:sameAs ?s2), notEqual(?s, ?s2), (?s ?p ?o), notEqual(?p, owl:sameAs) -> (?s2 ?p ?o)]
[eq-rep-p: (?p owl:sameAs ?p2), notEqual(?p, ?p2), (?s ?p ?o) -> (?s ?p2 ?o)]
[eq-rep-o: (?o owl:sameAs ?o2), notEqual(?o, ?o2), (?s ?p ?o), notEqual(?p, owl:sameAs) -> (?s ?p ?o2)]
";

fn assert_custom_rules_parity(rules: &str, ttl: &str, label: &str) {
    let s = store(ttl);
    let snap = s.snapshot();
    let profile = Profile::Rules(rules.to_string());

    let (explicit, _) = infer(snap.clone(), &profile, &opts_explicit()).unwrap();
    let (with_uf, _) = infer(snap.clone(), &profile, &opts_compressed()).unwrap();
    let compressed = infer_compressed(snap, &profile, &opts_compressed()).unwrap();
    let streamed = compressed.expand_derived().unwrap();

    let set_explicit: BTreeSet<String> = explicit.iter().map(ToString::to_string).collect();
    let set_with_uf: BTreeSet<String> = with_uf.iter().map(ToString::to_string).collect();
    let set_streamed: BTreeSet<String> = streamed.iter().map(ToString::to_string).collect();
    assert_eq!(set_with_uf, set_explicit, "{label}: infer(UF) != explicit");
    assert_eq!(
        set_streamed, set_explicit,
        "{label}: expand_derived != explicit"
    );
}

/// P1 #1: Canonicalizing a datatype IRI merged with a pinned XSD datatype must preserve
/// `cls-svf1-dt` (`isDType(?v, ?y)`) membership inference, both statically and dynamically.
#[test]
fn datatype_sameas_cls_svf1_dt_parity() {
    let static_ttl = r#"
        ex:Code a rdfs:Datatype ; owl:sameAs xsd:string .
        ex:R owl:onProperty ex:p ; owl:someValuesFrom ex:Code .
        ex:u ex:p "hello"^^ex:Code .
    "#;
    assert_exact_closure_parity(static_ttl, "datatype-sameas-static");
    let s = store(static_ttl);
    let c = infer_compressed(s.snapshot(), &Profile::OwlRl, &opts_compressed()).unwrap();
    assert!(c.is_compressed(), "datatype sameAs stays compressed");
    let rdf_type = NamedNode::new_unchecked("http://www.w3.org/1999/02/22-rdf-syntax-ns#type");
    assert!(
        c.entails(&Triple::new(ex_iri("u"), rdf_type.clone(), ex_term("R")))
            .unwrap(),
        "cls-svf1-dt must derive ex:u a ex:R"
    );

    // Also test a dynamic datatype merge derived mid-fixpoint via FunctionalProperty.
    let dynamic_ttl = r#"
        ex:dtLink a owl:FunctionalProperty .
        ex:hub ex:dtLink xsd:string , ex:Code .
        ex:R owl:onProperty ex:p ; owl:someValuesFrom xsd:string .
        ex:u ex:p "hello"^^ex:Code .
    "#;
    assert_exact_closure_parity(dynamic_ttl, "datatype-sameas-dynamic");
    let s2 = store(dynamic_ttl);
    let c2 = infer_compressed(s2.snapshot(), &Profile::OwlRl, &opts_compressed()).unwrap();
    assert!(c2.is_compressed());
    assert!(
        c2.entails(&Triple::new(ex_iri("u"), rdf_type, ex_term("R")))
            .unwrap(),
        "dynamic datatype merge must refresh cls-svf1-dt and derive ex:u a ex:R"
    );
}

/// P1 #2: Custom rules with unconstrained variable-predicate atoms or overlapping multi-`notEqual`
/// filters must fall back cleanly and match explicit evaluation identically.
#[test]
fn custom_rules_variable_predicate_and_multi_not_equal_parity() {
    // 1. Unconstrained variable predicate reading asserted `owl:sameAs`.
    let var_pred_rules = format!("{FIVE_EQ_RULES}\n[copy: (?s ?p ex:b) -> (?s ex:seen ex:b)]\n");
    let var_pred_ttl = "ex:a owl:sameAs ex:b .";
    assert_custom_rules_parity(&var_pred_rules, var_pred_ttl, "custom-var-pred");
    let s1 = store(var_pred_ttl);
    let c1 = infer_compressed(
        s1.snapshot(),
        &Profile::Rules(var_pred_rules),
        &opts_compressed(),
    )
    .unwrap();
    assert!(
        !c1.is_compressed(),
        "unconstrained variable-predicate rule must fall back"
    );
    assert!(
        c1.entails(&Triple::new(ex_iri("a"), ex_iri("seen"), ex_term("b")))
            .unwrap()
    );

    // 2. Pairwise 3-variable `notEqual` triangle on a 2-member equivalence class.
    let tri_rules = format!(
        "{FIVE_EQ_RULES}\n[tri: (?x ex:p ex:o), (?y ex:p ex:o), (?z ex:p ex:o), \
         notEqual(?x, ?y), notEqual(?y, ?z), notEqual(?x, ?z) -> (ex:marker ex:hit ex:yes)]\n"
    );
    let tri_ttl = "
        ex:a owl:sameAs ex:b .
        ex:a ex:p ex:o .
    ";
    assert_custom_rules_parity(&tri_rules, tri_ttl, "custom-multi-not-equal");
    let s2 = store(tri_ttl);
    let c2 = infer_compressed(
        s2.snapshot(),
        &Profile::Rules(tri_rules),
        &opts_compressed(),
    )
    .unwrap();
    assert!(
        !c2.is_compressed(),
        "overlapping multi-notEqual rule must fall back"
    );
    assert!(
        !c2.entails(&Triple::new(
            ex_iri("marker"),
            ex_iri("hit"),
            ex_term("yes")
        ))
        .unwrap(),
        "2-member class must not satisfy 3 pairwise notEqual filters"
    );
}

/// P1 #3: Diagonal `owl:sameAs` self-pairs (`ex:a owl:sameAs ex:a`) must be consistent across
/// `entails`, all `query_pattern` binding modes, and expanded derived output.
#[test]
fn sameas_self_pairs_match_explicit_across_all_binding_patterns() {
    let same_as_iri = NamedNode::new_unchecked("http://www.w3.org/2002/07/owl#sameAs");
    let same_as_term = Term::NamedNode(same_as_iri.clone());

    let check_all_patterns = |ttl: &str, profile: &Profile, label: &str| {
        let s = store(ttl);
        let snap = s.snapshot();
        let c_comp = infer_compressed(snap.clone(), profile, &opts_compressed()).unwrap();
        let c_exp = infer_compressed(snap.clone(), profile, &opts_explicit()).unwrap();

        let terms = [ex_term("a"), ex_term("b"), ex_term("solo")];
        let preds = [Some(&same_as_term), None];

        // Check `entails` on every pair (x, owl:sameAs, y).
        for x in &terms {
            let Term::NamedNode(xn) = x else { continue };
            for y in &terms {
                let t = Triple::new(xn.clone(), same_as_iri.clone(), y.clone());
                assert_eq!(
                    c_comp.entails(&t).unwrap(),
                    c_exp.entails(&t).unwrap(),
                    "{label}: entails mismatch on {t}"
                );
            }
        }

        // Check all 4 subject/object binding combinations for both `Some(sameAs)` and `None`.
        for p in preds {
            let s_opts: Vec<Option<&Term>> = std::iter::once(None)
                .chain(terms.iter().map(Some))
                .collect();
            let o_opts: Vec<Option<&Term>> = std::iter::once(None)
                .chain(terms.iter().map(Some))
                .collect();
            for &so in &s_opts {
                for &oo in &o_opts {
                    let got: BTreeSet<String> = c_comp
                        .query_pattern(so, p, oo)
                        .unwrap()
                        .into_iter()
                        .map(|t| t.to_string())
                        .collect();
                    let want: BTreeSet<String> = c_exp
                        .query_pattern(so, p, oo)
                        .unwrap()
                        .into_iter()
                        .map(|t| t.to_string())
                        .collect();
                    assert_eq!(got, want, "{label}: query_pattern({so:?}, {p:?}, {oo:?})");
                }
            }
        }

        // Expanded derived output must also match identically.
        let got_exp: BTreeSet<String> = c_comp
            .expand_derived()
            .unwrap()
            .into_iter()
            .map(|t| t.to_string())
            .collect();
        let want_exp: BTreeSet<String> = c_exp
            .expand_derived()
            .unwrap()
            .into_iter()
            .map(|t| t.to_string())
            .collect();
        assert_eq!(got_exp, want_exp, "{label}: expand_derived mismatch");
    };

    // Case 1: Bundled OWL RL without asserted self-pair (`same_as(a, a)` is true via eq-ref,
    // while `entails(a, sameAs, a)` is false matching explicit RDF closure).
    let ttl1 = "ex:a owl:sameAs ex:b .";
    check_all_patterns(ttl1, &Profile::OwlRl, "owl-rl-no-self");
    {
        let s = store(ttl1);
        let c = infer_compressed(s.snapshot(), &Profile::OwlRl, &opts_compressed()).unwrap();
        assert!(c.same_as(&ex_term("a"), &ex_term("a")));
        assert!(
            !c.entails(&Triple::new(ex_iri("a"), same_as_iri.clone(), ex_term("a")))
                .unwrap()
        );
    }

    // Case 2: Bundled OWL RL with asserted plural self-pair AND asserted singleton self-pair.
    let ttl2 = "
        ex:a owl:sameAs ex:b .
        ex:a owl:sameAs ex:a .
        ex:solo owl:sameAs ex:solo .
    ";
    check_all_patterns(ttl2, &Profile::OwlRl, "owl-rl-asserted-self");

    // Case 3: Custom rule set with ground axiom `-> (ex:solo owl:sameAs ex:solo)` AND
    // variable rule `(?x ex:flag ex:on) -> (?x owl:sameAs ?x)`.
    let custom_rules = format!(
        "{FIVE_EQ_RULES}
         [ground-self: -> (ex:solo owl:sameAs ex:solo)]
         [var-self: (?x ex:flag ex:on) -> (?x owl:sameAs ?x)]
        "
    );
    let ttl3 = "
        ex:a owl:sameAs ex:b .
        ex:a ex:flag ex:on .
    ";
    let prof = Profile::Rules(custom_rules);
    check_all_patterns(ttl3, &prof, "custom-derived-self");
    let s3 = store(ttl3);
    let c3 = infer_compressed(s3.snapshot(), &prof, &opts_compressed()).unwrap();
    assert!(c3.is_compressed());
    assert!(
        c3.entails(&Triple::new(
            ex_iri("solo"),
            same_as_iri.clone(),
            ex_term("solo")
        ))
        .unwrap()
    );
    assert!(
        c3.entails(&Triple::new(ex_iri("b"), same_as_iri, ex_term("b")))
            .unwrap()
    );
}

/// P1 #4: Literal fallback and explicitly disabled compression must detect `owl:AllDifferent`
/// conflicts for both `owl:members` (`eq-diff2`) and `owl:distinctMembers` (`eq-diff3`).
#[test]
fn literal_fallback_and_disabled_compression_detect_all_different_conflicts() {
    let ttl = r#"
        ex:a owl:sameAs ex:b .
        ex:c owl:sameAs "literal" .
        ex:ad1 a owl:AllDifferent ;
               owl:members ( ex:a ex:other ex:b ) .
        ex:ad2 a owl:AllDifferent ;
               owl:distinctMembers ( ex:b ex:other2 ex:a ) .
    "#;
    let s = store(ttl);
    for (label, opts) in [
        ("literal-fallback", opts_compressed()),
        ("compression-disabled", opts_operators_no_uf()),
        ("explicit", opts_explicit()),
    ] {
        let c = infer_compressed(s.snapshot(), &Profile::OwlRl, &opts).unwrap();
        assert!(!c.is_compressed(), "{label} should be uncompressed");
        let conflicts = c.check_sameas_inconsistencies().unwrap();
        assert!(
            conflicts.iter().any(|cf| matches!(
                cf,
                SameAsConflict::AllDifferent {
                    rule: "eq-diff2",
                    ..
                }
            )),
            "{label}: missing eq-diff2 conflict, got {conflicts:#?}"
        );
        assert!(
            conflicts.iter().any(|cf| matches!(
                cf,
                SameAsConflict::AllDifferent {
                    rule: "eq-diff3",
                    ..
                }
            )),
            "{label}: missing eq-diff3 conflict, got {conflicts:#?}"
        );
    }
}

/// P2 #5: `expand_derived` enforces `max_inferred`, and the incremental cache does not build
/// or retain an over-limit explicit closure when base-row expansion exceeds `Cache::limit()`.
#[test]
fn max_inferred_on_expand_derived_and_cache_cap_on_base_expansion() {
    // 1. 100-member chain: canonical derived count is ~420, expanded count > 9,900.
    let mut ttl = String::new();
    for i in 0..99 {
        ttl += &format!("ex:n{i} owl:sameAs ex:n{} .\n", i + 1);
    }
    let s = store(&ttl);
    let opts = ReasonOptions {
        max_inferred: 600,
        ..opts_compressed()
    };
    let closed = infer_compressed(s.snapshot(), &Profile::OwlRl, &opts).unwrap();
    assert!(closed.is_compressed());
    assert!(closed.canonical_derived_len() <= 600);
    let err = closed
        .expand_derived()
        .expect_err("expand_derived must enforce max_inferred");
    assert!(
        err.downcast_ref::<InferredLimitExceeded>().is_some(),
        "expected InferredLimitExceeded, got {err:#}"
    );

    // 2. Cache cap vs canonical base-row expansion:
    // Assert 1 sameAs pair + 60 base triples on the representative so base expansion adds
    // 60 derived triples beyond the live canonical derived tier.
    let mut base_ttl = String::from("ex:a owl:sameAs ex:b .\n");
    for i in 0..60 {
        base_ttl += &format!("ex:a ex:prop ex:o{i} .\n");
    }
    let s2 = store(&base_ttl);
    let rules_only = Profile::Rules(FIVE_EQ_RULES.to_string());
    // With FIVE_EQ_RULES only, live canonical derived count is 0, equality pairs = 1
    // (`ex:b sameAs ex:a`), while base expansion produces 60 derived triples (`ex:b ex:prop ex:oN`)
    // -> total 61 derived triples. A cache limit of 10 must NOT cache the closure.
    let cache = Cache::new(10);
    let rep = materialize_incremental(
        &s2,
        &rules_only,
        &Extras::default(),
        Incremental {
            since: None,
            cache: Some(&cache),
        },
        &opts_compressed(),
    )
    .unwrap();
    assert_eq!(rep.inferred, 61);
    assert!(
        cache.kept().is_none(),
        "cache must not keep a closure whose base-expanded size (61) exceeds limit (10)"
    );
}

/// P2 #6 & r2 P2 #4: Tight memory budgets charge old/new overlap sets during compressed
/// rematerialization and large extracted equality edge batches before allocation.
#[test]
fn tight_memory_budget_charges_overlap_rematerialization_and_equality_batch() {
    // 1. Repeated materialization with substantial overlap: `write_full` streams into a
    //    bounded `SortedQuadSpooler` and `WriteTxn::replace_graph_runs`, so the second write
    //    stays within the first write's peak, and a cap between inference-only peak and
    //    unbounded in-memory staging either succeeds within `tight_cap` by spilling bounded
    //    sorted runs or refuses cleanly with `MemoryLimitExceeded` (never exceeding `tight_cap`).
    // A 192-member chain yields at least 191² derived sameAs pairs. Growing the
    // spooler past 32,768 quads charges over 2 MiB for the old and new buffers
    // together, so write staging dominates variable parallel inference scratch.
    let mut ttl = String::from("ex:n0 ex:p ex:v .\n");
    for i in 0..191 {
        ttl += &format!("ex:n{i} owl:sameAs ex:n{} .\n", i + 1);
    }
    let s = store(&ttl);
    let inf = infer_compressed(s.snapshot(), &Profile::OwlRl, &opts_compressed()).unwrap();
    let r1 = materialize(&s, &Profile::OwlRl, &opts_compressed()).unwrap();
    let r2 = materialize(&s, &Profile::OwlRl, &opts_compressed()).unwrap();
    assert!(r2.inferred >= 191 * 191);
    assert!(
        r2.peak_bytes <= r1.peak_bytes + 64 * 1024,
        "overlapping rematerialization peak ({}) should not blow up past first write peak ({})",
        r2.peak_bytes,
        r1.peak_bytes
    );
    assert!(
        r2.peak_bytes > inf.peak_bytes(),
        "materialization write staging peak ({}) must exceed inference-only peak ({})",
        r2.peak_bytes,
        inf.peak_bytes()
    );
    let tight_cap = ((inf.peak_bytes() + r2.peak_bytes) / 2) as usize;
    let tight = ReasonOptions {
        max_memory: Some(tight_cap),
        ..opts_compressed()
    };
    match materialize(&s, &Profile::OwlRl, &tight) {
        Ok(r_tight) => {
            assert!(
                r_tight.peak_bytes as usize <= tight_cap,
                "bounded spilled rematerialization peak ({}) must stay within tight cap ({tight_cap})",
                r_tight.peak_bytes
            );
            assert_eq!(r_tight.inferred, r2.inferred);
            assert_eq!(r_tight.inferred_added, 0);
            assert_eq!(r_tight.inferred_removed, 0);
        }
        Err(err) => {
            assert!(
                err.downcast_ref::<MemoryLimitExceeded>().is_some(),
                "expected MemoryLimitExceeded, got {err:#}"
            );
            assert!(
                err.to_string().contains("writing the inferred graph"),
                "expected write-phase refusal, got: {err:#}"
            );
        }
    }

    // 2. Large dynamically derived equality edge batch (`prp-fp` uses O(k) spanning-forest
    //    merges rather than O(k^2) all-pairs: 300 values stay well below the old 300*299
    //    blowup, while 35,000 values generate 34,999 spanning edges -> >1.4 MiB in candidate
    //    outputs + extracted edges regardless of Rayon thread count). A fixed cap strictly
    //    above the single-value baseline and below the minimum live edge-batch memory refuses
    //    deterministically across 1..=32+ Rayon threads.
    let small_fp = store("ex:fp a owl:FunctionalProperty . ex:hub ex:fp ex:v0 .");
    let small_closed =
        infer_compressed(small_fp.snapshot(), &Profile::OwlRl, &opts_compressed()).unwrap();

    let mut fp_small_bucket = String::from("ex:fp a owl:FunctionalProperty .\n");
    for i in 0..300 {
        fp_small_bucket += &format!("ex:hub ex:fp ex:v{i} .\n");
    }
    let s_small_bucket = store(&fp_small_bucket);
    let closed_300 = infer_compressed(
        s_small_bucket.snapshot(),
        &Profile::OwlRl,
        &opts_compressed(),
    )
    .unwrap();
    let old_quadratic_bytes =
        300 * 299 * (std::mem::size_of::<[u64; 3]>() + std::mem::size_of::<[u64; 2]>());
    assert!(
        (closed_300.peak_bytes() as usize) < old_quadratic_bytes / 2,
        "spanning-forest prp-fp on 300 values ({}) should stay well below O(k^2) bytes ({})",
        closed_300.peak_bytes(),
        old_quadratic_bytes
    );

    let n_large = 35_000usize;
    let mut fp_ttl = String::from("ex:fp a owl:FunctionalProperty .\nex:hub ex:fp ex:v0");
    for i in 1..n_large {
        use std::fmt::Write;
        write!(&mut fp_ttl, " , ex:v{i}").unwrap();
    }
    fp_ttl.push_str(" .\n");
    let s2 = store(&fp_ttl);
    let full_fp = infer_compressed(s2.snapshot(), &Profile::OwlRl, &opts_compressed()).unwrap();
    let min_batch_bytes =
        (n_large - 1) * (std::mem::size_of::<[u64; 3]>() + std::mem::size_of::<[u64; 2]>());
    assert!(
        full_fp.peak_bytes() as usize >= min_batch_bytes,
        "large FP equality batch peak ({}) must charge at least spanning candidate + extracted edges ({})",
        full_fp.peak_bytes(),
        min_batch_bytes
    );
    let iter_cap = (small_closed.peak_bytes() as usize + 512 * 1024).min(min_batch_bytes * 2 / 3);
    assert!(
        iter_cap < min_batch_bytes,
        "iter_cap={iter_cap} must stay below min_batch_bytes={min_batch_bytes}"
    );
    let bounded = ReasonOptions {
        max_memory: Some(iter_cap),
        ..opts_compressed()
    };
    let err2 = infer_compressed(s2.snapshot(), &Profile::OwlRl, &bounded)
        .err()
        .expect("bounded cap must refuse large equality edge batch during iteration");
    assert!(
        err2.downcast_ref::<MemoryLimitExceeded>().is_some(),
        "expected MemoryLimitExceeded, got {err2:#}"
    );
    let msg2 = err2.to_string();
    assert!(
        msg2.contains("in iteration") || msg2.contains("prp-fp"),
        "expected iteration/prp-fp refusal, got: {msg2}"
    );
}

/// P2 #7: Cancellation flipped mid-run (not pre-set) promptly stops equality processing and
/// streaming expansion.
#[test]
fn mid_run_cancellation_stops_compressed_reasoning_and_expansion() {
    let mut ttl = String::from(
        "ex:fp a owl:FunctionalProperty .\n
         ex:Student rdfs:subClassOf ex:Person .\n
         ex:n0 a ex:Student .\n",
    );
    for i in 0..400 {
        ttl += &format!("ex:n{i} owl:sameAs ex:n{} .\n", i + 1);
        ttl += &format!("ex:hub ex:fp ex:m{i} .\n");
    }
    let s = store(&ttl);

    // 1. Mid-run cancellation triggered from the progress callback (NOT pre-set!).
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_cb = cancel.clone();
    let opts = ReasonOptions {
        cancel: Some(cancel.clone()),
        progress: Some(Arc::new(move |frac, _msg| {
            if frac >= 0.1 {
                cancel_cb.store(true, Ordering::Relaxed);
            }
        })),
        ..opts_compressed()
    };
    let err = infer_compressed(s.snapshot(), &Profile::OwlRl, &opts)
        .err()
        .expect("mid-run cancellation must fail");
    assert!(err.to_string().contains("cancelled"), "{err:#}");

    // 2. Mid-scan cancellation during streaming expansion of a completed compressed closure.
    let cancel2 = Arc::new(AtomicBool::new(false));
    let opts2 = ReasonOptions {
        cancel: Some(cancel2.clone()),
        ..opts_compressed()
    };
    let closed = infer_compressed(s.snapshot(), &Profile::OwlRl, &opts2).unwrap();
    assert!(closed.is_compressed());
    let mut seen = 0usize;
    let err2 = closed
        .stream_derived(|_| {
            seen += 1;
            if seen == 50 {
                cancel2.store(true, Ordering::Relaxed);
            }
            Ok(true)
        })
        .expect_err("mid-stream cancellation must fail");
    assert!(err2.to_string().contains("cancelled"), "{err2:#}");
    assert!(seen < 5_000, "stream should stop promptly, saw {seen}");
}

/// P2 #8: Many disjoint small `owl:sameAs` classes scale linearly (O(1) per-union budget
/// reconciliation instead of O(N^2) walking all classes).
#[test]
fn many_disjoint_sameas_pairs_scale_linearly() {
    let n = 2_000usize;
    let mut ttl = String::new();
    for i in 0..n {
        ttl += &format!("ex:a{i} owl:sameAs ex:b{i} .\n");
    }
    let s = store(&ttl);
    let t0 = Instant::now();
    let closed = infer_compressed(s.snapshot(), &Profile::OwlRl, &opts_compressed()).unwrap();
    let elapsed = t0.elapsed();
    assert!(closed.is_compressed());
    assert_eq!(closed.equiv_class_count(), n);
    assert_eq!(closed.equiv_member_count(), 2 * n);
    assert!(
        elapsed.as_secs() < 10,
        "2,000 disjoint sameAs pairs took {elapsed:?}"
    );
    assert!(closed.same_as(&ex_term("a0"), &ex_term("b0")));
    assert!(closed.same_as(&ex_term("a1999"), &ex_term("b1999")));
    assert!(!closed.same_as(&ex_term("a0"), &ex_term("b1")));
}

// ================================================== Sol review r2 regressions ===

/// r2 P1 #1: A mixed constant/variable `owl:sameAs` head (`(ex:a owl:sameAs ?x)`) or a
/// builtin-constrained diagonal head (`notEqual(?x, ex:a) -> (?x owl:sameAs ?x)`) must not
/// widen diagonals to the entire equivalence class.
#[test]
fn mixed_endpoint_and_constrained_diagonal_sameas_head_parity() {
    let same_as = NamedNode::new_unchecked("http://www.w3.org/2002/07/owl#sameAs");
    let ttl = "
        ex:a owl:sameAs ex:b .
        ex:a ex:p ex:o .
    ";

    // 1. Mixed constant/variable endpoint: derives ONLY `ex:a owl:sameAs ex:a`.
    let fixed_end_rules =
        format!("{FIVE_EQ_RULES}\n[fixed-end: (?x ex:p ex:o) -> (ex:a owl:sameAs ?x)]\n");
    assert_custom_rules_parity(&fixed_end_rules, ttl, "fixed-end-mixed-sameas-head");
    let s1 = store(ttl);
    let c1 = infer_compressed(
        s1.snapshot(),
        &Profile::Rules(fixed_end_rules),
        &opts_compressed(),
    )
    .unwrap();
    assert!(
        !c1.is_compressed(),
        "mixed constant/variable sameAs head falls back"
    );
    assert!(
        c1.entails(&Triple::new(ex_iri("a"), same_as.clone(), ex_term("a")))
            .unwrap()
    );
    assert!(
        !c1.entails(&Triple::new(ex_iri("b"), same_as.clone(), ex_term("b")))
            .unwrap(),
        "ex:b owl:sameAs ex:b must not be derived"
    );

    // 2. Variable diagonal head constrained by `notEqual(?x, ex:a)`: derives ONLY
    //    `ex:b owl:sameAs ex:b`.
    let constrained_rules = format!(
        "{FIVE_EQ_RULES}\n[constrained-diag: (?x ex:p ex:o), notEqual(?x, ex:a) -> (?x owl:sameAs ?x)]\n"
    );
    assert_custom_rules_parity(&constrained_rules, ttl, "constrained-diagonal-sameas-head");
    let s2 = store(ttl);
    let c2 = infer_compressed(
        s2.snapshot(),
        &Profile::Rules(constrained_rules),
        &opts_compressed(),
    )
    .unwrap();
    assert!(
        !c2.is_compressed(),
        "constrained diagonal sameAs head falls back"
    );
    assert!(
        !c2.entails(&Triple::new(ex_iri("a"), same_as.clone(), ex_term("a")))
            .unwrap(),
        "ex:a owl:sameAs ex:a must not be derived"
    );
    assert!(
        c2.entails(&Triple::new(ex_iri("b"), same_as, ex_term("b")))
            .unwrap()
    );
}

/// r2 P1 #2: An unfiltered unary equality reader (`(?x owl:sameAs ?y), (?x ex:p ex:o) -> (?x ex:q ?y)`)
/// must not be intercepted into plural-only evaluation and must fire on asserted singleton
/// diagonals (`ex:solo owl:sameAs ex:solo`).
#[test]
fn unfiltered_unary_equality_rule_reads_singleton_diagonal() {
    let rules = format!(
        "{FIVE_EQ_RULES}\n[read-self: (?x owl:sameAs ?y), (?x ex:p ex:o) -> (?x ex:q ?y)]\n"
    );
    let ttl = "
        ex:solo owl:sameAs ex:solo .
        ex:solo ex:p ex:o .
    ";
    assert_custom_rules_parity(&rules, ttl, "unfiltered-unary-eq-singleton-diagonal");
    let s = store(ttl);
    let c = infer_compressed(s.snapshot(), &Profile::Rules(rules), &opts_compressed()).unwrap();
    assert!(
        !c.is_compressed(),
        "unfiltered unary equality rule must fall back rather than skip singleton diagonals"
    );
    assert!(
        c.entails(&Triple::new(ex_iri("solo"), ex_iri("q"), ex_term("solo")))
            .unwrap(),
        "ex:solo ex:q ex:solo must be derived"
    );
}

/// r2 P1 #3: Datatype builtin admission must be independent of textual builtin order so
/// `isDType(?v, ?d), notDType(?v, ?e), equal(?d, ?e)` falls back regardless of where `equal`
/// appears and never derives contradictory conclusions.
#[test]
fn datatype_builtin_admission_is_order_independent() {
    let ttl = r#"
        ex:Code owl:sameAs ex:Other .
        ex:s ex:dt ex:Code ; ex:value "hello"^^ex:Code .
    "#;
    let rules_equal_after = format!(
        "{FIVE_EQ_RULES}
         [correlated: (ex:s ex:dt ?d), (ex:s ex:dt ?e), (ex:s ex:value ?v),
                      isDType(?v, ?d), notDType(?v, ?e), equal(?d, ?e)
                      -> (ex:marker ex:hit ex:yes)]
        "
    );
    let rules_equal_before = format!(
        "{FIVE_EQ_RULES}
         [correlated: (ex:s ex:dt ?d), (ex:s ex:dt ?e), (ex:s ex:value ?v),
                      equal(?d, ?e), isDType(?v, ?d), notDType(?v, ?e)
                      -> (ex:marker ex:hit ex:yes)]
        "
    );
    for (label, rules) in [
        ("equal-after-dtype", rules_equal_after),
        ("equal-before-dtype", rules_equal_before),
    ] {
        assert_custom_rules_parity(&rules, ttl, label);
        let s = store(ttl);
        let c = infer_compressed(s.snapshot(), &Profile::Rules(rules), &opts_compressed()).unwrap();
        assert!(!c.is_compressed(), "{label}: must fall back");
        assert!(
            !c.entails(&Triple::new(
                ex_iri("marker"),
                ex_iri("hit"),
                ex_term("yes")
            ))
            .unwrap(),
            "{label}: contradictory datatype conjunction must not fire"
        );
    }
}

// ================================================== Sol review r3 regressions ===

/// r3 P1: A diagonal `owl:sameAs` head whose endpoint is bound by `listMember(?l, ?x)` must
/// not widen the concrete asserted list element `ex:a` to the rest of its equivalence class.
#[test]
fn list_member_diagonal_sameas_head_falls_back_with_exact_parity() {
    let same_as = NamedNode::new_unchecked("http://www.w3.org/2002/07/owl#sameAs");
    let rules = format!(
        "{FIVE_EQ_RULES}\n[list-diag: (ex:holder ex:list ?l), listMember(?l, ?x) -> (?x owl:sameAs ?x)]\n"
    );
    let ttl = "
        ex:holder ex:list ( ex:a ) .
        ex:a owl:sameAs ex:b .
    ";
    assert_custom_rules_parity(&rules, ttl, "list-member-diagonal-sameas-head");
    let s = store(ttl);
    let c = infer_compressed(s.snapshot(), &Profile::Rules(rules), &opts_compressed()).unwrap();
    assert!(
        !c.is_compressed(),
        "listMember-bound diagonal sameAs head must fall back"
    );
    assert!(
        c.entails(&Triple::new(ex_iri("a"), same_as.clone(), ex_term("a")))
            .unwrap(),
        "ex:a owl:sameAs ex:a must be derived"
    );
    assert!(
        !c.entails(&Triple::new(ex_iri("b"), same_as, ex_term("b")))
            .unwrap(),
        "ex:b owl:sameAs ex:b must not be derived"
    );
}

#[test]
#[ignore = "manual release scaling benchmark: mbx test --release -p sparkles-reasoner --test sameas_compression bench_sameas_clique_scaling -- --ignored --nocapture"]
fn bench_sameas_clique_scaling() {
    let build_clique = |k: usize| {
        let mut ttl = String::from(
            "ex:Student rdfs:subClassOf ex:Person .
             ex:Person rdfs:subClassOf ex:Agent .
             ex:knows a owl:SymmetricProperty .
             ex:n0 a ex:Student .
             ex:n0 ex:knows ex:n1 .\n",
        );
        for i in 0..k.saturating_sub(1) {
            ttl += &format!("ex:n{i} owl:sameAs ex:n{} .\n", i + 1);
        }
        store(&ttl)
    };

    println!(
        "\n{:<6} | {:<14} | {:<14} | {:<14} | {:<12} | {:<12} | {:<12}",
        "k", "uf_time_ms", "uf_peak_kib", "uf_canon_len", "exp_time_ms", "exp_peak_kib", "exp_len"
    );
    println!("{}", "-".repeat(100));
    for &k in &[100usize, 250, 500, 1000, 5000] {
        let s = build_clique(k);
        // Warmup once for k == 100.
        if k == 100 {
            let _ = infer_compressed(s.snapshot(), &Profile::OwlRl, &opts_compressed()).unwrap();
        }
        let t0 = Instant::now();
        let uf = infer_compressed(s.snapshot(), &Profile::OwlRl, &opts_compressed()).unwrap();
        let uf_ms = t0.elapsed().as_secs_f64() * 1000.0;

        // Explicit uncompressed closure (closure_operators: true, same_as_compression: false)
        // for k <= 500 (at k=1000 explicit sameAs + knows blows past 2M triples).
        let (exp_ms, exp_kib, exp_len) = if k <= 500 {
            let t1 = Instant::now();
            let (triples, stats) =
                infer(s.snapshot(), &Profile::OwlRl, &opts_operators_no_uf()).unwrap();
            let ms = t1.elapsed().as_secs_f64() * 1000.0;
            (
                format!("{ms:.2}"),
                format!("{}", stats.peak_bytes / 1024),
                format!("{}", triples.len()),
            )
        } else {
            ("O(k^2) skip".into(), "-".into(), format!("~{}", 2 * k * k))
        };

        println!(
            "{:<6} | {:<14.2} | {:<14} | {:<14} | {:<12} | {:<12} | {:<12}",
            k,
            uf_ms,
            uf.peak_bytes() / 1024,
            uf.canonical_derived_len(),
            exp_ms,
            exp_kib,
            exp_len
        );
    }
}
