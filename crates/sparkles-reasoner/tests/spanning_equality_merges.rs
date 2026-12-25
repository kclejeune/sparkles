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
    assert!(compressed.same_as(&ex_term("a1"), &ex_term("b3")).unwrap());
    assert!(compressed.same_as(&ex_term("s1"), &ex_term("s3")).unwrap());
    assert!(compressed.same_as(&ex_term("s4"), &ex_term("s6")).unwrap());
    assert!(
        compressed
            .same_as(&ex_term("boss1"), &ex_term("boss4"))
            .unwrap()
    );
    assert!(
        !compressed
            .same_as(&ex_term("otherBoss1"), &ex_term("otherBoss2"))
            .unwrap()
    );
    assert!(
        compressed
            .same_as(&ex_term("adv1"), &ex_term("adv3"))
            .unwrap()
    );
    assert!(
        !compressed
            .same_as(&ex_term("adv1"), &ex_term("advJunior"))
            .unwrap()
    );
    assert!(
        compressed
            .same_as(&ex_term("lead1"), &ex_term("lead3"))
            .unwrap()
    );
    assert!(
        compressed
            .same_as(&ex_term("k1a"), &ex_term("k1d"))
            .unwrap()
    );
    assert!(
        !compressed
            .same_as(&ex_term("k1a"), &ex_term("k1other"))
            .unwrap()
    );
    assert!(
        compressed
            .same_as(&ex_term("casc1"), &ex_term("casc2"))
            .unwrap()
    );
    assert!(
        compressed
            .same_as(&ex_term("k2x"), &ex_term("k2z"))
            .unwrap()
    );
    assert!(
        !compressed
            .same_as(&ex_term("k2x"), &ex_term("k2miss"))
            .unwrap()
    );
    assert!(
        compressed
            .same_as(&ex_term("k3a"), &ex_term("k3d"))
            .unwrap()
    );
    assert!(
        !compressed
            .same_as(&ex_term("k3a"), &ex_term("k3miss"))
            .unwrap()
    );
    assert!(
        compressed
            .same_as(&ex_term("k4a"), &ex_term("k4b"))
            .unwrap()
    );
    assert!(
        compressed
            .same_as(&ex_term("k4b"), &ex_term("k4c"))
            .unwrap()
    );
    assert!(
        compressed
            .same_as(&ex_term("rep1"), &ex_term("rep2"))
            .unwrap()
    );
    assert!(
        !compressed
            .same_as(&ex_term("rep1"), &ex_term("repMiss"))
            .unwrap()
    );
    assert!(
        !compressed
            .same_as(&ex_term("cy1"), &ex_term("cy2"))
            .unwrap()
    );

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
    assert!(
        c_fp.same_as(&ex_term("v0"), &ex_term(&format!("v{}", k - 1)))
            .unwrap()
    );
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
    assert!(
        c_ifp
            .same_as(&ex_term("s0"), &ex_term(&format!("s{}", k - 1)))
            .unwrap()
    );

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
    assert!(
        c_key1
            .same_as(&ex_term("p0"), &ex_term(&format!("p{}", k - 1)))
            .unwrap()
    );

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
    assert!(
        c_key3
            .same_as(&ex_term("r0"), &ex_term(&format!("r{}", k - 1)))
            .unwrap()
    );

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
    assert!(
        c_maxc
            .same_as(&ex_term("m0"), &ex_term(&format!("m{}", k - 1)))
            .unwrap()
    );
    assert!(
        c_maxc
            .same_as(&ex_term("t0"), &ex_term(&format!("t{}", k - 1)))
            .unwrap()
    );
    assert!(c_maxc.same_as(&ex_term("q0"), &ex_term("q999")).unwrap());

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
    use std::sync::Mutex;

    // 1. Mid-scan cancellation inside `eval_max_card`'s restriction-membership loop:
    //    Build 2,000 maxCardinality-1 restrictions on `ex:p` and 2,000 untyped subjects
    //    with `(u, ex:p, v)` triples (~4M restriction membership checks if uncancelled).
    //    Do NOT cancel synchronously in the progress callback (which fires before iteration 0
    //    scans); instead spawn a thread once iteration 1 starts so cancellation flips while
    //    `eval_max_card` is actively scanning inside `subject_in_restrictions`.
    let n_rest = 2_000usize;
    let n_subj = 2_000usize;
    let mut ttl = String::new();
    for i in 0..n_rest {
        writeln!(
            &mut ttl,
            "ex:R{i} owl:maxCardinality 1 ; owl:onProperty ex:p ."
        )
        .unwrap();
    }
    for j in 0..n_subj {
        writeln!(&mut ttl, "ex:u{j} ex:p ex:v{j}a , ex:v{j}b .").unwrap();
    }
    let s = store(&ttl);
    let cancel = Arc::new(AtomicBool::new(false));
    let spawned = Arc::new(AtomicBool::new(false));
    let handle: Arc<Mutex<Option<std::thread::JoinHandle<()>>>> = Arc::new(Mutex::new(None));
    let cancel_cb = cancel.clone();
    let spawned_cb = spawned.clone();
    let handle_cb = handle.clone();
    let opts = ReasonOptions {
        cancel: Some(cancel.clone()),
        progress: Some(Arc::new(move |frac, _| {
            if frac >= 0.1 && !spawned_cb.swap(true, Ordering::Relaxed) {
                let c = cancel_cb.clone();
                let jh = std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    c.store(true, Ordering::Relaxed);
                });
                *handle_cb.lock().unwrap() = Some(jh);
            }
        })),
        ..opts_compressed()
    };
    let res = infer_compressed(s.snapshot(), &Profile::OwlRl, &opts);
    if let Some(jh) = handle.lock().unwrap().take() {
        jh.join().unwrap();
    }
    let err = res
        .err()
        .expect("mid-scan cancelled maxCardinality run must fail");
    assert!(
        err.to_string().contains("cancelled"),
        "unexpected error: {err:#}"
    );

    // 2. Mid-scan cancellation inside the literal-anchor drain (`BucketAnchor::feed`):
    //    4,000 distinct lexical forms of `1`^^xsd:integer plus `2`^^xsd:integer and `02`^^xsd:integer
    //    under a custom rule set without `notLiteral`. Cancellation fires via a background
    //    thread spawned after iteration 1 starts.
    let mut lit_ttl =
        String::from("ex:fp a owl:FunctionalProperty .\nex:hub ex:fp \"1\"^^xsd:integer");
    for i in 1..4_000usize {
        write!(&mut lit_ttl, " , \"{}1\"^^xsd:integer", "0".repeat(i)).unwrap();
    }
    lit_ttl.push_str(" , \"2\"^^xsd:integer , \"02\"^^xsd:integer .\n");
    let lit_rules = "\
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
[fp: (?p rdf:type owl:FunctionalProperty), (?x ?p ?y1), (?x ?p ?y2), notEqual(?y1, ?y2) -> (?y1 owl:sameAs ?y2)]
[eq-sym: (?x owl:sameAs ?y), notEqual(?x, ?y) -> (?y owl:sameAs ?x)]
[eq-trans: (?x owl:sameAs ?y), (?y owl:sameAs ?z), notEqual(?x, ?z) -> (?x owl:sameAs ?z)]
";
    let s_lit = store(&lit_ttl);
    let cancel2 = Arc::new(AtomicBool::new(false));
    let spawned2 = Arc::new(AtomicBool::new(false));
    let handle2: Arc<Mutex<Option<std::thread::JoinHandle<()>>>> = Arc::new(Mutex::new(None));
    let cancel2_cb = cancel2.clone();
    let spawned2_cb = spawned2.clone();
    let handle2_cb = handle2.clone();
    let opts2 = ReasonOptions {
        cancel: Some(cancel2),
        progress: Some(Arc::new(move |frac, _| {
            if frac >= 0.1 && !spawned2_cb.swap(true, Ordering::Relaxed) {
                let c = cancel2_cb.clone();
                let jh = std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    c.store(true, Ordering::Relaxed);
                });
                *handle2_cb.lock().unwrap() = Some(jh);
            }
        })),
        ..opts_operators_no_uf()
    };
    let res2 = infer(
        s_lit.snapshot(),
        &Profile::Rules(lit_rules.to_string()),
        &opts2,
    );
    if let Some(jh) = handle2.lock().unwrap().take() {
        jh.join().unwrap();
    }
    let err2 = res2.expect_err("mid-scan cancelled literal-anchor drain run must fail");
    assert!(
        err2.to_string().contains("cancelled"),
        "unexpected error: {err2:#}"
    );
}

