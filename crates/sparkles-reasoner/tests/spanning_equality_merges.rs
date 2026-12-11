//! Parity, determinism, scaling, budget-refusal, cancellation, explanation, witness,
//! and incremental-DRed tests for Rank #2-RL spanning-forest equality merges
//! (`prp-fp`, `prp-ifp`, `cls-maxc2`, `cls-maxqc3`, `cls-maxqc4`, `prp-key`).

use oxrdf::{NamedNode, Term, Triple};
use sparkles_core::index::Perm;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_reasoner::explain::{ExplainInput, ExplainOptions, Explained, explain};
use sparkles_reasoner::{
    Cache, Extras, INFERRED_GRAPH, Incremental, MemoryLimitExceeded, Method, Profile,
    ReasonOptions, ReasoningPool, infer, infer_compressed, materialize, materialize_incremental,
};
use std::collections::BTreeSet;
use std::fmt::Write;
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

/// Comprehensive OWL 2 RL ontology exercising all six equality-generating rule families,
/// multi-property keys (1..=4 properties), repeated key properties, multi-valued key
/// properties, existing `owl:sameAs` cascading merges, literal-value canonicalization,
/// qualified/unqualified maxCardinality 1 restrictions, and cyclic/shared-tail lists.
const FULL_EQUALITY_PARITY_TTL: &str = r#"
    # 1. prp-fp (multiple hubs, literals skipped by notLiteral, subproperty inheritance)
    ex:fp1 a owl:FunctionalProperty .
    ex:fpSub rdfs:subPropertyOf ex:fp1 .
    ex:hub1 ex:fp1 ex:a1 , ex:a2 , ex:a3 , ex:a4 , "lit-ignored" .
    ex:hub2 ex:fpSub ex:b1 , ex:b2 , ex:b3 .
    ex:a2 ex:tag ex:tagA .

    # 2. prp-ifp (shared URI object, canonicalized literal values via dt-eq-ifp)
    ex:ifp1 a owl:InverseFunctionalProperty .
    ex:s1 ex:ifp1 ex:token1 .
    ex:s2 ex:ifp1 ex:token1 .
    ex:s3 ex:ifp1 ex:token1 .
    ex:s4 ex:ifp1 "01"^^xsd:integer .
    ex:s5 ex:ifp1 "1"^^xsd:integer .
    ex:s6 ex:ifp1 "1.0"^^xsd:decimal .

    # 3. cls-maxc2 (multiple restrictions on same property, integer & decimal 1, literals skipped)
    ex:MaxC_A owl:maxCardinality "1"^^xsd:nonNegativeInteger ; owl:onProperty ex:boss .
    ex:MaxC_B owl:maxCardinality "1.0"^^xsd:decimal ; owl:onProperty ex:boss .
    ex:u1 a ex:MaxC_A ; ex:boss ex:boss1 , ex:boss2 , ex:boss3 , "skip-lit" .
    ex:u2 a ex:MaxC_B ; ex:boss ex:boss3 , ex:boss4 .
    # u3 is NOT an instance of MaxC_A/B so its bosses must NOT merge
    ex:u3 ex:boss ex:otherBoss1 , ex:otherBoss2 .

    # 4. cls-maxqc3 (qualified class + late rdf:type derivation unlocking merge)
    ex:MaxQC3 owl:maxQualifiedCardinality 1 ; owl:onProperty ex:advisor ; owl:onClass ex:Senior .
    ex:SubSenior rdfs:subClassOf ex:Senior .
    ex:stu1 a ex:MaxQC3 ; ex:advisor ex:adv1 , ex:adv2 , ex:adv3 , ex:advJunior .
    ex:adv1 a ex:Senior .
    ex:adv2 a ex:SubSenior .
    ex:adv3 a ex:Senior .
    ex:advJunior a ex:Junior .

    # 5. cls-maxqc4 (onClass owl:Thing -> merges untyped individuals, skips literals)
    ex:MaxQC4 owl:maxQualifiedCardinality 1 ; owl:onProperty ex:lead ; owl:onClass owl:Thing .
    ex:team1 a ex:MaxQC4 ; ex:lead ex:lead1 , ex:lead2 , ex:lead3 , "lit-lead" .

    # 6. prp-key (1, 2, 3, 4 properties + repeated property + multi-valued property + cyclic list)
    ex:K1 owl:hasKey ( ex:k1 ) .
    ex:K2 owl:hasKey ( ex:k1 ex:k2 ) .
    ex:K3 owl:hasKey ( ex:k1 ex:k2 ex:k3 ) .
    ex:K4 owl:hasKey ( ex:k1 ex:k2 ex:k3 ex:k4 ) .
    ex:KRep owl:hasKey ( ex:kr1 ex:kr1 ex:kr2 ) .
    ex:KCyc owl:hasKey _:cyc0 .
    _:cyc0 rdf:first ex:kc1 ; rdf:rest _:cyc1 .
    _:cyc1 rdf:first ex:kc2 ; rdf:rest _:cyc0 .

    # K1 with 4 members + existing sameAs cascading into fp1
    ex:k1a a ex:K1 ; ex:k1 "id-42" ; ex:fp1 ex:casc1 .
    ex:k1b a ex:K1 ; ex:k1 "id-42" ; ex:fp1 ex:casc2 .
    ex:k1c a ex:K1 ; ex:k1 "id-42" .
    ex:k1d a ex:K1 ; ex:k1 "id-42" .
    ex:k1other a ex:K1 ; ex:k1 "id-99" .

    # K2 with multi-valued key properties (x overlaps y on (v2, w1) and y overlaps z on (v2, w1))
    ex:k2x a ex:K2 ; ex:k1 ex:v1 , ex:v2 ; ex:k2 ex:w1 , ex:w2 .
    ex:k2y a ex:K2 ; ex:k1 ex:v2 ; ex:k2 ex:w1 .
    ex:k2z a ex:K2 ; ex:k1 ex:v2 , ex:v3 ; ex:k2 ex:w1 .
    ex:k2miss a ex:K2 ; ex:k1 ex:v1 ; ex:k2 ex:w3 .

    # K3 (3-property key) with 4 members + partial match excluded
    ex:k3a a ex:K3 ; ex:k1 ex:m1 ; ex:k2 ex:m2 ; ex:k3 ex:m3 .
    ex:k3b a ex:K3 ; ex:k1 ex:m1 ; ex:k2 ex:m2 ; ex:k3 ex:m3 .
    ex:k3c a ex:K3 ; ex:k1 ex:m1 ; ex:k2 ex:m2 ; ex:k3 ex:m3 .
    ex:k3d a ex:K3 ; ex:k1 ex:m1 ; ex:k2 ex:m2 ; ex:k3 ex:m3 .
    ex:k3miss a ex:K3 ; ex:k1 ex:m1 ; ex:k2 ex:m2 ; ex:k3 ex:m999 .

    # K4 (4-property key) unlocked by late sameAs merge (ex:casc1 sameAs ex:casc2)
    ex:k4a a ex:K4 ; ex:k1 ex:q1 ; ex:k2 ex:q2 ; ex:k3 ex:q3 ; ex:k4 ex:casc1 .
    ex:k4b a ex:K4 ; ex:k1 ex:q1 ; ex:k2 ex:q2 ; ex:k3 ex:q3 ; ex:k4 ex:casc2 .
    ex:k4c a ex:K4 ; ex:k1 ex:q1 ; ex:k2 ex:q2 ; ex:k3 ex:q3 ; ex:k4 ex:casc1 .

    # Repeated key property in list
    ex:rep1 a ex:KRep ; ex:kr1 ex:rv1 ; ex:kr2 ex:rv2 .
    ex:rep2 a ex:KRep ; ex:kr1 ex:rv1 ; ex:kr2 ex:rv2 .
    ex:repMiss a ex:KRep ; ex:kr1 ex:rv1 ; ex:kr2 ex:rv9 .

    # Cyclic key list must derive nothing
    ex:cy1 a ex:KCyc ; ex:kc1 ex:cv1 ; ex:kc2 ex:cv2 .
    ex:cy2 a ex:KCyc ; ex:kc1 ex:cv1 ; ex:kc2 ex:cv2 .

    # Existing owl:sameAs joining two buckets
    ex:a4 owl:sameAs ex:b1 .
