//! End-to-end integration tests for the unified Authorized, Commit-Pinned Read/Write
//! Contract (Wave D item 1; specs C25, C27, C29).

use oxrdf::{Literal, NamedNode, Triple, vocab::xsd};
use sparkles::access::authority::AuthorityRegistry;
use sparkles::access::{Decider, GraphAccess, GraphRule, Graphs, GuardDecision, Preparation};
use sparkles::evidence::{
    self, ActiveGrants, AuthorityFence, BitemporalSelection, BoundaryInput, BranchPin, ClaimInput,
    ClaimKind, ClaimState, CompletenessStatus, ConflictMode, DecisionInput, Disposition,
    EvidenceInput, FallbackKind, HeadPrecondition, MatchingPolicy, NormalizationInput,
    NormalizationStatus, Polarity, Policy, PolicyKind, PolicySelection, PolicyTarget,
    ReadContractRequest, RecordKey, RecordRef, RecordVersion, Settings, Sha256Digest,
    SourceContent, SourceRevisionInput, StatePin, TemporalVerdict, ValidTimeSelection,
    ValidityInput, VerdictPolicy, WithdrawalInput, WriteContractRequest, WritePrecondition,
    evaluate_validity, execute_propose, execute_review, execute_withdraw, prepare_read_contract,
};
use sparkles::history::At;
use sparkles::managed::ManagedErrorKind;
use sparkles::store::Snapshot;
use sparkles::task::Control;
use sparkles::{Dataset, Error};
use std::sync::Arc;
use uuid::Uuid;

const SOURCES: &str = "urn:ev:sources";
const CLAIMS: &str = "urn:ev:claims";
const DECISIONS: &str = "urn:ev:decisions";
const SUPPORTS: &str = "urn:ev:supports";
const OUTPUT: &str = "urn:ev:accepted";
const IDENTITIES: &str = "urn:ev:identities";
const MAPS: &str = "urn:ev:maps";
const MAP: &str = "urn:ev:map";
const VT_GREGORIAN: &str = "urn:x-sparkles:valid-time:Gregorian";

fn iri(s: &str) -> NamedNode {
    NamedNode::new(s).unwrap()
}

fn key(s: &str) -> RecordKey {
    RecordKey::new(s).unwrap()
}

fn sha(text: &str) -> Sha256Digest {
    Sha256Digest::of_bytes(text.as_bytes(), &Control::none()).unwrap()
}

fn prep_64m() -> Preparation {
    Preparation::new(Control::none(), 64 << 20).unwrap()
}

fn settings(version: u32) -> Settings {
    Settings {
        enabled: true,
        source_records: vec![SOURCES.into()],
        proposals: vec![CLAIMS.into()],
        decisions: vec![DECISIONS.into()],
        supports: vec![SUPPORTS.into()],
        identity: vec![IDENTITIES.into(), MAPS.into()],
        projections: vec![OUTPUT.into(), MAP.into()],
        policies: [(
            "main".to_string(),
            Policy {
                version,
                admitted_kinds: vec![ClaimKind::Reported],
                required_scope: Vec::new(),
                conflicts: ConflictMode::AdmitLabelled,
                boundary: vec![SOURCES.into(), CLAIMS.into()],
                decisions: DECISIONS.into(),
                supports: SUPPORTS.into(),
                output: OUTPUT.into(),
            },
        )]
        .into_iter()
        .collect(),
        matching_policies: [(
            "people".to_string(),
            MatchingPolicy {
                version: 1,
                boundary: vec![IDENTITIES.into()],
                decisions: DECISIONS.into(),
                maps: MAPS.into(),
                output: MAP.into(),
            },
        )]
        .into_iter()
        .collect(),
        ..Settings::default()
    }
}

fn configured_memory_dataset() -> Dataset {
    let ds = Dataset::memory();
    ds.store()
        .activate_memory_configuration_history(&prep_64m())
        .unwrap();
    evidence::configure(&ds, &settings(1), &Control::none()).unwrap();
    ds
}