#[test]
fn incremental_dred_explanation_and_witness_parity_including_3_key_warm_cache() {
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
    for target in [
        Triple::new(ex_iri("v1"), same_as.clone(), ex_term("v3")),
        Triple::new(ex_iri("a"), same_as, ex_term("b")),
    ] {
        let wc = w_cache_c
            .witnesses(&target)
            .unwrap()
            .expect("compressed witness");
        let we = w_cache_e
            .witnesses(&target)
            .unwrap()
            .expect("explicit witness");
        let mut a = wc.annotation.witnesses.clone();
        let mut b = we.annotation.witnesses.clone();
        a.sort();
        b.sort();
        assert_eq!(a, b, "witness mismatch for {target}");
        assert_eq!(wc.annotation.truncated, we.annotation.truncated);
    }
}

/// A native stack overflow aborts the process. Bound the reasoning worker
/// stack in a separate test process so the rest of the suite survives it.
#[test]
fn long_has_key_on_a_bounded_stack() {
    const CHILD: &str = "SPARKLES_LONG_HAS_KEY_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "long_has_key_on_a_bounded_stack", "--nocapture"])
            .env(CHILD, "1")
            .env("RUST_MIN_STACK", "524288")
            .status()
            .unwrap();
        assert!(status.success(), "long key subprocess exited with {status}");
        return;
    }

    const DEPTH: usize = 768;
    let opts = ReasonOptions {
        threads: Some(1),
        ..opts_compressed()
    };
    let mut ttl = String::from("ex:K owl:hasKey (");
    for i in 0..DEPTH {
        write!(ttl, " ex:p{i}").unwrap();
    }
    ttl.push_str(" ) .\n");
    let schema = infer_compressed(store(&ttl).snapshot(), &Profile::OwlRl, &opts).unwrap();
    assert_eq!(schema.equiv_class_count(), 0);
    drop(schema);

    // a and b agree on the full pass. Only c gains membership of K in the
    // next delta. Even if the merged representative is touched as well,
    // two subjects are less than a quarter of each property's population.
    ttl.push_str("ex:Later rdfs:subClassOf ex:K .\n");
    for x in ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k"] {
        let class = if x == "c" { "Later" } else { "K" };
        let value = if matches!(x, "a" | "b" | "c") {
            "shared"
        } else {
            x
        };
        write!(ttl, "ex:{x} a ex:{class}").unwrap();
        for i in 0..DEPTH {
            write!(ttl, " ; ex:p{i} ex:{value}").unwrap();
        }
        ttl.push_str(" .\n");
    }
    let result = infer_compressed(store(&ttl).snapshot(), &Profile::OwlRl, &opts).unwrap();
    assert!(result.is_compressed());
    assert!(result.same_as(&ex_term("a"), &ex_term("b")).unwrap());
    assert!(result.same_as(&ex_term("a"), &ex_term("c")).unwrap());
    assert!(!result.same_as(&ex_term("a"), &ex_term("d")).unwrap());
}