"#;

#[test]
fn exact_closure_parity_across_all_six_equality_rule_families() {
    let s = store(FULL_EQUALITY_PARITY_TTL);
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
        "spanning-forest compressed closure differs from all-pairs explicit baseline"
    );
    assert_eq!(
        set_no_uf, set_explicit,
        "spanning-forest uncompressed closure differs from all-pairs explicit baseline"
    );
    assert_eq!(
        set_streamed, set_explicit,
        "CompressedClosure::expand_derived differs from all-pairs explicit baseline"
    );
    assert_eq!(
        streamed.len(),
        set_streamed.len(),
        "duplicate triples in expand_derived"
    );
    assert!(compressed.is_compressed());

    // Spot-check key positive & negative entailments across all 6 rule families.
    assert!(compressed.same_as(&ex_term("a1"), &ex_term("b3")));
    assert!(compressed.same_as(&ex_term("s1"), &ex_term("s3")));
    assert!(compressed.same_as(&ex_term("s4"), &ex_term("s6")));
    assert!(compressed.same_as(&ex_term("boss1"), &ex_term("boss4")));
    assert!(!compressed.same_as(&ex_term("otherBoss1"), &ex_term("otherBoss2")));
    assert!(compressed.same_as(&ex_term("adv1"), &ex_term("adv3")));
    assert!(!compressed.same_as(&ex_term("adv1"), &ex_term("advJunior")));
    assert!(compressed.same_as(&ex_term("lead1"), &ex_term("lead3")));
    assert!(compressed.same_as(&ex_term("k1a"), &ex_term("k1d")));
    assert!(!compressed.same_as(&ex_term("k1a"), &ex_term("k1other")));
    assert!(compressed.same_as(&ex_term("casc1"), &ex_term("casc2")));
    assert!(compressed.same_as(&ex_term("k2x"), &ex_term("k2z")));
    assert!(!compressed.same_as(&ex_term("k2x"), &ex_term("k2miss")));
    assert!(compressed.same_as(&ex_term("k3a"), &ex_term("k3d")));
    assert!(!compressed.same_as(&ex_term("k3a"), &ex_term("k3miss")));
    assert!(compressed.same_as(&ex_term("k4a"), &ex_term("k4b")));
    assert!(compressed.same_as(&ex_term("k4b"), &ex_term("k4c")));
    assert!(compressed.same_as(&ex_term("rep1"), &ex_term("rep2")));
    assert!(!compressed.same_as(&ex_term("rep1"), &ex_term("repMiss")));
    assert!(!compressed.same_as(&ex_term("cy1"), &ex_term("cy2")));

    for t in &explicit {
        assert!(
            compressed.entails(t).unwrap(),
            "CompressedClosure::entails missed {t}"
        );
    }
}

