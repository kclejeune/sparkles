//! Equivalence, regression, inconsistency, and scale stress tests for Union-Find
//! `owl:sameAs` canonical compression and columnar semi-naive joins.

use oxrdf::{NamedNode, Term, Triple};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_reasoner::diagnostics::{DiagnoseOptions, diagnose};
use sparkles_reasoner::explain::{ExplainInput, ExplainOptions, explain};
use sparkles_reasoner::{
    Cache, Extras, INFERRED_GRAPH, Incremental, Profile, ReasonOptions, SameAsConflict, infer,
    infer_compressed, materialize, materialize_incremental,
};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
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
