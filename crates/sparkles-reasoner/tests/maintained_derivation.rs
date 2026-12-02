//! Integration and regression tests for the unified Maintained Derivation Contract
//! (`sparkles_reasoner::contract`), covering:
//! - exact-mode incremental maintenance (`ReasonerMaintainer` / `FixedPoint<TierProgram>`),
//! - record-based incremental maintenance (`RuleProgramMaintainer` / `FixedPoint<RuleProgram>`),
//! - typed fallback reasons and bounded work/memory fallback controls,
//! - pinned full recomputation (F22 / item 340) and strict `IncrementalOnly` refusal,
//! - F13 `Footprint`-backed freshness (`Current`, `Stale`, `Unknown`),
//! - exact parity verification hook (including Z-set transition verification and deliberate
//!   divergence detection).

use oxrdf::{GraphName, NamedNode, NamedOrBlankNode, Quad, Term, Triple};
use sparkles_core::branch::BranchOptions;
use sparkles_core::id::Id;
use sparkles_core::index::Perm;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_reasoner::contract::{
    DerivationEpoch, DerivationFreshness, DerivationKind, DerivationLimits, DerivationStateId,
    FallbackReason, FallbackRefused, MaintainedDerivation, MaintenanceMode, MaintenanceRequest,
    ParityConfig, ParityLimits, ParityReport, ParityViolation, ProgramIdentity, ProvenanceMode,
    ReasonerMaintainer, RuleProgramMaintainer, TermTripleDelta, read_inferred_triples,
    read_inferred_triples_typed, verify_store_parity, verify_zset_transition,
};
use sparkles_reasoner::{Extras, GraphRef, INFERRED_GRAPH, Inputs, Method, Profile, shacl_af};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const EX: &str = "http://ex.org/";
const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const RDFS: &str = "http://www.w3.org/2000/01/rdf-schema#";
const OWL: &str = "http://www.w3.org/2002/07/owl#";

fn iri(s: &str) -> NamedNode {
    NamedNode::new_unchecked(s)
}

fn triple(s: &str, p: &str, o: &str) -> Triple {
    Triple::new(iri(s), iri(p), iri(o))
}

fn load_ttl(store: &Store, ttl: &str) {
    let full = format!(
        "@prefix ex: <{EX}> .\n\
         @prefix rdf: <{RDF}> .\n\
         @prefix rdfs: <{RDFS}> .\n\
         @prefix owl: <{OWL}> .\n\
         @prefix sh: <http://www.w3.org/ns/shacl#> .\n\
         {ttl}"
    );
    store
        .load(&[Source::from_bytes(
            full.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
}

fn insert_named(store: &Store, graph_iri: &str, triples: &[Triple]) {
    let mut txn = store.write();
    let mut labels = Default::default();
    let g = GraphName::NamedNode(iri(graph_iri));
    for t in triples {
        let q = Quad::new(
            t.subject.clone(),
            t.predicate.clone(),
            t.object.clone(),
            g.clone(),
        );
        let enc = txn.encode_quad(&q, &mut labels).unwrap();
        txn.insert(enc).unwrap();
    }
    txn.commit().unwrap();
}

fn parity_request() -> MaintenanceRequest {
    MaintenanceRequest {
        mode: MaintenanceMode::IncrementalWithBoundedFallback,
        limits: DerivationLimits::default(),
        parity: ParityConfig::compare_against_full(),
        emit_zset: true,
        ..MaintenanceRequest::default()
    }
}

#[test]
fn reasoner_maintainer_incremental_lifecycle_with_parity_and_zset() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap();
    load_ttl(
        &store,
        "ex:Cat rdfs:subClassOf ex:Mammal .
         ex:Mammal rdfs:subClassOf ex:Animal .
         ex:tom a ex:Cat .
         ex:p a owl:TransitiveProperty .
         ex:a ex:p ex:b .
         ex:b ex:p ex:c .",
    );

    let observed: Arc<Mutex<Vec<ParityReport>>> = Arc::new(Mutex::new(Vec::new()));
    let observed_hook = observed.clone();
    let mut req = parity_request();
    req.parity.hook = Some(Arc::new(move |rep: &ParityReport| {
        observed_hook.lock().unwrap().push(rep.clone());
        Ok(())
    }));

    let mut maintainer =
        ReasonerMaintainer::new(Profile::OwlRl, Extras::default(), Inputs::default())
            .with_provenance(ProvenanceMode::BoundedWitnesses { max_witnesses: 4 });

    // Initial step: full materialization, parity verified.
    let first = maintainer.maintain(&store, &req).unwrap();
    assert_eq!(first.executed_method, Method::Full);
    assert!(first.fallback_reason.is_none());
    assert_eq!(first.freshness, DerivationFreshness::Current);
    assert!(first.parity.as_ref().expect("parity").passed);
    assert!(first.witness_report.is_some());
    assert!(first.budget.peak_memory_bytes > 0);

    // Step 2: incremental insertion + deletion via TermTripleDelta.
    let delta = TermTripleDelta {
        added: vec![
            triple(&format!("{EX}c"), &format!("{EX}p"), &format!("{EX}d")),
            triple(
                &format!("{EX}Animal"),
                &format!("{RDFS}subClassOf"),
                &format!("{EX}Being"),
            ),
        ],
        removed: vec![triple(
            &format!("{EX}a"),
            &format!("{EX}p"),
            &format!("{EX}b"),
        )],
    };
    delta.apply_to_graph(&store, &GraphRef::Default).unwrap();
    assert_eq!(
        maintainer.freshness(&store, &store.snapshot()),
        DerivationFreshness::Stale
    );

    let second = maintainer.maintain(&store, &req).unwrap();
    assert_eq!(second.executed_method, Method::Incremental);
    assert!(second.fallback_reason.is_none());
    assert_eq!(second.delta.base_added, 2);
    assert_eq!(second.delta.base_removed, 1);
    assert!(second.inferred_zset.as_ref().is_some_and(|z| !z.is_empty()));
    assert!(second.budget.deletion_visit_limit.is_some());
    assert!(second.budget.deletion_held_limit_bytes.is_some());
    assert!(second.parity.as_ref().expect("parity").passed);
    assert_eq!(
        maintainer.freshness(&store, &store.snapshot()),
        DerivationFreshness::Current
    );

    // Step 3: disk-reconstructed maintainer (no in-memory Cache) resumes from the same commit.
    let saved_state = maintainer.state().cloned();
    let mut disk_maintainer =
        ReasonerMaintainer::new(Profile::OwlRl, Extras::default(), Inputs::default())
            .with_cache(None);
    disk_maintainer.set_prior_state(saved_state);
    let delta2 = TermTripleDelta {
        added: vec![triple(
            &format!("{EX}d"),
            &format!("{EX}p"),
            &format!("{EX}e"),
        )],
        removed: vec![],
    };
    delta2.apply_to_graph(&store, &GraphRef::Default).unwrap();

    let third = disk_maintainer.maintain(&store, &req).unwrap();
    assert_eq!(third.executed_method, Method::Incremental);
    assert!(third.fallback_reason.is_none());
    assert!(third.parity.as_ref().expect("parity").passed);
    assert_eq!(observed.lock().unwrap().len(), 3);
}

#[test]
fn typed_fallbacks_and_bounded_fallback_triggers() {
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(
        &store,
        "ex:B rdfs:subClassOf ex:A .
         ex:x a ex:B .
         ex:y a ex:B .
         ex:z a ex:B .
         ex:w a ex:B .",
    );
    let req = parity_request();
    let mut m = ReasonerMaintainer::new(Profile::Rdfs, Extras::default(), Inputs::default());
    let init = m.maintain(&store, &req).unwrap();
    assert_eq!(init.executed_method, Method::Full);

    // 1. ProgramChanged fallback.
    m.set_profile(Profile::RdfsSimple);
    let r = m.maintain(&store, &req).unwrap();
    assert_eq!(r.executed_method, Method::Full);
    assert_eq!(r.fallback_reason, Some(FallbackReason::ProgramChanged));
    assert!(r.parity.as_ref().expect("parity").passed);

    // 2. InputsChanged fallback.
    insert_named(
        &store,
        &format!("{EX}onto"),
        &[triple(
            &format!("{EX}A"),
            &format!("{RDFS}subClassOf"),
            &format!("{EX}Top"),
        )],
    );
    m.set_inputs(Inputs {
        data_graphs: vec![GraphRef::Default],
        ontology_graphs: vec![GraphRef::Named(format!("{EX}onto"))],
        ..Inputs::default()
    });
    let r = m.maintain(&store, &req).unwrap();
    assert_eq!(r.executed_method, Method::Full);
    assert_eq!(r.fallback_reason, Some(FallbackReason::InputsChanged));
    assert!(r.parity.as_ref().expect("parity").passed);

    // 3. RuleBlocker fallback (`noValue`).
    let novalue = Profile::Rules(
        "@prefix ex: <http://ex.org/> .
         [n: (?x rdf:type ex:B), noValue(?x, ex:flag) -> (?x rdf:type ex:Unflagged)]"
            .into(),
    );
    let mut nv = ReasonerMaintainer::new(novalue, Extras::default(), Inputs::default());
    nv.maintain(&store, &req).unwrap();
    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}u"),
            &format!("{RDF}type"),
            &format!("{EX}B"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();
    let r = nv.maintain(&store, &req).unwrap();
    assert_eq!(r.executed_method, Method::Full);
    assert!(matches!(
        r.fallback_reason,
        Some(FallbackReason::RuleBlocker { .. })
    ));
    assert_eq!(r.fallback_reason.as_ref().unwrap().code(), "rule-blocker");
    assert!(r.parity.as_ref().expect("parity").passed);

    // 4. ListMutation fallback under OWL 2 RL.
    let mut owl = ReasonerMaintainer::new(Profile::OwlRl, Extras::default(), Inputs::default());
    owl.maintain(&store, &req).unwrap();
    load_ttl(&store, "ex:U owl:unionOf (ex:A ex:Q) .");
    let r = owl.maintain(&store, &req).unwrap();
    assert_eq!(r.executed_method, Method::Full);
    assert!(matches!(
        r.fallback_reason,
        Some(FallbackReason::ListMutation { .. })
    ));
    assert_eq!(r.fallback_reason.as_ref().unwrap().code(), "list-mutation");
    assert!(r.parity.as_ref().expect("parity").passed);

    // 5. LargeDeletionRatio fallback via DerivationLimits.
    let mut ratio_m =
        ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default());
    ratio_m.maintain(&store, &req).unwrap();
    TermTripleDelta {
        added: vec![],
        removed: vec![
            triple(&format!("{EX}x"), &format!("{RDF}type"), &format!("{EX}B")),
            triple(&format!("{EX}y"), &format!("{RDF}type"), &format!("{EX}B")),
            triple(&format!("{EX}z"), &format!("{RDF}type"), &format!("{EX}B")),
        ],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();
    let mut ratio_req = parity_request();
    ratio_req.limits.large_deletion_min_explicit = 4;
    ratio_req.limits.large_deletion_ratio_denom = Some(10);
    let r = ratio_m.maintain(&store, &ratio_req).unwrap();
    assert_eq!(r.executed_method, Method::Full);
    assert!(matches!(
        r.fallback_reason,
        Some(FallbackReason::LargeDeletionRatio {
            removed: 3,
            max_ratio_denom: 10,
            ..
        })
    ));
    assert!(r.parity.as_ref().expect("parity").passed);

    // 6. EpochMovedBackwards fallback.
    let mut back_state = ratio_m.state().cloned().unwrap();
    back_state.epoch.commit += 100;
    ratio_m.set_prior_state(Some(back_state));
    let r = ratio_m.maintain(&store, &req).unwrap();
    assert_eq!(r.executed_method, Method::Full);
    assert!(matches!(
        r.fallback_reason,
        Some(FallbackReason::EpochMovedBackwards { .. })
    ));

    // 7. NoPriorState fallback on an in-memory store without a Cache.
    let mem_only = Store::in_memory(StoreOptions::default());
    load_ttl(&mem_only, "ex:B rdfs:subClassOf ex:A . ex:x a ex:B .");
    let mut stateless =
        ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default())
            .with_cache(None);
    stateless.maintain(&mem_only, &req).unwrap();
    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}y"),
            &format!("{RDF}type"),
            &format!("{EX}B"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&mem_only, &GraphRef::Default)
    .unwrap();
    let r = stateless.maintain(&mem_only, &req).unwrap();
    assert_eq!(r.executed_method, Method::Full);
    assert!(matches!(
        r.fallback_reason,
        Some(FallbackReason::NoPriorState { .. })
    ));
}