#[test]
fn determinism_across_1_4_16_threads() {
    let s = store(FULL_EQUALITY_PARITY_TTL);
    let mut baseline_compressed: Option<(usize, Vec<String>)> = None;
    let mut baseline_uncompressed: Option<Vec<String>> = None;

    for threads in [1usize, 4, 16] {
        let pool = Arc::new(ReasoningPool::new(threads).unwrap());
        let opts_c = ReasonOptions {
            pool: Some(pool.clone()),
            ..opts_compressed()
        };
        let closed = infer_compressed(s.snapshot(), &Profile::OwlRl, &opts_c).unwrap();
        let classes = closed.equiv_class_count();
        let streamed: Vec<String> = closed
            .expand_derived()
            .unwrap()
            .into_iter()
            .map(|t| t.to_string())
            .collect();
        if let Some((prev_classes, prev_streamed)) = &baseline_compressed {
            assert_eq!(
                classes, *prev_classes,
                "class count diverged at {threads} threads"
            );
            assert_eq!(
                &streamed, prev_streamed,
                "compressed expansion order diverged at {threads} threads"
            );
        } else {
            baseline_compressed = Some((classes, streamed));
        }

        let opts_u = ReasonOptions {
            pool: Some(pool),
            ..opts_operators_no_uf()
        };
        let (derived, _) = infer(s.snapshot(), &Profile::OwlRl, &opts_u).unwrap();
        let out: Vec<String> = derived.into_iter().map(|t| t.to_string()).collect();
        if let Some(prev) = &baseline_uncompressed {
            assert_eq!(
                &out, prev,
                "uncompressed derivation order diverged at {threads} threads"
            );
        } else {
            baseline_uncompressed = Some(out);
        }
    }
}

