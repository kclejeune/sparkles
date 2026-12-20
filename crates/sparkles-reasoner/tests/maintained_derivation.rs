//! Integration and regression tests for the unified Maintained Derivation Contract
//! (`sparkles_reasoner::contract`), covering:
//! - exact-mode incremental maintenance (`ReasonerMaintainer` / `FixedPoint<TierProgram>`),
//! - record-based incremental maintenance (`RuleProgramMaintainer` / `FixedPoint<RuleProgram>`),
//! - typed fallback reasons and bounded work/memory fallback controls,
//! - pinned full recomputation (F22 / item 340) and strict `IncrementalOnly` refusal,
//! - F13 `Footprint`-backed freshness (`Current`, `Stale`, `Unknown`),
//! - exact parity verification hook (including Z-set transition verification and deliberate
//!   divergence detection).

use oxrdf::{BlankNode, GraphName, NamedNode, NamedOrBlankNode, Quad, Term, Triple};
use sparkles_core::branch::BranchOptions;
use sparkles_core::id::Id;
use sparkles_core::index::Perm;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_reasoner::contract::{
    BudgetReport, DerivationEpoch, DerivationFreshness, DerivationKind, DerivationLimits,
    DerivationStateId, FallbackReason, FallbackRefused, MaintainedDerivation, MaintenanceMode,
    MaintenanceReport, MaintenanceRequest, ParityConfig, ParityLimits, ParityMode, ParityReport,
    ParityViolation, ProgramIdentity, ProvenanceMode, ReasonerMaintainer, RuleProgramMaintainer,
    TermTripleDelta, read_inferred_triples, read_inferred_triples_typed, verify_rdf_graph_parity,
    verify_staged_txn_parity, verify_store_parity, verify_zset_transition,
};
use sparkles_reasoner::{
    Extras, GraphRef, INFERRED_GRAPH, InferredLimitExceeded, Inputs, MemoryLimitExceeded, Method,
    Profile, TestPostTranslationZSetFault, shacl_af, test_set_post_commit_hook,
    test_set_post_translation_zset_fault, test_set_shacl_write_preparation_fault,
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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
    let mut nv = ReasonerMaintainer::new(novalue, Extras::default(), Inputs::default())
        .with_stratified_negation(false);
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

    // 4. ListMutation fallback under OWL 2 RL (deriving an RDF list triple).
    let mut owl = ReasonerMaintainer::new(Profile::OwlRl, Extras::default(), Inputs::default());
    owl.maintain(&store, &req).unwrap();
    load_ttl(
        &store,
        "ex:myFirst rdfs:subPropertyOf rdf:first . ex:listCell ex:myFirst ex:A .",
    );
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
fn shacl_af_profile_maintains_supported_rules_and_passes_parity() {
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
    assert_eq!(
        m.cache().unwrap().shacl_kept(),
        Some((1, first.current_state.epoch.commit))
    );

    // The next step maintains the inferences, emits their change and passes parity.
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
    assert_eq!(second.executed_method, Method::Incremental);
    assert_eq!(second.fallback_reason, None);
    assert!(second.parity.as_ref().expect("parity").passed);
    assert_eq!(second.inferred_total, 2);
    assert_eq!(second.delta.derived_added, 1);
    assert_eq!(second.delta.derived_removed, 0);
    assert_eq!(second.inferred_zset.as_ref().map(Vec::len), Some(1));

    // IncrementalOnly maintains as well.
    TermTripleDelta {
        added: vec![],
        removed: vec![triple(
            &format!("{EX}alice"),
            &format!("{RDF}type"),
            &format!("{EX}Person"),
        )],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();
    let mut inc_only = parity_request();
    inc_only.mode = MaintenanceMode::IncrementalOnly;
    let third = m.maintain(&store, &inc_only).unwrap();
    assert_eq!(third.executed_method, Method::Incremental);
    assert!(third.parity.as_ref().expect("parity").passed);
    assert_eq!(third.inferred_total, 1);
    assert_eq!(third.delta.derived_removed, 1);
    assert_eq!(
        m.cache().unwrap().shacl_kept(),
        Some((1, third.current_state.epoch.commit))
    );
}

const SHACL_UPDATE_PREFIXES: &str = "PREFIX ex: <http://ex.org/>
PREFIX sh: <http://www.w3.org/ns/shacl#>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
";

fn sparql_update(store: &Store, u: &str) {
    sparkles_core::sparql::update::update(
        store,
        &format!("{SHACL_UPDATE_PREFIXES}{u}"),
        &sparkles_core::sparql::QueryOptions::default(),
    )
    .unwrap();
}

/// A `shacl-af` maintainer over `ttl` after its first, full run.
fn shacl_af_after_full_run(ttl: &str, cfg: shacl_af::ShaclAf) -> (Store, ReasonerMaintainer) {
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(&store, ttl);
    let mut m =
        ReasonerMaintainer::new(Profile::ShaclAf(cfg), Extras::default(), Inputs::default());
    let first = m.maintain(&store, &parity_request()).unwrap();
    assert_eq!(first.executed_method, Method::Full);
    assert!(first.parity.as_ref().expect("parity").passed);
    (store, m)
}

/// Apply the update `u` and maintain the inferences. The step's parity check compares the
/// inferred graph with a full run over the same state, up to the names of the blank
/// nodes the rules make, and the change the step emits with the graphs before and after
/// it, and fails the step on any difference.
fn shacl_af_step(store: &Store, m: &mut ReasonerMaintainer, u: &str) -> MaintenanceReport {
    sparql_update(store, u);
    let rep = m.maintain(store, &parity_request()).unwrap();
    let parity = rep.parity.as_ref().expect("parity");
    assert!(parity.passed, "after `{u}`: {parity:?}");
    if rep.executed_method == Method::Incremental {
        assert_eq!(
            rep.inferred_zset.as_ref().map(Vec::len),
            Some((rep.delta.derived_added + rep.delta.derived_removed) as usize),
            "after `{u}`"
        );
    }
    rep
}

/// Apply `u` and check that the step was maintained.
fn shacl_af_maintained(store: &Store, m: &mut ReasonerMaintainer, u: &str) -> MaintenanceReport {
    let rep = shacl_af_step(store, m, u);
    assert_eq!(rep.executed_method, Method::Incremental, "after `{u}`");
    assert_eq!(rep.fallback_reason, None, "after `{u}`");
    rep
}

fn shacl_af_fixpoint() -> shacl_af::ShaclAf {
    shacl_af::ShaclAf::default()
}

fn shacl_af_one_pass() -> shacl_af::ShaclAf {
    shacl_af::ShaclAf {
        one_pass: true,
        ..shacl_af::ShaclAf::default()
    }
}

const SHACL_TYPES: &str = "
ex:PersonShape a sh:NodeShape ;
    sh:targetClass ex:Person ;
    sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate rdf:type ; sh:object ex:Agent ] .
ex:AgentShape a sh:NodeShape ;
    sh:targetClass ex:Agent ;
    sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate ex:isAgent ; sh:object true ] .
ex:Student rdfs:subClassOf ex:Person .
";

#[test]
fn shacl_af_maintained_inserts_and_deletes_match_full_runs() {
    let (store, mut m) = shacl_af_after_full_run(
        &format!("{SHACL_TYPES} ex:a a ex:Person ."),
        shacl_af_fixpoint(),
    );
    let rep = shacl_af_maintained(&store, &mut m, "INSERT DATA { ex:b a ex:Person }");
    assert_eq!(rep.inferred_total, 4);
    // a class target reads the class hierarchy
    let rep = shacl_af_maintained(&store, &mut m, "INSERT DATA { ex:c a ex:Student }");
    assert_eq!(rep.inferred_total, 6);
    let rep = shacl_af_maintained(&store, &mut m, "DELETE DATA { ex:a a ex:Person }");
    assert_eq!(rep.inferred_total, 4);
    // an inferred triple that is also stated leaves the inferred graph, and comes back
    // when the statement goes
    let rep = shacl_af_maintained(&store, &mut m, "INSERT DATA { ex:b a ex:Agent }");
    assert_eq!(rep.inferred_total, 3);
    assert_eq!(rep.delta.derived_removed, 1);
    let rep = shacl_af_maintained(&store, &mut m, "DELETE DATA { ex:b a ex:Person }");
    assert_eq!(rep.inferred_total, 3);
    let rep = shacl_af_maintained(&store, &mut m, "DELETE DATA { ex:b a ex:Agent }");
    assert_eq!(rep.inferred_total, 2);
    // a change that touches no focus node changes nothing
    let rep = shacl_af_maintained(&store, &mut m, "INSERT DATA { ex:z ex:label \"z\" }");
    assert_eq!(rep.inferred_total, 2);
    assert_eq!(rep.delta.derived_added + rep.delta.derived_removed, 0);
    // a triple written to the inferred graph by hand is taken out again
    sparql_update(
        &store,
        &format!("INSERT DATA {{ GRAPH <{INFERRED_GRAPH}> {{ ex:z ex:isAgent true }} }}"),
    );
    let rep = shacl_af_maintained(&store, &mut m, "INSERT DATA { ex:y ex:label \"y\" }");
    assert_eq!(rep.inferred_total, 2);
    assert_eq!(rep.delta.derived_removed, 1);
}

const SHACL_PROOFS: &str = "
ex:ParentProofShape a sh:NodeShape ;
    sh:targetSubjectsOf ex:parent ;
    sh:rule [ a sh:SPARQLRule ; sh:construct '''
        PREFIX ex: <http://ex.org/>
        CONSTRUCT { ?p ex:hasChild $this } WHERE { $this ex:parent ?p }''' ] .
ex:ChildShape a sh:NodeShape ;
    sh:targetSubjectsOf ex:child ;
    sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate ex:hasChild ;
        sh:object [ sh:path ex:child ] ] .
";

#[test]
fn shacl_af_maintained_two_proof_deletions_match_full_runs() {
    for cfg in [shacl_af_fixpoint(), shacl_af_one_pass()] {
        let (store, mut m) = shacl_af_after_full_run(
            &format!("{SHACL_PROOFS} ex:a ex:parent ex:b . ex:b ex:child ex:a ."),
            cfg,
        );
        let rep = shacl_af_maintained(&store, &mut m, "DELETE DATA { ex:a ex:parent ex:b }");
        assert_eq!(rep.inferred_total, 1, "the other proof keeps the triple");
        assert_eq!(rep.delta.derived_added + rep.delta.derived_removed, 0);
        shacl_af_maintained(&store, &mut m, "INSERT DATA { ex:a ex:parent ex:b }");
        let rep = shacl_af_maintained(&store, &mut m, "DELETE DATA { ex:b ex:child ex:a }");
        assert_eq!(rep.inferred_total, 1, "the first proof keeps the triple");
        let rep = shacl_af_maintained(&store, &mut m, "DELETE DATA { ex:a ex:parent ex:b }");
        assert_eq!(rep.inferred_total, 0, "the last proof is gone");
        assert_eq!(rep.delta.derived_removed, 1);
    }
}

/// The transitive closure of `ex:parent` as `ex:ancestor`, by rules that read what they
/// infer, and rules that make blank nodes.
const SHACL_RECURSIVE: &str = "
ex:ParentShape a sh:NodeShape ;
    sh:targetSubjectsOf ex:parent ;
    sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate ex:ancestor ;
        sh:object [ sh:path ex:parent ] ] .
ex:MiddleShape a sh:NodeShape ;
    sh:targetObjectsOf ex:ancestor ;
    sh:rule [ a sh:SPARQLRule ; sh:construct '''
        PREFIX ex: <http://ex.org/>
        CONSTRUCT { ?c ex:ancestor ?a }
        WHERE { ?c ex:ancestor $this . $this ex:ancestor ?a }''' ] .
ex:CityShape a sh:NodeShape ;
    sh:targetSubjectsOf ex:city ;
    sh:rule [ a sh:SPARQLRule ; sh:construct '''
        PREFIX ex: <http://ex.org/>
        CONSTRUCT { $this ex:address _:a . _:a ex:inCity ?c . _:a a ex:Address }
        WHERE { $this ex:city ?c }''' ] .
ex:AddressShape a sh:NodeShape ;
    sh:targetClass ex:Address ;
    sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate ex:checked ;
        sh:object [ sh:path ex:inCity ] ] .
";

#[test]
fn shacl_af_maintained_recursive_rules_and_blank_nodes_match_full_runs() {
    let (store, mut m) = shacl_af_after_full_run(
        &format!(
            "{SHACL_RECURSIVE} ex:a ex:parent ex:b . ex:b ex:parent ex:c . ex:c ex:parent ex:a .
             ex:a ex:city \"Paris\" ."
        ),
        shacl_af_fixpoint(),
    );
    // the cycle supports itself only through the deleted edge
    let rep = shacl_af_maintained(&store, &mut m, "DELETE DATA { ex:c ex:parent ex:a }");
    assert_eq!(rep.inferred_total, 3 + 4);
    shacl_af_maintained(
        &store,
        &mut m,
        "INSERT DATA { ex:c ex:parent ex:d . ex:d ex:parent ex:a }",
    );
    shacl_af_maintained(&store, &mut m, "INSERT DATA { ex:a ex:city \"Lyon\" }");
    shacl_af_maintained(&store, &mut m, "DELETE DATA { ex:b ex:parent ex:c }");
    shacl_af_maintained(&store, &mut m, "DELETE DATA { ex:a ex:city \"Paris\" }");
    shacl_af_maintained(
        &store,
        &mut m,
        "INSERT DATA { ex:b ex:parent ex:c } ; DELETE DATA { ex:d ex:parent ex:a }",
    );
    shacl_af_maintained(&store, &mut m, "DELETE WHERE { ?x ex:parent ?y }");
    let rep = shacl_af_maintained(&store, &mut m, "DELETE WHERE { ?x ex:city ?y }");
    assert_eq!(rep.inferred_total, 0);
}

const SHACL_ORDERED: &str = "
ex:FirstShape a sh:NodeShape ;
    sh:targetClass ex:Person ;
    sh:rule [ a sh:TripleRule ; sh:order 1 ; sh:subject sh:this ; sh:predicate rdf:type ;
        sh:object ex:Agent ] .
ex:SecondShape a sh:NodeShape ;
    sh:targetClass ex:Agent ;
    sh:rule [ a sh:TripleRule ; sh:order 2 ; sh:subject sh:this ; sh:predicate ex:status ;
        sh:object ex:Active ] .
ex:ThirdShape a sh:NodeShape ;
    sh:targetClass ex:Agent ;
    sh:rule [ a sh:TripleRule ; sh:order 0 ; sh:subject sh:this ; sh:predicate ex:early ;
        sh:object true ] .
";

#[test]
fn shacl_af_maintained_order_groups_match_full_runs() {
    for cfg in [shacl_af_fixpoint(), shacl_af_one_pass()] {
        let (store, mut m) =
            shacl_af_after_full_run(&format!("{SHACL_ORDERED} ex:a a ex:Person ."), cfg);
        let rep = shacl_af_maintained(&store, &mut m, "INSERT DATA { ex:b a ex:Agent }");
        // order 0 runs before ex:a's type is inferred
        assert_eq!(rep.inferred_total, 4);
        shacl_af_maintained(&store, &mut m, "INSERT DATA { ex:b a ex:Person }");
        shacl_af_maintained(&store, &mut m, "DELETE DATA { ex:b a ex:Agent }");
        shacl_af_maintained(&store, &mut m, "DELETE DATA { ex:a a ex:Person }");
        // changing a rule's order changes the shapes: all orders must be evaluated in their new order
        let rep = shacl_af_step(
            &store,
            &mut m,
            "DELETE { ?r sh:order 0 } INSERT { ?r sh:order 3 }
             WHERE { ex:ThirdShape sh:rule ?r . ?r sh:order 0 }",
        );
        assert_eq!(rep.executed_method, Method::Incremental);
        assert_eq!(rep.fallback_reason, None);
        shacl_af_maintained(&store, &mut m, "INSERT DATA { ex:c a ex:Agent }");
        shacl_af_maintained(&store, &mut m, "DELETE DATA { ex:c a ex:Agent }");
    }
}