#[test]
fn deletion_visit_and_memory_bounds_trigger_typed_fallback() {
    // Build a small transitive chain so deletion visits multiple rule instances.
    let store = Store::in_memory(StoreOptions::default());
    let rules = Profile::Rules(
        "@prefix ex: <http://ex.org/> .
         [tr: (?a ex:p ?b), (?b ex:p ?c) -> (?a ex:p ?c)]
         [q: (?a ex:p ?b) -> (?a ex:reach ?b)]"
            .into(),
    );
    let mut ttl = String::new();
    for i in 0..8 {
        ttl.push_str(&format!("ex:n{i} ex:p ex:n{} .\n", i + 1));
    }
    load_ttl(&store, &ttl);

    // 1. Tight visit bound triggers VisitBoundExceeded and falls back to bounded full recompute.
    let mut m = ReasonerMaintainer::new(rules.clone(), Extras::default(), Inputs::default());
    m.maintain(&store, &parity_request()).unwrap();
    TermTripleDelta {
        added: vec![],
        removed: vec![triple(
            &format!("{EX}n3"),
            &format!("{EX}p"),
            &format!("{EX}n4"),
        )],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();
    let mut visit_req = parity_request();
    visit_req.limits.max_deletion_visits = Some(1);
    let r = m.maintain(&store, &visit_req).unwrap();
    assert_eq!(r.executed_method, Method::Full);
    assert!(matches!(
        r.fallback_reason,
        Some(FallbackReason::VisitBoundExceeded { limit: 1, .. })
    ));
    assert!(r.parity.as_ref().expect("parity").passed);

    // 2. Tight memory bound (0 bytes beside closure) triggers MemoryBoundExceeded.
    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}n3"),
            &format!("{EX}p"),
            &format!("{EX}n4"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();
    m.maintain(&store, &parity_request()).unwrap();

    TermTripleDelta {
        added: vec![],
        removed: vec![triple(
            &format!("{EX}n2"),
            &format!("{EX}p"),
            &format!("{EX}n3"),
        )],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();
    let mut mem_req = parity_request();
    mem_req.limits.max_deletion_held_bytes = Some(0);
    let r = m.maintain(&store, &mem_req).unwrap();
    assert_eq!(r.executed_method, Method::Full);
    assert!(matches!(
        r.fallback_reason,
        Some(FallbackReason::MemoryBoundExceeded { limit_bytes: 0, .. })
    ));
    assert!(r.parity.as_ref().expect("parity").passed);
}

#[test]
fn pinned_full_recompute_and_incremental_only_modes() {
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(&store, "ex:B rdfs:subClassOf ex:A . ex:x a ex:B .");

    // 1. PinnedFullRecompute (F22 / item 340 initial execution model).
    let mut analysis = ReasonerMaintainer::for_pinned_analysis(
        Profile::RdfsSimple,
        Extras::default(),
        Inputs::default(),
    );
    let mut pinned_req = parity_request();
    pinned_req.mode = MaintenanceMode::PinnedFullRecompute;
    let first = analysis.maintain(&store, &pinned_req).unwrap();
    assert_eq!(
        first.current_state.program.kind,
        DerivationKind::PinnedAnalysis
    );
    assert_eq!(first.executed_method, Method::Full);
    assert_eq!(
        first.fallback_reason,
        Some(FallbackReason::ForcedFullRecompute)
    );
    assert!(first.parity.as_ref().expect("parity").passed);

    // 2. IncrementalOnly refuses before any initial epoch exists.
    let mut strict =
        ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default());
    let mut inc_only = parity_request();
    inc_only.mode = MaintenanceMode::IncrementalOnly;
    let err = strict.maintain(&store, &inc_only).unwrap_err();
    assert_eq!(
        err.downcast_ref::<FallbackRefused>(),
        Some(&FallbackRefused(FallbackReason::NoPriorEpoch))
    );

    // Once initialized, ordinary edits succeed under IncrementalOnly.
    strict.maintain(&store, &parity_request()).unwrap();
    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}y"),
            &format!("{RDF}type"),
            &format!("{EX}B"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();
    let ok = strict.maintain(&store, &inc_only).unwrap();
    assert_eq!(ok.executed_method, Method::Incremental);
    assert!(ok.parity.as_ref().expect("parity").passed);

    // Switching profile under IncrementalOnly refuses fallback without mutating INFERRED_GRAPH.
    let before = read_inferred_triples(&store.snapshot()).unwrap();
    strict.set_profile(Profile::Rdfs);
    let err = strict.maintain(&store, &inc_only).unwrap_err();
    assert_eq!(
        err.downcast_ref::<FallbackRefused>(),
        Some(&FallbackRefused(FallbackReason::ProgramChanged))
    );
    let after = read_inferred_triples(&store.snapshot()).unwrap();
    assert_eq!(before, after);
}

#[test]
fn shacl_af_profile_reports_unsupported_profile_and_passes_parity() {
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(
        &store,
        "ex:PersonShape a sh:NodeShape ;
            sh:targetClass ex:Person ;
            sh:rule [
                a sh:TripleRule ;
                sh:subject sh:this ;
                sh:predicate rdf:type ;
                sh:object ex:Agent
            ] .
         ex:alice a ex:Person .",
    );
    let mut m = ReasonerMaintainer::new(
        Profile::ShaclAf(shacl_af::ShaclAf::default()),
        Extras::default(),
        Inputs::default(),
    );
    let first = m.maintain(&store, &parity_request()).unwrap();
    assert_eq!(first.current_state.program.kind, DerivationKind::ShaclAf);
    assert_eq!(first.executed_method, Method::Full);
    assert!(first.fallback_reason.is_none());
    assert!(first.parity.as_ref().expect("parity").passed);

    // Subsequent step falls back with UnsupportedProfile(shacl-af) and still passes parity.
    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}bob"),
            &format!("{RDF}type"),
            &format!("{EX}Person"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();
    let second = m.maintain(&store, &parity_request()).unwrap();
    assert_eq!(second.executed_method, Method::Full);
    assert!(matches!(
        second.fallback_reason,
        Some(FallbackReason::UnsupportedProfile { ref profile, .. }) if profile == "shacl-af"
    ));
    assert!(second.parity.as_ref().expect("parity").passed);

    // IncrementalOnly refuses SHACL-AF cleanly.
    let mut inc_only = parity_request();
    inc_only.mode = MaintenanceMode::IncrementalOnly;
    let err = m.maintain(&store, &inc_only).unwrap_err();
    assert!(matches!(
        err.downcast_ref::<FallbackRefused>(),
        Some(FallbackRefused(FallbackReason::UnsupportedProfile { .. }))
    ));
}

#[test]
fn footprint_freshness_distinguishes_current_stale_and_unknown() {
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(
        &store,
        "ex:Cat rdfs:subClassOf ex:Animal . ex:tom a ex:Cat .",
    );
    let mut m = ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default());
    let rep = m.maintain(&store, &MaintenanceRequest::default()).unwrap();
    assert_eq!(
        m.freshness(&store, &store.snapshot()),
        DerivationFreshness::Current
    );

    // Unrelated named graph commit leaves freshness Current.
    insert_named(
        &store,
        &format!("{EX}unrelated"),
        &[triple(
            &format!("{EX}u"),
            &format!("{EX}p"),
            &format!("{EX}v"),
        )],
    );
    assert_eq!(
        m.freshness(&store, &store.snapshot()),
        DerivationFreshness::Current
    );

    // Commit touching the watched default graph marks freshness Stale.
    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}felix"),
            &format!("{RDF}type"),
            &format!("{EX}Cat"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();
    assert_eq!(
        m.freshness(&store, &store.snapshot()),
        DerivationFreshness::Stale
    );

    // Unverifiable gap (target snapshot behind current head so DeltaSet::read cannot match
    // target commit) conservatively reports Unknown rather than Current.
    let stale_target = store.snapshot();
    insert_named(
        &store,
        &format!("{EX}another"),
        &[triple(
            &format!("{EX}k"),
            &format!("{EX}p"),
            &format!("{EX}m"),
        )],
    );
    let mut synthetic = rep.current_state.clone();
    synthetic.epoch.commit = 0;
    m.set_prior_state(Some(synthetic));
    assert_eq!(
        m.freshness(&store, &stale_target),
        DerivationFreshness::Unknown
    );

    // Generation jump at the same commit also reports Unknown (never silently Current).
    let mut gen_jump = rep.current_state;
    gen_jump.epoch.generation_uid = gen_jump.epoch.generation_uid.wrapping_add(1);
    m.set_prior_state(Some(gen_jump));
    let head = store.snapshot();
    assert_eq!(m.freshness(&store, &head), DerivationFreshness::Unknown);
}