#[test]
fn large_bucket_5000_scaling_under_tight_memory_cap() {
    let k = 5_000usize;
    // 24 MiB cap: O(k^2) all-pairs emits 25M edges (~1.4 GiB) and would immediately OOM/refuse,
    // while O(k) spanning-forest emits 4,999 edges (~3-5 MiB total peak including OWL-RL rules).
    let tight_cap = 24 * 1024 * 1024;
    let opts = ReasonOptions {
        max_memory: Some(tight_cap),
        ..opts_compressed()
    };

    // 1. prp-fp: 5,000 values on one hub
    let mut fp_ttl = String::from("ex:fp a owl:FunctionalProperty .\nex:hub ex:fp ex:v0");
    for i in 1..k {
        write!(&mut fp_ttl, " , ex:v{i}").unwrap();
    }
    fp_ttl.push_str(" .\n");
    let s_fp = store(&fp_ttl);
    let t0 = Instant::now();
    let c_fp = infer_compressed(s_fp.snapshot(), &Profile::OwlRl, &opts).unwrap();
    let fp_ms = t0.elapsed().as_millis();
    assert!(c_fp.is_compressed());
    assert_eq!(c_fp.equiv_class_count(), 1);
    assert!(c_fp.same_as(&ex_term("v0"), &ex_term(&format!("v{}", k - 1))));
    assert!(
        (c_fp.peak_bytes() as usize) < tight_cap,
        "prp-fp peak {} exceeded cap {tight_cap}",
        c_fp.peak_bytes()
    );

    // 2. prp-ifp: 5,000 subjects sharing one inverse-functional value
    let mut ifp_ttl = String::from("ex:ifp a owl:InverseFunctionalProperty .\n");
    for i in 0..k {
        writeln!(&mut ifp_ttl, "ex:s{i} ex:ifp ex:sharedVal .").unwrap();
    }
    let s_ifp = store(&ifp_ttl);
    let t0 = Instant::now();
    let c_ifp = infer_compressed(s_ifp.snapshot(), &Profile::OwlRl, &opts).unwrap();
    let ifp_ms = t0.elapsed().as_millis();
    assert!(c_ifp.is_compressed());
    assert_eq!(c_ifp.equiv_class_count(), 1);
    assert!(c_ifp.same_as(&ex_term("s0"), &ex_term(&format!("s{}", k - 1))));

    // 3. prp-key-1: 5,000 individuals sharing a 1-property HasKey
    let mut key1_ttl = String::from("ex:Person owl:hasKey ( ex:ssn ) .\n");
    for i in 0..k {
        writeln!(&mut key1_ttl, "ex:p{i} a ex:Person ; ex:ssn \"same-ssn\" .").unwrap();
    }
    let s_key1 = store(&key1_ttl);
    let t0 = Instant::now();
    let c_key1 = infer_compressed(s_key1.snapshot(), &Profile::OwlRl, &opts).unwrap();
    let key1_ms = t0.elapsed().as_millis();
    assert!(c_key1.is_compressed());
    assert_eq!(c_key1.equiv_class_count(), 1);
    assert!(c_key1.same_as(&ex_term("p0"), &ex_term(&format!("p{}", k - 1))));

    // 4. prp-key-3+: 5,000 individuals sharing a 3-property HasKey (proves zero O(k^2) keyAgree!)
    let mut key3_ttl = String::from("ex:Record owl:hasKey ( ex:k1 ex:k2 ex:k3 ) .\n");
    for i in 0..k {
        writeln!(
            &mut key3_ttl,
            "ex:r{i} a ex:Record ; ex:k1 ex:kv1 ; ex:k2 ex:kv2 ; ex:k3 ex:kv3 ."
        )
        .unwrap();
    }
    let s_key3 = store(&key3_ttl);
    let t0 = Instant::now();
    let c_key3 = infer_compressed(s_key3.snapshot(), &Profile::OwlRl, &opts).unwrap();
    let key3_ms = t0.elapsed().as_millis();
    assert!(c_key3.is_compressed());
    assert_eq!(c_key3.equiv_class_count(), 1);
    assert!(c_key3.same_as(&ex_term("r0"), &ex_term(&format!("r{}", k - 1))));

    // 5. cls-maxc2 / cls-maxqc3 / cls-maxqc4: 5,000 values on one restricted subject
    let mut maxc_ttl = String::from(
        "ex:R1 owl:maxCardinality 1 ; owl:onProperty ex:p1 .\n\
         ex:R2 owl:maxQualifiedCardinality 1 ; owl:onProperty ex:p2 ; owl:onClass ex:Q .\n\
         ex:R3 owl:maxQualifiedCardinality 1 ; owl:onProperty ex:p3 ; owl:onClass owl:Thing .\n\
         ex:u1 a ex:R1 .\n\
         ex:u2 a ex:R2 .\n\
         ex:u3 a ex:R3 .\n",
    );
    write!(&mut maxc_ttl, "ex:u1 ex:p1 ex:m0").unwrap();
    for i in 1..k {
        write!(&mut maxc_ttl, " , ex:m{i}").unwrap();
    }
    maxc_ttl.push_str(" .\n");
    write!(&mut maxc_ttl, "ex:u3 ex:p3 ex:t0").unwrap();
    for i in 1..k {
        write!(&mut maxc_ttl, " , ex:t{i}").unwrap();
    }
    maxc_ttl.push_str(" .\n");
    for i in 0..1_000 {
        writeln!(&mut maxc_ttl, "ex:u2 ex:p2 ex:q{i} . ex:q{i} a ex:Q .").unwrap();
    }
    let s_maxc = store(&maxc_ttl);
    let t0 = Instant::now();
    let c_maxc = infer_compressed(s_maxc.snapshot(), &Profile::OwlRl, &opts).unwrap();
    let maxc_ms = t0.elapsed().as_millis();
    assert!(c_maxc.is_compressed());
    assert_eq!(c_maxc.equiv_class_count(), 3);
    assert!(c_maxc.same_as(&ex_term("m0"), &ex_term(&format!("m{}", k - 1))));
    assert!(c_maxc.same_as(&ex_term("t0"), &ex_term(&format!("t{}", k - 1))));
    assert!(c_maxc.same_as(&ex_term("q0"), &ex_term("q999")));

    eprintln!(
        "5k spanning-forest scaling: fp={fp_ms}ms ({} KiB), ifp={ifp_ms}ms ({} KiB), \
         key1={key1_ms}ms ({} KiB), key3={key3_ms}ms ({} KiB), maxc={maxc_ms}ms ({} KiB)",
        c_fp.peak_bytes() / 1024,
        c_ifp.peak_bytes() / 1024,
        c_key1.peak_bytes() / 1024,
        c_key3.peak_bytes() / 1024,
        c_maxc.peak_bytes() / 1024,
    );
}