#[test]
fn shacl_af_schema_changes_preserve_maintenance() {
    let (store, mut m) = shacl_af_after_full_run(
        &format!("{SHACL_TYPES} ex:a a ex:Person ."),
        shacl_af_fixpoint(),
    );
    let rep = shacl_af_step(
        &store,
        &mut m,
        "INSERT DATA { ex:PersonShape sh:targetClass ex:Robot }",
    );
    assert_eq!(rep.executed_method, Method::Incremental);
    assert_eq!(rep.fallback_reason, None);
    let rep = shacl_af_maintained(&store, &mut m, "INSERT DATA { ex:r a ex:Robot }");
    assert_eq!(rep.inferred_total, 4);
    let rep = shacl_af_step(
        &store,
        &mut m,
        "INSERT DATA { ex:Robot rdfs:subClassOf ex:Agent }",
    );
    assert_eq!(rep.executed_method, Method::Incremental);
    assert_eq!(rep.fallback_reason, None);
    shacl_af_maintained(&store, &mut m, "DELETE DATA { ex:r a ex:Robot }");

    // Even a strict step admits the new shapes.
    sparql_update(&store, "INSERT DATA { ex:New a sh:NodeShape }");
    let before = read_inferred_triples(&store.snapshot()).unwrap();
    let mut inc_only = parity_request();
    inc_only.mode = MaintenanceMode::IncrementalOnly;
    assert_eq!(
        m.maintain(&store, &inc_only).unwrap().executed_method,
        Method::Incremental
    );
    assert_eq!(read_inferred_triples(&store.snapshot()).unwrap(), before);
}

#[test]
fn shacl_af_separate_shapes_graph_changes_are_maintained() {
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(&store, "ex:a a ex:Person .");
    let shapes = "http://ex.org/shapes";
    store
        .load(&[Source::from_bytes(
            format!(
                "@prefix ex: <{EX}> .
                 @prefix rdf: <{RDF}> .
                 @prefix rdfs: <{RDFS}> .
                 @prefix sh: <http://www.w3.org/ns/shacl#> .
                 {SHACL_TYPES}"
            )
            .into_bytes(),
            RdfFormat::Turtle,
            Some(iri(shapes)),
        )])
        .unwrap();
    let cfg = shacl_af::ShaclAf {
        shapes: vec![shapes.into()],
        ..shacl_af::ShaclAf::default()
    };
    let mut m =
        ReasonerMaintainer::new(Profile::ShaclAf(cfg), Extras::default(), Inputs::default());
    let first = m.maintain(&store, &parity_request()).unwrap();
    assert_eq!(first.executed_method, Method::Full);
    assert_eq!(first.inferred_total, 2);
    let rep = shacl_af_maintained(&store, &mut m, "INSERT DATA { ex:b a ex:Person }");
    assert_eq!(rep.inferred_total, 4);
    let rep = shacl_af_step(
        &store,
        &mut m,
        &format!("INSERT DATA {{ GRAPH <{shapes}> {{ ex:AgentShape sh:targetClass ex:Robot }} }}"),
    );
    assert_eq!(rep.executed_method, Method::Incremental);
    assert_eq!(rep.fallback_reason, None);
    let rep = shacl_af_maintained(&store, &mut m, "INSERT DATA { ex:r a ex:Robot }");
    assert_eq!(rep.inferred_total, 5);
}

#[test]
fn shacl_af_multi_step_rules_follow_remote_deletions() {
    let ttl = "ex:S a sh:NodeShape ; sh:targetClass ex:Person ;
         sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate ex:gp ;
            sh:object [ sh:path ( ex:parent ex:parent ) ] ] .
         ex:a a ex:Person ; ex:parent ex:b . ex:b ex:parent ex:c .";
    let (store, mut m) = shacl_af_after_full_run(ttl, shacl_af_fixpoint());
    assert!(m.cache().unwrap().shacl_kept().is_some());
    let rep = shacl_af_maintained(
        &store,
        &mut m,
        "INSERT DATA { ex:d a ex:Person ; ex:parent ex:a }",
    );
    assert_eq!(rep.inferred_total, 2);
    sparql_update(&store, "DELETE DATA { ex:b ex:parent ex:c }");
    let rep = m.maintain(&store, &incremental_only()).unwrap();
    assert_eq!(rep.executed_method, Method::Incremental);
    assert!(rep.parity.as_ref().expect("parity").passed);
    assert_eq!(rep.inferred_total, 1);
}

#[test]
fn shacl_af_without_a_cache_runs_in_full_with_its_reason() {
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(&store, &format!("{SHACL_TYPES} ex:a a ex:Person ."));
    let mut m = ReasonerMaintainer::new(
        Profile::ShaclAf(shacl_af::ShaclAf::default()),
        Extras::default(),
        Inputs::default(),
    )
    .with_cache(None);
    m.maintain(&store, &parity_request()).unwrap();
    let rep = shacl_af_step(&store, &mut m, "INSERT DATA { ex:b a ex:Person }");
    assert_eq!(rep.executed_method, Method::Full);
    assert!(
        matches!(
            rep.fallback_reason,
            Some(FallbackReason::NoPriorState { .. })
        ),
        "{:?}",
        rep.fallback_reason
    );
    assert_eq!(rep.inferred_total, 4);

    // pinned full recomputation keeps the state for the next maintained step
    let mut m = ReasonerMaintainer::new(
        Profile::ShaclAf(shacl_af::ShaclAf::default()),
        Extras::default(),
        Inputs::default(),
    );
    let mut pinned = parity_request();
    pinned.mode = MaintenanceMode::PinnedFullRecompute;
    let rep = m.maintain(&store, &pinned).unwrap();
    assert_eq!(rep.executed_method, Method::Full);
    shacl_af_maintained(&store, &mut m, "DELETE DATA { ex:b a ex:Person }");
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
    let bogus = Id::new(sparkles_core::id::Tag::Vocab, 9_999_999);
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

// =========================================================================
// Round 2 review regression tests (R2 P1 #1 - #7 and R2 P2 #1 - #3)
// =========================================================================

struct PostCommitHookGuard;

impl PostCommitHookGuard {
    fn install(hook: impl Fn() + Send + Sync + 'static) -> Self {
        test_set_post_commit_hook(Some(Arc::new(hook)));
        Self
    }
}

impl Drop for PostCommitHookGuard {
    fn drop(&mut self) {
        test_set_post_commit_hook(None);
    }
}

struct PostTranslationFaultGuard;

impl PostTranslationFaultGuard {
    fn install(fault: TestPostTranslationZSetFault) -> Self {
        test_set_post_translation_zset_fault(Some(fault));
        Self
    }
}

impl Drop for PostTranslationFaultGuard {
    fn drop(&mut self) {
        test_set_post_translation_zset_fault(None);
    }
}

#[test]
fn r2_p1_1_commit_with_snapshot_pins_exact_epoch_across_short_history_and_compaction() {
    // 0. Direct `WriteTxn::commit_with_snapshot()` arc identity check: with no concurrent
    //    writer, the returned `Arc<Snapshot>` is the exact published snapshot arc.
    let direct = Store::in_memory(StoreOptions {
        memory_commit_ring: 1,
        history_cache_bytes: 0,
        ..StoreOptions::default()
    });
    {
        let mut txn = direct.write();
        let mut labels = std::collections::HashMap::new();
        let q = txn
            .encode_quad(
                &Quad::new(
                    iri(&format!("{EX}direct_s")),
                    iri(&format!("{EX}direct_p")),
                    Term::NamedNode(iri(&format!("{EX}direct_o"))),
                    GraphName::DefaultGraph,
                ),
                &mut labels,
            )
            .unwrap();
        txn.insert(q).unwrap();
        let (receipt, committed_snap) = txn.commit_with_snapshot().unwrap();
        let published_snap = direct.snapshot();
        assert!(
            Arc::ptr_eq(&committed_snap, &published_snap),
            "commit_with_snapshot must return the exact published Arc<Snapshot>"
        );
        assert_eq!(committed_snap.commit, receipt.commit.seq);
    }

    // 1. Short in-memory history retention: a deterministic post-commit barrier fires
    //    immediately after `txn.commit_with_snapshot()` and BEFORE `finish()` reads
    //    `committed_epoch`, unblocking a competing writer thread via channels to commit
    //    4 times and evict the reasoner's commit from `memory_commit_ring = 1`.
    let store = Arc::new(Store::in_memory(StoreOptions {
        memory_commit_ring: 1,
        history_cache_bytes: 0,
        ..StoreOptions::default()
    }));
    load_ttl(&store, "ex:B rdfs:subClassOf ex:A . ex:x a ex:B .");
    let mut m = ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default());
    m.maintain(&store, &parity_request()).unwrap();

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

    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let store_bg = store.clone();
    let writer_handle = std::thread::spawn(move || {
        go_rx.recv().unwrap();
        for i in 0..4 {
            TermTripleDelta {
                added: vec![triple(
                    &format!("{EX}race{i}"),
                    &format!("{RDF}type"),
                    &format!("{EX}B"),
                )],
                removed: vec![],
            }
            .apply_to_graph(&store_bg, &GraphRef::Default)
            .unwrap();
        }
        let _ = done_tx.send(());
    });

    let hook_ran = Arc::new(AtomicBool::new(false));
    let hook_ran_cb = hook_ran.clone();
    let go_tx = Mutex::new(Some(go_tx));
    let done_rx = Mutex::new(Some(done_rx));
    let rep = {
        let _guard = PostCommitHookGuard::install(move || {
            if !hook_ran_cb.swap(true, Ordering::SeqCst) {
                if let Some(tx) = go_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = done_rx.lock().unwrap().take() {
                    rx.recv().unwrap();
                }
            }
        });
        m.maintain(&store, &parity_request()).unwrap()
    };
    writer_handle.join().unwrap();
    assert!(hook_ran.load(Ordering::SeqCst));
    let receipt_seq = rep
        .reason_report
        .as_ref()
        .unwrap()
        .receipt
        .as_ref()
        .unwrap()
        .commit
        .seq;
    // Reported epoch MUST equal the exact committed receipt seq even though history evicted
    // it before `finish()` read `committed_epoch`.
    assert_eq!(rep.current_state.epoch.commit, receipt_seq);
    assert!(store.snapshot().commit >= receipt_seq + 4);
    assert_eq!(
        m.freshness(&store, &store.snapshot()),
        DerivationFreshness::Stale
    );

    // 2. Persistent store: compaction runs deterministically RIGHT AFTER `commit_with_snapshot()`
    //    and BEFORE `finish()` captures `committed_epoch`, changing the generation at the
    //    SAME commit sequence; reported epoch must retain the exact published generation.
    let dir = tempfile::tempdir().unwrap();
    let pstore = Arc::new(
        Store::open(&dir.path().join("r2_p1_1_compact"), StoreOptions::default()).unwrap(),
    );
    load_ttl(&pstore, "ex:B rdfs:subClassOf ex:A . ex:x a ex:B .");
    let mut pm = ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default());
    let init = pm.maintain(&pstore, &parity_request()).unwrap();
    let pre_gen = init.current_state.epoch.generation_uid;

    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}z"),
            &format!("{RDF}type"),
            &format!("{EX}B"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&pstore, &GraphRef::Default)
    .unwrap();

    let compact_ran = Arc::new(AtomicBool::new(false));
    let compact_ran_cb = compact_ran.clone();
    let pstore_cb = pstore.clone();
    let crep = {
        let _guard = PostCommitHookGuard::install(move || {
            if !compact_ran_cb.swap(true, Ordering::SeqCst) {
                pstore_cb.compact().unwrap();
            }
        });
        pm.maintain(&pstore, &parity_request()).unwrap()
    };
    assert!(compact_ran.load(Ordering::SeqCst));
    let post_compact_snap = pstore.snapshot();
    assert_eq!(crep.current_state.epoch.commit, post_compact_snap.commit);
    assert_eq!(crep.current_state.epoch.generation_uid, pre_gen);
    assert_ne!(
        crep.current_state.epoch.generation_uid,
        post_compact_snap.generation.uid
    );
}