#[test]
fn dataset_mismatch_and_disjoint_graph_step() {
    let store1 = Store::in_memory(StoreOptions::default());
    let store2 = Store::in_memory(StoreOptions::default());
    load_ttl(&store1, "ex:B rdfs:subClassOf ex:A . ex:x a ex:B .");
    load_ttl(&store2, "ex:D rdfs:subClassOf ex:C . ex:y a ex:D .");

    let mut m = ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default());
    m.maintain(&store1, &parity_request()).unwrap();

    // Disjoint named-graph edit reports touches_footprint == Some(false) and succeeds incrementally.
    insert_named(
        &store1,
        &format!("{EX}unrelated"),
        &[triple(
            &format!("{EX}u"),
            &format!("{EX}p"),
            &format!("{EX}v"),
        )],
    );
    let noop = m.maintain(&store1, &parity_request()).unwrap();
    assert_eq!(noop.executed_method, Method::Incremental);
    assert_eq!(noop.delta.touches_footprint, Some(false));
    assert!(noop.parity.as_ref().expect("parity").passed);

    // Switching to another dataset under IncrementalOnly refuses with DatasetMismatch.
    let mut inc_only = parity_request();
    inc_only.mode = MaintenanceMode::IncrementalOnly;
    let err = m.maintain(&store2, &inc_only).unwrap_err();
    assert_eq!(
        err.downcast_ref::<FallbackRefused>(),
        Some(&FallbackRefused(FallbackReason::DatasetMismatch))
    );

    // Under IncrementalWithBoundedFallback, it falls back cleanly with DatasetMismatch.
    let switched = m.maintain(&store2, &parity_request()).unwrap();
    assert_eq!(switched.executed_method, Method::Full);
    assert_eq!(
        switched.fallback_reason,
        Some(FallbackReason::DatasetMismatch)
    );
    assert!(switched.parity.as_ref().expect("parity").passed);
    assert_eq!(switched.current_state.epoch.dataset_id, store2.dataset_id());
}