/// P1-1 regression: a branching `owl:hasKey` head with >257 two-cell paths must NOT
/// silently drop the 257th+ path when two instances agree only on that path.
#[test]
fn has_key_exceeding_256_two_cell_paths_derives_257th_path_equality() {
    let n_paths = 270usize;
    let mut ttl = String::from("ex:BranchKey owl:hasKey ex:head .\nex:head rdf:first ex:p0 .\n");
    for i in 0..n_paths {
        writeln!(
            &mut ttl,
            "ex:head rdf:rest ex:cell{i:03} .\nex:cell{i:03} rdf:first ex:q{i:03} ; rdf:rest rdf:nil ."
        )
        .unwrap();
    }
    // `instA` and `instB` agree ONLY on the 257th path (index 256);
    // `instC` and `instD` agree ONLY on the 270th path (index 269).
    ttl.push_str(
        "ex:instA a ex:BranchKey ; ex:p0 ex:shared0 ; ex:q256 ex:v256 .\n\
         ex:instB a ex:BranchKey ; ex:p0 ex:shared0 ; ex:q256 ex:v256 .\n\
         ex:instC a ex:BranchKey ; ex:p0 ex:shared0 ; ex:q269 ex:v269 .\n\
         ex:instD a ex:BranchKey ; ex:p0 ex:shared0 ; ex:q269 ex:v269 .\n\
         ex:instMiss a ex:BranchKey ; ex:p0 ex:shared0 ; ex:q256 ex:vOther .\n",
    );

    let s = store(&ttl);
    let snap = s.snapshot();
    let (explicit, _) = infer(snap.clone(), &Profile::OwlRl, &opts_explicit()).unwrap();
    let (no_uf, _) = infer(snap.clone(), &Profile::OwlRl, &opts_operators_no_uf()).unwrap();
    let (with_uf, _) = infer(snap.clone(), &Profile::OwlRl, &opts_compressed()).unwrap();
    let compressed = infer_compressed(snap, &Profile::OwlRl, &opts_compressed()).unwrap();

    let set_explicit: BTreeSet<String> = explicit.iter().map(ToString::to_string).collect();
    let set_no_uf: BTreeSet<String> = no_uf.iter().map(ToString::to_string).collect();
    let set_with_uf: BTreeSet<String> = with_uf.iter().map(ToString::to_string).collect();

    assert_eq!(set_no_uf, set_explicit);
    assert_eq!(set_with_uf, set_explicit);
    assert!(
        compressed
            .same_as(&ex_term("instA"), &ex_term("instB"))
            .unwrap(),
        "equality on the 257th two-cell HasKey path must be derived"
    );
    assert!(
        compressed
            .same_as(&ex_term("instC"), &ex_term("instD"))
            .unwrap(),
        "equality on the 270th two-cell HasKey path must be derived"
    );
    assert!(
        !compressed
            .same_as(&ex_term("instA"), &ex_term("instMiss"))
            .unwrap()
    );
}