#[test]
fn tight_budget_refuses_spanning_equality_buffers_cleanly() {
    let base = store(
        "ex:Person owl:hasKey ( ex:k1 ex:k2 ex:k3 ) . ex:p0 a ex:Person ; ex:k1 ex:a ; ex:k2 ex:b ; ex:k3 ex:c .",
    );
    let base_closed =
        infer_compressed(base.snapshot(), &Profile::OwlRl, &opts_compressed()).unwrap();

    let n = 15_000usize;
    let mut ttl = String::from("ex:Person owl:hasKey ( ex:k1 ex:k2 ex:k3 ) .\n");
    for i in 0..n {
        writeln!(
            &mut ttl,
            "ex:p{i} a ex:Person ; ex:k1 ex:a ; ex:k2 ex:b ; ex:k3 ex:c ."
        )
        .unwrap();
    }
    let s = store(&ttl);
    let full = infer_compressed(s.snapshot(), &Profile::OwlRl, &opts_compressed()).unwrap();
    assert_eq!(full.equiv_class_count(), 1);
    assert!(
        full.peak_bytes() > base_closed.peak_bytes() + 512 * 1024,
        "expected measurable O(k) peak growth: base={} full={}",
        base_closed.peak_bytes(),
        full.peak_bytes()
    );

    let tight_cap = ((base_closed.peak_bytes() + full.peak_bytes()) / 2) as usize;
    let err = infer_compressed(
        s.snapshot(),
        &Profile::OwlRl,
        &ReasonOptions {
            max_memory: Some(tight_cap),
            ..opts_compressed()
        },
    )
    .err()
    .expect("tight cap must refuse spanning equality merge");
    assert!(
        err.downcast_ref::<MemoryLimitExceeded>().is_some(),
        "expected MemoryLimitExceeded, got {err:#}"
    );
}