#[test]
fn r2_p1_2_independent_staged_graph_parity_catches_perturbation_and_bulk_quads() {
    // 1. Transactional perturbation: stage the valid incremental write AND an extra
    //    spurious quad in INFERRED_GRAPH not reflected in `change_triples`.
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(&store, "ex:B rdfs:subClassOf ex:A . ex:x a ex:B .");
    let mut m = ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default());
    m.maintain(&store, &parity_request()).unwrap();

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

    let expected_new = triple(&format!("{EX}y"), &format!("{RDF}type"), &format!("{EX}A"));
    let spurious = triple(
        &format!("{EX}spurious"),
        &format!("{RDF}type"),
        &format!("{EX}A"),
    );
    let mut txn = store.write();
    let g = txn.intern(&Term::NamedNode(iri(INFERRED_GRAPH))).unwrap();
    let mut labels = std::collections::HashMap::new();
    let q_ok = txn
        .encode_quad(
            &Quad::new(
                expected_new.subject.clone(),
                expected_new.predicate.clone(),
                expected_new.object.clone(),
                GraphName::NamedNode(iri(INFERRED_GRAPH)),
            ),
            &mut labels,
        )
        .unwrap();
    txn.insert([q_ok[0], q_ok[1], q_ok[2], g]).unwrap();
    let change_triples = vec![(expected_new.clone(), 1i64)];
    let pcfg = ParityConfig {
        mode: ParityMode::CompareAgainstBoundedFull,
        fail_on_mismatch: false,
        verify_zset: true,
        ..ParityConfig::default()
    };
    // Unperturbed staged transaction passes.
    let ok_rep = verify_staged_txn_parity(
        &store,
        &txn,
        &Profile::RdfsSimple,
        &Extras::default(),
        &Inputs::default(),
        2,
        Method::Incremental,
        Some(&change_triples),
        &pcfg,
    )
    .unwrap();
    assert!(
        ok_rep.passed,
        "unperturbed staged txn should pass: {ok_rep:?}"
    );

    // Perturb the staged INFERRED_GRAPH independently of `change_triples`: parity MUST fail
    // on BOTH the graph diff and the Z-set transition check.
    let q_bad = txn
        .encode_quad(
            &Quad::new(
                spurious.subject.clone(),
                spurious.predicate.clone(),
                spurious.object.clone(),
                GraphName::NamedNode(iri(INFERRED_GRAPH)),
            ),
            &mut labels,
        )
        .unwrap();
    txn.insert([q_bad[0], q_bad[1], q_bad[2], g]).unwrap();
    let bad_rep = verify_staged_txn_parity(
        &store,
        &txn,
        &Profile::RdfsSimple,
        &Extras::default(),
        &Inputs::default(),
        2,
        Method::Incremental,
        Some(&change_triples),
        &pcfg,
    )
    .unwrap();
    assert!(!bad_rep.passed, "perturbed staged txn must fail parity");
    let mm = bad_rep.mismatch.expect("mismatch details");
    assert_eq!(mm.extra_count, 1);
    assert!(mm.zset_mismatch.is_some());
    drop(txn);

    // 2. Buffered bulk-insert staging (`bulk_threshold: 2`): `txn.view()` alone does NOT
    //    contain buffered bulk quads, so `verify_staged_txn_parity` must read `staged_bulk_quads`.
    let bstore = Store::in_memory(StoreOptions {
        bulk_threshold: 2,
        ..StoreOptions::default()
    });
    load_ttl(
        &bstore,
        "ex:B rdfs:subClassOf ex:A . ex:x1 a ex:B . ex:x2 a ex:B . ex:x3 a ex:B .",
    );
    let mut btxn = bstore.write();
    let bg = btxn.intern(&Term::NamedNode(iri(INFERRED_GRAPH))).unwrap();
    let mut blabels = std::collections::HashMap::new();
    let mut bulk_quads = Vec::new();
    for i in 1..=3 {
        let t = triple(
            &format!("{EX}x{i}"),
            &format!("{RDF}type"),
            &format!("{EX}A"),
        );
        let q = btxn
            .encode_quad(
                &Quad::new(
                    t.subject,
                    t.predicate,
                    t.object,
                    GraphName::NamedNode(iri(INFERRED_GRAPH)),
                ),
                &mut blabels,
            )
            .unwrap();
        bulk_quads.push([q[0], q[1], q[2], bg]);
    }
    btxn.insert_bulk(bulk_quads).unwrap();
    assert!(
        !btxn.staged_bulk_quads().is_empty(),
        "bulk quads must be buffered past bulk_threshold"
    );
    let bulk_ok = verify_staged_txn_parity(
        &bstore,
        &btxn,
        &Profile::RdfsSimple,
        &Extras::default(),
        &Inputs::default(),
        3,
        Method::Full,
        None,
        &pcfg,
    )
    .unwrap();
    assert!(
        bulk_ok.passed,
        "valid bulk-staged txn must pass: {bulk_ok:?}"
    );

    // Perturb buffered bulk quads with a spurious triple and assert parity catches it.
    let q_spurious = btxn
        .encode_quad(
            &Quad::new(
                spurious.subject,
                spurious.predicate,
                spurious.object,
                GraphName::NamedNode(iri(INFERRED_GRAPH)),
            ),
            &mut blabels,
        )
        .unwrap();
    btxn.insert_bulk(vec![
        [q_spurious[0], q_spurious[1], q_spurious[2], bg],
        [q_spurious[0], q_spurious[1], q_spurious[2], bg],
        [q_spurious[0], q_spurious[1], q_spurious[2], bg],
    ])
    .unwrap();
    let bulk_bad = verify_staged_txn_parity(
        &bstore,
        &btxn,
        &Profile::RdfsSimple,
        &Extras::default(),
        &Inputs::default(),
        3,
        Method::Full,
        None,
        &pcfg,
    )
    .unwrap();
    assert!(!bulk_bad.passed, "spurious bulk quad must fail parity");
    assert_eq!(bulk_bad.mismatch.unwrap().extra_count, 1);
    drop(btxn);
}

#[test]
fn r2_p1_3_abort_restores_relation_facts_witnesses_and_survives_warning_oom() {
    // 1. Property-chain last-edge deletion (from tests/rule_programs.rs): observer rejects,
    //    then strict IncrementalOnly retry MUST delete the derived chain triple AND preserve
    //    witnesses cleanly.
    let chain_rules = Profile::Rules(
        "@prefix ex: <http://ex.org/> .
         .decl p1(x, y)
         .decl p2(x, y)
         .decl p3(x, y)
         p1(?x, ?y) :- (?x ex:c1 ?y) .
         p2(?x, ?z) :- p1(?x, ?y), (?y ex:c2 ?z) .
         p3(?x, ?z) :- p2(?x, ?y), (?y ex:c3 ?z) .
         (?x ex:h4 ?z) :- p3(?x, ?y), (?y ex:c4 ?z) ."
            .into(),
    );
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(
        &store,
        "ex:a0 ex:c1 ex:a1 . ex:a1 ex:c2 ex:a2 . ex:a2 ex:c3 ex:a3 . ex:a3 ex:c4 ex:a4 .",
    );
    let mut m = ReasonerMaintainer::new(chain_rules, Extras::default(), Inputs::default())
        .with_provenance(ProvenanceMode::BoundedWitnesses { max_witnesses: 4 });
    let init = m.maintain(&store, &parity_request()).unwrap();
    assert_eq!(init.inferred_total, 1);
    assert!(init.witness_report.is_some());
    let chain_fact = format!("<{EX}a0> <{EX}h4> <{EX}a4>");
    assert!(
        read_inferred_triples(&store.snapshot())
            .unwrap()
            .contains(&chain_fact)
    );

    // Delete the chain's last edge (connected to ex:h4 ONLY through internal relation p3).
    TermTripleDelta {
        added: vec![],
        removed: vec![triple(
            &format!("{EX}a3"),
            &format!("{EX}c4"),
            &format!("{EX}a4"),
        )],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();

    // Observer rejects before commit.
    let mut reject_req = parity_request();
    reject_req.parity.hook = Some(Arc::new(|_| {
        anyhow::bail!("observer rejected chain delete")
    }));
    let err = m.maintain(&store, &reject_req).unwrap_err();
    assert!(err.to_string().contains("observer rejected chain delete"));
    assert!(
        read_inferred_triples(&store.snapshot())
            .unwrap()
            .contains(&chain_fact),
        "aborted delete must leave INFERRED_GRAPH unchanged"
    );

    // Strict IncrementalOnly retry MUST rebuild relation facts and delete `chain_fact`!
    let mut strict_req = parity_request();
    strict_req.mode = MaintenanceMode::IncrementalOnly;
    let retry = m.maintain(&store, &strict_req).unwrap();
    assert_eq!(retry.executed_method, Method::Incremental);
    assert!(retry.parity.as_ref().expect("parity").passed);
    assert_eq!(retry.inferred_total, 0);
    assert!(
        !read_inferred_triples(&store.snapshot())
            .unwrap()
            .contains(&chain_fact),
        "strict retry after abort must remove chain fact via rebuilt relation facts"
    );
    assert!(retry.witness_report.is_some());

    // 2. Warning allocation error at `extend_borrowed` under tight memory must NOT drop the
    //    cache receipt before `finish` receives it.
    let wstore = Store::in_memory(StoreOptions::default());
    load_ttl(&wstore, "ex:B rdfs:subClassOf ex:A . ex:x a ex:B .");
    let mut wm = ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default());
    let w1 = wm
        .maintain(&wstore, &MaintenanceRequest::default())
        .unwrap();
    let baseline_mem = w1.budget.peak_memory_bytes as usize;

    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}y"),
            &format!("{RDF}type"),
            &format!("{EX}B"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&wstore, &GraphRef::Default)
    .unwrap();

    // Return a 2 MiB inspect warning while capping max_memory_bytes below 2 MiB (but well
    // above the small closure update) so `warnings.extend_borrowed(&inspected)` OOMs.
    let mut warn_oom_req = MaintenanceRequest {
        mode: MaintenanceMode::IncrementalOnly,
        limits: DerivationLimits {
            max_memory_bytes: Some(baseline_mem.saturating_add(512 << 10)),
            ..DerivationLimits::default()
        },
        inspect: Some(Arc::new(|_| Ok(vec!["w".repeat(2 << 20)]))),
        ..MaintenanceRequest::default()
    };
    let err = wm.maintain(&wstore, &warn_oom_req).unwrap_err();
    assert!(
        matches!(
            err.downcast_ref::<FallbackRefused>(),
            Some(FallbackRefused(FallbackReason::MemoryBoundExceeded { .. }))
        ),
        "expected MemoryBoundExceeded refusal from inspect warning OOM, got: {err:#}"
    );

    // Subsequent strict retry without the giant warning MUST still find the preserved cache!
    warn_oom_req.inspect = None;
    warn_oom_req.limits.max_memory_bytes = None;
    let ok = wm.maintain(&wstore, &warn_oom_req).unwrap();
    assert_eq!(ok.executed_method, Method::Incremental);
    assert_eq!(ok.inferred_total, 2);
}