#[test]
fn parity_verifier_catches_extra_missing_count_and_zset_divergence() {
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(&store, "ex:B rdfs:subClassOf ex:A . ex:x a ex:B .");
    let mut m = ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default());
    let rep = m.maintain(&store, &parity_request()).unwrap();
    assert!(rep.parity.as_ref().expect("parity").passed);

    // Deliberately inject a bogus triple into INFERRED_GRAPH to simulate a buggy maintainer.
    insert_named(
        &store,
        INFERRED_GRAPH,
        &[triple(
            &format!("{EX}ghost"),
            &format!("{RDF}type"),
            &format!("{EX}Bogus"),
        )],
    );
    let snap = store.snapshot();
    let check = verify_store_parity(
        &snap,
        &Profile::RdfsSimple,
        &Extras::default(),
        &Inputs::default(),
        rep.inferred_total,
        &ParityLimits::default(),
        None,
    )
    .unwrap();
    assert!(!check.passed);
    let mismatch = check.mismatch.as_ref().expect("mismatch");
    assert_eq!(mismatch.extra_count, 1);
    assert!(mismatch.extra_in_maintained[0].contains("ghost"));
    assert!(mismatch.count_mismatch);

    // ParityViolation formats a clear diagnostic message.
    let err = ParityViolation {
        report: Box::new(check),
    };
    assert!(err.to_string().contains("extra=1"));

    // Bogus Z-set weight is also caught by verify_zset_transition.
    let post = read_inferred_triples(&snap).unwrap();
    let s_id = snap.lookup_iri(&format!("{EX}ghost")).unwrap();
    let p_id = snap.lookup_iri(&format!("{RDF}type")).unwrap();
    let o_id = snap.lookup_iri(&format!("{EX}Bogus")).unwrap();
    let zerr = verify_zset_transition(&snap, &post, &post, &[([s_id, p_id, o_id], 2)]).unwrap();
    assert!(zerr.as_deref().is_some_and(|s| s.contains("weight 2")));
}

#[test]
fn rule_program_maintainer_record_mode_satisfies_contract_and_parity() {
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(
        &store,
        "ex:C0 rdfs:subClassOf ex:C1 .
         ex:C1 rdfs:subClassOf ex:C2 .
         ex:C2 rdfs:subClassOf ex:C0 .
         ex:i0 a ex:C0 .
         ex:i0 ex:knows ex:i1 .",
    );
    let rules = r#"
        [sc: (?x rdf:type ?c) (?c rdfs:subClassOf ?d) -> (?x rdf:type ?d)]
        [tr: (?c rdfs:subClassOf ?d) (?d rdfs:subClassOf ?e) -> (?c rdfs:subClassOf ?e)]
        [sym: (?a <http://ex.org/knows> ?b) -> (?b <http://ex.org/knows> ?a)]
    "#;
    let mut m = RuleProgramMaintainer::new(rules).unwrap();

    // IncrementalOnly before initial build refuses with NoPriorEpoch.
    let mut inc_only = parity_request();
    inc_only.mode = MaintenanceMode::IncrementalOnly;
    let err = m.maintain(&store, &inc_only).unwrap_err();
    assert_eq!(
        err.downcast_ref::<FallbackRefused>(),
        Some(&FallbackRefused(FallbackReason::NoPriorEpoch))
    );

    // Initial build succeeds and passes exact parity against fresh FixedPoint::build.
    let r1 = m.maintain(&store, &parity_request()).unwrap();
    assert_eq!(r1.executed_method, Method::Full);
    assert_eq!(
        r1.current_state.program.provenance,
        ProvenanceMode::DerivationRecord
    );
    assert!(r1.parity.as_ref().expect("parity").passed);
    assert!(r1.budget.peak_memory_bytes > 0);

    // Break the class cycle and add a new edge: maintained incrementally via derivation records.
    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}i1"),
            &format!("{EX}knows"),
            &format!("{EX}i2"),
        )],
        removed: vec![triple(
            &format!("{EX}C2"),
            &format!("{RDFS}subClassOf"),
            &format!("{EX}C0"),
        )],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();
    let r2 = m.maintain(&store, &inc_only).unwrap();
    assert_eq!(r2.executed_method, Method::Incremental);
    assert!(r2.fallback_reason.is_none());
    assert!(r2.inferred_zset.as_ref().is_some_and(|z| !z.is_empty()));
    assert!(r2.parity.as_ref().expect("parity").passed);

    // Verify a derived fact carries a non-explicit derivation record.
    let snap = store.snapshot();
    let derived = [
        snap.lookup_iri(&format!("{EX}i0")).unwrap(),
        snap.lookup_iri(&format!("{RDF}type")).unwrap(),
        snap.lookup_iri(&format!("{EX}C2")).unwrap(),
    ];
    let rec = m.record_of(&derived).expect("derived record present");
    assert!(!rec.is_explicit());

    // PinnedFullRecompute works cleanly on RuleProgramMaintainer too.
    let mut pinned = parity_request();
    pinned.mode = MaintenanceMode::PinnedFullRecompute;
    let r3 = m.maintain(&store, &pinned).unwrap();
    assert_eq!(r3.executed_method, Method::Full);
    assert_eq!(
        r3.fallback_reason,
        Some(FallbackReason::ForcedFullRecompute)
    );
    assert!(r3.parity.as_ref().expect("parity").passed);

    // Verify DerivationStateId fields on the resulting state.
    let state: &DerivationStateId = m.state().unwrap();
    assert_eq!(state.epoch, DerivationEpoch::from_store(&store, &snap));
    assert_eq!(state.program.kind, DerivationKind::ViewCircuit);
    let _ = ProgramIdentity {
        kind: state.program.kind,
        profile: state.program.profile.clone(),
        program_digest: state.program.program_digest,
        provenance: state.program.provenance,
        inputs: state.program.inputs.clone(),
        also_read: state.program.also_read.clone(),
    };
}

// =========================================================================
// Review regression tests (P1 #1 - #7 and P2 #1 - #5)
// =========================================================================