#[test]
fn mid_scan_cancellation_stops_spanning_equality_promptly() {
    let n = 4_000usize;
    let mut ttl = String::from(
        "ex:fp a owl:FunctionalProperty .\n\
         ex:Person owl:hasKey ( ex:k1 ex:k2 ) .\n",
    );
    write!(&mut ttl, "ex:hub ex:fp ex:v0").unwrap();
    for i in 1..n {
        write!(&mut ttl, " , ex:v{i}").unwrap();
    }
    ttl.push_str(" .\n");
    for i in 0..n {
        writeln!(&mut ttl, "ex:p{i} a ex:Person ; ex:k1 ex:a ; ex:k2 ex:b .").unwrap();
    }
    let s = store(&ttl);

    // 1. Mid-run cancellation flipped from progress callback right before iteration 1 scans.
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_cb = cancel.clone();
    let opts = ReasonOptions {
        cancel: Some(cancel),
        progress: Some(Arc::new(move |frac, _| {
            if frac >= 0.1 {
                cancel_cb.store(true, Ordering::Relaxed);
            }
        })),
        ..opts_compressed()
    };
    let err = infer_compressed(s.snapshot(), &Profile::OwlRl, &opts)
        .err()
        .expect("cancelled spanning equality run must fail");
    assert!(
        err.to_string().contains("cancelled"),
        "unexpected error: {err:#}"
    );
}