#[test]
fn r2_p1_4_shacl_af_fresh_reference_bnode_disjoint_from_preserved_input_bnode() {
    let store = Store::in_memory(StoreOptions::default());
    // Allocate two blank nodes (b0 and b1), then delete b0 so ONLY b1 remains as an input
    // blank node. In the isolated reference copy, b1 is copied as b0, and the SHACL rule's
    // fresh blank node is allocated as b1 — directly colliding with the original input label.
    let b0_triple = {
        let mut txn = store.write();
        let b0 = txn.new_bnode();
        let b1 = txn.new_bnode();
        let rdf_type = txn
            .intern(&Term::NamedNode(iri(&format!("{RDF}type"))))
            .unwrap();
        let discard = txn
            .intern(&Term::NamedNode(iri(&format!("{EX}Discard"))))
            .unwrap();
        let item = txn
            .intern(&Term::NamedNode(iri(&format!("{EX}Item"))))
            .unwrap();
        txn.insert([b0, rdf_type, discard, Id::DEFAULT_GRAPH])
            .unwrap();
        txn.insert([b1, rdf_type, item, Id::DEFAULT_GRAPH]).unwrap();
        txn.commit().unwrap();
        let snap = store.snapshot();
        let mut found = None;
        for k in snap.scan_keys(Perm::Gspo, &[Id::DEFAULT_GRAPH.0]).unwrap() {
            let q = snap.quad_to_terms(&Perm::Gspo.to_quad(&k)).unwrap();
            if q.object == Term::NamedNode(iri(&format!("{EX}Discard"))) {
                found = Some(Triple::new(q.subject, q.predicate, q.object));
            }
        }
        found.unwrap()
    };
    TermTripleDelta {
        added: vec![],
        removed: vec![b0_triple],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();

    // Add a SHACL-AF SPARQLRule CONSTRUCT creating a fresh blank node linked to the retained
    // input blank node.
    load_ttl(
        &store,
        "ex:GenShape a sh:NodeShape ;
             sh:targetClass ex:Item ;
             sh:rule [
                 a sh:SPARQLRule ;
                 sh:construct \"\"\"
                     PREFIX ex: <http://ex.org/>
                     CONSTRUCT { $this ex:hasBlank _:fresh . _:fresh a ex:Generated . }
                     WHERE { $this a ex:Item . }
                 \"\"\" ;
             ] .",
    );

    let mut m = ReasonerMaintainer::new(
        Profile::ShaclAf(shacl_af::ShaclAf::default()),
        Extras::default(),
        Inputs::default(),
    );
    let rep = m.maintain(&store, &parity_request()).unwrap();
    assert_eq!(rep.inferred_total, 2);
    let parity = rep.parity.as_ref().expect("parity report");
    assert!(
        parity.passed,
        "SHACL-AF fresh reference blank node must not collide with preserved input bnode: {parity:?}"
    );
}

#[test]
fn r2_p1_5_hard_byte_ceilings_simultaneous_staging_and_isomorphism_bounds() {
    // 1. Record-mode staging clone admission under tight `max_memory_bytes`.
    let store = Store::in_memory(StoreOptions::default());
    let mut ttl = String::new();
    for i in 0..80 {
        ttl.push_str(&format!("ex:n{i} ex:p ex:v{i} .\n"));
    }
    load_ttl(&store, &ttl);
    let mut rp = RuleProgramMaintainer::new(
        "@prefix ex: <http://ex.org/> . [r: (?x ex:p ?y) -> (?x ex:q ?y)]",
    )
    .unwrap();
    let r1 = rp.maintain(&store, &MaintenanceRequest::default()).unwrap();
    assert_eq!(r1.inferred_total, 80);

    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}n99"),
            &format!("{EX}p"),
            &format!("{EX}v99"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();

    // Cap max_memory_bytes below what the prior derived set + staged FixedPoint clone need.
    let tight_req = MaintenanceRequest {
        mode: MaintenanceMode::IncrementalOnly,
        limits: DerivationLimits {
            max_memory_bytes: Some(256),
            ..DerivationLimits::default()
        },
        ..MaintenanceRequest::default()
    };
    let err = rp.maintain(&store, &tight_req).unwrap_err();
    assert!(
        matches!(
            err.downcast_ref::<FallbackRefused>(),
            Some(FallbackRefused(FallbackReason::MemoryBoundExceeded { .. }))
        ),
        "tight staging memory limit must return FallbackRefused(MemoryBoundExceeded), got: {err:#}"
    );
    assert_eq!(
        rp.state().unwrap().epoch.commit,
        r1.current_state.epoch.commit
    );

    // 2. Parity shared budget fails before commit when maintained + reference exceed limit.
    let mut tight_parity = parity_request();
    tight_parity.parity.limits.max_memory_bytes = Some(1024);
    assert!(rp.maintain(&store, &tight_parity).is_err());
    assert_eq!(
        rp.state().unwrap().epoch.commit,
        r1.current_state.epoch.commit
    );

    // 3. Isomorphism recursion depth cap & O(N) shared-signature handling (>256 fresh nodes).
    let mut m_set = std::collections::HashSet::new();
    let mut r_set = std::collections::HashSet::new();
    let p = iri(&format!("{EX}tag"));
    let o = Term::NamedNode(iri(&format!("{EX}Same")));
    for i in 0..300 {
        m_set.insert(Triple::new(
            NamedOrBlankNode::BlankNode(BlankNode::new_unchecked(format!("m{i}"))),
            p.clone(),
            o.clone(),
        ));
        r_set.insert(Triple::new(
            NamedOrBlankNode::BlankNode(BlankNode::new_unchecked(format!("r{i}"))),
            p.clone(),
            o.clone(),
        ));
    }
    let iso_rep = verify_rdf_graph_parity(
        &m_set,
        &r_set,
        &std::collections::HashSet::new(),
        300,
        DerivationEpoch::from_store(&store, &store.snapshot()),
        BudgetReport::default(),
        4,
        None,
    );
    assert!(!iso_rep.passed);
    assert!(
        iso_rep
            .unsupported_reason
            .as_deref()
            .is_some_and(|r| r.contains("recursion depth")),
        "expected depth-bound unsupported_reason, got: {iso_rep:?}"
    );
}

#[test]
fn r2_p1_6_shacl_af_enforces_total_iteration_ceiling_in_maintenance_and_parity() {
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(
        &store,
        "ex:x a ex:A .
         ex:S a sh:NodeShape ;
             sh:targetClass ex:A ;
             sh:rule [
                 a sh:TripleRule ;
                 sh:subject sh:this ;
                 sh:predicate rdf:type ;
                 sh:object ex:B ;
             ] .",
    );
    let mut m = ReasonerMaintainer::new(
        Profile::ShaclAf(shacl_af::ShaclAf::default()),
        Extras::default(),
        Inputs::default(),
    );

    // 1. Maintenance pass with max_iterations = 0 must fail before commit.
    let mut zero_maint = MaintenanceRequest::default();
    zero_maint.limits.max_iterations = 0;
    let err = m.maintain(&store, &zero_maint).unwrap_err();
    assert!(
        err.to_string().contains("iteration"),
        "expected iteration limit error in maintenance, got: {err:#}"
    );
    assert!(read_inferred_triples(&store.snapshot()).unwrap().is_empty());
    assert!(m.state().is_none());

    // 2. Unrestricted maintenance + parity max_iterations = 0 must fail parity before commit.
    let mut zero_parity = parity_request();
    zero_parity.parity.limits.max_iterations = 0;
    let err2 = m.maintain(&store, &zero_parity).unwrap_err();
    assert!(
        err2.to_string().contains("iteration"),
        "expected iteration limit error in parity reference, got: {err2:#}"
    );
    assert!(read_inferred_triples(&store.snapshot()).unwrap().is_empty());
    assert!(m.state().is_none());
}

#[test]
fn r2_p1_7_record_mode_replacement_under_max_inferred_and_zero_deletion_budget_insert() {
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(&store, "ex:a ex:p ex:b .");
    let mut rp = RuleProgramMaintainer::new(
        "@prefix ex: <http://ex.org/> . [c: (?x ex:p ?y) -> (?x ex:q ?y)]",
    )
    .unwrap();
    let r1 = rp.maintain(&store, &parity_request()).unwrap();
    assert_eq!(r1.inferred_total, 1);

    // 1. 1-for-1 replacement under max_inferred = 1 must SUCCEED incrementally.
    TermTripleDelta {
        removed: vec![triple(
            &format!("{EX}a"),
            &format!("{EX}p"),
            &format!("{EX}b"),
        )],
        added: vec![triple(
            &format!("{EX}c"),
            &format!("{EX}p"),
            &format!("{EX}d"),
        )],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();

    let mut replace_req = parity_request();
    replace_req.mode = MaintenanceMode::IncrementalOnly;
    replace_req.limits.max_inferred = 1;
    let r2 = rp.maintain(&store, &replace_req).unwrap();
    assert_eq!(r2.executed_method, Method::Incremental);
    assert_eq!(r2.inferred_total, 1);
    assert_eq!(r2.delta.derived_added, 1);
    assert_eq!(r2.delta.derived_removed, 1);
    assert!(r2.parity.as_ref().expect("parity").passed);

    // 2. 1-for-2 replacement under max_inferred = 1 must fail with typed InferredLimitExceeded
    //    and leave prior state intact.
    TermTripleDelta {
        removed: vec![triple(
            &format!("{EX}c"),
            &format!("{EX}p"),
            &format!("{EX}d"),
        )],
        added: vec![
            triple(&format!("{EX}e"), &format!("{EX}p"), &format!("{EX}f")),
            triple(&format!("{EX}g"), &format!("{EX}p"), &format!("{EX}h")),
        ],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();
    let err = rp.maintain(&store, &replace_req).unwrap_err();
    assert!(
        err.downcast_ref::<InferredLimitExceeded>().is_some(),
        "expected typed InferredLimitExceeded, got: {err:#}"
    );
    assert_eq!(
        rp.state().unwrap().epoch.commit,
        r2.current_state.epoch.commit
    );

    // 3. Pure insertion with max_deletion_held_bytes = Some(0) must SUCCEED incrementally.
    let pstore = Store::in_memory(StoreOptions::default());
    load_ttl(&pstore, "ex:a ex:p ex:b .");
    let mut prp = RuleProgramMaintainer::new(
        "@prefix ex: <http://ex.org/> . [c: (?x ex:p ?y) -> (?x ex:q ?y)]",
    )
    .unwrap();
    prp.maintain(&pstore, &parity_request()).unwrap();

    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}x"),
            &format!("{EX}p"),
            &format!("{EX}y"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&pstore, &GraphRef::Default)
    .unwrap();

    let mut zero_del_req = parity_request();
    zero_del_req.mode = MaintenanceMode::IncrementalOnly;
    zero_del_req.limits.max_deletion_held_bytes = Some(0);
    let r_ins = prp.maintain(&pstore, &zero_del_req).unwrap();
    assert_eq!(r_ins.executed_method, Method::Incremental);
    assert_eq!(r_ins.inferred_total, 2);
    assert_eq!(r_ins.budget.deletion_peak_held_bytes, 0);
    assert!(r_ins.parity.as_ref().expect("parity").passed);
}

#[test]
fn r2_p2_1_record_rebuild_reports_net_derived_delta() {
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(&store, "ex:a ex:p ex:b .");
    let mut rp = RuleProgramMaintainer::new(
        "@prefix ex: <http://ex.org/> . [c: (?x ex:p ?y) -> (?x ex:q ?y)]",
    )
    .unwrap();
    let r1 = rp.maintain(&store, &parity_request()).unwrap();
    assert_eq!(r1.inferred_total, 1);
    assert_eq!(r1.delta.derived_added, 1);
    assert_eq!(r1.delta.derived_removed, 0);

    // Delete the sole premise and force a full rebuild.
    TermTripleDelta {
        removed: vec![triple(
            &format!("{EX}a"),
            &format!("{EX}p"),
            &format!("{EX}b"),
        )],
        added: vec![],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();

    let mut rebuild_req = parity_request();
    rebuild_req.mode = MaintenanceMode::PinnedFullRecompute;
    let r2 = rp.maintain(&store, &rebuild_req).unwrap();
    assert_eq!(r2.executed_method, Method::Full);
    assert_eq!(r2.inferred_total, 0);
    assert_eq!(r2.delta.derived_added, 0);
    assert_eq!(r2.delta.derived_removed, 1);
    assert!(r2.parity.as_ref().expect("parity").passed);

    // Add a premise back, then run an identical-output full rebuild: net delta must be (0, 0).
    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}a"),
            &format!("{EX}p"),
            &format!("{EX}b"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();
    let r3 = rp.maintain(&store, &parity_request()).unwrap();
    assert_eq!(r3.inferred_total, 1);

    let r4 = rp.maintain(&store, &rebuild_req).unwrap();
    assert_eq!(r4.executed_method, Method::Full);
    assert_eq!(r4.inferred_total, 1);
    assert_eq!(r4.delta.derived_added, 0);
    assert_eq!(r4.delta.derived_removed, 0);
}

#[test]
fn r2_p2_2_term_triple_delta_preserves_blank_node_only_inside_rdf12_triple_term() {
    let store = Store::in_memory(StoreOptions::default());
    // Insert a triple whose blank node occurs ONLY inside an RDF 1.2 triple-term object.
    {
        let mut txn = store.write();
        let mut labels = std::collections::HashMap::new();
        let inner = Triple::new(
            NamedOrBlankNode::BlankNode(BlankNode::new_unchecked("nested")),
            iri(&format!("{EX}p")),
            Term::NamedNode(iri(&format!("{EX}old"))),
        );
        let q = Quad::new(
            NamedOrBlankNode::NamedNode(iri(&format!("{EX}s"))),
            iri(&format!("{EX}asserts")),
            Term::Triple(Box::new(inner)),
            GraphName::DefaultGraph,
        );
        let enc = txn.encode_quad(&q, &mut labels).unwrap();
        txn.insert(enc).unwrap();
        txn.commit().unwrap();
    }

    let snap1 = store.snapshot();
    let mut stored_triples = Vec::new();
    for k in snap1.scan_keys(Perm::Gspo, &[Id::DEFAULT_GRAPH.0]).unwrap() {
        let q = snap1.quad_to_terms(&Perm::Gspo.to_quad(&k)).unwrap();
        stored_triples.push(Triple::new(q.subject, q.predicate, q.object));
    }
    assert_eq!(stored_triples.len(), 1);
    let old_triple = stored_triples[0].clone();
    let Term::Triple(ref old_inner) = old_triple.object else {
        panic!("expected RDF 1.2 triple term, got {:?}", old_triple.object);
    };
    let NamedOrBlankNode::BlankNode(ref stored_bnode) = old_inner.subject else {
        panic!("expected blank node inside triple term");
    };

    // Remove-and-replace keeping the exact same nested blank node while changing only ex:old -> ex:new.
    let replacement = Triple::new(
        NamedOrBlankNode::NamedNode(iri(&format!("{EX}s"))),
        iri(&format!("{EX}asserts")),
        Term::Triple(Box::new(Triple::new(
            NamedOrBlankNode::BlankNode(stored_bnode.clone()),
            iri(&format!("{EX}p")),
            Term::NamedNode(iri(&format!("{EX}new"))),
        ))),
    );
    TermTripleDelta {
        removed: vec![old_triple],
        added: vec![replacement.clone()],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();

    let snap2 = store.snapshot();
    let mut after = Vec::new();
    for k in snap2.scan_keys(Perm::Gspo, &[Id::DEFAULT_GRAPH.0]).unwrap() {
        let q = snap2.quad_to_terms(&Perm::Gspo.to_quad(&k)).unwrap();
        after.push(Triple::new(q.subject, q.predicate, q.object));
    }
    assert_eq!(after.len(), 1);
    assert_eq!(
        after[0], replacement,
        "nested blank node inside RDF 1.2 triple term must keep its stored identity"
    );
}

#[test]
fn r2_p2_3_post_advance_write_phase_memory_fallback_retains_deletion_telemetry() {
    // Derive 3,000 facts with long IRIs gated by `ex:root a ex:Trigger`, then delete ONLY
    // `ex:root a ex:Trigger` (1 base triple -> negligible staging memory). Incremental
    // `advance` deletes the 3,000 ID-space triples (recording deletion telemetry), and then
    // `prepare_changes` decodes all 3,000 removed triples into `change_triples` + Z-set on
    // top of the live closure, pushing the overall incremental peak strictly into the write
    // phase. Falling back to a full recompute derives 0 triples and fits easily under the cap.
    let pad = "p".repeat(220);
    let build_fixture = || {
        let store = Store::in_memory(StoreOptions::default());
        let rules = Profile::Rules(
            "@prefix ex: <http://ex.org/> .
             @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
             [r: (ex:root rdf:type ex:Trigger), (?x ex:tag ex:T) -> (?x rdf:type ex:Derived)]"
                .into(),
        );
        let mut init_added = Vec::with_capacity(3_001);
        init_added.push(triple(
            &format!("{EX}root"),
            &format!("{RDF}type"),
            &format!("{EX}Trigger"),
        ));
        for i in 0..3_000 {
            init_added.push(triple(
                &format!("{EX}item_{i}_{pad}"),
                &format!("{EX}tag"),
                &format!("{EX}T"),
            ));
        }
        TermTripleDelta {
            added: init_added,
            removed: vec![],
        }
        .apply_to_graph(&store, &GraphRef::Default)
        .unwrap();
        let mut m = ReasonerMaintainer::new(rules, Extras::default(), Inputs::default());
        let first = m.maintain(&store, &MaintenanceRequest::default()).unwrap();
        assert_eq!(first.inferred_total, 3_000);
        TermTripleDelta {
            removed: vec![triple(
                &format!("{EX}root"),
                &format!("{RDF}type"),
                &format!("{EX}Trigger"),
            )],
            added: vec![],
        }
        .apply_to_graph(&store, &GraphRef::Default)
        .unwrap();
        (store, m)
    };

    // Measure unconstrained peak of the incremental pass.
    let (probe_store, mut probe_m) = build_fixture();
    let probe = probe_m
        .maintain(
            &probe_store,
            &MaintenanceRequest {
                emit_zset: true,
                ..MaintenanceRequest::default()
            },
        )
        .unwrap();
    assert_eq!(probe.executed_method, Method::Incremental);
    assert!(probe.budget.deletion_visits > 0);
    assert!(probe.budget.checked_facts > 0);
    let peak = probe.budget.peak_memory_bytes as usize;

    // Step slightly below `peak` and assert that the distinct incremental write marker
    // `"writing inferred graph (incremental)"` is reached BEFORE full fallback starts
    // (`"reading the input graphs"` / `"writing inferred graph"`), proving `advance`
    // completed and the refusal occurred inside the incremental write phase.
    let mut hit = None;
    let mut hit_cap = 0usize;
    for pct in [98usize, 95, 92, 88, 84, 80, 75, 70] {
        let cap = peak * pct / 100;
        let (store, mut m) = build_fixture();
        let stages: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let stages_cb = stages.clone();
        let req = MaintenanceRequest {
            mode: MaintenanceMode::IncrementalWithBoundedFallback,
            emit_zset: true,
            limits: DerivationLimits {
                max_memory_bytes: Some(cap),
                ..DerivationLimits::default()
            },
            progress: Some(Arc::new(move |_, stage: &str| {
                stages_cb.lock().unwrap().push(stage.to_string());
            })),
            ..MaintenanceRequest::default()
        };
        if let Ok(rep) = m.maintain(&store, &req) {
            let seq = stages.lock().unwrap().clone();
            let inc_write_pos = seq
                .iter()
                .position(|s| s == "writing inferred graph (incremental)");
            let full_read_pos = seq.iter().position(|s| s == "reading the input graphs");
            let full_write_pos = seq.iter().position(|s| s == "writing inferred graph");
            if let (Some(iw), Some(fr), Some(fw)) = (inc_write_pos, full_read_pos, full_write_pos)
                && iw < fr
                && fr < fw
                && rep.executed_method == Method::Full
                && matches!(
                    rep.fallback_reason,
                    Some(FallbackReason::MemoryBoundExceeded { .. })
                )
            {
                hit = Some(rep);
                hit_cap = cap;
                break;
            }
        }
    }
    let fb = hit.expect(
        "expected write-phase MemoryBoundExceeded fallback after reaching 'writing inferred graph (incremental)' before full fallback",
    );
    assert_eq!(fb.inferred_total, 0);
    assert_eq!(fb.budget.deletion_visits, probe.budget.deletion_visits);
    assert_eq!(fb.budget.checked_facts, probe.budget.checked_facts);
    assert!(fb.budget.peak_memory_bytes > 0);

    // Cross-check the exact same `hit_cap` in strict `IncrementalOnly` mode: it must emit
    // `"writing inferred graph (incremental)"`, NEVER emit full-pass stages, and refuse with
    // typed `FallbackRefused(MemoryBoundExceeded)`.
    let (strict_store, mut strict_m) = build_fixture();
    let strict_stages: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let strict_stages_cb = strict_stages.clone();
    let strict_req = MaintenanceRequest {
        mode: MaintenanceMode::IncrementalOnly,
        emit_zset: true,
        limits: DerivationLimits {
            max_memory_bytes: Some(hit_cap),
            ..DerivationLimits::default()
        },
        progress: Some(Arc::new(move |_, stage: &str| {
            strict_stages_cb.lock().unwrap().push(stage.to_string());
        })),
        ..MaintenanceRequest::default()
    };
    let strict_err = strict_m.maintain(&strict_store, &strict_req).unwrap_err();
    assert!(
        matches!(
            strict_err.downcast_ref::<FallbackRefused>(),
            Some(FallbackRefused(FallbackReason::MemoryBoundExceeded { .. }))
        ),
        "expected FallbackRefused(MemoryBoundExceeded) at incremental write phase, got: {strict_err:#}"
    );
    let sseq = strict_stages.lock().unwrap();
    assert!(
        sseq.iter()
            .any(|s| s == "writing inferred graph (incremental)")
    );
    assert!(!sseq.iter().any(|s| s == "writing inferred graph"));
    assert!(!sseq.iter().any(|s| s == "reading the input graphs"));
}

// =========================================================================
// Round 3 review regression tests (R3 P1 #1 - #5 and R3 P2 #1)
// =========================================================================

#[test]
fn r3_p1_1_post_publication_zset_id_failure_withholds_zset_and_preserves_commit() {
    for (fail_on_mismatch, fault) in [
        (true, TestPostTranslationZSetFault::CorruptId),
        (false, TestPostTranslationZSetFault::CorruptId),
        (true, TestPostTranslationZSetFault::StorageError),
        (false, TestPostTranslationZSetFault::StorageError),
    ] {
        let store = Store::in_memory(StoreOptions::default());
        load_ttl(&store, "ex:B rdfs:subClassOf ex:A . ex:x a ex:B .");
        let mut m =
            ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default());
        m.maintain(&store, &parity_request()).unwrap();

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

        let hook_calls = Arc::new(AtomicUsize::new(0));
        let hook_passed = Arc::new(Mutex::new(Vec::<bool>::new()));
        let hc = hook_calls.clone();
        let hp = hook_passed.clone();

        let mut req = parity_request();
        req.parity.fail_on_mismatch = fail_on_mismatch;
        req.parity.hook = Some(Arc::new(move |rep: &ParityReport| {
            hc.fetch_add(1, Ordering::SeqCst);
            hp.lock().unwrap().push(rep.passed);
            Ok(())
        }));

        let rep = {
            let _fault_guard = PostTranslationFaultGuard::install(fault);
            m.maintain(&store, &req).unwrap_or_else(|e| {
                panic!(
                    "post-publication Z-set validation failure ({fault:?}, fail_on_mismatch={fail_on_mismatch}) must preserve durable commit instead of returning Err: {e:#}"
                )
            })
        };

        // 1. Durable commit preserved in INFERRED_GRAPH.
        let inferred = read_inferred_triples(&store.snapshot()).unwrap();
        assert_eq!(inferred.len(), 2);
        assert!(inferred.contains(&format!("<{EX}y> <{RDF}type> <{EX}A>")));

        // 2. Maintainer state advanced to committed epoch and is Current.
        assert_eq!(m.state().unwrap().epoch, rep.current_state.epoch);
        assert_eq!(m.state().unwrap().program, rep.current_state.program);
        assert_eq!(rep.current_state.epoch.commit, store.snapshot().commit);
        assert_eq!(
            m.freshness(&store, &store.snapshot()),
            DerivationFreshness::Current
        );

        // 3. Pre-commit observer ran exactly once with `passed == true`, consistent with `rep.parity`.
        assert_eq!(hook_calls.load(Ordering::SeqCst), 1);
        assert_eq!(*hook_passed.lock().unwrap(), vec![true]);
        assert!(rep.parity.as_ref().expect("parity report").passed);

        // 4. Offending Z-set is withheld on both MaintenanceReport and ReasonReport with an explicit reason.
        assert!(
            rep.inferred_zset.is_none(),
            "offending Z-set must be withheld when fail_on_mismatch={fail_on_mismatch} ({fault:?})"
        );
        assert!(
            rep.reason_report
                .as_ref()
                .unwrap()
                .inferred_change
                .is_none()
        );
        assert!(
            rep.zset_unavailable_reason
                .as_deref()
                .is_some_and(|r| r.contains("post-publication emitted Z-set ID validation")),
            "expected explicit post-publication unavailability reason, got: {:?}",
            rep.zset_unavailable_reason
        );

        // 5. Subsequent strict incremental update works cleanly on the advanced state and kept cache.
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
        let mut next_req = parity_request();
        next_req.mode = MaintenanceMode::IncrementalOnly;
        let next = m.maintain(&store, &next_req).unwrap();
        assert_eq!(next.executed_method, Method::Incremental);
        assert_eq!(next.inferred_total, 3);
        assert!(next.inferred_zset.is_some());
        assert!(next.zset_unavailable_reason.is_none());
        assert!(next.parity.as_ref().expect("parity").passed);
    }

    // Also exercise a generation-rebuilding bulk commit (`bulk_threshold: 2`) under
    // post-translation ID corruption: pre-commit original-ID validation runs against
    // `txn.view()` + `staged_bulk_quads()`, commit publishes the new generation, and
    // post-translation ID failure withholds the offending Z-set while preserving the commit.
    let bstore = Store::in_memory(StoreOptions {
        bulk_threshold: 2,
        ..StoreOptions::default()
    });
    load_ttl(&bstore, "ex:B rdfs:subClassOf ex:A . ex:x0 a ex:B .");
    let mut bm = ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default());
    bm.maintain(&bstore, &parity_request()).unwrap();

    TermTripleDelta {
        added: vec![
            triple(&format!("{EX}b1"), &format!("{RDF}type"), &format!("{EX}B")),
            triple(&format!("{EX}b2"), &format!("{RDF}type"), &format!("{EX}B")),
            triple(&format!("{EX}b3"), &format!("{RDF}type"), &format!("{EX}B")),
        ],
        removed: vec![],
    }
    .apply_to_graph(&bstore, &GraphRef::Default)
    .unwrap();
    let pre_gen = bstore.snapshot().generation.uid;

    let brep = {
        let _fault_guard =
            PostTranslationFaultGuard::install(TestPostTranslationZSetFault::CorruptId);
        bm.maintain(&bstore, &parity_request()).unwrap()
    };
    assert_eq!(brep.executed_method, Method::Incremental);
    assert_eq!(brep.inferred_total, 4);
    assert_ne!(brep.current_state.epoch.generation_uid, pre_gen);
    assert_eq!(bm.state().unwrap().epoch, brep.current_state.epoch);
    assert!(brep.inferred_zset.is_none());
    assert!(
        brep.zset_unavailable_reason
            .as_deref()
            .is_some_and(|r| r.contains("post-publication emitted Z-set ID validation"))
    );
    assert!(brep.parity.as_ref().expect("parity").passed);
}

#[test]
fn r3_p1_2_cache_restoration_preserves_geosparql_default_explicit_flags() {
    const GEO: &str = "http://www.opengis.net/ont/geosparql#";
    let rules = Profile::Rules(format!(
        "@prefix ex: <{EX}> .\n\
         @prefix geo: <{GEO}> .\n\
         [from_p: (?f ex:p ?g) -> (?f ex:h ?g)]\n\
         [from_default: (?f geo:hasDefaultGeometry ?g) -> (?f ex:h ?g)]"
    ));
    let extras = Extras {
        geo_default_geometry: true,
        ..Extras::default()
    };
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(
        &store,
        &format!(
            "@prefix geo: <{GEO}> .\n\
             ex:f geo:hasGeometry ex:g .\n\
             ex:f ex:p ex:g ."
        ),
    );
    let mut m = ReasonerMaintainer::new(rules, extras, Inputs::default());
    let init = m.maintain(&store, &parity_request()).unwrap();
    // Synthetic `ex:f geo:hasDefaultGeometry ex:g` + derived `ex:f ex:h ex:g`.
    assert_eq!(init.inferred_total, 2);
    let derived_h = format!("<{EX}f> <{EX}h> <{EX}g>");
    let synth_default = format!("<{EX}f> <{GEO}hasDefaultGeometry> <{EX}g>");
    let inferred_init = read_inferred_triples(&store.snapshot()).unwrap();
    assert!(inferred_init.contains(&derived_h));
    assert!(inferred_init.contains(&synth_default));

    // Delete only `ex:f ex:p ex:g`; the synthetic `geo:hasDefaultGeometry` still supports `ex:h`.
    TermTripleDelta {
        added: vec![],
        removed: vec![triple(
            &format!("{EX}f"),
            &format!("{EX}p"),
            &format!("{EX}g"),
        )],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();

    // First incremental run is rejected by the parity observer, triggering `restore_prior`.
    let mut reject_req = parity_request();
    reject_req.parity.hook = Some(Arc::new(|_| {
        anyhow::bail!("observer rejected geo default delete")
    }));
    let err = m.maintain(&store, &reject_req).unwrap_err();
    assert!(
        err.to_string()
            .contains("observer rejected geo default delete")
    );

    // Repeat in strict `IncrementalOnly` mode: the restored closure MUST flag the synthetic
    // default explicit so backward proof search keeps `ex:f ex:h ex:g` alive.
    let mut strict_req = parity_request();
    strict_req.mode = MaintenanceMode::IncrementalOnly;
    let retry = m.maintain(&store, &strict_req).unwrap();
    assert_eq!(retry.executed_method, Method::Incremental);
    assert_eq!(retry.inferred_total, 2);
    assert!(retry.parity.as_ref().expect("parity").passed);
    let inferred_after = read_inferred_triples(&store.snapshot()).unwrap();
    assert!(
        inferred_after.contains(&derived_h),
        "surviving synthetic geo:hasDefaultGeometry must keep ex:h proved on strict retry"
    );
    assert!(inferred_after.contains(&synth_default));
}

#[test]
fn r3_p1_3_hard_memory_ceilings_stream_scans_nested_terms_and_program_clone() {
    // 1. Large ground input graph (2,000 ground triples = 64 KiB of raw keys if `scan_keys`
    //    allocated upfront) with a tiny inferred graph: streaming `collect_input_bnodes_budgeted`
    //    and `read_staged_inferred_triples_budgeted` avoid allocating a `Vec<Key>` before charging.
    let gstore = Store::in_memory(StoreOptions::default());
    let mut gttl = String::from("ex:B rdfs:subClassOf ex:A . ex:x a ex:B .\n");
    for i in 0..2_000 {
        gttl.push_str(&format!("ex:g{i} ex:groundPred ex:val{i} .\n"));
    }
    load_ttl(&gstore, &gttl);
    let mut gm = ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default());
    let mut ground_req = parity_request();
    // Large enough for the 1-triple inferred graph + RDFS-simple derivation, well below
    // allocating multiple 64 KiB key vectors alongside the derivation.
    ground_req.parity.limits.max_memory_bytes = Some(256 << 10);
    let grep = gm.maintain(&gstore, &ground_req).unwrap();
    assert_eq!(grep.inferred_total, 1);
    assert!(grep.parity.as_ref().expect("parity").passed);

    // 2. Large nested RDF 1.2 triple term: a single triple carrying a 32 KiB literal inside
    //    `Term::Triple` must be charged its full nested byte size (not flat 64 bytes) and be
    //    rejected under a 16 KiB parity memory cap.
    let nstore = Store::in_memory(StoreOptions::default());
    {
        let mut txn = nstore.write();
        let mut labels = std::collections::HashMap::new();
        let big_payload = "x".repeat(32 << 10);
        let inner = Triple::new(
            NamedOrBlankNode::NamedNode(iri(&format!("{EX}inner_s"))),
            iri(&format!("{EX}inner_p")),
            Term::Literal(oxrdf::Literal::new_simple_literal(big_payload)),
        );
        let nested = Triple::new(
            NamedOrBlankNode::NamedNode(iri(&format!("{EX}outer_s"))),
            iri(&format!("{EX}wrap")),
            Term::Triple(Box::new(inner)),
        );
        let q = Quad::new(
            nested.subject,
            nested.predicate,
            nested.object,
            GraphName::DefaultGraph,
        );
        let enc = txn.encode_quad(&q, &mut labels).unwrap();
        txn.insert(enc).unwrap();
        txn.commit().unwrap();
    }
    let nested_rules = Profile::Rules(
        "@prefix ex: <http://ex.org/> . [r: (?s ex:wrap ?o) -> (?s ex:derived ?o)]".into(),
    );
    let mut nm = ReasonerMaintainer::new(nested_rules, Extras::default(), Inputs::default());
    let mut nested_req = parity_request();
    nested_req.parity.limits.max_memory_bytes = Some(16 << 10);
    let nerr = nm.maintain(&nstore, &nested_req).unwrap_err();
    assert!(
        nerr.downcast_ref::<MemoryLimitExceeded>().is_some(),
        "large nested RDF 1.2 triple term must trip MemoryLimitExceeded under 16 KiB cap, got: {nerr:#}"
    );
    assert!(
        read_inferred_triples(&nstore.snapshot())
            .unwrap()
            .is_empty()
    );

    // 3. Record clone whose `RuleProgram` dominates its fact store: 200 rules with ~512-byte
    //    IRI constants (>100 KiB of `RuleProgram` heap) and only 1 fact in the store
    //    (`FixedPoint::bytes()` < 1 KiB). Cloning under a 32 KiB cap must refuse BEFORE cloning.
    let mut big_rules = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..200 {
        let pad = "a".repeat(256);
        big_rules.push_str(&format!(
            "[r{i}: (?x ex:p{i}_{pad} ?y) -> (?x ex:q{i}_{pad} ?y)]\n"
        ));
    }
    let pstore = Store::in_memory(StoreOptions::default());
    let pad0 = "a".repeat(256);
    load_ttl(&pstore, &format!("ex:s1 ex:p0_{pad0} ex:o1 ."));
    let mut rp = RuleProgramMaintainer::new(&big_rules).unwrap();
    let r1 = rp
        .maintain(&pstore, &MaintenanceRequest::default())
        .unwrap();
    assert_eq!(r1.inferred_total, 1);
    assert!(
        rp.fixed_point().unwrap().bytes() < 4_096,
        "fact store itself must stay tiny so RuleProgram dominates the clone"
    );

    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}s2"),
            &format!("{EX}p0_{pad0}"),
            &format!("{EX}o2"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&pstore, &GraphRef::Default)
    .unwrap();

    let prog_tight_req = MaintenanceRequest {
        mode: MaintenanceMode::IncrementalOnly,
        limits: DerivationLimits {
            max_memory_bytes: Some(32 << 10),
            ..DerivationLimits::default()
        },
        ..MaintenanceRequest::default()
    };
    let perr = rp.maintain(&pstore, &prog_tight_req).unwrap_err();
    assert!(
        matches!(
            perr.downcast_ref::<FallbackRefused>(),
            Some(FallbackRefused(FallbackReason::MemoryBoundExceeded { .. }))
        ),
        "program-dominated record clone must refuse with MemoryBoundExceeded under 32 KiB cap, got: {perr:#}"
    );
    assert_eq!(
        rp.state().unwrap().epoch.commit,
        r1.current_state.epoch.commit
    );
}

#[test]
fn r3_p1_4_record_mode_inferred_limit_excludes_derived_fact_promoted_to_explicit() {
    let store = Store::in_memory(StoreOptions::default());
    // Pre-intern `ex:q` with an unrelated explicit triple so asserting `ex:a ex:q ex:b`
    // later stays in the same vocabulary without triggering a rebase.
    load_ttl(&store, "ex:a ex:p ex:b . ex:seed ex:q ex:seed .");
    let mut rp = RuleProgramMaintainer::new(
        "@prefix ex: <http://ex.org/> . [r: (?x ex:p ?y) -> (?x ex:q ?y)]",
    )
    .unwrap();
    let r1 = rp.maintain(&store, &parity_request()).unwrap();
    assert_eq!(r1.inferred_total, 1);

    // In one commit: promote the previously derived `ex:a ex:q ex:b` to explicit AND add
    // `ex:c ex:p ex:d`. Only `ex:c ex:q ex:d` is derived-only in the target snapshot.
    TermTripleDelta {
        added: vec![
            triple(&format!("{EX}a"), &format!("{EX}q"), &format!("{EX}b")),
            triple(&format!("{EX}c"), &format!("{EX}p"), &format!("{EX}d")),
        ],
        removed: vec![],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();

    let mut req = parity_request();
    req.mode = MaintenanceMode::IncrementalOnly;
    req.limits.max_inferred = 1;
    let r2 = rp.maintain(&store, &req).unwrap();
    assert_eq!(r2.executed_method, Method::Incremental);
    assert_eq!(r2.inferred_total, 1);
    assert!(r2.parity.as_ref().expect("parity").passed);
    let facts = rp.render_facts(&store.snapshot()).unwrap();
    assert_eq!(facts.len(), 1);
    assert!(facts.contains(&format!("<{EX}c> <{EX}q> <{EX}d>")));
}

#[test]
fn r3_p1_5_post_advance_memory_refusals_obey_bounded_fallback_and_strict_refusal() {
    // 1. Record mode: limit crossed ONLY while constructing post-advance output/delta/Z-set.
    //    Deleting all 80 premises with ~300-byte IRIs lets `advance` complete cleanly on the
    //    shrinking store, then post-advance `term_delta` + `emitted_zset` crosses the cap.
    //    Falling back to `Method::Full` on the empty target fits easily while preserving
    //    attempted deletion telemetry.
    let pad = "p".repeat(250);
    let build_record_fixture = || {
        let store = Store::in_memory(StoreOptions::default());
        let mut ttl = String::new();
        let mut removed = Vec::with_capacity(80);
        for i in 0..80 {
            let s = format!("{EX}rec_s_{i}_{pad}");
            let o = format!("{EX}rec_o_{i}_{pad}");
            ttl.push_str(&format!("<{s}> ex:p <{o}> .\n"));
            removed.push(triple(&s, &format!("{EX}p"), &o));
        }
        load_ttl(&store, &ttl);
        let mut rp = RuleProgramMaintainer::new(
            "@prefix ex: <http://ex.org/> . [r: (?x ex:p ?y) -> (?x ex:q ?y)]",
        )
        .unwrap();
        let r1 = rp.maintain(&store, &MaintenanceRequest::default()).unwrap();
        assert_eq!(r1.inferred_total, 80);
        TermTripleDelta {
            added: vec![],
            removed,
        }
        .apply_to_graph(&store, &GraphRef::Default)
        .unwrap();
        (store, rp, r1)
    };

    let (probe_store, mut probe_rp, _) = build_record_fixture();
    let probe = probe_rp
        .maintain(
            &probe_store,
            &MaintenanceRequest {
                emit_zset: true,
                ..MaintenanceRequest::default()
            },
        )
        .unwrap();
    assert_eq!(probe.executed_method, Method::Incremental);
    assert_eq!(probe.inferred_total, 0);
    assert_eq!(probe.delta.derived_removed, 80);
    assert!(probe.budget.checked_facts > 0);
    let rec_peak = probe.budget.peak_memory_bytes as usize;

    // Step below `rec_peak` to find a cap where `advance` completes (matching `checked_facts`)
    // and post-advance output/delta/Z-set triggers `MemoryBoundExceeded` fallback to Full.
    let mut rec_fb = None;
    let mut rec_cap = 0usize;
    for pct in [98usize, 95, 92, 88, 84, 80, 75, 70, 65] {
        let cap = rec_peak * pct / 100;
        let (store, mut rp, _) = build_record_fixture();
        let req = MaintenanceRequest {
            mode: MaintenanceMode::IncrementalWithBoundedFallback,
            emit_zset: true,
            limits: DerivationLimits {
                max_memory_bytes: Some(cap),
                ..DerivationLimits::default()
            },
            ..MaintenanceRequest::default()
        };
        if let Ok(rep) = rp.maintain(&store, &req)
            && rep.executed_method == Method::Full
            && matches!(
                rep.fallback_reason,
                Some(FallbackReason::MemoryBoundExceeded { .. })
            )
            && rep.budget.checked_facts == probe.budget.checked_facts
        {
            rec_fb = Some(rep);
            rec_cap = cap;
            break;
        }
    }
    let rec_fb = rec_fb.expect(
        "expected record post-advance MemoryBoundExceeded bounded fallback preserving checked_facts",
    );
    assert_eq!(rec_fb.inferred_total, 0);
    assert_eq!(rec_fb.delta.derived_removed, 80);
    assert_eq!(rec_fb.budget.deletion_visits, probe.budget.deletion_visits);

    // Same cap in strict `IncrementalOnly` must return typed `FallbackRefused(MemoryBoundExceeded)`.
    let (s_store, mut s_rp, s_r1) = build_record_fixture();
    let s_err = s_rp
        .maintain(
            &s_store,
            &MaintenanceRequest {
                mode: MaintenanceMode::IncrementalOnly,
                emit_zset: true,
                limits: DerivationLimits {
                    max_memory_bytes: Some(rec_cap),
                    ..DerivationLimits::default()
                },
                ..MaintenanceRequest::default()
            },
        )
        .unwrap_err();
    assert!(
        matches!(
            s_err.downcast_ref::<FallbackRefused>(),
            Some(FallbackRefused(FallbackReason::MemoryBoundExceeded { .. }))
        ),
        "record post-advance refusal in strict mode must return FallbackRefused(MemoryBoundExceeded), got: {s_err:#}"
    );
    assert_eq!(
        s_rp.state().unwrap().epoch.commit,
        s_r1.current_state.epoch.commit
    );

    // 2. Tier adapter: limit crossed ONLY during final warning admission (where
    //    `warnings.extend_borrowed(inspected)` fits `closure + W`, while the second live
    //    copy in final warning admission `closure + 2*W` exceeds `max_memory_bytes`, and
    //    falling back to `Method::Full` on the empty target fits `empty_closure + 2*W`).
    let build_tier_fixture = || {
        let store = Store::in_memory(StoreOptions::default());
        let rules = Profile::Rules(
            "@prefix ex: <http://ex.org/> .\n\
             [r: (?x ex:p ?y) -> (?x ex:q ?y)]"
                .into(),
        );
        let mut ttl = String::new();
        let mut removed = Vec::with_capacity(2_500);
        for i in 0..2_500 {
            let s = format!("{EX}tw_s_{i}");
            let o = format!("{EX}tw_o_{i}");
            ttl.push_str(&format!("<{s}> ex:p <{o}> .\n"));
            removed.push(triple(&s, &format!("{EX}p"), &o));
        }
        load_ttl(&store, &ttl);
        let mut m = ReasonerMaintainer::new(rules, Extras::default(), Inputs::default());
        m.maintain(&store, &MaintenanceRequest::default()).unwrap();
        TermTripleDelta {
            added: vec![],
            removed,
        }
        .apply_to_graph(&store, &GraphRef::Default)
        .unwrap();
        (store, m)
    };

    let warn_size = 2usize << 20;
    let (tw_probe_store, mut tw_probe_m) = build_tier_fixture();
    let tw_probe = tw_probe_m
        .maintain(
            &tw_probe_store,
            &MaintenanceRequest {
                inspect: Some(Arc::new(move |_| Ok(vec!["w".repeat(warn_size)]))),
                parity: ParityConfig::compare_against_full(),
                ..MaintenanceRequest::default()
            },
        )
        .unwrap();
    assert_eq!(tw_probe.executed_method, Method::Incremental);
    let tw_inc_peak = tw_probe.budget.peak_memory_bytes as usize;
    assert!(
        tw_inc_peak > 2 * warn_size,
        "unconstrained incremental peak with 2 MiB inspect warning should exceed 4 MiB"
    );

    // Pick a cap just below `tw_inc_peak` and safely above `2 * warn_size` (~4 MiB) so:
    // - `closure + 1 * warn_size` (~3.5 MiB) succeeds during `warnings.extend_borrowed`,
    // - `closure + 2 * warn_size` (> cap) fails during final warning admission,
    // - bounded `Method::Full` on the empty graph (`empty + 2 * warn_size`) succeeds!
    let mut tier_fb = None;
    let mut tier_cap = 0usize;
    for delta in [32usize << 10, 64 << 10, 128 << 10, 256 << 10, 384 << 10] {
        let cap = tw_inc_peak.saturating_sub(delta);
        if cap <= 2 * warn_size + (16 << 10) {
            continue;
        }
        let (store, mut m) = build_tier_fixture();
        let req = MaintenanceRequest {
            mode: MaintenanceMode::IncrementalWithBoundedFallback,
            limits: DerivationLimits {
                max_memory_bytes: Some(cap),
                ..DerivationLimits::default()
            },
            inspect: Some(Arc::new(move |_| Ok(vec!["w".repeat(warn_size)]))),
            parity: ParityConfig::compare_against_full(),
            ..MaintenanceRequest::default()
        };
        if let Ok(rep) = m.maintain(&store, &req)
            && rep.executed_method == Method::Full
            && matches!(
                rep.fallback_reason,
                Some(FallbackReason::MemoryBoundExceeded { .. })
            )
            && rep.budget.checked_facts == tw_probe.budget.checked_facts
        {
            tier_fb = Some(rep);
            tier_cap = cap;
            break;
        }
    }
    let tier_fb = tier_fb.expect(
        "expected tier final-warning MemoryBoundExceeded fallback preserving checked_facts and passing parity",
    );
    assert!(
        tier_cap > tw_inc_peak - warn_size,
        "cap {tier_cap} must be well above the first warning copy so only final warning admission trips it"
    );
    assert_eq!(tier_fb.inferred_total, 0);
    assert!(tier_fb.parity.as_ref().expect("parity").passed);
    assert_eq!(
        tier_fb.budget.deletion_visits,
        tw_probe.budget.deletion_visits
    );

    // Same cap in strict `IncrementalOnly` must return typed `FallbackRefused(MemoryBoundExceeded)`,
    // leave `INFERRED_GRAPH` untouched, and restore cache for a subsequent strict retry.
    let (ts_store, mut ts_m) = build_tier_fixture();
    let ts_err = ts_m
        .maintain(
            &ts_store,
            &MaintenanceRequest {
                mode: MaintenanceMode::IncrementalOnly,
                limits: DerivationLimits {
                    max_memory_bytes: Some(tier_cap),
                    ..DerivationLimits::default()
                },
                inspect: Some(Arc::new(move |_| Ok(vec!["w".repeat(warn_size)]))),
                parity: ParityConfig::compare_against_full(),
                ..MaintenanceRequest::default()
            },
        )
        .unwrap_err();
    assert!(
        matches!(
            ts_err.downcast_ref::<FallbackRefused>(),
            Some(FallbackRefused(FallbackReason::MemoryBoundExceeded { .. }))
        ),
        "tier final-warning refusal in strict mode must return FallbackRefused(MemoryBoundExceeded), got: {ts_err:#}"
    );
    assert_eq!(
        read_inferred_triples(&ts_store.snapshot()).unwrap().len(),
        2_500
    );
    // Strict retry without the giant warning succeeds incrementally via the restored cache.
    let ts_ok = ts_m
        .maintain(
            &ts_store,
            &MaintenanceRequest {
                mode: MaintenanceMode::IncrementalOnly,
                ..MaintenanceRequest::default()
            },
        )
        .unwrap();
    assert_eq!(ts_ok.executed_method, Method::Incremental);
    assert_eq!(ts_ok.inferred_total, 0);

    // Independent parity budget failure stays on the verification path (never falls back).
    let (tp_store, mut tp_m) = build_tier_fixture();
    let mut tp_req = parity_request();
    tp_req.mode = MaintenanceMode::IncrementalWithBoundedFallback;
    tp_req.parity.limits.max_memory_bytes = Some(16);
    // Re-add one triple so parity has work to charge.
    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}keep_s"),
            &format!("{EX}p"),
            &format!("{EX}keep_o"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&tp_store, &GraphRef::Default)
    .unwrap();
    let tp_err = tp_m.maintain(&tp_store, &tp_req).unwrap_err();
    assert!(
        tp_err.downcast_ref::<MemoryLimitExceeded>().is_some(),
        "parity budget failure must remain on verification path as MemoryLimitExceeded, got: {tp_err:#}"
    );
}

#[test]
fn r3_p2_1_memory_bounded_record_rebuild_propagates_prior_set_admission_failure() {
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(&store, "ex:a ex:p ex:b .");
    let mut rp = RuleProgramMaintainer::new(
        "@prefix ex: <http://ex.org/> . [c: (?x ex:p ?y) -> (?x ex:q ?y)]",
    )
    .unwrap();
    let r1 = rp.maintain(&store, &parity_request()).unwrap();
    assert_eq!(r1.inferred_total, 1);

    // Delete the sole premise so the target rebuild produces 0 triples, then force a full
    // rebuild with `max_memory_bytes` below the cost of decoding 1 prior derived triple.
    TermTripleDelta {
        removed: vec![triple(
            &format!("{EX}a"),
            &format!("{EX}p"),
            &format!("{EX}b"),
        )],
        added: vec![],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();

    let tight_rebuild = MaintenanceRequest {
        mode: MaintenanceMode::PinnedFullRecompute,
        limits: DerivationLimits {
            max_memory_bytes: Some(64),
            ..DerivationLimits::default()
        },
        ..MaintenanceRequest::default()
    };
    let err = rp.maintain(&store, &tight_rebuild).unwrap_err();
    assert!(
        err.downcast_ref::<MemoryLimitExceeded>().is_some(),
        "prior-set admission failure during bounded full rebuild must propagate MemoryLimitExceeded instead of fabricating derived_removed = 0, got: {err:#}"
    );
    assert_eq!(
        rp.state().unwrap().epoch.commit,
        r1.current_state.epoch.commit
    );
    assert_eq!(rp.render_facts(&store.snapshot()).unwrap().len(), 1);
}

#[test]
fn r4_p1_unrelated_oversized_ground_literal_passes_tight_parity_and_record_resolution_refuses() {
    // 1. Unrelated 512 KiB ground literal in the input graph must not be decoded during
    //    `collect_input_bnodes_budgeted`, so a small closure passes parity under a 256 KiB cap.
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(&store, "ex:B rdfs:subClassOf ex:A . ex:x a ex:B .");
    {
        let mut txn = store.write();
        let mut labels = std::collections::HashMap::new();
        let big = "G".repeat(512 << 10);
        let q = Quad::new(
            NamedOrBlankNode::NamedNode(iri(&format!("{EX}unused"))),
            iri(&format!("{EX}unrelated")),
            Term::Literal(oxrdf::Literal::new_simple_literal(big)),
            GraphName::DefaultGraph,
        );
        let enc = txn.encode_quad(&q, &mut labels).unwrap();
        txn.insert(enc).unwrap();
        txn.commit().unwrap();
    }
    let mut m = ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default());
    let mut req = parity_request();
    req.parity.limits.max_memory_bytes = Some(256 << 10);
    let rep = m.maintain(&store, &req).unwrap();
    assert_eq!(rep.inferred_total, 1);
    assert!(rep.parity.as_ref().expect("parity").passed);

    // 2. Record-program maintainer with an unstored 256 KiB constant refuses under a cap
    //    that admits compilation and resolution tables but not local-vocabulary growth,
    //    leaving prior state untouched.
    let rstore = Store::in_memory(StoreOptions::default());
    load_ttl(&rstore, "ex:a ex:p ex:b .");
    let big_const = "C".repeat(256 << 10);
    let rules =
        format!("@prefix ex: <http://ex.org/> . [r: (?x ex:p ?y) -> (?x ex:q \"{big_const}\")]");
    let mut rp = RuleProgramMaintainer::new(&rules).unwrap();
    let r1 = rp
        .maintain(&rstore, &MaintenanceRequest::default())
        .unwrap();
    assert_eq!(r1.inferred_total, 1);

    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}c"),
            &format!("{EX}p"),
            &format!("{EX}d"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&rstore, &GraphRef::Default)
    .unwrap();

    // Tight cap that cannot hold the cloned program + coexisting resolution buffers.
    let tight_req = MaintenanceRequest {
        mode: MaintenanceMode::IncrementalOnly,
        limits: DerivationLimits {
            max_memory_bytes: Some(128 << 10),
            ..DerivationLimits::default()
        },
        ..MaintenanceRequest::default()
    };
    let err = rp.maintain(&rstore, &tight_req).unwrap_err();
    assert!(
        matches!(
            err.downcast_ref::<FallbackRefused>(),
            Some(FallbackRefused(FallbackReason::MemoryBoundExceeded { .. }))
        ),
        "expected MemoryBoundExceeded refusal on oversized record resolution, got: {err:#}"
    );
    assert_eq!(
        rp.state().unwrap().epoch.commit,
        r1.current_state.epoch.commit
    );
}