/// P1-2 regression: a bucket containing `"1"^^xsd:integer`, `"01"^^xsd:integer`,
/// `"2"^^xsd:integer`, and `"02"^^xsd:integer` under `notEqual`-guarded `eq-trans` must
/// derive ALL 4 unordered (8 directed) cross-value pairs, matching ordinary all-pairs
/// evaluation exactly.
#[test]
fn value_equal_literal_bucket_matches_all_pairs_under_guarded_transitivity() {
    let rules = "\
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix ex: <http://ex.org/> .
[fp: (?p rdf:type owl:FunctionalProperty), (?x ?p ?y1), (?x ?p ?y2), notEqual(?y1, ?y2) -> (?y1 owl:sameAs ?y2)]
[eq-sym: (?x owl:sameAs ?y), notEqual(?x, ?y) -> (?y owl:sameAs ?x)]
[eq-trans: (?x owl:sameAs ?y), (?y owl:sameAs ?z), notEqual(?x, ?z) -> (?x owl:sameAs ?z)]
[obs: (?x owl:sameAs ?y), (?a ex:holds ?x), (?b ex:holds ?y) -> (?a ex:matched ?b)]
";

    // Case 1: 2 value classes {1, 01} and {2, 02} -> all 4 cross-value pairs (8 directed).
    let s2 = store(
        "ex:fp a owl:FunctionalProperty .\n\
         ex:hub ex:fp \"1\"^^xsd:integer , \"01\"^^xsd:integer , \"2\"^^xsd:integer , \"02\"^^xsd:integer .\n\
         ex:t1 ex:holds \"1\"^^xsd:integer .\n\
         ex:t01 ex:holds \"01\"^^xsd:integer .\n\
         ex:t2 ex:holds \"2\"^^xsd:integer .\n\
         ex:t02 ex:holds \"02\"^^xsd:integer .\n",
    );
    let profile = Profile::Rules(rules.to_string());
    let (explicit, _) = infer(s2.snapshot(), &profile, &opts_explicit()).unwrap();
    let (no_uf, _) = infer(s2.snapshot(), &profile, &opts_operators_no_uf()).unwrap();
    let (with_uf, _) = infer(s2.snapshot(), &profile, &opts_compressed()).unwrap();

    let set_explicit: BTreeSet<String> = explicit.iter().map(ToString::to_string).collect();
    let set_no_uf: BTreeSet<String> = no_uf.iter().map(ToString::to_string).collect();
    let set_with_uf: BTreeSet<String> = with_uf.iter().map(ToString::to_string).collect();

    assert_eq!(
        set_no_uf, set_explicit,
        "2-class literal bucket parity (no_uf)"
    );
    assert_eq!(
        set_with_uf, set_explicit,
        "2-class literal bucket parity (compressed)"
    );

    let matched = ex_iri("matched");
    let has_pair = |a: &str, b: &str| {
        no_uf.iter().any(|t| {
            t.subject == ex_iri(a).into() && t.predicate == matched && t.object == ex_term(b)
        })
    };
    for (a, b) in [
        ("t1", "t2"),
        ("t2", "t1"),
        ("t1", "t02"),
        ("t02", "t1"),
        ("t01", "t2"),
        ("t2", "t01"),
        ("t01", "t02"),
        ("t02", "t01"),
    ] {
        assert!(has_pair(a, b), "missing cross-value pair ({a}, {b})");
    }
    for (a, b) in [("t1", "t01"), ("t01", "t1"), ("t2", "t02"), ("t02", "t2")] {
        assert!(!has_pair(a, b), "unexpected same-value pair ({a}, {b})");
    }

    // Case 2: 3 value classes {1, 01}, {2, 02}, {3, 03} -> all 12 unordered (24 directed) pairs.
    let s3 = store(
        "ex:fp a owl:FunctionalProperty .\n\
         ex:hub ex:fp \"1\"^^xsd:integer , \"01\"^^xsd:integer , \"2\"^^xsd:integer , \"02\"^^xsd:integer , \"3\"^^xsd:integer , \"03\"^^xsd:integer .\n\
         ex:t1 ex:holds \"1\"^^xsd:integer .\n\
         ex:t01 ex:holds \"01\"^^xsd:integer .\n\
         ex:t2 ex:holds \"2\"^^xsd:integer .\n\
         ex:t02 ex:holds \"02\"^^xsd:integer .\n\
         ex:t3 ex:holds \"3\"^^xsd:integer .\n\
         ex:t03 ex:holds \"03\"^^xsd:integer .\n",
    );
    let (exp3, _) = infer(s3.snapshot(), &profile, &opts_explicit()).unwrap();
    let (no_uf3, _) = infer(s3.snapshot(), &profile, &opts_operators_no_uf()).unwrap();
    let (with_uf3, _) = infer(s3.snapshot(), &profile, &opts_compressed()).unwrap();
    let set_exp3: BTreeSet<String> = exp3.iter().map(ToString::to_string).collect();
    let set_no_uf3: BTreeSet<String> = no_uf3.iter().map(ToString::to_string).collect();
    let set_with_uf3: BTreeSet<String> = with_uf3.iter().map(ToString::to_string).collect();
    assert_eq!(
        set_no_uf3, set_exp3,
        "3-class literal bucket parity (no_uf)"
    );
    assert_eq!(
        set_with_uf3, set_exp3,
        "3-class literal bucket parity (compressed)"
    );
}