fn configured_persistent_dataset() -> (tempfile::TempDir, Dataset) {
    let dir = tempfile::tempdir().unwrap();
    {
        let ds = Dataset::open(dir.path()).unwrap();
        evidence::configure(&ds, &settings(1), &Control::none()).unwrap();
    }
    sparkles::migrate::activate_configuration_history(dir.path(), false, &prep_64m()).unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    (dir, ds)
}

fn jan_validity() -> ValidityInput {
    ValidityInput {
        start: BoundaryInput::Known {
            earliest: Literal::new_typed_literal("2026-01-01T00:00:00Z", xsd::DATE_TIME),
            latest: Literal::new_typed_literal("2026-01-01T00:00:00Z", xsd::DATE_TIME),
            precision: iri("urn:x-sparkles:valid-time:Second"),
            source_value: "2026-01-01T00:00:00Z".into(),
        },
        end: BoundaryInput::Known {
            earliest: Literal::new_typed_literal("2026-02-01T00:00:00Z", xsd::DATE_TIME),
            latest: Literal::new_typed_literal("2026-02-01T00:00:00Z", xsd::DATE_TIME),
            precision: iri("urn:x-sparkles:valid-time:Second"),
            source_value: "2026-02-01T00:00:00Z".into(),
        },
        normalization: NormalizationInput {
            status: NormalizationStatus::Normalized,
            method: iri("https://example.org/norm"),
            method_version: "1".into(),
            calendar: iri(VT_GREGORIAN),
            timezone_policy: None,
            tzdb_version: None,
            fold_choice: None,
        },
    }
}

fn claim_batch(source: &str, occ: &str, validity: Option<ValidityInput>) -> EvidenceInput {
    EvidenceInput {
        revisions: vec![SourceRevisionInput {
            version: RecordVersion::V1,
            key: key("rev"),
            source: iri(&format!("urn:source:{source}")),
            source_key: key(source),
            upstream_version: None,
            content: SourceContent::MetadataOnly {
                digest: sha(&format!("body:{source}:{occ}")),
            },
            metadata: Default::default(),
            times: Default::default(),
            lineage: Default::default(),
        }],
        claims: vec![ClaimInput {
            version: RecordVersion::V1,
            key: key("claim"),
            occurrence_key: key(occ),
            revision: RecordRef::Local(key("rev")),
            proposition: Triple::new(iri("urn:release"), iri("urn:affectedBy"), iri("urn:cve")),
            kind: ClaimKind::Reported,
            polarity: Polarity::Positive,
            attributed_author: iri("urn:author:reporter"),
            scope: Default::default(),
            confidence: Default::default(),
            validity,
        }],
        ..EvidenceInput::default()
    }
}

struct RegistryFence {
    registry: Arc<AuthorityRegistry>,
    grants: ActiveGrants,
}

impl AuthorityFence for RegistryFence {
    fn enter(&self) -> sparkles::Result<Box<dyn std::any::Any>> {
        let hold = self.grants.begin_authorized_hold(&self.registry)?;
        Ok(Box::new(hold))
    }
}