#[test]
fn r4_p2_rollback_preserves_prior_cache_under_contended_shared_retained_parent() {
    use sparkles_budget::MemoryLease;
    use sparkles_core::sparql::pool::QueryPool;
    use std::sync::Mutex;

    let store = Store::in_memory(StoreOptions::default());
    load_ttl(&store, "ex:B rdfs:subClassOf ex:A . ex:x a ex:B .");

    let retained_cap: u64 = 512 << 10;
    let pool = Arc::new(QueryPool::with_retained_capacity(8 << 20, retained_cap).unwrap());
    let retained_parent = pool.retained_parent();
    let cache =
        sparkles_reasoner::Cache::default().with_retained_parent(Some(retained_parent.clone()));
    let mut m = ReasonerMaintainer::new(Profile::RdfsSimple, Extras::default(), Inputs::default())
        .with_cache(Some(cache));

    let init = m.maintain(&store, &parity_request()).unwrap();
    assert_eq!(init.inferred_total, 1);
    assert!(m.cache().unwrap().kept().is_some());
    let seeded_reserved = pool.domain_stats().retained_reserved;
    assert!(
        seeded_reserved > 0 && seeded_reserved < retained_cap,
        "seeded closure should reserve part of the finite retained pool (reserved={seeded_reserved}, cap={retained_cap})"
    );

    TermTripleDelta {
        added: vec![triple(
            &format!("{EX}y"),
            "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
            &format!("{EX}B"),
        )],
        removed: vec![],
    }
    .apply_to_graph(&store, &GraphRef::Default)
    .unwrap();

    // Inside the rejecting parity observer, claim ALL remaining free retained credit from a
    // clone of the shared parent and hold it until AFTER `m.maintain` returns.
    let held_lease: Arc<Mutex<Option<MemoryLease>>> = Arc::new(Mutex::new(None));
    let lease_slot = held_lease.clone();
    let hook_pool = pool.clone();
    let hook_parent = retained_parent.clone();
    let mut reject_req = parity_request();
    reject_req.parity.hook = Some(Arc::new(move |_| {
        let used = hook_pool.domain_stats().retained_reserved;
        let free = retained_cap.saturating_sub(used);
        if free > 0 {
            let lease = hook_parent
                .reserve(free)
                .expect("claim all free retained credit during in-flight maintenance");
            *lease_slot.lock().unwrap() = Some(lease);
        }
        anyhow::bail!("observer rejected while holding all free retained credit")
    }));
    let err = m.maintain(&store, &reject_req).unwrap_err();
    assert!(
        err.to_string()
            .contains("observer rejected while holding all free retained credit")
    );
    assert_eq!(
        m.state().unwrap().epoch.commit,
        init.current_state.epoch.commit
    );
    assert_eq!(
        m.cache().unwrap().kept().map(|(_, c)| c),
        Some(init.current_state.epoch.commit),
        "rollback must restore prior cached closure even while the observer holds all remaining retained credit"
    );

    // Release the observer's lease and verify a strict `IncrementalOnly` retry succeeds on
    // the in-memory store (which has no persisted closure to reconstruct).
    drop(held_lease.lock().unwrap().take());
    let mut strict_req = parity_request();
    strict_req.mode = MaintenanceMode::IncrementalOnly;
    let retry = m.maintain(&store, &strict_req).unwrap();
    assert_eq!(retry.executed_method, Method::Incremental);
    assert_eq!(retry.inferred_total, 2);
    assert!(retry.parity.as_ref().expect("parity").passed);

    // Clearing the cache returns all retained credit cleanly back to 0.
    m.cache().unwrap().clear();
    assert_eq!(pool.domain_stats().retained_reserved, 0);
    assert_eq!(pool.granted(), 0);
}