#[test]
fn p1_1_concurrent_writer_in_post_commit_progress_callback_does_not_skew_parity_or_epoch() {
    let store = Arc::new(Store::in_memory(StoreOptions::default()));
    load_ttl(&store, "ex:B rdfs:subClassOf ex:A . ex:x a ex:B .");

    let mut m = ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default());
    let first = m.maintain(&store, &parity_request()).unwrap();
    assert_eq!(first.executed_method, Method::Full);
    assert!(first.parity.as_ref().expect("parity").passed);

    // Queue an edit, then fire a concurrent writer inside the post-commit "done" progress callback.
    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}y"),
            &format!("{RDF}type"),
            &format!("{EX}B"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();

    let writer_ran = Arc::new(AtomicBool::new(false));
    let writer_ran_cb = writer_ran.clone();
    let store_cb = store.clone();
    let mut req = parity_request();
    req.progress = Some(Arc::new(move |frac: f32, stage: &str| {
        if stage == "done" && frac >= 1.0 && !writer_ran_cb.swap(true, Ordering::SeqCst) {
            TermTripleDelta {
                added: vec![triple(
                    &format!("{EX}concurrent"),
                    &format!("{RDF}type"),
                    &format!("{EX}B"),
                )],
                removed: vec![],
            }
            .apply_to_graph(&store_cb, &GraphRef::Default)
            .unwrap();
        }
    }));

    let rep = m.maintain(&store, &req).unwrap();
    assert!(writer_ran.load(Ordering::SeqCst));
    assert_eq!(rep.executed_method, Method::Incremental);
    assert!(rep.parity.as_ref().expect("parity").passed);
    let receipt_seq = rep
        .reason_report
        .as_ref()
        .unwrap()
        .receipt
        .as_ref()
        .unwrap()
        .commit
        .seq;
    // Reported epoch is pinned to THIS step's committed receipt, not the concurrent writer's later commit.
    assert_eq!(rep.current_state.epoch.commit, receipt_seq);
    assert!(store.snapshot().commit > receipt_seq);
    // Freshness immediately sees the concurrent writer's commit as Stale.
    assert_eq!(
        m.freshness(&store, &store.snapshot()),
        DerivationFreshness::Stale
    );

    // Next incremental step cleanly incorporates the concurrent writer's triple and passes parity.
    let next = m.maintain(&store, &parity_request()).unwrap();
    assert_eq!(next.executed_method, Method::Incremental);
    assert!(next.parity.as_ref().expect("parity").passed);
}

#[test]
fn p1_2_compaction_generation_switch_and_bulk_insert_zset_translation() {
    // 1. Real compaction generation switch at the same commit on a persistent store.
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("compact_db"), StoreOptions::default()).unwrap();
    load_ttl(&store, "ex:B rdfs:subClassOf ex:A . ex:x a ex:B .");

    let mut m = ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default());
    let first = m.maintain(&store, &parity_request()).unwrap();
    let gen_before = first.current_state.epoch.generation_uid;

    // Compact to force a real storage generation switch at the exact same commit.
    store.compact().unwrap();
    let compacted_snap = store.snapshot();
    assert_eq!(compacted_snap.commit, first.current_state.epoch.commit);
    assert_ne!(compacted_snap.generation.uid, gen_before);
    // Same-commit generation switch must report Unknown, never silently Current.
    assert_eq!(
        m.freshness(&store, &compacted_snap),
        DerivationFreshness::Unknown
    );

    // Subsequent edit after compaction still maintains cleanly and passes parity.
    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}y"),
            &format!("{RDF}type"),
            &format!("{EX}B"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();
    let after_compact = m.maintain(&store, &parity_request()).unwrap();
    assert!(after_compact.parity.as_ref().expect("parity").passed);

    // 2. Low bulk_threshold incremental insertion that triggers a generation rebuild in write_changes.
    let dir2 = tempfile::tempdir().unwrap();
    let bulk_opts = StoreOptions {
        bulk_threshold: 2,
        ..StoreOptions::default()
    };
    let bulk_store = Store::open(&dir2.path().join("bulk_db"), bulk_opts).unwrap();
    load_ttl(
        &bulk_store,
        "ex:C0 rdfs:subClassOf ex:C1 .
         ex:C1 rdfs:subClassOf ex:C2 .
         ex:C2 rdfs:subClassOf ex:C3 .
         ex:C3 rdfs:subClassOf ex:C4 .
         ex:seed a ex:C0 .",
    );
    let mut bm = ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default());
    let b1 = bm.maintain(&bulk_store, &parity_request()).unwrap();
    let pre_inferred = read_inferred_triples(&bulk_store.snapshot()).unwrap();

    // Insert one explicit fact whose derived fan-out (> 2 triples) crosses bulk_threshold.
    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}trigger"),
            &format!("{RDF}type"),
            &format!("{EX}C0"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&bulk_store, &GraphRef::Default)
    .unwrap();
    let pre_gen = bulk_store.snapshot().generation.uid;

    let b2 = bm.maintain(&bulk_store, &parity_request()).unwrap();
    assert_eq!(b2.executed_method, Method::Incremental);
    assert!(b2.parity.as_ref().expect("parity").passed);
    let post_snap = bulk_store.snapshot();
    assert_ne!(
        post_snap.generation.uid, pre_gen,
        "bulk insert should have rebuilt the storage generation"
    );
    assert_eq!(
        b2.current_state.epoch.generation_uid,
        post_snap.generation.uid
    );
    // Every emitted Z-set ID must decode in the NEW generation and satisfy verify_zset_transition.
    let post_inferred = read_inferred_triples(&post_snap).unwrap();
    if let Some(zset) = b2.inferred_zset.as_deref() {
        let zerr = verify_zset_transition(&post_snap, &pre_inferred, &post_inferred, zset).unwrap();
        assert!(zerr.is_none(), "translated zset failed: {zerr:?}");
    } else {
        assert!(b2.zset_unavailable_reason.is_some());
    }
    let _ = b1;
}

#[test]
fn p1_3_atomic_parity_observer_failure_and_strict_refusal_preserve_usable_cache() {
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(
        &store,
        "ex:B rdfs:subClassOf ex:A .
         ex:A rdfs:subClassOf ex:Top .
         ex:x a ex:B .",
    );
    let mut m = ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default());
    let init = m.maintain(&store, &parity_request()).unwrap();
    let init_commit = init.current_state.epoch.commit;
    let inferred_before = read_inferred_triples(&store.snapshot()).unwrap();

    // Edit input so a nonempty inferred update is produced.
    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}y"),
            &format!("{RDF}type"),
            &format!("{EX}B"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();

    // 1. Failing parity observer aborts BEFORE commit: store, state, and cache stay coherent.
    let mut fail_req = parity_request();
    fail_req.parity.hook = Some(Arc::new(|_| anyhow::bail!("observer rejected update")));
    let err = m.maintain(&store, &fail_req).unwrap_err();
    assert!(err.to_string().contains("observer rejected update"));
    assert_eq!(m.state().unwrap().epoch.commit, init_commit);
    assert_eq!(
        read_inferred_triples(&store.snapshot()).unwrap(),
        inferred_before,
        "failed pre-commit observer must not publish INFERRED_GRAPH changes"
    );

    // 2. Strict IncrementalOnly retry after removing the failing observer succeeds using preserved cache!
    let mut inc_only = parity_request();
    inc_only.mode = MaintenanceMode::IncrementalOnly;
    let ok = m.maintain(&store, &inc_only).unwrap();
    assert_eq!(ok.executed_method, Method::Incremental);
    assert!(ok.parity.as_ref().expect("parity").passed);

    // 3. Strict profile mismatch refusal preserves prior cache for subsequent strict retry.
    m.set_profile(Profile::Rdfs);
    let err = m.maintain(&store, &inc_only).unwrap_err();
    assert_eq!(
        err.downcast_ref::<FallbackRefused>(),
        Some(&FallbackRefused(FallbackReason::ProgramChanged))
    );
    m.set_profile(Profile::RdfsSimple);
    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}z"),
            &format!("{RDF}type"),
            &format!("{EX}B"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();
    let ok2 = m.maintain(&store, &inc_only).unwrap();
    assert_eq!(ok2.executed_method, Method::Incremental);
    assert!(ok2.parity.as_ref().expect("parity").passed);
}