#[test]
fn commit_pinned_read_and_write_lifecycle_with_historical_policies_and_authority_fence() {
    let (_dir, ds) = configured_persistent_dataset();
    let registry = Arc::new(AuthorityRegistry::default());
    let principal = iri("urn:x-sparkles:principal:alice");
    let grants = ActiveGrants::new(
        Some("user:alice".into()),
        Arc::new(GraphAccess::all()),
        Some(registry.generation()),
        Some(64 << 20),
    );
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));

    // 1. Propose a claim with C27 validity through the unified write contract.
    let head_before = ds.store().head_commit().seq;
    let mut propose_req =
        WriteContractRequest::new(principal.clone(), BranchPin::main(), grants.clone());
    propose_req.authority = Some(Arc::new(RegistryFence {
        registry: registry.clone(),
        grants: grants.clone(),
    }));
    propose_req.precondition = WritePrecondition {
        expected_dataset: Some(ds.dataset_id()),
        expected_branch: Some(ds.store().branch_id()),
        head: HeadPrecondition::at(head_before),
        expected_policy: None,
        idempotency_key: Some("idem-1".into()),
        dry_run: false,
    };

    let batch = claim_batch("src-1", "occ-1", Some(jan_validity()));
    let proposed = execute_propose(
        None,
        &ds,
        &ds,
        &batch,
        &propose_req,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("proposal commits");
    assert!(proposed.committed);
    assert!(!proposed.replayed);
    assert!(proposed.first_available_at.is_some());
    assert!(proposed.completeness.is_complete());
    assert!(proposed.coordinates.matches_identity(
        ds.dataset_id(),
        ds.store().branch_id(),
        proposed.payload.commit
    ));

    let claim_rec = proposed
        .payload
        .records
        .iter()
        .find(|r| r.key == "claim")
        .expect("claim record")
        .clone();

    // 2. Idempotent replay returns the original receipt without writing a new commit.
    propose_req.precondition.head = HeadPrecondition::any();
    let replayed = execute_propose(
        None,
        &ds,
        &ds,
        &batch,
        &propose_req,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("idempotent replay");
    assert!(!replayed.committed);
    assert!(replayed.replayed);
    assert_eq!(replayed.operation, proposed.operation);
    assert_eq!(replayed.coordinates.commit, proposed.coordinates.commit);

    // 3. Dry run leaves the head untouched.
    let mut dry_req = propose_req.clone();
    dry_req.precondition.idempotency_key = Some("idem-dry".into());
    dry_req.precondition.dry_run = true;
    let dry_res = execute_propose(
        None,
        &ds,
        &ds,
        &claim_batch("src-dry", "occ-dry", None),
        &dry_req,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("dry run succeeds");
    assert!(!dry_res.committed);
    assert_eq!(ds.store().head_commit().seq, proposed.coordinates.commit);

    // 4. Review and accept the claim under policy "main" v1 with exact head precondition.
    let head_after_propose = ds.store().head_commit().seq;
    let mut review_req =
        WriteContractRequest::new(principal.clone(), BranchPin::main(), grants.clone());
    review_req.authority = Some(Arc::new(RegistryFence {
        registry: registry.clone(),
        grants: grants.clone(),
    }));
    review_req.precondition = WritePrecondition {
        expected_dataset: Some(ds.dataset_id()),
        expected_branch: Some(ds.store().branch_id()),
        head: HeadPrecondition::at(head_after_propose),
        expected_policy: Some(PolicyTarget::versioned("main", 1)),
        idempotency_key: Some("review-1".into()),
        dry_run: false,
    };
    let decision = DecisionInput {
        key: "d1".into(),
        target: claim_rec.iri.clone(),
        target_digest: claim_rec.digest,
        disposition: Disposition::Accepted,
        supersedes: None,
    };
    let reviewed = execute_review(None, &ds, &ds, &[decision], &review_req, &mut read_all)
        .expect("review commits");
    assert!(reviewed.committed);
    let resolved_pol = reviewed.policy.as_ref().expect("resolved policy");
    assert_eq!(resolved_pol.name, "main");
    assert_eq!(resolved_pol.version, 1);
    assert_eq!(resolved_pol.kind, PolicyKind::Review);
    let accepted_commit = reviewed.coordinates.commit;

    // 5. Bump policy version to 2 and withdraw the claim.
    evidence::configure(&ds, &settings(2), &Control::none()).unwrap();
    let head_before_withdraw = ds.store().head_commit().seq;
    let mut withdraw_req =
        WriteContractRequest::new(principal.clone(), BranchPin::main(), grants.clone());
    withdraw_req.precondition.head = HeadPrecondition::at(head_before_withdraw);
    let withdrawal = WithdrawalInput {
        key: "w1".into(),
        target: claim_rec.iri.clone(),
        target_digest: claim_rec.digest,
    };
    let withdrawn = execute_withdraw(&ds, &ds, &[withdrawal], &withdraw_req, &mut read_all)
        .expect("withdraw commits");
    assert!(withdrawn.committed);

    // 6. Commit-pinned read at `accepted_commit` binds to historical settings (v1) and
    // sees the claim as Accepted, while requesting v2 on that historical pin refuses with
    // `policy-changed`.
    let mut read_v1 = ReadContractRequest::new(
        StatePin::at_commit(BranchPin::main(), accepted_commit),
        grants.clone(),
    );
    read_v1.policies = PolicySelection {
        review_policy: Some(PolicyTarget::versioned("main", 1)),
        matching_policy: Some(PolicyTarget::versioned("people", 1)),
        reviewed_only: false,
    };
    read_v1.bitemporal = BitemporalSelection {
        valid_time: ValidTimeSelection::At {
            instant_ms: sparkles::access::parse_rfc3339_ms("2026-01-15T00:00:00Z").unwrap(),
        },
        verdict_policy: VerdictPolicy::DefiniteOnly,
        clock_ms: Some(1_770_000_000_000),
        max_first_available_ms: None,
    };
    let prepared_v1 = prepare_read_contract(&ds, &ds, &read_v1).expect("historical v1 read");
    assert_eq!(prepared_v1.coordinates().commit, accepted_commit);
    assert_eq!(prepared_v1.metadata().clock_ms, 1_770_000_000_000);
    assert_eq!(
        prepared_v1
            .metadata()
            .review_policy
            .as_ref()
            .unwrap()
            .version,
        1
    );
    assert_eq!(
        prepared_v1
            .metadata()
            .matching_policy
            .as_ref()
            .unwrap()
            .version,
        1
    );
    assert!(prepared_v1.metadata().retained_evidence.authenticated);
    assert!(prepared_v1.metadata().completeness.is_complete());
    let states_v1 = prepared_v1
        .with_review_claims(|claims| claims.states(std::slice::from_ref(&claim_rec.iri)))
        .expect("claim state at historical pin");
    assert_eq!(states_v1.len(), 1);
    assert_eq!(
        states_v1[0].as_ref().expect("claim visible").state,
        ClaimState::Accepted
    );

    // Stale/mismatched version at the historical pin fails closed with PolicyChanged.
    let mut wrong_ver = read_v1.clone();
    wrong_ver.policies.review_policy = Some(PolicyTarget::versioned("main", 2));
    let err = match prepare_read_contract(&ds, &ds, &wrong_ver) {
        Ok(_) => panic!("mismatched version must fail"),
        Err(e) => e,
    };
    assert!(matches!(
        err,
        Error::Managed(m) if m.kind == ManagedErrorKind::PolicyChanged
    ));

    // Reading at Head with policy v2 sees the claim as Withdrawn.
    let mut read_head = ReadContractRequest::new(StatePin::head(), grants.clone());
    read_head.policies.review_policy = Some(PolicyTarget::versioned("main", 2));
    let prepared_head = prepare_read_contract(&ds, &ds, &read_head).expect("head v2 read");
    let states_head = prepared_head
        .with_review_claims(|claims| claims.states(std::slice::from_ref(&claim_rec.iri)))
        .expect("claim state at head");
    assert_eq!(states_head.len(), 1);
    assert_eq!(
        states_head[0].as_ref().expect("claim visible").state,
        ClaimState::Withdrawn
    );

    // 7. Advancing the authority registry causes a subsequent write under the stale epoch
    // to refuse with AuthorityChanged without changing head.
    let head_before_drift = ds.store().head_commit().seq;
    drop(registry.begin_update());
    let mut drifted_req = WriteContractRequest::new(principal, BranchPin::main(), grants.clone());
    drifted_req.authority = Some(Arc::new(RegistryFence {
        registry: registry.clone(),
        grants,
    }));
    drifted_req.precondition.head = HeadPrecondition::at(head_before_drift);
    let err = execute_propose(
        None,
        &ds,
        &ds,
        &claim_batch("src-drifted", "occ-drifted", None),
        &drifted_req,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        Error::Managed(m) if m.kind == ManagedErrorKind::AuthorityChanged
    ));
    assert_eq!(ds.store().head_commit().seq, head_before_drift);
}

#[test]
fn active_grants_uniform_policy_hiding_bounded_refusal_and_reviewed_only_fallback() {
    let ds = configured_memory_dataset();

    // Caller that cannot read DECISIONS gets the same uniform error for "main" as for
    // a nonexistent policy.
    let restricted_access = Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new([SOURCES, CLAIMS, OUTPUT], &[])),
        Graphs::none(),
    ));
    let restricted_grants = ActiveGrants::new(
        Some("user:bob".into()),
        restricted_access,
        None,
        Some(16 << 20),
    );
    let mut hidden_req = ReadContractRequest::new(StatePin::head(), restricted_grants.clone());
    hidden_req.policies.review_policy = Some(PolicyTarget::named("main"));
    let hidden_err = match prepare_read_contract(&ds, &ds, &hidden_req) {
        Ok(_) => panic!("hidden policy must be refused"),
        Err(e) => e,
    };

    let mut missing_req = ReadContractRequest::new(StatePin::head(), restricted_grants);
    missing_req.policies.review_policy = Some(PolicyTarget::named("does-not-exist"));
    let missing_err = match prepare_read_contract(&ds, &ds, &missing_req) {
        Ok(_) => panic!("missing policy must be refused"),
        Err(e) => e,
    };
    assert_eq!(
        hidden_err.to_string().replace("main", "X"),
        missing_err.to_string().replace("does-not-exist", "X")
    );

    // Uncontrolled guard provider refuses with Unsupported and never falls back.
    struct LegacyOnlyGuard;
    impl GuardDecision for LegacyOnlyGuard {
        fn exempt(&self, _snap: &Arc<Snapshot>) -> Vec<String> {
            vec!["urn:x-guarded:ok".into()]
        }
    }
    let guarded_grants = ActiveGrants::new(
        None,
        Arc::new(GraphAccess::graphs(
            Graphs::All.guarded_by("urn:x-guarded:*", Decider(Arc::new(LegacyOnlyGuard))),
            Graphs::none(),
        )),
        None,
        Some(16 << 20),
    );
    let guard_req = ReadContractRequest::new(StatePin::head(), guarded_grants);
    let guard_err = match prepare_read_contract(&ds, &ds, &guard_req) {
        Ok(_) => panic!("uncontrolled guard must refuse"),
        Err(e) => e,
    };
    assert!(matches!(guard_err, Error::Unsupported(_)));

    // Tight C29 preparation cap fails closed with BudgetExceeded.
    let tiny_grants = ActiveGrants::new(None, Arc::new(GraphAccess::all()), None, Some(64));
    let tiny_req = ReadContractRequest::new(StatePin::head(), tiny_grants);
    let tiny_err = match prepare_read_contract(&ds, &ds, &tiny_req) {
        Ok(_) => panic!("64-byte preparation cap must refuse"),
        Err(e) => e,
    };
    assert!(matches!(tiny_err, Error::BudgetExceeded(_)));

    // reviewedOnly hides INFERRED_GRAPH conservatively and discloses the fallback.
    let mut rev_only = ReadContractRequest::new(StatePin::head(), ActiveGrants::unrestricted());
    rev_only.policies.reviewed_only = true;
    let prepared = prepare_read_contract(&ds, &ds, &rev_only).expect("reviewedOnly read");
    assert!(
        !prepared
            .access()
            .read
            .allows_iri(sparkles::access::triples::INFERRED_GRAPH)
    );
    assert!(matches!(
        prepared.metadata().completeness,
        CompletenessStatus::Fallback {
            kind: FallbackKind::LegacyReviewedOnlyHideInferred,
            ..
        }
    ));
}