fn incremental_only() -> MaintenanceRequest {
    MaintenanceRequest {
        mode: MaintenanceMode::IncrementalOnly,
        ..parity_request()
    }
}

/// A failed reparse must leave the previous state available to a strict retry.
#[test]
fn shacl_af_strict_refusals_keep_the_state() {
    let (store, mut m) = shacl_af_after_full_run(
        &format!("{SHACL_TYPES} ex:a a ex:Person ."),
        shacl_af_fixpoint(),
    );
    let kept = m.cache().unwrap().shacl_kept();
    assert!(kept.is_some());
    sparql_update(
        &store,
        "INSERT DATA { ex:PersonShape sh:rule ex:InvalidRule }",
    );
    assert!(m.maintain(&store, &incremental_only()).is_err());
    assert_eq!(m.cache().unwrap().shacl_kept(), kept);
    sparql_update(
        &store,
        "DELETE DATA { ex:PersonShape sh:rule ex:InvalidRule }",
    );
    sparql_update(&store, "INSERT DATA { ex:b a ex:Person }");
    let rep = m.maintain(&store, &incremental_only()).unwrap();
    assert_eq!(rep.executed_method, Method::Incremental);
    assert!(rep.parity.as_ref().expect("parity").passed);
    assert_eq!(rep.inferred_total, 4);
}