#[test]
fn p1_4_rule_program_maintainer_stages_updates_atomically_on_rebase_and_observer_error() {
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(&store, "ex:a a ex:Seed .");
    // ex:FreshPred is NOT in the store initially, so RuleProgram assigns it a local ID.
    let rules = "[r: (?x rdf:type <http://ex.org/Seed>) -> (?x <http://ex.org/FreshPred> <http://ex.org/Tag>)]";
    let mut m = RuleProgramMaintainer::new(rules).unwrap();
    let r1 = m.maintain(&store, &parity_request()).unwrap();
    assert_eq!(r1.inferred_total, 1);

    // 1. Introduce ex:FreshPred into a named graph so it enters the store vocabulary (triggering rebase).
    insert_named(
        &store,
        &format!("{EX}other"),
        &[triple(
            &format!("{EX}u"),
            &format!("{EX}FreshPred"),
            &format!("{EX}v"),
        )],
    );
    let mut inc_only = parity_request();
    inc_only.mode = MaintenanceMode::IncrementalOnly;

    // First strict call must refuse with VocabularyRebased.
    let err1 = m.maintain(&store, &inc_only).unwrap_err();
    assert_eq!(
        err1.downcast_ref::<FallbackRefused>(),
        Some(&FallbackRefused(FallbackReason::VocabularyRebased))
    );
    // Second strict call MUST STILL refuse with VocabularyRebased (program was NOT mutated in place!).
    let err2 = m.maintain(&store, &inc_only).unwrap_err();
    assert_eq!(
        err2.downcast_ref::<FallbackRefused>(),
        Some(&FallbackRefused(FallbackReason::VocabularyRebased))
    );

    // Fallback mode rebuilds cleanly and passes parity.
    let rebuilt = m.maintain(&store, &parity_request()).unwrap();
    assert_eq!(rebuilt.executed_method, Method::Full);
    assert_eq!(
        rebuilt.fallback_reason,
        Some(FallbackReason::VocabularyRebased)
    );
    assert!(rebuilt.parity.as_ref().expect("parity").passed);

    // 2. Observer error after incremental update leaves self.fp and self.state completely unchanged.
    let commit_before = m.state().unwrap().epoch.commit;
    let snap_before = store.snapshot();
    let facts_before = m.render_inferred_triples(&snap_before).unwrap();

    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}b"),
            &format!("{RDF}type"),
            &format!("{EX}Seed"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();

    let mut fail_req = inc_only.clone();
    fail_req.parity.hook = Some(Arc::new(|_| anyhow::bail!("record observer boom")));
    let err = m.maintain(&store, &fail_req).unwrap_err();
    assert!(err.to_string().contains("record observer boom"));
    assert_eq!(m.state().unwrap().epoch.commit, commit_before);
    assert_eq!(
        m.render_inferred_triples(&snap_before).unwrap(),
        facts_before
    );

    // Retry without failing hook succeeds incrementally and passes parity.
    let ok = m.maintain(&store, &inc_only).unwrap();
    assert_eq!(ok.executed_method, Method::Incremental);
    assert_eq!(ok.inferred_total, 2);
    assert!(ok.parity.as_ref().expect("parity").passed);
}

#[test]
fn p1_5_sibling_branch_triggers_dataset_mismatch_in_both_maintainers() {
    let dir = tempfile::tempdir().unwrap();
    let main_store = Store::open(&dir.path().join("branch_db"), StoreOptions::default()).unwrap();
    load_ttl(&main_store, "ex:B rdfs:subClassOf ex:A . ex:x a ex:B .");
    main_store
        .create_branch("sibling", &BranchOptions::default())
        .unwrap();
    let sibling = main_store.branch("sibling").unwrap();
    assert_eq!(
        main_store.snapshot().dataset_id,
        sibling.snapshot().dataset_id
    );
    assert_ne!(main_store.branch_id(), sibling.branch_id());

    // Advance sibling with an edit so it has a commit number >= main's commit.
    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}sib"),
            &format!("{RDF}type"),
            &format!("{EX}B"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&sibling, &GraphRef::Default)
    .unwrap();

    // 1. ReasonerMaintainer detects sibling branch mismatch under both IncrementalOnly and fallback.
    let mut rm = ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default());
    rm.maintain(&main_store, &parity_request()).unwrap();
    assert_eq!(
        rm.freshness(&sibling, &sibling.snapshot()),
        DerivationFreshness::Stale
    );
    let mut inc_only = parity_request();
    inc_only.mode = MaintenanceMode::IncrementalOnly;
    let err = rm.maintain(&sibling, &inc_only).unwrap_err();
    assert_eq!(
        err.downcast_ref::<FallbackRefused>(),
        Some(&FallbackRefused(FallbackReason::DatasetMismatch))
    );
    let fb = rm.maintain(&sibling, &parity_request()).unwrap();
    assert_eq!(fb.executed_method, Method::Full);
    assert_eq!(fb.fallback_reason, Some(FallbackReason::DatasetMismatch));
    assert_eq!(fb.delta.touches_footprint, None);
    assert_eq!(fb.current_state.epoch.branch_id, sibling.branch_id());
    assert!(fb.parity.as_ref().expect("parity").passed);

    // 2. RuleProgramMaintainer detects sibling branch mismatch as DatasetMismatch (not generation change).
    let mut rp = RuleProgramMaintainer::new(
        "[sc: (?x rdf:type ?c) (?c rdfs:subClassOf ?d) -> (?x rdf:type ?d)]",
    )
    .unwrap();
    rp.maintain(&main_store, &parity_request()).unwrap();
    let err = rp.maintain(&sibling, &inc_only).unwrap_err();
    assert_eq!(
        err.downcast_ref::<FallbackRefused>(),
        Some(&FallbackRefused(FallbackReason::DatasetMismatch))
    );
    let fb2 = rp.maintain(&sibling, &parity_request()).unwrap();
    assert_eq!(fb2.fallback_reason, Some(FallbackReason::DatasetMismatch));
    assert_eq!(fb2.current_state.epoch.branch_id, sibling.branch_id());
    assert!(fb2.parity.as_ref().expect("parity").passed);
}

#[test]
fn p1_6_exact_parity_handles_make_temp_and_shacl_af_input_bnode_focus() {
    // 1. Rule with makeTemp(?b) produces fresh blank nodes (store b<N> vs local r0): isomorphism passes.
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(&store, "ex:box1 a ex:Box . ex:box2 a ex:Box .");
    let rules = Profile::Rules(
        "@prefix ex: <http://ex.org/> .
         [mk: (?x rdf:type ex:Box), makeTemp(?b) -> (?x ex:has ?b), (?b rdf:type ex:Slot)]"
            .into(),
    );
    let mut m = ReasonerMaintainer::new(rules, Extras::default(), Inputs::default());
    let rep = m.maintain(&store, &parity_request()).unwrap();
    assert!(rep.inferred_total >= 3);
    assert!(rep.parity.as_ref().expect("parity").passed);

    // 2. Rule with makeSkolem(?b, ?x) produces distinct fresh blank nodes per ?x (4 triples): isomorphism passes.
    let skolem_store = Store::in_memory(StoreOptions::default());
    load_ttl(&skolem_store, "ex:box1 a ex:Box . ex:box2 a ex:Box .");
    let skolem_rules = Profile::Rules(
        "@prefix ex: <http://ex.org/> .
         [sk: (?x rdf:type ex:Box), makeSkolem(?b, ?x) -> (?x ex:has ?b), (?b rdf:type ex:Slot)]"
            .into(),
    );
    let mut skm = ReasonerMaintainer::new(skolem_rules, Extras::default(), Inputs::default());
    let skrep = skm.maintain(&skolem_store, &parity_request()).unwrap();
    assert_eq!(skrep.inferred_total, 4);
    assert!(skrep.parity.as_ref().expect("parity").passed);

    // 3. SHACL-AF deriving a triple about an existing input blank-node focus node passes parity.
    let shacl_store = Store::in_memory(StoreOptions::default());
    load_ttl(
        &shacl_store,
        "ex:PersonShape a sh:NodeShape ;
            sh:targetClass ex:Person ;
            sh:rule [
                a sh:TripleRule ;
                sh:subject sh:this ;
                sh:predicate rdf:type ;
                sh:object ex:Agent
            ] .
         _:blank_focus a ex:Person .",
    );
    let mut sm = ReasonerMaintainer::new(
        Profile::ShaclAf(shacl_af::ShaclAf::default()),
        Extras::default(),
        Inputs::default(),
    );
    let srep = sm.maintain(&shacl_store, &parity_request()).unwrap();
    assert_eq!(srep.inferred_total, 1);
    assert!(srep.parity.as_ref().expect("parity").passed);
}