#[test]
fn unactivated_store_fails_closed_by_default_and_discloses_explicit_fallback() {
    let ds = Dataset::memory();

    // Default refuses when configuration history is inactive.
    let default_req = ReadContractRequest::default();
    let err = match prepare_read_contract(&ds, &ds, &default_req) {
        Ok(_) => panic!("inactive config history must refuse by default"),
        Err(e) => e,
    };
    assert!(matches!(
        err,
        Error::Managed(m) if m.kind == ManagedErrorKind::ConfigurationHistoryInactive
    ));

    // Opt-in fallback works only when no review/matching policy is requested.
    let mut fallback_req = ReadContractRequest {
        allow_unactivated_fallback: true,
        ..Default::default()
    };
    let prepared = prepare_read_contract(&ds, &ds, &fallback_req).expect("opt-in fallback");
    assert!(!prepared.metadata().retained_evidence.authenticated);
    assert!(matches!(
        prepared.metadata().completeness,
        CompletenessStatus::Fallback {
            kind: FallbackKind::UnactivatedEvidenceProfile,
            ..
        }
    ));

    // Requesting a review policy still fails closed even with allow_unactivated_fallback.
    fallback_req.policies.review_policy = Some(PolicyTarget::named("main"));
    let err = match prepare_read_contract(&ds, &ds, &fallback_req) {
        Ok(_) => panic!("policy request cannot use unactivated fallback"),
        Err(e) => e,
    };
    assert!(matches!(
        err,
        Error::Managed(m) if m.kind == ManagedErrorKind::ConfigurationHistoryInactive
    ));
}