/// P1-2 regression (r2): non-transitive XPath numeric promotion (`xsd:float` /
/// `xsd:double` against high-precision `xsd:integer` / `xsd:decimal`) must match
/// ordinary all-pairs evaluation exactly in every arrival order, including when a
/// float/double arrives after a 3-anchor integer triangle and collides with all 3 anchors.
#[test]
fn non_transitive_numeric_literal_bucket_matches_all_pairs() {
    let rules = "\
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix ex: <http://ex.org/> .
[seed-late: (?h ex:lateFp ?v) -> (?h ex:fp ?v)]
[fp: (?p rdf:type owl:FunctionalProperty), (?x ?p ?y1), (?x ?p ?y2), notEqual(?y1, ?y2) -> (?y1 owl:sameAs ?y2)]
[eq-sym: (?x owl:sameAs ?y), notEqual(?x, ?y) -> (?y owl:sameAs ?x)]
[eq-trans: (?x owl:sameAs ?y), (?y owl:sameAs ?z), notEqual(?x, ?z) -> (?x owl:sameAs ?z)]
[obs: (?x owl:sameAs ?y), (?a ex:holds ?x), (?b ex:holds ?y) -> (?a ex:matched ?b)]
";
    let profile = Profile::Rules(rules.to_string());
    let matched = ex_iri("matched");

    // Helper: run all-pairs explicit baseline vs spanning (uncompressed & compressed) and
    // assert identical closures, plus verify required positive/negative observer pairs.
    let assert_parity = |label: &str,
                         ttl: &str,
                         must_match: &[(&str, &str)],
                         must_not_match: &[(&str, &str)]| {
        let s = store(ttl);
        let (explicit, _) = infer(s.snapshot(), &profile, &opts_explicit()).unwrap();
        let (no_uf, _) = infer(s.snapshot(), &profile, &opts_operators_no_uf()).unwrap();
        let (with_uf, _) = infer(s.snapshot(), &profile, &opts_compressed()).unwrap();

        let set_explicit: BTreeSet<String> = explicit.iter().map(ToString::to_string).collect();
        let set_no_uf: BTreeSet<String> = no_uf.iter().map(ToString::to_string).collect();
        let set_with_uf: BTreeSet<String> = with_uf.iter().map(ToString::to_string).collect();

        assert_eq!(
            set_no_uf, set_explicit,
            "{label}: spanning uncompressed closure diverged from all-pairs baseline"
        );
        assert_eq!(
            set_with_uf, set_explicit,
            "{label}: spanning compressed closure diverged from all-pairs baseline"
        );

        let has_pair = |a: &str, b: &str| {
            no_uf.iter().any(|t| {
                t.subject == ex_iri(a).into() && t.predicate == matched && t.object == ex_term(b)
            })
        };
        for &(a, b) in must_match {
            assert!(
                has_pair(a, b),
                "{label}: missing expected cross-value pair ({a}, {b})"
            );
        }
        for &(a, b) in must_not_match {
            assert!(
                !has_pair(a, b),
                "{label}: unexpected same-value pair ({a}, {b})"
            );
        }
    };

    // 1a. Sol's exact counterexample with float forced LAST (integers in base tier,
    //     `"33554432"^^xsd:float` derived into derived tier via `ex:lateFp`).
    assert_parity(
        "sol-f32-float-last",
        "ex:fp a owl:FunctionalProperty .\n\
         ex:hub ex:fp \"33554432\"^^xsd:integer , \"33554433\"^^xsd:integer , \"33554434\"^^xsd:integer , \"33554436\"^^xsd:integer .\n\
         ex:hub ex:lateFp \"33554432\"^^xsd:float .\n\
         ex:t32 ex:holds \"33554432\"^^xsd:integer .\n\
         ex:t33 ex:holds \"33554433\"^^xsd:integer .\n\
         ex:t34 ex:holds \"33554434\"^^xsd:integer .\n\
         ex:t36 ex:holds \"33554436\"^^xsd:integer .\n\
         ex:tf  ex:holds \"33554432\"^^xsd:float .\n",
        &[
            ("tf", "t36"),
            ("t36", "tf"),
            ("t32", "t33"),
            ("t32", "t34"),
            ("t32", "t36"),
        ],
        &[
            ("tf", "t32"),
            ("t32", "tf"),
            ("tf", "t33"),
            ("t33", "tf"),
            ("tf", "t34"),
            ("t34", "tf"),
        ],
    );

    // 1b. Reversed order: float forced FIRST (in base tier), 4 integers derived later.
    assert_parity(
        "sol-f32-float-first",
        "ex:fp a owl:FunctionalProperty .\n\
         ex:hub ex:fp \"33554432\"^^xsd:float .\n\
         ex:hub ex:lateFp \"33554436\"^^xsd:integer , \"33554434\"^^xsd:integer , \"33554433\"^^xsd:integer , \"33554432\"^^xsd:integer .\n\
         ex:t32 ex:holds \"33554432\"^^xsd:integer .\n\
         ex:t33 ex:holds \"33554433\"^^xsd:integer .\n\
         ex:t34 ex:holds \"33554434\"^^xsd:integer .\n\
         ex:t36 ex:holds \"33554436\"^^xsd:integer .\n\
         ex:tf  ex:holds \"33554432\"^^xsd:float .\n",
        &[("tf", "t36"), ("t36", "tf")],
        &[("tf", "t32"), ("tf", "t33"), ("tf", "t34")],
    );

    // 2. 54-bit integers + xsd:double (`2^54 = 18014398509481984`, ULP = 4 in IEEE-754 f64),
    //    both double-last and double-first.
    assert_parity(
        "double-54bit-last",
        "ex:fp a owl:FunctionalProperty .\n\
         ex:hub ex:fp \"18014398509481984\"^^xsd:integer , \"18014398509481985\"^^xsd:integer , \"18014398509481986\"^^xsd:integer , \"18014398509481988\"^^xsd:integer .\n\
         ex:hub ex:lateFp \"18014398509481984\"^^xsd:double .\n\
         ex:d0 ex:holds \"18014398509481984\"^^xsd:integer .\n\
         ex:d1 ex:holds \"18014398509481985\"^^xsd:integer .\n\
         ex:d2 ex:holds \"18014398509481986\"^^xsd:integer .\n\
         ex:d4 ex:holds \"18014398509481988\"^^xsd:integer .\n\
         ex:dbl ex:holds \"18014398509481984\"^^xsd:double .\n",
        &[("dbl", "d4"), ("d4", "dbl"), ("d0", "d4")],
        &[("dbl", "d0"), ("dbl", "d1"), ("dbl", "d2")],
    );
    assert_parity(
        "double-54bit-first",
        "ex:fp a owl:FunctionalProperty .\n\
         ex:hub ex:fp \"18014398509481984\"^^xsd:double .\n\
         ex:hub ex:lateFp \"18014398509481988\"^^xsd:integer , \"18014398509481986\"^^xsd:integer , \"18014398509481985\"^^xsd:integer , \"18014398509481984\"^^xsd:integer .\n\
         ex:d0 ex:holds \"18014398509481984\"^^xsd:integer .\n\
         ex:d4 ex:holds \"18014398509481988\"^^xsd:integer .\n\
         ex:dbl ex:holds \"18014398509481984\"^^xsd:double .\n",
        &[("dbl", "d4"), ("d4", "dbl")],
        &[("dbl", "d0")],
    );

    // 3. Two-float-bucket non-transitivity (`f1` collides with 2 of 3 integer anchors,
    //    `f2` collides with the 3rd -> `(f1, f2)` has zero common neighbors).
    assert_parity(
        "two-float-bucket",
        "ex:fp a owl:FunctionalProperty .\n\
         ex:hub ex:fp \"33554432\"^^xsd:integer , \"33554433\"^^xsd:integer , \"33554436\"^^xsd:integer .\n\
         ex:hub ex:lateFp \"33554432\"^^xsd:float , \"33554436\"^^xsd:float .\n\
         ex:f1 ex:holds \"33554432\"^^xsd:float .\n\
         ex:f2 ex:holds \"33554436\"^^xsd:float .\n\
         ex:i32 ex:holds \"33554432\"^^xsd:integer .\n\
         ex:i36 ex:holds \"33554436\"^^xsd:integer .\n",
        &[("f1", "f2"), ("f2", "f1"), ("f1", "i36"), ("f2", "i32")],
        &[("f1", "i32"), ("f2", "i36")],
    );

    // 4. xsd:decimal + xsd:float + xsd:double (`"0.1"^^xsd:decimal` equals both
    //    `"0.1"^^xsd:float` and `"0.1"^^xsd:double`, which differ from each other).
    assert_parity(
        "decimal-float-double",
        "ex:fp a owl:FunctionalProperty .\n\
         ex:hub ex:fp \"0.1\"^^xsd:float , \"0.1\"^^xsd:double , \"0.2\"^^xsd:decimal .\n\
         ex:hub ex:lateFp \"0.1\"^^xsd:decimal , \"0.2\"^^xsd:float .\n\
         ex:f01 ex:holds \"0.1\"^^xsd:float .\n\
         ex:g01 ex:holds \"0.1\"^^xsd:double .\n\
         ex:d01 ex:holds \"0.1\"^^xsd:decimal .\n\
         ex:d02 ex:holds \"0.2\"^^xsd:decimal .\n\
         ex:f02 ex:holds \"0.2\"^^xsd:float .\n",
        &[
            ("f01", "g01"),
            ("g01", "f01"),
            ("d01", "f02"),
            ("f02", "d01"),
            ("d01", "d02"),
        ],
        &[("d01", "f01"), ("d01", "g01"), ("d02", "f02")],
    );
}