/// The deletion bounds of the request bound the deletions of rules that read what they
/// infer: a strict step past them refuses with the typed reason, writes nothing and
/// keeps the state, and the step within them is maintained.
#[test]
fn shacl_af_deletion_bounds_refuse_strict_steps() {
    let (store, mut m) = shacl_af_after_full_run(
        &format!("{SHACL_RECURSIVE} ex:a ex:parent ex:b . ex:b ex:parent ex:c ."),
        shacl_af_fixpoint(),
    );
    sparql_update(&store, "DELETE DATA { ex:a ex:parent ex:b }");
    let before = read_inferred_triples(&store.snapshot()).unwrap();
    let mut bounded = incremental_only();
    bounded.limits.max_deletion_visits = Some(0);
    let err = m.maintain(&store, &bounded).unwrap_err();
    assert!(
        matches!(
            err.downcast_ref::<FallbackRefused>(),
            Some(FallbackRefused(FallbackReason::VisitBoundExceeded {
                limit: 0,
                visited,
                estimated: false,
            })) if *visited > 0
        ),
        "{err:#}"
    );
    assert_eq!(read_inferred_triples(&store.snapshot()).unwrap(), before);
    let rep = m.maintain(&store, &incremental_only()).unwrap();
    assert_eq!(rep.executed_method, Method::Incremental);
    assert!(rep.parity.as_ref().expect("parity").passed);
    assert!(rep.budget.deletion_visits > 0);
    assert!(rep.budget.deletion_visit_limit.is_some());
    assert_eq!(rep.inferred_total, 1);
}

/// A SPARQL rule that calls `list:member` reads every cell of the list, so a change of
/// a later cell replays the order.
#[test]
fn shacl_af_property_function_rules_are_maintained() {
    let (store, mut m) = shacl_af_after_full_run(
        "ex:S a sh:NodeShape ; sh:targetNode ex:head ;
             sh:rule [ a sh:SPARQLRule ; sh:construct '''
                PREFIX ex: <http://ex.org/>
                PREFIX list: <http://jena.apache.org/ARQ/list#>
                CONSTRUCT { $this ex:has ?v } WHERE { $this list:member ?v }''' ] .
         ex:head rdf:first ex:x ; rdf:rest ex:cell2 . ex:cell2 rdf:first ex:y ; rdf:rest rdf:nil .",
        shacl_af_fixpoint(),
    );
    let rep = shacl_af_step(
        &store,
        &mut m,
        "DELETE DATA { ex:cell2 rdf:first ex:y } ; INSERT DATA { ex:cell2 rdf:first ex:z }",
    );
    assert_eq!(rep.executed_method, Method::Incremental);
    assert_eq!(rep.fallback_reason, None);
    assert_eq!(rep.inferred_total, 2);
}

/// A rule that infers a subclass and a rule of the same order that targets the
/// superclass match a full run on an instance of the subclass.
#[test]
fn shacl_af_subclass_feedback_is_maintained() {
    let (store, mut m) = shacl_af_after_full_run(
        "ex:S1 a sh:NodeShape ; sh:targetNode ex:Child ;
             sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate rdfs:subClassOf ;
                sh:object ex:Parent ] .
         ex:S2 a sh:NodeShape ; sh:targetClass ex:Parent ;
             sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate ex:isParent ;
                sh:object true ] .
         ex:old a ex:Child .",
        shacl_af_fixpoint(),
    );
    let rep = shacl_af_step(&store, &mut m, "INSERT DATA { ex:new a ex:Child }");
    assert_eq!(rep.executed_method, Method::Incremental);
    assert_eq!(rep.fallback_reason, None);
    // the subclass and ex:isParent of both instances
    assert_eq!(rep.inferred_total, 3);
}