#[test]
fn bitemporal_dual_selection_separates_valid_time_from_first_availability() {
    let (_dir, ds) = configured_persistent_dataset();
    let principal = iri("urn:x-sparkles:principal:ingester");
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));

    let write_req =
        WriteContractRequest::new(principal, BranchPin::main(), ActiveGrants::unrestricted());
    let jan_claim = jan_validity();
    let first = execute_propose(
        None,
        &ds,
        &ds,
        &claim_batch("src-early", "occ-early", Some(jan_claim.clone())),
        &write_req,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("first proposal");
    // Ensure server clock advances by at least 2 ms for a distinct second commit timestamp.
    std::thread::sleep(std::time::Duration::from_millis(5));
    let second = execute_propose(
        None,
        &ds,
        &ds,
        &claim_batch("src-late", "occ-late", Some(jan_claim.clone())),
        &write_req,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("second proposal");

    let t1 = first.coordinates.commit_time_ms;
    let t2 = second.coordinates.commit_time_ms;
    assert!(
        t2 > t1,
        "second proposal commit time must strictly follow first"
    );

    // Pinning at the first commit excludes the later import via first_available_cutoff_ms,
    // even though both claims report January validity.
    let mut req = ReadContractRequest::new(
        StatePin::at_commit(BranchPin::main(), first.coordinates.commit),
        ActiveGrants::unrestricted(),
    );
    req.bitemporal.valid_time = ValidTimeSelection::At {
        instant_ms: sparkles::access::parse_rfc3339_ms("2026-01-15T00:00:00Z").unwrap(),
    };
    let prepared = prepare_read_contract(&ds, &ds, &req).expect("pinned at first commit");
    assert!(prepared.admits_first_available(t1));
    assert!(!prepared.admits_first_available(t2));
    assert_eq!(
        evaluate_validity(Some(&jan_claim), &req.bitemporal.valid_time).unwrap(),
        Some(TemporalVerdict::Definite)
    );
}

#[test]
fn write_contract_enforces_head_and_policy_preconditions_and_branch_pin_identity() {
    let ds = configured_memory_dataset();
    let principal = iri("urn:x-sparkles:principal:alice");
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));

    // Wrong if_head refuses proposal with HeadChanged.
    let mut stale = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::unrestricted(),
    );
    stale.precondition.head = HeadPrecondition::at(999);
    let err = execute_propose(
        None,
        &ds,
        &ds,
        &claim_batch("src-stale", "occ-stale", None),
        &stale,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        Error::Managed(m) if m.kind == ManagedErrorKind::HeadChanged
    ));

    // Review without expected_policy or without expected_head is refused cleanly.
    let no_policy = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::unrestricted(),
    );
    assert!(matches!(
        execute_review(None, &ds, &ds, &[], &no_policy, &mut read_all),
        Err(Error::Invalid(_))
    ));

    let mut no_head = no_policy.clone();
    no_head.precondition.expected_policy = Some(PolicyTarget::versioned("main", 1));
    assert!(matches!(
        execute_review(None, &ds, &ds, &[], &no_head, &mut read_all),
        Err(Error::Invalid(_))
    ));

    // Branch UUID mismatch on read or write fails closed (prevents branch aliasing).
    let wrong_branch_read = ReadContractRequest::new(
        StatePin::on_branch(BranchPin::id(Uuid::new_v4()), At::Head),
        ActiveGrants::unrestricted(),
    );
    assert!(matches!(
        prepare_read_contract(&ds, &ds, &wrong_branch_read),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn unretained_commit_refuses_without_falling_back_to_head_and_branch_pins_stay_isolated() {
    // 1. An unretained commit on an in-memory store refuses with HistoryGone rather than
    // silently reading head (C27 A7, C29).
    let mem = configured_memory_dataset();
    let principal = iri("urn:x-sparkles:principal:alice");
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));
    let write_req =
        WriteContractRequest::new(principal, BranchPin::main(), ActiveGrants::unrestricted());
    let first = execute_propose(
        None,
        &mem,
        &mem,
        &claim_batch("src-mem-1", "occ-mem-1", None),
        &write_req,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("first memory proposal");
    execute_propose(
        None,
        &mem,
        &mem,
        &claim_batch("src-mem-2", "occ-mem-2", None),
        &write_req,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("second memory proposal");
    let stale_pin = ReadContractRequest::new(
        StatePin::at_commit(BranchPin::main(), first.coordinates.commit),
        ActiveGrants::unrestricted(),
    );
    let err = match prepare_read_contract(&mem, &mem, &stale_pin) {
        Ok(_) => panic!("unretained commit must refuse with HistoryGone"),
        Err(e) => e,
    };
    assert!(matches!(err, Error::HistoryGone(_)));

    // 2. On a persistent dataset with a branch, branch pins stay strictly isolated from main.
    let (_dir, main) = configured_persistent_dataset();
    main.create_branch("review", &sparkles::branch::BranchOptions::default())
        .unwrap();
    let review = main.branch("review").unwrap();

    // Naming "main" against the review branch dataset fails closed.
    let wrong_name = ReadContractRequest::new(
        StatePin::on_branch(BranchPin::main(), At::Head),
        ActiveGrants::unrestricted(),
    );
    assert!(matches!(
        prepare_read_contract(&main, &review, &wrong_name),
        Err(Error::Invalid(_))
    ));

    // Naming "review" against the review branch succeeds with distinct branch UUID.
    let branch_req = ReadContractRequest::new(
        StatePin::on_branch(BranchPin::named("review"), At::Head),
        ActiveGrants::unrestricted(),
    );
    let prepared = prepare_read_contract(&main, &review, &branch_req).expect("branch read");
    assert_eq!(prepared.coordinates().dataset_id, main.dataset_id());
    assert_eq!(
        prepared.coordinates().logical_branch_id,
        review.store().branch_id()
    );
    assert_ne!(
        prepared.coordinates().logical_branch_id,
        main.store().branch_id()
    );
}