#[test]
fn incremental_dred_explanation_and_witness_parity_including_3_key_warm_cache() {
    let rdf_type = NamedNode::new_unchecked("http://www.w3.org/1999/02/22-rdf-syntax-ns#type");
    let same_as = NamedNode::new_unchecked("http://www.w3.org/2002/07/owl#sameAs");

    // 1. Warm-cache incremental 3-property key lifecycle starting with `EquivTable::is_empty()`:
    //    Step 1: a and b share (k1, k2) only -> zero sameAs derived -> warm cache has no keyAgree.
    //    Step 2: insert a k3 v3 & b k3 v3 -> incremental refresh populates keyAgree -> derives a sameAs b.
    //    Step 3: insert a k3 v3_alt & b k3 v3_alt (second proof).
    //    Step 4: pure deletion of a k3 v3 -> a sameAs b MUST survive!
    //    Step 5: pure deletion of a k3 v3_alt -> a sameAs b MUST retract!
    let s = store(
        "ex:K3 owl:hasKey ( ex:k1 ex:k2 ex:k3 ) .\n\
         ex:a a ex:K3 ; ex:k1 ex:v1 ; ex:k2 ex:v2 .\n\
         ex:b a ex:K3 ; ex:k1 ex:v1 ; ex:k2 ex:v2 .\n\
         ex:fp a owl:FunctionalProperty .\n\
         ex:hub ex:fp ex:f1 .\n",
    );
    let cache = Cache::default();
    let run_inc = |since: Option<u64>| {
        materialize_incremental(
            &s,
            &Profile::OwlRl,
            &Extras::default(),
            Incremental {
                since,
                cache: Some(&cache),
            },
            &opts_compressed(),
        )
        .unwrap()
    };
    let delete_triples = |ts: &[Triple]| {
        let mut txn = s.write();
        let mut labels = Default::default();
        for t in ts {
            let q = oxrdf::Quad::new(
                t.subject.clone(),
                t.predicate.clone(),
                t.object.clone(),
                oxrdf::GraphName::DefaultGraph,
            );
            let q = txn.encode_quad(&q, &mut labels).unwrap();
            txn.delete(q).unwrap();
        }
        txn.commit().unwrap();
    };
    let assert_matches_full = |label: &str| {
        let (full, _) = infer(s.snapshot(), &Profile::OwlRl, &opts_explicit()).unwrap();
        let expected: BTreeSet<String> = full.iter().map(ToString::to_string).collect();
        let snap = s.snapshot();
        let inf_g = snap
            .lookup_iri(INFERRED_GRAPH)
            .expect("inferred graph must exist");
        let actual: BTreeSet<String> = snap
            .scan_keys(Perm::Gspo, &[inf_g.0])
            .unwrap()
            .iter()
            .map(|k| {
                let q = snap.quad_to_terms(&Perm::Gspo.to_quad(k)).unwrap();
                Triple::new(q.subject, q.predicate, q.object).to_string()
            })
            .collect();
        assert_eq!(actual, expected, "{label}: incremental closure diverged");
    };

    let r1 = run_inc(None);
    assert_matches_full("step 1 (empty equiv 3-key)");
    let mut seq = r1.receipt.unwrap().commit.seq;

    // Step 2: insert k3 values + second fp value
    s.load(&[Source::from_bytes(
        format!("{PREFIXES}ex:a ex:k3 ex:v3 . ex:b ex:k3 ex:v3 . ex:hub ex:fp ex:f2 .\n")
            .into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let r2 = run_inc(Some(seq));
    assert_eq!(r2.method, Method::Incremental, "{:?}", r2.fallback);
    assert_matches_full("step 2 (insert k3 + fp)");
    seq = r2.receipt.unwrap().commit.seq;

    // Step 3: add alternate k3 value (second proof)
    s.load(&[Source::from_bytes(
        format!("{PREFIXES}ex:a ex:k3 ex:v3_alt . ex:b ex:k3 ex:v3_alt .\n").into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let r3 = run_inc(Some(seq));
    assert_eq!(r3.method, Method::Incremental, "{:?}", r3.fallback);
    assert_matches_full("step 3 (second k3 proof)");
    seq = r3.receipt.unwrap().commit.seq;

    // Step 4: pure deletion of first k3 value -> a sameAs b must survive
    delete_triples(&[Triple::new(ex_iri("a"), ex_iri("k3"), ex_term("v3"))]);
    let r4 = run_inc(Some(seq));
    assert_eq!(r4.method, Method::Incremental, "{:?}", r4.fallback);
    assert_matches_full("step 4 (pure deletion keeping alt proof)");
    seq = r4.receipt.unwrap().commit.seq;

    // Step 5: pure deletion of alt k3 value -> a sameAs b must retract
    delete_triples(&[Triple::new(ex_iri("a"), ex_iri("k3"), ex_term("v3_alt"))]);
    let r5 = run_inc(Some(seq));
    assert_eq!(r5.method, Method::Incremental, "{:?}", r5.fallback);
    assert_matches_full("step 5 (pure deletion retracting a sameAs b)");

    // 2. Explanation & witness parity over all 6 rule families materialized with spanning merges.
    let s2 = store(FULL_EQUALITY_PARITY_TTL);
    materialize(&s2, &Profile::OwlRl, &opts_compressed()).unwrap();
    let snap2 = s2.snapshot();
    let inf_id = snap2.lookup_iri(INFERRED_GRAPH);
    let default_g = sparkles_core::id::Id::DEFAULT_GRAPH;
    for (s_name, o_name) in [
        ("a1", "a3"),
        ("s1", "s3"),
        ("boss1", "boss3"),
        ("adv1", "adv3"),
        ("lead1", "lead3"),
        ("k1a", "k1d"),
        ("k3a", "k3d"),
    ] {
        let target = [
            ex_term(s_name),
            Term::NamedNode(same_as.clone()),
            ex_term(o_name),
        ];
        let explained = explain(
            &ExplainInput {
                snap: snap2.clone(),
                profile: &Profile::OwlRl,
                extras: &Extras::default(),
                inputs: &[default_g],
                inferred: inf_id,
            },
            &target,
            &ExplainOptions::default(),
        )
        .unwrap();
        match explained {
            Explained::Found { trees, .. } => {
                assert!(
                    !trees.is_empty(),
                    "expected explanation tree for ({s_name} owl:sameAs {o_name})"
                );
            }
            other => panic!(
                "expected Found explanation for ({s_name} owl:sameAs {o_name}), got {other:?}"
            ),
        }
    }

    // 3. Witness parity: witnesses built on compressed spanning-forest closure match explicit.
    let w_cache_c = Cache::default();
    let w_cache_e = Cache::default();
    let s_wc = store(
        "ex:fp a owl:FunctionalProperty .\n\
         ex:hub ex:fp ex:v1 , ex:v2 , ex:v3 .\n\
         ex:K3 owl:hasKey ( ex:k1 ex:k2 ex:k3 ) .\n\
         ex:a a ex:K3 ; ex:k1 ex:x ; ex:k2 ex:y ; ex:k3 ex:z .\n\
         ex:b a ex:K3 ; ex:k1 ex:x ; ex:k2 ex:y ; ex:k3 ex:z .\n",
    );
    let s_we = store(
        "ex:fp a owl:FunctionalProperty .\n\
         ex:hub ex:fp ex:v1 , ex:v2 , ex:v3 .\n\
         ex:K3 owl:hasKey ( ex:k1 ex:k2 ex:k3 ) .\n\
         ex:a a ex:K3 ; ex:k1 ex:x ; ex:k2 ex:y ; ex:k3 ex:z .\n\
         ex:b a ex:K3 ; ex:k1 ex:x ; ex:k2 ex:y ; ex:k3 ex:z .\n",
    );
    materialize_incremental(
        &s_wc,
        &Profile::OwlRl,
        &Extras::default(),
        Incremental {
            since: None,
            cache: Some(&w_cache_c),
        },
        &ReasonOptions {
            witnesses: Some(8),
            ..opts_compressed()
        },
    )
    .unwrap();
    materialize_incremental(
        &s_we,
        &Profile::OwlRl,
        &Extras::default(),
        Incremental {
            since: None,
            cache: Some(&w_cache_e),
        },
        &ReasonOptions {
            witnesses: Some(8),
            ..opts_explicit()
        },
    )
    .unwrap();
    let _ = rdf_type;
    for target in [
        Triple::new(ex_iri("v1"), same_as.clone(), ex_term("v3")),
        Triple::new(ex_iri("a"), same_as, ex_term("b")),
    ] {
        let wc = w_cache_c.witnesses(&target).expect("compressed witness");
        let we = w_cache_e.witnesses(&target).expect("explicit witness");
        let mut a = wc.annotation.witnesses.clone();
        let mut b = we.annotation.witnesses.clone();
        a.sort();
        b.sort();
        assert_eq!(a, b, "witness mismatch for {target}");
        assert_eq!(wc.annotation.truncated, we.annotation.truncated);
    }
}