/// P1-3 regression: a cardinality rule with conflicting `equal(?n, 1)` and `equal(?n, 2)`
/// is unsatisfiable and must NOT be matched or invent `owl:sameAs`.
#[test]
fn conflicting_cardinality_constants_do_not_invent_equality() {
    let rules = "\
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
[eq-sym: (?x owl:sameAs ?y), notEqual(?x, ?y) -> (?y owl:sameAs ?x)]
[eq-trans: (?x owl:sameAs ?y), (?y owl:sameAs ?z), notEqual(?x, ?z) -> (?x owl:sameAs ?z)]
[unsat-maxc2: (?x owl:maxCardinality ?n), equal(?n, 1), equal(?n, 2), (?x owl:onProperty ?p), (?u rdf:type ?x), (?u ?p ?y1), notLiteral(?y1), (?u ?p ?y2), notLiteral(?y2), notEqual(?y1, ?y2) -> (?y1 owl:sameAs ?y2)]
";
    let s = store(
        "ex:R1 owl:maxCardinality 1 ; owl:onProperty ex:p .\n\
         ex:R2 owl:maxCardinality 2 ; owl:onProperty ex:p .\n\
         ex:u1 a ex:R1 ; ex:p ex:a1 , ex:a2 .\n\
         ex:u2 a ex:R2 ; ex:p ex:b1 , ex:b2 .\n",
    );
    let profile = Profile::Rules(rules.to_string());
    let (explicit, _) = infer(s.snapshot(), &profile, &opts_explicit()).unwrap();
    let (no_uf, _) = infer(s.snapshot(), &profile, &opts_operators_no_uf()).unwrap();
    let (with_uf, _) = infer(s.snapshot(), &profile, &opts_compressed()).unwrap();

    assert!(explicit.is_empty(), "explicit baseline must derive nothing");
    assert!(
        no_uf.is_empty(),
        "unsatisfiable equal(?n,1)&equal(?n,2) must derive nothing (no_uf): {no_uf:?}"
    );
    assert!(
        with_uf.is_empty(),
        "unsatisfiable equal(?n,1)&equal(?n,2) must derive nothing (compressed): {with_uf:?}"
    );
}