#[test]
fn p1_7_enforces_work_and_memory_bounds_across_maintainers_and_parity() {
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(
        &store,
        "ex:n0 ex:p ex:n1 .
         ex:n1 ex:p ex:n2 .
         ex:n2 ex:p ex:n3 .
         ex:n3 ex:p ex:n4 .",
    );
    let rules =
        "[tr: (?a <http://ex.org/p> ?b) (?b <http://ex.org/p> ?c) -> (?a <http://ex.org/p> ?c)]";

    // 1. RuleProgramMaintainer: max_inferred = 0 stops nonempty derivation.
    let mut rp = RuleProgramMaintainer::new(rules).unwrap();
    let mut req0 = MaintenanceRequest::default();
    req0.limits.max_inferred = 0;
    assert!(rp.maintain(&store, &req0).is_err());
    assert!(rp.state().is_none());

    // 2. RuleProgramMaintainer: max_iterations = 0 stops nonempty derivation.
    let mut req_iter = MaintenanceRequest::default();
    req_iter.limits.max_iterations = 0;
    assert!(rp.maintain(&store, &req_iter).is_err());

    // 3. RuleProgramMaintainer: max_deletion_visits triggers VisitBoundExceeded and carries telemetry.
    rp.maintain(&store, &parity_request()).unwrap();
    TermTripleDelta {
        added: vec![],
        removed: vec![triple(
            &format!("{EX}n1"),
            &format!("{EX}p"),
            &format!("{EX}n2"),
        )],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();
    let mut visit_strict = parity_request();
    visit_strict.mode = MaintenanceMode::IncrementalOnly;
    visit_strict.limits.max_deletion_visits = Some(1);
    let err = rp.maintain(&store, &visit_strict).unwrap_err();
    assert!(matches!(
        err.downcast_ref::<FallbackRefused>(),
        Some(FallbackRefused(FallbackReason::VisitBoundExceeded {
            limit: 1,
            ..
        }))
    ));
    let mut visit_fb = parity_request();
    visit_fb.limits.max_deletion_visits = Some(1);
    let fb = rp.maintain(&store, &visit_fb).unwrap();
    assert_eq!(fb.executed_method, Method::Full);
    assert!(matches!(
        fb.fallback_reason,
        Some(FallbackReason::VisitBoundExceeded { limit: 1, .. })
    ));
    assert!(fb.budget.deletion_visits > 1);
    assert_eq!(fb.budget.deletion_visit_limit, Some(1));
    assert_eq!(fb.delta.base_removed, 1);
    assert!(fb.parity.as_ref().expect("parity").passed);

    // 4. ReasonerMaintainer: lowered max_inferred = 0 fails even on an incremental no-op.
    let rstore = Store::in_memory(StoreOptions::default());
    load_ttl(&rstore, "ex:B rdfs:subClassOf ex:A . ex:x a ex:B .");
    let mut rm = ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default());
    rm.maintain(&rstore, &MaintenanceRequest::default())
        .unwrap();
    let mut lowered = MaintenanceRequest::default();
    lowered.limits.max_inferred = 0;
    assert!(rm.maintain(&rstore, &lowered).is_err());

    // 5. ReasonerMaintainer: hard memory admission error under IncrementalOnly yields FallbackRefused(MemoryBoundExceeded).
    let tiny_mem = MaintenanceRequest {
        mode: MaintenanceMode::IncrementalOnly,
        limits: DerivationLimits {
            max_memory_bytes: Some(1),
            ..DerivationLimits::default()
        },
        ..MaintenanceRequest::default()
    };
    let err = rm.maintain(&rstore, &tiny_mem).unwrap_err();
    assert!(matches!(
        err.downcast_ref::<FallbackRefused>(),
        Some(FallbackRefused(FallbackReason::MemoryBoundExceeded {
            limit_bytes: 1,
            ..
        }))
    ));

    // 6. Parity reference bounds (max_inferred = 0 and max_memory_bytes = Some(1)) abort before commit.
    let mut p_inferred = parity_request();
    p_inferred.parity.limits.max_inferred = 0;
    assert!(rm.maintain(&rstore, &p_inferred).is_err());

    let mut p_mem = parity_request();
    p_mem.parity.limits.max_memory_bytes = Some(1);
    assert!(rm.maintain(&rstore, &p_mem).is_err());
}

#[test]
fn p2_1_freshness_checks_configured_program_and_rejects_unsupported_provenance() {
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(&store, "ex:B rdfs:subClassOf ex:A . ex:x a ex:B .");

    // 1. Freshness becomes Stale immediately when profile, extras, or inputs change at the same snapshot.
    let mut m = ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default());
    m.maintain(&store, &MaintenanceRequest::default()).unwrap();
    let snap = store.snapshot();
    assert_eq!(m.freshness(&store, &snap), DerivationFreshness::Current);

    m.set_profile(Profile::Rdfs);
    assert_eq!(m.freshness(&store, &snap), DerivationFreshness::Stale);
    m.set_profile(Profile::RdfsSimple);
    assert_eq!(m.freshness(&store, &snap), DerivationFreshness::Current);

    m.set_extras(Extras {
        geo_default_geometry: true,
        ..Extras::default()
    });
    assert_eq!(m.freshness(&store, &snap), DerivationFreshness::Stale);
    m.set_extras(Extras::default());
    assert_eq!(m.freshness(&store, &snap), DerivationFreshness::Current);

    m.set_inputs(Inputs {
        data_graphs: vec![GraphRef::Named(format!("{EX}other"))],
        ..Inputs::default()
    });
    assert_eq!(m.freshness(&store, &snap), DerivationFreshness::Stale);

    // 2. Unsupported ProvenanceMode requests are rejected cleanly without mutating the store.
    let mut bad_rec =
        ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default())
            .with_provenance(ProvenanceMode::DerivationRecord);
    assert!(
        bad_rec
            .maintain(&store, &MaintenanceRequest::default())
            .is_err()
    );

    let mut bad_shacl = ReasonerMaintainer::new(
        Profile::ShaclAf(shacl_af::ShaclAf::default()),
        Extras::default(),
        Inputs::default(),
    )
    .with_provenance(ProvenanceMode::BoundedWitnesses { max_witnesses: 4 });
    assert!(
        bad_shacl
            .maintain(&store, &MaintenanceRequest::default())
            .is_err()
    );
}