/// Declaring a property a SPIN rule property is a change of the shapes.
#[test]
fn shacl_af_spin_rule_aliases_change_the_shapes() {
    let (store, mut m) = shacl_af_after_full_run(
        &format!(
            "{SHACL_TYPES} ex:a a ex:Person .
             ex:Person ex:customRule ex:r1 .
             ex:r1 a <http://spinrdf.org/sp#Construct> ;
                <http://spinrdf.org/sp#text> '''
                    PREFIX ex: <http://ex.org/>
                    CONSTRUCT {{ ?this ex:spun true }} WHERE {{ ?this ex:label ?l }}''' .
             ex:a ex:label \"a\" ."
        ),
        shacl_af_fixpoint(),
    );
    let rep = shacl_af_step(
        &store,
        &mut m,
        "INSERT DATA { ex:customRule rdfs:subPropertyOf <http://spinrdf.org/spin#rule> }",
    );
    assert_eq!(rep.executed_method, Method::Incremental);
    assert_eq!(rep.fallback_reason, None);
}

/// A property declared a SPIN rule property before the first run, and not used then,
/// attaches a rule when a later commit uses it: the commit changes the shapes, and the
/// maintained run fires the new rule.
#[test]
fn shacl_af_unused_spin_rule_aliases_change_the_shapes_when_used() {
    let (store, mut m) = shacl_af_after_full_run(
        &format!(
            "{SHACL_TYPES} ex:a a ex:Person .
             ex:customRule rdfs:subPropertyOf <http://spinrdf.org/spin#rule> .
             ex:r a <http://spinrdf.org/sp#Construct> ;
                <http://spinrdf.org/sp#text> '''
                    PREFIX ex: <http://ex.org/>
                    CONSTRUCT {{ ?this ex:spun true }} WHERE {{ ?this ex:label ?l }}''' .
             ex:a ex:label \"a\" ."
        ),
        shacl_af_fixpoint(),
    );
    let before = read_inferred_triples(&store.snapshot()).unwrap().len();
    let rep = shacl_af_step(
        &store,
        &mut m,
        "INSERT DATA { ex:Person ex:customRule ex:r }",
    );
    assert_eq!(rep.executed_method, Method::Incremental);
    assert_eq!(rep.fallback_reason, None);
    let after = read_inferred_triples(&store.snapshot()).unwrap();
    assert_eq!(after.len(), before + 1, "the new rule fires");
    assert!(
        after.iter().any(|t| t.contains(&format!("<{EX}spun>"))),
        "{after:?}"
    );
}

#[test]
fn shacl_af_spin_mixed_history() {
    let (store, mut m) = shacl_af_after_full_run(
        "ex:Person <http://spinrdf.org/spin#rule> ex:rule .
         ex:rule a <http://spinrdf.org/sp#Construct> ;
            <http://spinrdf.org/sp#text> '''
                PREFIX ex: <http://ex.org/>
                CONSTRUCT { ?this ex:department ?d } WHERE { ?this ex:worksFor ?b . ?b ex:in ?d }''' .
         ex:a a ex:Person ; ex:worksFor ex:b . ex:b ex:in ex:d .",
        shacl_af_fixpoint(),
    );
    for (change, count) in [
        ("DELETE DATA { ex:b ex:in ex:d }", 0),
        (
            "INSERT DATA { ex:b ex:in ex:e . ex:c a ex:Person ; ex:worksFor ex:b }",
            2,
        ),
        (
            "DELETE DATA { ex:a a ex:Person }; INSERT DATA { ex:b ex:in ex:f }",
            2,
        ),
        (
            "DELETE DATA { ex:Person <http://spinrdf.org/spin#rule> ex:rule }",
            0,
        ),
    ] {
        assert_eq!(
            shacl_af_maintained(&store, &mut m, change).inferred_total,
            count
        );
    }
}

/// Resets the write preparation fault of this thread when a test ends.
struct WritePreparationFault;

impl WritePreparationFault {
    fn on() -> WritePreparationFault {
        test_set_shacl_write_preparation_fault(true);
        WritePreparationFault
    }
}

impl Drop for WritePreparationFault {
    fn drop(&mut self) {
        test_set_shacl_write_preparation_fault(false);
    }
}

/// A refusal of the memory that the write of a maintained run prepares, after its rules
/// ran, takes the run's fallback policy: a bounded run materializes in full, and a strict
/// run refuses with the typed reason and keeps the cached state.
#[test]
fn shacl_af_write_preparation_refusals_take_the_fallback_policy() {
    let (store, mut m) = shacl_af_after_full_run(
        &format!("{SHACL_TYPES} ex:a a ex:Person ."),
        shacl_af_fixpoint(),
    );
    sparql_update(&store, "INSERT DATA { ex:b a ex:Person }");
    {
        let _fault = WritePreparationFault::on();
        let rep = m.maintain(&store, &parity_request()).unwrap();
        assert_eq!(rep.executed_method, Method::Full);
        // the reason carries the peak of the maintained run whose write fell back, not
        // the limit of the refusal alone
        assert!(
            matches!(
                rep.fallback_reason,
                Some(FallbackReason::MemoryBoundExceeded { held_bytes, .. }) if held_bytes > 1
            ),
            "{:?}",
            rep.fallback_reason
        );
        assert!(rep.parity.as_ref().expect("parity").passed);
    }
    sparql_update(&store, "INSERT DATA { ex:c a ex:Person }");
    let mut strict = parity_request();
    strict.mode = MaintenanceMode::IncrementalOnly;
    let before = read_inferred_triples(&store.snapshot()).unwrap();
    {
        let _fault = WritePreparationFault::on();
        let err = m.maintain(&store, &strict).unwrap_err();
        assert!(
            matches!(
                err.downcast_ref::<FallbackRefused>(),
                Some(FallbackRefused(FallbackReason::MemoryBoundExceeded { .. }))
            ),
            "{err:#}"
        );
    }
    assert_eq!(read_inferred_triples(&store.snapshot()).unwrap(), before);
    // the refusal put the kept state back, and the same change is then maintained
    let rep = m.maintain(&store, &strict).unwrap();
    assert_eq!(rep.executed_method, Method::Incremental);
    assert!(rep.parity.as_ref().expect("parity").passed);
}

/// A deletion that passes its visit bound in a bounded run falls back to a full run, and
/// the report keeps the work the deletion did and its limit.
#[test]
fn shacl_af_deletion_telemetry_survives_fallback() {
    let (store, mut m) = shacl_af_after_full_run(
        &format!(
            "{SHACL_RECURSIVE} ex:a ex:parent ex:b . ex:b ex:parent ex:c . ex:c ex:parent ex:d ."
        ),
        shacl_af_fixpoint(),
    );
    sparql_update(&store, "DELETE DATA { ex:a ex:parent ex:b }");
    let mut req = parity_request();
    req.limits.max_deletion_visits = Some(1);
    let rep = m.maintain(&store, &req).unwrap();
    assert_eq!(rep.executed_method, Method::Full);
    assert!(
        matches!(
            rep.fallback_reason,
            Some(FallbackReason::VisitBoundExceeded { limit: 1, .. })
        ),
        "{:?}",
        rep.fallback_reason
    );
    assert!(rep.budget.deletion_visits > 1, "{:?}", rep.budget);
    assert_eq!(rep.budget.deletion_visit_limit, Some(1));
    assert!(rep.budget.deletion_held_limit_bytes.is_some());
    assert!(rep.parity.as_ref().expect("parity").passed);
}

/// A strict run whose memory limit cannot hold a copy of a large kept state refuses with
/// the typed reason before it makes the copy, and keeps the cached state.
#[test]
fn shacl_af_strict_copy_is_admitted_before_it_is_made() {
    let mut ttl = SHACL_TYPES.to_string();
    for i in 0..4000 {
        ttl.push_str(&format!("ex:p{i} a ex:Person .\n"));
    }
    let (store, mut m) = shacl_af_after_full_run(&ttl, shacl_af_fixpoint());
    sparql_update(&store, "INSERT DATA { ex:new a ex:Person }");
    let before = read_inferred_triples(&store.snapshot()).unwrap();
    let mut strict = parity_request();
    strict.mode = MaintenanceMode::IncrementalOnly;
    let mut tight = strict.clone();
    // far less than the proof tables and indexes of 8000 inferred triples
    tight.limits.max_memory_bytes = Some(64 << 10);
    let err = m.maintain(&store, &tight).unwrap_err();
    assert!(
        matches!(
            err.downcast_ref::<FallbackRefused>(),
            Some(FallbackRefused(FallbackReason::MemoryBoundExceeded { .. }))
        ),
        "{err:#}"
    );
    assert_eq!(read_inferred_triples(&store.snapshot()).unwrap(), before);
    let rep = m.maintain(&store, &strict).unwrap();
    assert_eq!(rep.executed_method, Method::Incremental);
    assert!(rep.parity.as_ref().expect("parity").passed);
}

#[test]
fn witness_preparation_shares_deletion_bounds_and_reports_the_abandoned_peak() {
    // Removing the one edge that feeds every join leaves an empty full closure.
    // Witness preparation sees those joins before the deletion's first proof.
    for memory in [false, true] {
        let store = Store::in_memory(StoreOptions::default());
        let mut ttl = String::from("ex:a ex:p ex:b .\n");
        for i in 0..200 {
            ttl.push_str(&format!("ex:b ex:q ex:x{i} .\n"));
        }
        load_ttl(&store, &ttl);
        let rules = Profile::Rules(
            "@prefix ex: <http://ex.org/> .
             [join: (?x ex:p ?y), (?y ex:q ?z) -> (?x ex:r ?z)]"
                .into(),
        );
        let mut m = ReasonerMaintainer::new(rules, Extras::default(), Inputs::default())
            .with_provenance(ProvenanceMode::BoundedWitnesses { max_witnesses: 2 });
        let mut req = parity_request();
        m.maintain(&store, &req).unwrap();
        TermTripleDelta {
            added: vec![],
            removed: vec![triple(
                &format!("{EX}a"),
                &format!("{EX}p"),
                &format!("{EX}b"),
            )],
        }
        .apply_to_graph(&store, &GraphRef::Default)
        .unwrap();
        if memory {
            req.limits.max_deletion_held_bytes = Some(0);
        } else {
            req.limits.max_deletion_visits = Some(1);
        }
        let fb = m.maintain(&store, &req).unwrap();
        assert_eq!(fb.executed_method, Method::Full);
        assert_eq!(fb.budget.checked_facts, 0);
        if memory {
            assert!(matches!(
                fb.fallback_reason,
                Some(FallbackReason::MemoryBoundExceeded { limit_bytes: 0, .. })
            ));
            assert!(fb.budget.deletion_peak_held_bytes > 0);
            assert_eq!(fb.budget.deletion_held_limit_bytes, Some(0));
        } else {
            assert!(matches!(
                fb.fallback_reason,
                Some(FallbackReason::VisitBoundExceeded {
                    estimated: false,
                    ..
                })
            ));
            assert_eq!(fb.budget.deletion_visits, 200);
            assert_eq!(fb.budget.deletion_visit_limit, Some(1));
        }
        assert_eq!(
            fb.reason_report.unwrap().peak_bytes,
            fb.budget.peak_memory_bytes
        );
        assert!(fb.parity.unwrap().passed);
    }
}

#[test]
fn maintained_negation_refreshes_blockers_and_recursive_dependents_in_order() {
    for rules in [
        "[flag: (?x ex:seed ?v) -> (?x ex:block ?v)]
         [ok: (?x rdf:type ex:Thing), noValue(?x, ex:block) -> (?x ex:ok ex:yes)]
         [follow: (?x ex:ok ex:yes) -> (?x ex:visible ex:yes)]
         [cycle: (?x ex:visible ex:yes) -> (?x ex:ok ex:yes)]
         [hidden: (?x rdf:type ex:Thing), noValue(?x, ex:visible) -> (?x ex:hidden ex:yes)]",
        ".decl block(x)
         block(?x) :- (?x ex:seed ?v).
         (?x ex:ok ex:yes) :- (?x rdf:type ex:Thing), not block(?x).
         (?x ex:visible ex:yes) :- (?x ex:ok ex:yes).
         (?x ex:ok ex:yes) :- (?x ex:visible ex:yes).
         (?x ex:hidden ex:yes) :- (?x rdf:type ex:Thing), not (?x ex:visible ex:yes).",
    ] {
        let store = Store::in_memory(StoreOptions::default());
        load_ttl(
            &store,
            "ex:x a ex:Thing . ex:x ex:seed ex:y . ex:z a ex:Thing .",
        );
        let mut m = ReasonerMaintainer::new(
            Profile::Rules(format!("@prefix ex: <http://ex.org/> .\n{rules}")),
            Extras::default(),
            Inputs::default(),
        );
        let mut req = parity_request();
        let initial = m.maintain(&store, &req).unwrap();
        assert!(initial.parity.unwrap().passed);
        let hidden = triple(
            &format!("{EX}x"),
            &format!("{EX}hidden"),
            &format!("{EX}yes"),
        );
        assert!(
            read_inferred_triples_typed(&store.snapshot())
                .unwrap()
                .contains(&hidden)
        );
        req.mode = MaintenanceMode::IncrementalOnly;
        let edge = triple(&format!("{EX}x"), &format!("{EX}seed"), &format!("{EX}y"));
        for blocked in [false, true, false] {
            let mut delta = TermTripleDelta {
                added: vec![],
                removed: vec![],
            };
            if blocked {
                delta.added.push(edge.clone());
            } else {
                delta.removed.push(edge.clone());
            }
            delta.apply_to_graph(&store, &GraphRef::Default).unwrap();
            let report = m.maintain(&store, &req).unwrap();
            assert_eq!(report.executed_method, Method::Incremental);
            assert!(report.parity.unwrap().passed);
            assert!(report.inferred_zset.is_some_and(|z| !z.is_empty()));
            assert_eq!(
                read_inferred_triples_typed(&store.snapshot())
                    .unwrap()
                    .contains(&hidden),
                blocked
            );
        }
    }
}

#[test]
fn nested_no_value_and_standalone_parity_use_complete_lower_strata() {
    for rule in [
        "[ok: (?x ex:seed ?y), noValue(?x, ex:block) -> (?x ex:ok ?y)]",
        "[outer: (?x ex:seed ?y) -> [ok: noValue(?x, ex:block) -> (?x ex:ok ?y)]]",
    ] {
        let store = Store::in_memory(StoreOptions::default());
        load_ttl(&store, "ex:x ex:seed ex:y . ex:x ex:flag ex:y .");
        let profile = Profile::Rules(format!(
            "@prefix ex: <{EX}> . {rule}
            [block: (?x ex:flag ?y) -> (?x ex:block ?y)]"
        ));
        let extras = Extras::default();
        let inputs = Inputs::default();
        let mut req = parity_request();
        let maintainer =
            || ReasonerMaintainer::new(profile.clone(), extras.clone(), inputs.clone());
        let mut legacy = maintainer().with_stratified_negation(false);
        legacy.maintain(&store, &req).unwrap();
        let snap = store.snapshot();
        // Forward firing sees the absence before the blocker is derived.
        assert_eq!(read_inferred_triples_typed(&snap).unwrap().len(), 2);
        assert!(
            legacy
                .verify_store_parity_for_branch(
                    &snap,
                    store.branch_id(),
                    2,
                    &req.parity.limits,
                    None
                )
                .unwrap()
                .passed
        );
        assert!(
            legacy
                .verify_staged_txn_parity(
                    &store,
                    &store.write(),
                    2,
                    Method::Full,
                    None,
                    &req.parity
                )
                .unwrap()
                .passed
        );
        let mut m = maintainer();
        m.maintain(&store, &req).unwrap();
        assert_eq!(
            read_inferred_triples_typed(&store.snapshot())
                .unwrap()
                .len(),
            1,
            "{rule}"
        );
        let report = verify_store_parity(
            &store.snapshot(),
            &profile,
            &extras,
            &inputs,
            1,
            &ParityLimits::default(),
            None,
        )
        .unwrap();
        assert!(report.passed, "{report:?}");
        let report = verify_staged_txn_parity(
            &store,
            &store.write(),
            &profile,
            &extras,
            &inputs,
            1,
            Method::Full,
            None,
            &req.parity,
        )
        .unwrap();
        assert!(report.passed, "{report:?}");
        TermTripleDelta {
            added: vec![],
            removed: vec![triple(
                &format!("{EX}x"),
                &format!("{EX}flag"),
                &format!("{EX}y"),
            )],
        }
        .apply_to_graph(&store, &GraphRef::Default)
        .unwrap();
        req.mode = MaintenanceMode::IncrementalOnly;
        let report = m.maintain(&store, &req).unwrap();
        assert_eq!(report.executed_method, Method::Incremental);
        assert!(
            read_inferred_triples_typed(&store.snapshot())
                .unwrap()
                .contains(&triple(
                    &format!("{EX}x"),
                    &format!("{EX}ok"),
                    &format!("{EX}y")
                ))
        );
    }
}

const SPIN_CALL: &str = "
    @prefix spin: <http://spinrdf.org/spin#> .
    @prefix spl: <http://spinrdf.org/spl#> .
    @prefix sp: <http://spinrdf.org/sp#> .
    ex:Person spin:rule ex:call .
    ex:a a ex:Person .
    ex:call a ex:Child ; ex:arg ex:old .
    ex:Child rdfs:subClassOf ex:First .
    ex:First a spin:ConstructTemplate ;
      spin:constraint [ a spl:Argument ; spl:predicate ex:arg ] ;
      spin:body [ a sp:Construct ; sp:text '''
          CONSTRUCT { ?this <urn:first> ?arg } WHERE { ?this a <http://ex.org/Person> }''' ] .
    ex:Second a spin:ConstructTemplate ;
      spin:constraint [ a spl:Argument ; spl:predicate ex:arg ] ;
      spin:body [ a sp:Construct ; sp:text '''
          CONSTRUCT { ?this <urn:second> ?arg } WHERE { ?this a <http://ex.org/Person> }''' ] .";

#[test]
fn spin_named_template_argument() {
    let (store, mut m) = shacl_af_after_full_run(SPIN_CALL, shacl_af_fixpoint());
    let rep = shacl_af_maintained(
        &store,
        &mut m,
        "DELETE DATA { ex:call ex:arg ex:old }; INSERT DATA { ex:call ex:arg ex:new }",
    );
    assert_eq!((rep.delta.derived_removed, rep.delta.derived_added), (1, 1));
}

#[test]
fn spin_template_superclass() {
    let (store, mut m) = shacl_af_after_full_run(SPIN_CALL, shacl_af_fixpoint());
    let rep = shacl_af_maintained(
        &store,
        &mut m,
        "DELETE DATA { ex:Child rdfs:subClassOf ex:First }; INSERT DATA { ex:Child rdfs:subClassOf ex:Second }",
    );
    assert_eq!((rep.delta.derived_removed, rep.delta.derived_added), (1, 1));
}

#[test]
fn graph_membership_survives_earlier_order() {
    let store = Store::in_memory(StoreOptions::default());
    load_ttl(&store, "ex:S a sh:NodeShape ; sh:targetNode ex:a ;
        sh:rule [ a sh:TripleRule ; sh:order 0 ; sh:subject sh:this ; sh:predicate ex:p ; sh:object ex:b ],
                [ a sh:SPARQLRule ; sh:order 1 ; sh:construct '''
                    PREFIX ex: <http://ex.org/>
                    CONSTRUCT { $this ex:q ex:b } WHERE { GRAPH <urn:B> { $this ex:p ex:b } }''' ] .");
    sparql_update(
        &store,
        "INSERT DATA { GRAPH <urn:B> { ex:x ex:other ex:y } }",
    );
    let mut m = ReasonerMaintainer::new(
        Profile::ShaclAf(shacl_af_fixpoint()),
        Extras::default(),
        Inputs {
            data_graphs: vec![GraphRef::Default, GraphRef::Named("urn:B".into())],
            ..Default::default()
        },
    );
    assert_eq!(
        m.maintain(&store, &parity_request())
            .unwrap()
            .inferred_total,
        1
    );
    for op in ["INSERT", "DELETE"] {
        let rep = shacl_af_maintained(
            &store,
            &mut m,
            &format!("{op} DATA {{ GRAPH <urn:B> {{ ex:a ex:p ex:b }} }}"),
        );
        assert_eq!(rep.inferred_total, 1);
        assert_eq!((rep.delta.derived_removed, rep.delta.derived_added), (1, 1));
    }
}

#[test]
fn external_graph_uses_full_evaluation() {
    let (store, mut m) = shacl_af_after_full_run(
        "ex:S a sh:NodeShape ; sh:targetNode ex:a ;
        sh:rule [ a sh:SPARQLRule ; sh:construct '''
            PREFIX ex: <http://ex.org/>
            CONSTRUCT { $this ex:q ex:b } WHERE { GRAPH <urn:ref> { $this ex:p ex:b } }''' ] .",
        shacl_af_fixpoint(),
    );
    for (op, expected) in [("INSERT", 1), ("DELETE", 0)] {
        let rep = shacl_af_step(
            &store,
            &mut m,
            &format!("{op} DATA {{ GRAPH <urn:ref> {{ ex:a ex:p ex:b }} }}"),
        );
        assert_eq!(rep.executed_method, Method::Full);
        assert_eq!(rep.inferred_total, expected);
        assert!(matches!(
            rep.fallback_reason,
            Some(FallbackReason::RuleBlocker { .. })
        ));
    }
}