#[test]
fn multivalued_key_edits_match_full_equality_and_explanations() {
    // Use named list cells so both derivations have identical proof leaves.
    let schema = "ex:K owl:hasKey ex:l . ex:l rdf:first ex:group ; rdf:rest ex:m .
        ex:m rdf:first ex:number ; rdf:rest ex:n . ex:n rdf:first ex:ref ; rdf:rest rdf:nil .";
    let data = r#"
        ex:a a ex:K ; ex:group ex:g, ex:other ; ex:number "01"^^xsd:integer, 7 ; ex:ref ex:r, ex:s .
        ex:b a ex:K ; ex:group ex:g ; ex:number 1.0, 8 ; ex:ref ex:t .
        ex:c a ex:K ; ex:group ex:g ; ex:number "1.0E0"^^xsd:double ; ex:ref ex:r .
        ex:fp a owl:FunctionalProperty . ex:hub ex:fp ex:r .
    "#;
    let s = store(&format!("{schema}{data}"));
    let cache = Cache::default();
    let mut since = None;
    let same_as = Term::NamedNode(NamedNode::new_unchecked(
        "http://www.w3.org/2002/07/owl#sameAs",
    ));
    let proof = |store: &Store| {
        let snap = store.snapshot();
        let explanation = explain(
            &ExplainInput {
                inferred: snap.lookup_iri(INFERRED_GRAPH),
                snap,
                profile: &Profile::OwlRl,
                extras: &Extras::default(),
                inputs: &[sparkles_core::id::Id::DEFAULT_GRAPH],
            },
            &[ex_term("a"), same_as.clone(), ex_term("b")],
            &ExplainOptions::default(),
        )
        .unwrap();
        match explanation {
            Explained::Found { trees, .. } => {
                assert!(!trees.is_empty());
                let mut facts = Vec::new();
                let mut stack = trees.iter().collect::<Vec<_>>();
                while let Some(node) = stack.pop() {
                    facts.push((
                        node.kind,
                        node.triple.clone(),
                        node.rule.clone(),
                        node.premises.len(),
                    ));
                    stack.extend(node.premises.iter().rev());
                }
                Some(facts)
            }
            Explained::NotFound => None,
            other => panic!("unexpected explanation {other:?}"),
        }
    };
    let late = "ex:hub ex:fp ex:t .";
    let edited = schema.replace("ex:ref", "ex:replacement");
    for (step, current, extra, expected) in [
        (0, schema, "", false),
        (1, schema, late, true),
        (2, edited.as_str(), late, false),
        (3, schema, late, true),
        (4, schema, "", false),
    ] {
        if step != 0 {
            let mut txn = s.write();
            let mut labels = Default::default();
            let mut change = |subject, predicate, object, insert| {
                let quad = oxrdf::Quad::new(
                    ex_iri(subject),
                    predicate,
                    ex_iri(object),
                    oxrdf::GraphName::DefaultGraph,
                );
                let q = txn.encode_quad(&quad, &mut labels).unwrap();
                if insert {
                    txn.insert(q).unwrap();
                } else {
                    txn.delete(q).unwrap();
                }
            };
            if step == 1 || step == 4 {
                change("hub", ex_iri("fp"), "t", step == 1);
            } else {
                let first = oxrdf::vocab::rdf::FIRST.into_owned();
                change("n", first.clone(), "ref", step == 3);
                change("n", first, "replacement", step == 2);
            }
            txn.commit().unwrap();
        }
        let run = materialize_incremental(
            &s,
            &Profile::OwlRl,
            &Extras::default(),
            Incremental {
                since,
                cache: Some(&cache),
            },
            &opts_compressed(),
        )
        .unwrap();
        since = Some(run.receipt.unwrap().commit.seq);
        let fresh = store(&format!("{current}{data}{extra}"));
        materialize(&fresh, &Profile::OwlRl, &opts_explicit()).unwrap();
        let equalities = |store: &Store| {
            let snap = store.snapshot();
            let id = snap.lookup_iri(INFERRED_GRAPH).unwrap();
            snap.scan_keys(Perm::Gspo, &[id.0])
                .unwrap()
                .iter()
                .filter_map(|k| {
                    let q = snap.quad_to_terms(&Perm::Gspo.to_quad(k)).unwrap();
                    (Term::NamedNode(q.predicate) == same_as)
                        .then(|| (q.subject.to_string(), q.object.to_string()))
                })
                .collect::<BTreeSet<_>>()
        };
        assert_eq!(equalities(&s), equalities(&fresh), "step {step}");
        let actual = proof(&s);
        assert_eq!(actual.is_some(), expected, "step {step}");
        assert_eq!(actual, proof(&fresh), "step {step}");
    }
}