#[test]
fn p2_2_zset_verifier_rejects_opposing_duplicates_missing_deletion_and_undecodable_id() {
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(&store, "ex:s ex:p ex:o .");
    let snap = store.snapshot();
    let s = snap.lookup_iri(&format!("{EX}s")).unwrap();
    let p = snap.lookup_iri(&format!("{EX}p")).unwrap();
    let o = snap.lookup_iri(&format!("{EX}o")).unwrap();
    let empty = std::collections::BTreeSet::new();

    // Opposing cancelling duplicate [(t, +1), (t, -1)] must be rejected.
    let dup =
        verify_zset_transition(&snap, &empty, &empty, &[([s, p, o], 1), ([s, p, o], -1)]).unwrap();
    assert!(dup.as_deref().is_some_and(|m| m.contains("duplicate")));

    // Missing deletion must be rejected.
    let del = verify_zset_transition(&snap, &empty, &empty, &[([s, p, o], -1)]).unwrap();
    assert!(del.as_deref().is_some_and(|m| m.contains("absent")));

    // Undecodable term ID must fail closed with Err.
    let bogus = Id::vocab(9_999_999);
    assert!(verify_zset_transition(&snap, &empty, &empty, &[([bogus, p, o], 1)]).is_err());
}

#[test]
fn p2_3_rule_program_derived_only_output_and_local_constant_id_space() {
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(&store, "ex:x a ex:Seed .");

    // 1. Empty rule program over 1 explicit triple must report 0 inferred facts!
    let mut empty_m = RuleProgramMaintainer::new("").unwrap();
    let r = empty_m.maintain(&store, &parity_request()).unwrap();
    assert_eq!(r.inferred_total, 0);
    assert_eq!(r.delta.derived_added, 0);
    assert!(r.parity.as_ref().expect("parity").passed);

    // 2. Rule with a constant absent from the store reports derived facts cleanly and does not
    //    export unresolvable local IDs in inferred_zset.
    let rules = "[r: (?x rdf:type <http://ex.org/Seed>) -> (?x <http://ex.org/OnlyInRule> <http://ex.org/Val>)]";
    let mut lm = RuleProgramMaintainer::new(rules).unwrap();
    let r1 = lm.maintain(&store, &parity_request()).unwrap();
    assert_eq!(r1.inferred_total, 1);
    assert!(r1.parity.as_ref().expect("parity").passed);

    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}y"),
            &format!("{RDF}type"),
            &format!("{EX}Seed"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();
    let r2 = lm.maintain(&store, &parity_request()).unwrap();
    assert_eq!(r2.executed_method, Method::Incremental);
    assert_eq!(r2.inferred_total, 2);
    assert_eq!(r2.delta.derived_added, 1);
    assert!(r2.inferred_zset.is_none());
    assert!(r2.zset_unavailable_reason.is_some());
    assert!(r2.parity.as_ref().expect("parity").passed);
    let decoded = lm.render_inferred_triples(&store.snapshot()).unwrap();
    assert_eq!(decoded.len(), 2);
}

#[test]
fn p2_4_term_triple_delta_deletes_and_replaces_existing_blank_node_triple() {
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(&store, "_:node ex:p ex:old .");

    // Read the stored blank node back from the default graph.
    let snap = store.snapshot();
    let mut stored_bnode = None;
    for k in snap.scan_keys(Perm::Gspo, &[Id::DEFAULT_GRAPH.0]).unwrap() {
        let q = snap.quad_to_terms(&Perm::Gspo.to_quad(&k)).unwrap();
        if let NamedOrBlankNode::BlankNode(b) = q.subject {
            stored_bnode = Some(b);
        }
    }
    let b = stored_bnode.expect("stored blank node");

    // Apply a remove-and-replace edit sharing the existing blank node.
    TermTripleDelta {
        removed: vec![Triple::new(
            b.clone(),
            iri(&format!("{EX}p")),
            Term::NamedNode(iri(&format!("{EX}old"))),
        )],
        added: vec![Triple::new(
            b.clone(),
            iri(&format!("{EX}p")),
            Term::NamedNode(iri(&format!("{EX}new"))),
        )],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();

    // Verify ex:old is gone and ex:new uses the EXACT same stored blank node.
    let snap2 = store.snapshot();
    let mut remaining = Vec::new();
    for k in snap2.scan_keys(Perm::Gspo, &[Id::DEFAULT_GRAPH.0]).unwrap() {
        let q = snap2.quad_to_terms(&Perm::Gspo.to_quad(&k)).unwrap();
        remaining.push(Triple::new(q.subject, q.predicate, q.object));
    }
    assert_eq!(remaining.len(), 1);
    assert_eq!(
        remaining[0],
        Triple::new(
            b,
            iri(&format!("{EX}p")),
            Term::NamedNode(iri(&format!("{EX}new"))),
        )
    );
    let _ = read_inferred_triples_typed(&snap2).unwrap();
}

#[test]
fn p2_5_honest_fallback_and_mismatch_telemetry() {
    // 1. DatasetMismatch and EpochMovedBackwards report touches_footprint == None (never Some(true)).
    let s1 = Store::in_memory(StoreOptions::default());
    let s2 = Store::in_memory(StoreOptions::default());
    load_ttl(&s1, "ex:B rdfs:subClassOf ex:A . ex:x a ex:B .");
    load_ttl(&s2, "ex:B rdfs:subClassOf ex:A . ex:y a ex:B .");
    let mut m = ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default());
    m.maintain(&s1, &MaintenanceRequest::default()).unwrap();

    let mismatch_rep = m.maintain(&s2, &MaintenanceRequest::default()).unwrap();
    assert_eq!(
        mismatch_rep.fallback_reason,
        Some(FallbackReason::DatasetMismatch)
    );
    assert_eq!(mismatch_rep.delta.touches_footprint, None);

    let mut back = mismatch_rep.current_state;
    back.epoch.commit += 50;
    m.set_prior_state(Some(back));
    let back_rep = m.maintain(&s2, &MaintenanceRequest::default()).unwrap();
    assert!(matches!(
        back_rep.fallback_reason,
        Some(FallbackReason::EpochMovedBackwards { .. })
    ));
    assert_eq!(back_rep.delta.touches_footprint, None);

    // 2. VisitBoundExceeded fallback carries actual base_removed and deletion visit telemetry.
    let chain = Store::in_memory(StoreOptions::default());
    let rules = Profile::Rules(
        "@prefix ex: <http://ex.org/> .
         [tr: (?a ex:p ?b), (?b ex:p ?c) -> (?a ex:p ?c)]
         [q: (?a ex:p ?b) -> (?a ex:reach ?b)]"
            .into(),
    );
    let mut ttl = String::new();
    for i in 0..8 {
        ttl.push_str(&format!("ex:n{i} ex:p ex:n{} .\n", i + 1));
    }
    load_ttl(&chain, &ttl);
    let mut cm = ReasonerMaintainer::new(rules, Extras::default(), Inputs::default());
    cm.maintain(&chain, &MaintenanceRequest::default()).unwrap();
    TermTripleDelta {
        added: vec![],
        removed: vec![triple(
            &format!("{EX}n3"),
            &format!("{EX}p"),
            &format!("{EX}n4"),
        )],
    }
    .apply_to_graph(&chain, &GraphRef::Default)
    .unwrap();
    let mut req = parity_request();
    req.limits.max_deletion_visits = Some(1);
    let fb = cm.maintain(&chain, &req).unwrap();
    assert_eq!(fb.executed_method, Method::Full);
    assert!(matches!(
        fb.fallback_reason,
        Some(FallbackReason::VisitBoundExceeded { limit: 1, .. })
    ));
    assert_eq!(fb.delta.base_removed, 1);
    assert!(fb.budget.deletion_visits > 1);
    assert_eq!(fb.budget.deletion_visit_limit, Some(1));
    assert!(fb.budget.peak_memory_bytes > 0);
}