#[test]
fn sparse_multivalued_keys_avoid_the_product_and_dense_keys_keep_parity() {
    // Each individual has 2^24 tuples, but only one possible partner.
    let mut ttl = String::from("ex:K owl:hasKey (");
    for i in 0..24 {
        write!(ttl, " ex:p{i}").unwrap();
    }
    ttl.push_str(" ) . ex:a a ex:K . ex:b a ex:K .\n");
    for i in 0..24 {
        writeln!(
            ttl,
            "ex:a ex:p{i} ex:left, ex:shared . ex:b ex:p{i} ex:right, ex:shared ."
        )
        .unwrap();
    }
    let sparse = store(&ttl);
    let closed = infer_compressed(
        sparse.snapshot(),
        &Profile::OwlRl,
        &ReasonOptions {
            max_memory: Some(16 << 20),
            ..opts_compressed()
        },
    )
    .unwrap();
    assert!(closed.same_as(&ex_term("a"), &ex_term("b")).unwrap());

    // Both properties have more partners than the fixed probe can hold.
    let mut dense = String::from("ex:K owl:hasKey ( ex:p ex:q ) .\n");
    for i in 0..12 {
        writeln!(
            dense,
            "ex:x{i} a ex:K ; ex:p ex:p0, ex:p1 ; ex:q ex:q0, ex:q1 ."
        )
        .unwrap();
    }
    let dense = store(&dense);
    let facts = |opts| {
        infer(dense.snapshot(), &Profile::OwlRl, &opts)
            .unwrap()
            .0
            .iter()
            .map(ToString::to_string)
            .collect::<BTreeSet<_>>()
    };
    assert_eq!(facts(opts_compressed()), facts(opts_explicit()));
}
