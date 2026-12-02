//! End-to-end integration tests for the unified Authorized, Commit-Pinned Read/Write
//! Contract (Wave D item 1; specs C25, C27, C29).

use oxrdf::{Literal, NamedNode, Triple, vocab::xsd};
use sparkles::access::authority::AuthorityRegistry;
use sparkles::access::triples::{Caller, Limits, Protection, Rule, TripleRules};
use sparkles::access::{Decider, GraphAccess, GraphRule, Graphs, GuardDecision, Preparation};
use sparkles::evidence::{
    self, ActiveGrants, AuthorityFence, BitemporalSelection, BoundaryInput, BranchPin, ClaimInput,
    ClaimKind, ClaimState, ConflictMode, DecisionInput, Disposition, EvidenceInput, FallbackKind,
    HeadPrecondition, IdentityInput, IdentityRelation, MatchingPolicy, MethodRef,
    NormalizationInput, NormalizationStatus, PartialReason, Polarity, Policy, PolicyKind,
    PolicySelection, PolicyTarget, ReadContractRequest, RecordKey, RecordRef, RecordVersion,
    Settings, Sha256Digest, SourceContent, SourceRevisionInput, StatePin, TemporalVerdict,
    ValidTimeSelection, ValidityInput, VerdictPolicy, WithdrawalInput, WriteContractRequest,
    WritePrecondition, evaluate_validity, execute_propose, execute_review, execute_withdraw,
    parse_rfc3339_ms, prepare_read_contract,
};
use sparkles::history::At;
use sparkles::managed::{ManagedError, ManagedErrorKind};
use sparkles::store::Snapshot;
use sparkles::task::Control;
use sparkles::{Dataset, Error};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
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

fn validity_range(start: &str, end: &str) -> ValidityInput {
    ValidityInput {
        start: BoundaryInput::Known {
            earliest: Literal::new_typed_literal(start, xsd::DATE_TIME),
            latest: Literal::new_typed_literal(start, xsd::DATE_TIME),
            precision: iri("urn:x-sparkles:valid-time:Second"),
            source_value: start.into(),
        },
        end: BoundaryInput::Known {
            earliest: Literal::new_typed_literal(end, xsd::DATE_TIME),
            latest: Literal::new_typed_literal(end, xsd::DATE_TIME),
            precision: iri("urn:x-sparkles:valid-time:Second"),
            source_value: end.into(),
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

fn jan_validity() -> ValidityInput {
    validity_range("2026-01-01T00:00:00Z", "2026-02-01T00:00:00Z")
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
            was_revision_of: None,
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

struct LiveAuthorityFence {
    registry: Arc<AuthorityRegistry>,
    grants: ActiveGrants,
    revoked: Arc<AtomicBool>,
}

impl AuthorityFence for LiveAuthorityFence {
    fn enter(&self) -> sparkles::Result<Box<dyn std::any::Any>> {
        let hold = self.grants.begin_authorized_hold(&self.registry)?;
        if self.revoked.load(Ordering::SeqCst) {
            return Err(ManagedError::error(
                ManagedErrorKind::AuthorityChanged,
                "credential revoked without epoch advance",
            ));
        }
        Ok(Box::new(hold))
    }
}

#[test]
fn commit_pinned_read_and_write_lifecycle_with_historical_policies_and_authority_fence() {
    let (_dir, ds) = configured_persistent_dataset();
    let registry = Arc::new(AuthorityRegistry::default());
    let revoked = Arc::new(AtomicBool::new(false));
    let principal = iri("urn:x-sparkles:principal:alice");
    let grants = ActiveGrants::read_write(
        Some("user:alice".into()),
        Arc::new(GraphAccess::all()),
        Some(registry.generation()),
        Some(64 << 20),
    )
    .bound_to(ds.dataset_id(), ds.store().branch_id());
    let fence: Arc<dyn AuthorityFence> = Arc::new(LiveAuthorityFence {
        registry: registry.clone(),
        grants: grants.clone(),
        revoked: revoked.clone(),
    });
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));

    // 1. Propose a claim with C27 validity through the unified write contract.
    let head_before = ds.store().head_commit().seq;
    let mut propose_req =
        WriteContractRequest::new(principal.clone(), BranchPin::main(), grants.clone());
    propose_req.authority = Some(fence.clone());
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
    review_req.authority = Some(fence.clone());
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

    // 5. Bump policy version to 2 and withdraw the claim with live authority fence.
    evidence::configure(&ds, &settings(2), &Control::none()).unwrap();
    let head_before_withdraw = ds.store().head_commit().seq;
    let mut withdraw_req =
        WriteContractRequest::new(principal.clone(), BranchPin::main(), grants.clone());
    withdraw_req.authority = Some(fence.clone());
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
    // enforces bitemporal selection in `claim_states`.
    let mut read_v1 = ReadContractRequest::new(
        StatePin::at_commit(BranchPin::main(), accepted_commit),
        grants.clone(),
    );
    read_v1.authority = Some(fence.clone());
    read_v1.policies = PolicySelection {
        review_policy: Some(PolicyTarget::versioned("main", 1)),
        matching_policy: Some(PolicyTarget::versioned("people", 1)),
        reviewed_only: false,
    };
    read_v1.bitemporal = BitemporalSelection {
        valid_time: ValidTimeSelection::At {
            instant_ms: parse_rfc3339_ms("2026-01-15T00:00:00Z").unwrap(),
        },
        verdict_policy: VerdictPolicy::DefiniteOnly,
        clock_ms: Some(1_770_000_000_000),
        max_first_available_ms: None,
    };
    let mut prepared_v1 = prepare_read_contract(&ds, &ds, &read_v1).expect("historical v1 read");
    assert_eq!(prepared_v1.coordinates().commit, accepted_commit);
    assert_eq!(prepared_v1.metadata().clock_ms, 1_770_000_000_000);
    assert_eq!(
        prepared_v1.metadata().bitemporal.valid_time,
        read_v1.bitemporal.valid_time
    );
    assert_eq!(
        prepared_v1.metadata().bitemporal.verdict_policy,
        VerdictPolicy::DefiniteOnly
    );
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
        .claim_states(std::slice::from_ref(&claim_rec.iri))
        .expect("claim state at historical pin");
    assert_eq!(states_v1.len(), 1);
    let occ_v1 = states_v1[0].as_ref().expect("claim visible");
    assert_eq!(occ_v1.occurrence.state, ClaimState::Accepted);
    assert_eq!(occ_v1.temporal_verdict, Some(TemporalVerdict::Definite));
    let _env_v1 = prepared_v1.into_envelope(states_v1).expect("envelope ok");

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
    read_head.authority = Some(fence.clone());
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

    // 7. Credential revocation WITHOUT a generation update invalidates reads (both
    // between preparation and publication, and on fresh preparation) and writes.
    let prepared_before_revoke = prepare_read_contract(&ds, &ds, &read_head).expect("open read");
    revoked.store(true, Ordering::SeqCst);
    assert_eq!(registry.generation(), 0, "generation did not advance");
    let pub_err = prepared_before_revoke.into_envelope(()).unwrap_err();
    assert!(matches!(
        pub_err,
        Error::Managed(m) if m.kind == ManagedErrorKind::AuthorityChanged
    ));
    let prep_err = match prepare_read_contract(&ds, &ds, &read_head) {
        Ok(_) => panic!("revoked credential must refuse fresh read"),
        Err(e) => e,
    };
    assert!(matches!(
        prep_err,
        Error::Managed(m) if m.kind == ManagedErrorKind::AuthorityChanged
    ));
    let head_before_revoked_write = ds.store().head_commit().seq;
    let mut revoked_write =
        WriteContractRequest::new(principal.clone(), BranchPin::main(), grants.clone());
    revoked_write.authority = Some(fence.clone());
    revoked_write.precondition.head = HeadPrecondition::at(head_before_revoked_write);
    let err = execute_propose(
        None,
        &ds,
        &ds,
        &claim_batch("src-revoked", "occ-revoked", None),
        &revoked_write,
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
    assert_eq!(ds.store().head_commit().seq, head_before_revoked_write);

    // 8. Clearing revocation and advancing the authority registry also invalidates reads
    // (at publication and preparation) and writes.
    revoked.store(false, Ordering::SeqCst);
    let prepared_before_epoch = prepare_read_contract(&ds, &ds, &read_head).expect("open read");
    let head_before_drift = ds.store().head_commit().seq;
    drop(registry.begin_update());
    assert!(matches!(
        prepared_before_epoch.into_envelope(()),
        Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged
    ));
    let mut drifted_req = WriteContractRequest::new(principal, BranchPin::main(), grants);
    drifted_req.authority = Some(fence);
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
fn authenticated_contracts_require_fence_and_reject_readonly_or_cross_dataset_grants() {
    let (_dir_a, ds_a) = configured_persistent_dataset();
    let (_dir_b, ds_b) = configured_persistent_dataset();
    ds_a.create_branch("review", &sparkles::branch::BranchOptions::default())
        .unwrap();
    ds_b.create_branch("review", &sparkles::branch::BranchOptions::default())
        .unwrap();
    let rev_a = ds_a.branch("review").unwrap();
    let rev_b = ds_b.branch("review").unwrap();
    let principal = iri("urn:x-sparkles:principal:alice");
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));

    // 1. Authenticated/epoch-bound read with authority: None refuses with AuthorityChanged.
    let epoch_grants = ActiveGrants::read_only(
        Some("user:alice".into()),
        Arc::new(GraphAccess::all()),
        Some(0),
        Some(16 << 20),
    )
    .bound_to(ds_a.dataset_id(), rev_a.store().branch_id());
    let unfenced_read = ReadContractRequest::new(
        StatePin::on_branch(BranchPin::named("review"), At::Head),
        epoch_grants,
    );
    let err = match prepare_read_contract(&ds_a, &rev_a, &unfenced_read) {
        Ok(_) => panic!("unfenced authenticated read must refuse"),
        Err(e) => e,
    };
    assert!(matches!(
        err,
        Error::Managed(m) if m.kind == ManagedErrorKind::AuthorityChanged
    ));

    // 2. Read-only all-graphs caller cannot write.
    let ro_all = ActiveGrants::read_only(
        Some("user:reader".into()),
        Arc::new(GraphAccess::all()),
        None,
        None,
    )
    .bound_to(ds_a.dataset_id(), rev_a.store().branch_id());
    let ro_write = WriteContractRequest::new(principal.clone(), BranchPin::named("review"), ro_all);
    let err = execute_propose(
        None,
        &ds_a,
        &rev_a,
        &claim_batch("src-ro", "occ-ro", None),
        &ro_write,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .unwrap_err();
    assert!(matches!(err, Error::NotPermitted(_)));

    // 3. Grants bound to dataset A's "review" branch are refused on dataset B's identically
    // named "review" branch for both reads and writes.
    let bound_to_a = ActiveGrants::read_write(None, Arc::new(GraphAccess::all()), None, None)
        .bound_to(ds_a.dataset_id(), rev_a.store().branch_id());
    let ok_a = ReadContractRequest::new(
        StatePin::on_branch(BranchPin::named("review"), At::Head),
        bound_to_a.clone(),
    );
    assert!(prepare_read_contract(&ds_a, &rev_a, &ok_a).is_ok());

    let cross_read = ReadContractRequest::new(
        StatePin::on_branch(BranchPin::named("review"), At::Head),
        bound_to_a.clone(),
    );
    let err = match prepare_read_contract(&ds_b, &rev_b, &cross_read) {
        Ok(_) => panic!("cross-dataset branch grants must refuse"),
        Err(e) => e,
    };
    assert!(matches!(err, Error::NotPermitted(_)));

    let cross_write = WriteContractRequest::new(principal, BranchPin::named("review"), bound_to_a);
    let err = execute_propose(
        None,
        &ds_b,
        &rev_b,
        &claim_batch("src-cross", "occ-cross", None),
        &cross_write,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .unwrap_err();
    assert!(matches!(err, Error::NotPermitted(_)));
}

#[test]
fn active_grants_uniform_policy_hiding_bounded_refusal_and_combined_fallback_partial_status() {
    let ds = configured_memory_dataset();

    // Caller that cannot read DECISIONS gets the same uniform error for "main" as for
    // a nonexistent policy.
    let restricted_access = Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new([SOURCES, CLAIMS, OUTPUT], &[])),
        Graphs::none(),
    ));
    let restricted_grants = ActiveGrants::read_only(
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
    let guarded_grants = ActiveGrants::read_only(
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
    let tiny_grants = ActiveGrants::read_only(None, Arc::new(GraphAccess::all()), None, Some(64));
    let tiny_req = ReadContractRequest::new(StatePin::head(), tiny_grants);
    let tiny_err = match prepare_read_contract(&ds, &ds, &tiny_req) {
        Ok(_) => panic!("64-byte preparation cap must refuse"),
        Err(e) => e,
    };
    assert!(matches!(tiny_err, Error::BudgetExceeded(_)));

    // reviewedOnly + unactivated fallback + mark_partial retains ALL three notices.
    let unact = Dataset::memory();
    let mut both_req = ReadContractRequest {
        allow_unactivated_fallback: true,
        ..Default::default()
    };
    both_req.policies.reviewed_only = true;
    let mut prepared = prepare_read_contract(&unact, &unact, &both_req).expect("combined fallback");
    assert!(
        !prepared
            .prepared_view()
            .allows_read_iri(sparkles::access::triples::INFERRED_GRAPH)
    );
    prepared.mark_partial(
        PartialReason::MembersTruncated,
        Some("cluster cap reached".into()),
    );
    let env = prepared.into_envelope(()).expect("envelope");
    assert!(
        env.metadata
            .completeness
            .has_fallback(FallbackKind::UnactivatedEvidenceProfile)
    );
    assert!(
        env.metadata
            .completeness
            .has_fallback(FallbackKind::LegacyReviewedOnlyHideInferred)
    );
    assert!(
        env.metadata
            .completeness
            .has_partial(PartialReason::MembersTruncated)
    );
    assert_eq!(env.metadata.completeness.fallbacks.len(), 2);
    assert_eq!(env.metadata.completeness.partials.len(), 1);
}

#[test]
fn shared_preparation_allowance_bounds_combined_fallback_snapshot_and_triple_mask() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    // Insert enough triples so the retained delta snapshot and triple mask each use
    // measurable preparation memory.
    let mut insert = String::from("INSERT DATA { GRAPH <urn:g:data> {\n");
    for i in 0..400 {
        insert.push_str(&format!(
            "  <urn:s:{i}> <urn:p:secret> \"val-{i}\" ; <urn:p:public> \"pub-{i}\" .\n"
        ));
    }
    insert.push_str("} }");
    ds.update(&insert).unwrap();
    let snap = ds.store().snapshot();

    let secret_prot = Arc::new(Protection {
        name: "secret".into(),
        predicates: Some(vec!["urn:p:secret".into()]),
        classes: None,
        subclasses: false,
        graphs: None,
        pattern: None,
        prefixes: BTreeMap::new(),
        hide_inferences: false,
    });
    let masked_access = Arc::new(GraphAccess::with_triples(
        Graphs::All,
        Graphs::none(),
        TripleRules {
            rules: vec![Rule {
                protection: secret_prot,
                read: Graphs::none(),
                write: Graphs::none(),
            }],
            caller: Caller::default(),
            limits: Limits::default(),
        },
    ));

    // Binary search for the smallest cap that admits the physical snapshot alone (no mask).
    let snapshot_fits = |cap: u64| -> bool {
        let mut req = ReadContractRequest::new(
            StatePin::head(),
            ActiveGrants::read_only(None, Arc::new(GraphAccess::all()), None, Some(cap)),
        );
        req.allow_unactivated_fallback = true;
        prepare_read_contract(&ds, &ds, &req).is_ok()
    };
    // Binary search for the smallest cap that admits the triple mask alone (against `snap`).
    let mask_fits = |cap: u64| -> bool {
        Preparation::new(Control::none(), cap)
            .and_then(|prep| masked_access.masked_controlled(&snap, &prep))
            .is_ok()
    };
    let find_min = |pred: &dyn Fn(u64) -> bool| -> u64 {
        let mut lo = 1024u64;
        let mut hi = 64u64 << 20;
        assert!(pred(hi), "64 MiB must fit");
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if pred(mid) {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        lo
    };
    let min_snap = find_min(&snapshot_fits);
    let min_mask = find_min(&mask_fits);
    // Pick a cap that admits EACH stage individually, yet is smaller than both combined.
    let combined_cap = min_snap.max(min_mask) + 256;
    assert!(snapshot_fits(combined_cap), "snapshot alone fits");
    assert!(mask_fits(combined_cap), "mask alone fits");

    let mut combined_req = ReadContractRequest::new(
        StatePin::head(),
        ActiveGrants::read_only(None, masked_access, None, Some(combined_cap)),
    );
    combined_req.allow_unactivated_fallback = true;
    let err = match prepare_read_contract(&ds, &ds, &combined_req) {
        Ok(_) => panic!(
            "combined snapshot ({min_snap}) + mask ({min_mask}) must exceed shared cap ({combined_cap})"
        ),
        Err(e) => e,
    };
    assert!(matches!(err, Error::BudgetExceeded(_)));
}

#[test]
fn review_writes_hide_policy_existence_and_version_uniformly_for_review_and_matching_policies() {
    let ds = configured_memory_dataset();
    let principal = iri("urn:x-sparkles:principal:alice");
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));

    // Propose a claim so the dataset has a real target.
    let write_all = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::unrestricted(),
    );
    let proposed = execute_propose(
        None,
        &ds,
        &ds,
        &claim_batch("src-h", "occ-h", None),
        &write_all,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("proposal");
    let claim_rec = proposed
        .payload
        .records
        .iter()
        .find(|r| r.key == "claim")
        .unwrap();
    let decision = DecisionInput {
        key: "d1".into(),
        target: claim_rec.iri.clone(),
        target_digest: claim_rec.digest,
        disposition: Disposition::Accepted,
        supersedes: None,
    };
    let head = ds.store().head_commit().seq;

    // Caller cannot read DECISIONS (hides review policy "main") or MAPS (hides matching
    // policy "people").
    let restricted = Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new([SOURCES, CLAIMS, OUTPUT, IDENTITIES], &[])),
        Graphs::Only(GraphRule::new([SOURCES, CLAIMS, OUTPUT, IDENTITIES], &[])),
    ));
    let mut read_restricted = |_: &Dataset, _: &str| Some(restricted.clone());
    let restricted_grants =
        ActiveGrants::read_write(Some("user:bob".into()), restricted.clone(), None, None);

    let mut run = |policy_name: &str, version: u32| -> String {
        let mut req = WriteContractRequest::new(
            principal.clone(),
            BranchPin::main(),
            restricted_grants.clone(),
        );
        req.precondition.head = HeadPrecondition::at(head);
        req.precondition.expected_policy = Some(PolicyTarget::versioned(policy_name, version));
        let err = execute_review(
            None,
            &ds,
            &ds,
            std::slice::from_ref(&decision),
            &req,
            &mut read_restricted,
        )
        .unwrap_err();
        assert!(
            matches!(err, Error::Invalid(_)),
            "expected uniform Invalid refusal for {policy_name} v{version}, got {err:?}"
        );
        err.to_string().replace(policy_name, "POLICY")
    };

    let missing_v1 = run("no-such-policy", 1);
    let missing_v99 = run("no-such-policy", 99);
    let hidden_review_match = run("main", 1);
    let hidden_review_mismatch = run("main", 99);
    let hidden_matching_match = run("people", 1);
    let hidden_matching_mismatch = run("people", 99);

    assert_eq!(hidden_review_match, missing_v1);
    assert_eq!(hidden_review_mismatch, missing_v99);
    assert_eq!(hidden_matching_match, missing_v1);
    assert_eq!(hidden_matching_mismatch, missing_v99);
    assert_eq!(missing_v1, missing_v99);

    // No-query-grant case: `read` callback returns `None` even though the caller's write
    // view (`options.write`) can read all graphs. Must fail closed with the exact same
    // uniform Invalid refusal and never disclose `PolicyChanged`.
    let mut read_none = |_: &Dataset, _: &str| None;
    let mut run_no_query_grant = |policy_name: &str, version: u32| -> String {
        let mut req = WriteContractRequest::new(
            principal.clone(),
            BranchPin::main(),
            ActiveGrants::unrestricted(),
        );
        req.precondition.head = HeadPrecondition::at(head);
        req.precondition.expected_policy = Some(PolicyTarget::versioned(policy_name, version));
        let err = execute_review(
            None,
            &ds,
            &ds,
            std::slice::from_ref(&decision),
            &req,
            &mut read_none,
        )
        .unwrap_err();
        assert!(
            matches!(err, Error::Invalid(_)),
            "no-query-grant None must return uniform Invalid for {policy_name} v{version}, got {err:?}"
        );
        err.to_string().replace(policy_name, "POLICY")
    };
    assert_eq!(run_no_query_grant("main", 1), missing_v1);
    assert_eq!(run_no_query_grant("main", 99), missing_v1);
    assert_eq!(run_no_query_grant("people", 1), missing_v1);
    assert_eq!(run_no_query_grant("people", 99), missing_v1);

    // Matching review must invoke the mutable branch read callback only once (for both
    // uniform policy visibility and the matching writer), so the writer cannot observe a
    // different permission decision than the uniform visibility check.
    let id_prop = execute_propose(
        None,
        &ds,
        &ds,
        &EvidenceInput {
            identities: vec![IdentityInput {
                version: RecordVersion::V1,
                key: key("id-p"),
                occurrence_key: key("id-occ-1"),
                entities: vec![iri("urn:person:a"), iri("urn:person:b")],
                relation: IdentityRelation::PossibleMatch,
                preferred: Some(iri("urn:person:a")),
                attributed_author: iri("urn:matcher"),
                method: Some(MethodRef {
                    method: iri("urn:method:names"),
                    version: key("1"),
                }),
            }],
            ..Default::default()
        },
        &write_all,
        None,
        None,
        Some(iri(IDENTITIES)),
        None,
        &mut read_all,
    )
    .expect("identity proposal");
    let id_rec = id_prop
        .payload
        .records
        .iter()
        .find(|r| r.key == "id-p")
        .unwrap();
    let match_decision = DecisionInput {
        key: "md1".into(),
        target: id_rec.iri.clone(),
        target_digest: id_rec.digest,
        disposition: Disposition::Accepted,
        supersedes: None,
    };
    let head_after_id = ds.store().head_commit().seq;
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = calls.clone();
    // Return `Some(all)` on call 1 and `None` (denied) on any subsequent call; a single
    // branch-read decision allows the matching review to succeed without re-calling.
    let mut read_once = move |_: &Dataset, _: &str| {
        if calls_ref.fetch_add(1, Ordering::SeqCst) == 0 {
            Some(Arc::new(GraphAccess::all()))
        } else {
            None
        }
    };
    let mut match_req =
        WriteContractRequest::new(principal, BranchPin::main(), ActiveGrants::unrestricted());
    match_req.precondition.head = HeadPrecondition::at(head_after_id);
    match_req.precondition.expected_policy = Some(PolicyTarget::versioned("people", 1));
    let reviewed = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&match_decision),
        &match_req,
        &mut read_once,
    )
    .expect("matching review must reuse single branch read decision");
    assert!(reviewed.committed);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "matching review must invoke the branch read callback exactly once"
    );
}

#[test]
fn write_envelope_captures_bound_policy_across_concurrent_settings_edit_and_exact_inherited_replay()
{
    let (_dir, main) = configured_persistent_dataset();
    let base_ts = main.store().head_commit().timestamp_ms + 60_000;
    let clock = Arc::new(AtomicI64::new(base_ts));
    let c = clock.clone();
    main.store()
        .set_clock(Arc::new(move || c.load(Ordering::SeqCst)));

    let principal = iri("urn:x-sparkles:principal:alice");
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));
    let base_write = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::unrestricted(),
    );

    let proposed = execute_propose(
        None,
        &main,
        &main,
        &claim_batch("src-env", "occ-env", Some(jan_validity())),
        &base_write,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("propose");
    let claim_rec = proposed
        .payload
        .records
        .iter()
        .find(|r| r.key == "claim")
        .unwrap()
        .clone();

    // 1. Concurrent settings edit between commit publication (when authority guard drops)
    // and execute_review response assembly: the response MUST report v1 (bound by the
    // operation's capability), NOT v2 from current settings.
    struct EditSettingsOnDrop {
        ds: Dataset,
        fire: bool,
    }
    impl Drop for EditSettingsOnDrop {
        fn drop(&mut self) {
            if self.fire {
                // Runs after the commit has published and released the writer lock,
                // before execute_review finishes building WriteContractResponse.
                let _ = evidence::configure(&self.ds, &settings(2), &Control::none());
            }
        }
    }
    struct PostPublishSettingsEditFence {
        ds: Dataset,
        enters: AtomicUsize,
    }
    impl AuthorityFence for PostPublishSettingsEditFence {
        fn enter(&self) -> sparkles::Result<Box<dyn std::any::Any>> {
            // 1st enter is preflight; 2nd enter is the under-writer publication hook.
            let n = self.enters.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(EditSettingsOnDrop {
                ds: self.ds.clone(),
                fire: n == 1,
            }))
        }
    }

    let review_t1 = base_ts + 120_000;
    clock.store(review_t1, Ordering::SeqCst);
    let head_before_review = main.store().head_commit().seq;
    let mut review_req = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::unrestricted(),
    );
    review_req.authority = Some(Arc::new(PostPublishSettingsEditFence {
        ds: main.clone(),
        enters: AtomicUsize::new(0),
    }));
    review_req.precondition = WritePrecondition {
        expected_dataset: Some(main.dataset_id()),
        expected_branch: Some(main.store().branch_id()),
        head: HeadPrecondition::at(head_before_review),
        expected_policy: Some(PolicyTarget::versioned("main", 1)),
        idempotency_key: Some("review-concurrent-edit".into()),
        dry_run: false,
    };
    let decision = DecisionInput {
        key: "d1".into(),
        target: claim_rec.iri.clone(),
        target_digest: claim_rec.digest,
        disposition: Disposition::Accepted,
        supersedes: None,
    };
    let reviewed = execute_review(
        None,
        &main,
        &main,
        std::slice::from_ref(&decision),
        &review_req,
        &mut read_all,
    )
    .expect("review v1 commits");
    // Current settings are now v2, yet the write envelope reports the bound v1 policy and
    // exact commit stamp `review_t1`.
    assert_eq!(
        evidence::settings(&main).unwrap().settings.policies["main"].version,
        2
    );
    let reported = reviewed.policy.as_ref().expect("bound policy");
    assert_eq!(reported.version, 1);
    assert_eq!(reviewed.coordinates.commit_time_ms, Some(review_t1));

    // 2. Inherited replay on a branch: propose on `main` at T1, fork branch `review`,
    // advance branch clock to T2 and commit on `review`, then replay the original
    // idempotency key on `review`. Replay coordinates MUST report `main`'s commit stamp T1
    // and serving_branch == main, NOT the branch head's timestamp T2.
    let prop_t1 = base_ts + 240_000;
    clock.store(prop_t1, Ordering::SeqCst);
    let mut main_idem = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::unrestricted(),
    );
    main_idem.precondition.idempotency_key = Some("inherited-prop-key".into());
    let batch = claim_batch("src-inh", "occ-inh", None);
    let first = execute_propose(
        None,
        &main,
        &main,
        &batch,
        &main_idem,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("main proposal");
    assert_eq!(first.coordinates.commit_time_ms, Some(prop_t1));

    main.create_branch("review", &sparkles::branch::BranchOptions::default())
        .unwrap();
    let review_branch = main.branch("review").unwrap();
    let branch_t2 = base_ts + 480_000;
    let c_branch = Arc::new(AtomicI64::new(branch_t2));
    let cb = c_branch.clone();
    review_branch
        .store()
        .set_clock(Arc::new(move || cb.load(Ordering::SeqCst)));

    let branch_write = WriteContractRequest::new(
        principal.clone(),
        BranchPin::named("review"),
        ActiveGrants::unrestricted(),
    );
    let later = execute_propose(
        None,
        &main,
        &review_branch,
        &claim_batch("src-br-later", "occ-br-later", None),
        &branch_write,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("later branch proposal");
    assert_eq!(later.coordinates.commit_time_ms, Some(branch_t2));

    let mut replay_on_branch = branch_write;
    replay_on_branch.precondition.idempotency_key = Some("inherited-prop-key".into());
    let replayed = execute_propose(
        None,
        &main,
        &review_branch,
        &batch,
        &replay_on_branch,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("inherited replay");
    assert!(replayed.replayed);
    assert!(!replayed.committed);
    assert_eq!(replayed.coordinates.commit, first.coordinates.commit);
    assert_eq!(replayed.coordinates.serving_branch_id, main.dataset_id());
    assert_eq!(
        replayed.coordinates.logical_branch_id,
        review_branch.store().branch_id()
    );
    assert_eq!(replayed.coordinates.commit_time_ms, Some(prop_t1));
    assert_ne!(replayed.coordinates.commit_time_ms, Some(branch_t2));
}

#[test]
fn bitemporal_claim_states_enforces_valid_time_and_tightened_first_availability_cutoff() {
    let (_dir, ds) = configured_persistent_dataset();
    let jan_mid = parse_rfc3339_ms("2026-01-15T00:00:00Z").unwrap();
    let t1 = ds.store().head_commit().timestamp_ms + 60_000;
    let t2 = t1 + 3_600_000;
    let clock = Arc::new(AtomicI64::new(t1));
    let c = clock.clone();
    ds.store()
        .set_clock(Arc::new(move || c.load(Ordering::SeqCst)));

    let principal = iri("urn:x-sparkles:principal:ingester");
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));
    let write_req =
        WriteContractRequest::new(principal, BranchPin::main(), ActiveGrants::unrestricted());

    // Claim 1: published at T1 (Jan 15), valid in Jan [Jan 1, Feb 1).
    let jan = jan_validity();
    let p1 = execute_propose(
        None,
        &ds,
        &ds,
        &claim_batch("src-early", "occ-early", Some(jan.clone())),
        &write_req,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("first proposal");
    let c1_iri = p1
        .payload
        .records
        .iter()
        .find(|r| r.key == "claim")
        .unwrap()
        .iri
        .clone();

    // Advance deterministic store clock to T2 (Mar 1).
    clock.store(t2, Ordering::SeqCst);

    // Claim 2: published at T2 (Mar 1), valid in Mar [Mar 1, Apr 1).
    let mar = validity_range("2026-03-01T00:00:00Z", "2026-04-01T00:00:00Z");
    let p2 = execute_propose(
        None,
        &ds,
        &ds,
        &claim_batch("src-mar", "occ-mar", Some(mar)),
        &write_req,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("second proposal");
    let c2_iri = p2
        .payload
        .records
        .iter()
        .find(|r| r.key == "claim")
        .unwrap()
        .iri
        .clone();

    // Claim 3: published at T2 (Mar 1), back-reporting Jan validity [Jan 1, Feb 1).
    let p3 = execute_propose(
        None,
        &ds,
        &ds,
        &claim_batch("src-late-jan", "occ-late-jan", Some(jan.clone())),
        &write_req,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("third proposal");
    let c3_iri = p3
        .payload
        .records
        .iter()
        .find(|r| r.key == "claim")
        .unwrap()
        .iri
        .clone();

    assert_eq!(p1.coordinates.commit_time_ms, Some(t1));
    assert_eq!(p2.coordinates.commit_time_ms, Some(t2));
    assert_eq!(p3.coordinates.commit_time_ms, Some(t2));

    // 1. At Head with valid_time=Jan 15 AND tightened max_first_available_ms=T1:
    // - with_review_claims refuses (temporal filter active, explicit boundary).
    // - claim_states keeps c1 (Jan + T1), excludes c2 (Mar + T2) and c3 (Jan + T2 > T1).
    let mut tight_req = ReadContractRequest::new(StatePin::head(), ActiveGrants::unrestricted());
    tight_req.policies.review_policy = Some(PolicyTarget::named("main"));
    tight_req.bitemporal = BitemporalSelection {
        valid_time: ValidTimeSelection::At {
            instant_ms: jan_mid,
        },
        verdict_policy: VerdictPolicy::DefiniteOnly,
        clock_ms: Some(t2),
        max_first_available_ms: Some(t1),
    };
    let mut prepared = prepare_read_contract(&ds, &ds, &tight_req).expect("tight bitemporal read");
    assert!(prepared.has_temporal_filter());
    assert!(matches!(
        prepared.with_review_claims(|_| Ok(())),
        Err(Error::Invalid(_))
    ));
    let filtered = prepared
        .claim_states(&[c1_iri.clone(), c2_iri.clone(), c3_iri.clone()])
        .expect("filtered claim states");
    assert!(filtered[0].is_some(), "c1 matches valid-time and cutoff");
    assert!(
        filtered[1].is_none(),
        "c2 has nonmatching validity interval and later availability"
    );
    assert!(
        filtered[2].is_none(),
        "c3 matches valid-time but exceeds tightened max_first_available_ms"
    );
    assert_eq!(
        filtered[0].as_ref().unwrap().temporal_verdict,
        Some(TemporalVerdict::Definite)
    );
    assert_eq!(filtered[0].as_ref().unwrap().first_available_ms, Some(t1));

    // 2. Without a tightened cutoff, valid_time=Jan 15 admits c1 and c3, and still
    // excludes c2 (nonmatching March validity interval).
    tight_req.bitemporal.max_first_available_ms = None;
    let mut prepared_jan =
        prepare_read_contract(&ds, &ds, &tight_req).expect("jan valid-time read");
    let jan_only = prepared_jan
        .claim_states(&[c1_iri.clone(), c2_iri.clone(), c3_iri.clone()])
        .expect("jan filtered");
    assert!(jan_only[0].is_some());
    assert!(
        jan_only[1].is_none(),
        "March claim excluded by Jan valid_time"
    );
    assert!(jan_only[2].is_some());

    // 3. Pinning at p1's commit also excludes p2/p3 via commit-pinned cutoff without needing
    // an explicit max_first_available_ms.
    let mut pin_req = ReadContractRequest::new(
        StatePin::at_commit(BranchPin::main(), p1.coordinates.commit),
        ActiveGrants::unrestricted(),
    );
    pin_req.bitemporal.valid_time = ValidTimeSelection::At {
        instant_ms: jan_mid,
    };
    let prepared_pin = prepare_read_contract(&ds, &ds, &pin_req).expect("pinned at p1");
    assert!(prepared_pin.admits_first_available(t1));
    assert!(!prepared_pin.admits_first_available(t2));
    assert_eq!(
        evaluate_validity(Some(&jan), &pin_req.bitemporal.valid_time).unwrap(),
        Some(TemporalVerdict::Definite)
    );
}

#[test]
fn unactivated_store_fails_closed_by_default_and_discloses_explicit_fallback() {
    let ds = Dataset::memory();

    let default_req = ReadContractRequest::default();
    let err = match prepare_read_contract(&ds, &ds, &default_req) {
        Ok(_) => panic!("inactive config history must refuse by default"),
        Err(e) => e,
    };
    assert!(matches!(
        err,
        Error::Managed(m) if m.kind == ManagedErrorKind::ConfigurationHistoryInactive
    ));

    let mut fallback_req = ReadContractRequest {
        allow_unactivated_fallback: true,
        ..Default::default()
    };
    let prepared = prepare_read_contract(&ds, &ds, &fallback_req).expect("opt-in fallback");
    assert!(!prepared.metadata().retained_evidence.authenticated);
    assert!(
        prepared
            .metadata()
            .completeness
            .has_fallback(FallbackKind::UnactivatedEvidenceProfile)
    );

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
fn write_contract_enforces_head_and_policy_preconditions_and_branch_pin_identity() {
    let ds = configured_memory_dataset();
    let principal = iri("urn:x-sparkles:principal:alice");
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));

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

    let (_dir, main) = configured_persistent_dataset();
    main.create_branch("review", &sparkles::branch::BranchOptions::default())
        .unwrap();
    let review = main.branch("review").unwrap();

    let wrong_name = ReadContractRequest::new(
        StatePin::on_branch(BranchPin::main(), At::Head),
        ActiveGrants::unrestricted(),
    );
    assert!(matches!(
        prepare_read_contract(&main, &review, &wrong_name),
        Err(Error::Invalid(_))
    ));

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

#[test]
fn revoked_or_drifted_authority_refuses_replays_and_dry_runs() {
    let (_dir, ds) = configured_persistent_dataset();
    let registry = Arc::new(AuthorityRegistry::default());
    let revoked = Arc::new(AtomicBool::new(false));
    let principal = iri("urn:x-sparkles:principal:alice");
    let grants = ActiveGrants::read_write(
        Some("user:alice".into()),
        Arc::new(GraphAccess::all()),
        Some(registry.generation()),
        Some(64 << 20),
    )
    .bound_to(ds.dataset_id(), ds.store().branch_id());
    let fence: Arc<dyn AuthorityFence> = Arc::new(LiveAuthorityFence {
        registry: registry.clone(),
        grants: grants.clone(),
        revoked: revoked.clone(),
    });
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));

    let base_req = |key_str: Option<&str>, dry_run: bool| -> WriteContractRequest {
        let mut req =
            WriteContractRequest::new(principal.clone(), BranchPin::main(), grants.clone());
        req.authority = Some(fence.clone());
        req.precondition.expected_dataset = Some(ds.dataset_id());
        req.precondition.expected_branch = Some(ds.store().branch_id());
        req.precondition.idempotency_key = key_str.map(String::from);
        req.precondition.dry_run = dry_run;
        req
    };

    // 1. Publish a proposal, an identity proposal, a review, a matching review, and a
    // withdrawal, each with an idempotency key.
    let prop_batch = claim_batch("src-rep-auth", "occ-rep-auth", Some(jan_validity()));
    let mut prop_req = base_req(Some("prop-key-1"), false);
    prop_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    let proposed = execute_propose(
        None,
        &ds,
        &ds,
        &prop_batch,
        &prop_req,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("proposal");
    let claim_rec = proposed
        .payload
        .records
        .iter()
        .find(|r| r.key == "claim")
        .unwrap()
        .clone();

    let id_batch = EvidenceInput {
        identities: vec![IdentityInput {
            version: RecordVersion::V1,
            key: key("id-auth"),
            occurrence_key: key("id-occ-auth"),
            entities: vec![iri("urn:ent:x"), iri("urn:ent:y")],
            relation: IdentityRelation::PossibleMatch,
            preferred: Some(iri("urn:ent:x")),
            attributed_author: iri("urn:matcher"),
            method: Some(MethodRef {
                method: iri("urn:method:names"),
                version: key("1"),
            }),
        }],
        ..Default::default()
    };
    let mut id_prop_req = base_req(Some("id-prop-key-1"), false);
    id_prop_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    let id_proposed = execute_propose(
        None,
        &ds,
        &ds,
        &id_batch,
        &id_prop_req,
        None,
        None,
        Some(iri(IDENTITIES)),
        None,
        &mut read_all,
    )
    .expect("identity proposal");
    let id_rec = id_proposed
        .payload
        .records
        .iter()
        .find(|r| r.key == "id-auth")
        .unwrap()
        .clone();

    let rev_decision = DecisionInput {
        key: "d-auth".into(),
        target: claim_rec.iri.clone(),
        target_digest: claim_rec.digest,
        disposition: Disposition::Accepted,
        supersedes: None,
    };
    let mut rev_req = base_req(Some("rev-key-1"), false);
    rev_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    rev_req.precondition.expected_policy = Some(PolicyTarget::versioned("main", 1));
    execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&rev_decision),
        &rev_req,
        &mut read_all,
    )
    .expect("review");

    let match_decision = DecisionInput {
        key: "m-auth".into(),
        target: id_rec.iri.clone(),
        target_digest: id_rec.digest,
        disposition: Disposition::Accepted,
        supersedes: None,
    };
    let mut match_req = base_req(Some("match-key-1"), false);
    match_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    match_req.precondition.expected_policy = Some(PolicyTarget::versioned("people", 1));
    execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&match_decision),
        &match_req,
        &mut read_all,
    )
    .expect("matching review");

    let wd_input = WithdrawalInput {
        key: "w-auth".into(),
        target: claim_rec.iri.clone(),
        target_digest: claim_rec.digest,
    };
    let mut wd_req = base_req(Some("wd-key-1"), false);
    wd_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    execute_withdraw(
        &ds,
        &ds,
        std::slice::from_ref(&wd_input),
        &wd_req,
        &mut read_all,
    )
    .expect("withdrawal");

    // Sanity check: while authority is still valid, replays succeed.
    assert!(
        execute_propose(
            None,
            &ds,
            &ds,
            &prop_batch,
            &prop_req,
            None,
            None,
            None,
            None,
            &mut read_all,
        )
        .expect("live proposal replay")
        .replayed
    );
    assert!(
        execute_review(
            None,
            &ds,
            &ds,
            std::slice::from_ref(&rev_decision),
            &rev_req,
            &mut read_all,
        )
        .expect("live review replay")
        .replayed
    );
    assert!(
        execute_review(
            None,
            &ds,
            &ds,
            std::slice::from_ref(&match_decision),
            &match_req,
            &mut read_all,
        )
        .expect("live matching replay")
        .replayed
    );
    assert!(
        execute_withdraw(
            &ds,
            &ds,
            std::slice::from_ref(&wd_input),
            &wd_req,
            &mut read_all,
        )
        .expect("live withdrawal replay")
        .replayed
    );

    // Dry-run requests prepared at current head.
    let dry_batch = claim_batch("src-dry-auth", "occ-dry-auth", None);
    let mut dry_prop = base_req(None, true);
    dry_prop.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    let mut dry_rev = base_req(None, true);
    dry_rev.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    dry_rev.precondition.expected_policy = Some(PolicyTarget::versioned("main", 1));
    let mut dry_wd = base_req(None, true);
    dry_wd.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);

    let assert_all_refused =
        |label: &str, read_all: &mut dyn FnMut(&Dataset, &str) -> Option<Arc<GraphAccess>>| {
            fn is_auth<T>(r: sparkles::Result<T>) -> bool {
                matches!(r, Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged)
            }
            assert!(
                is_auth(execute_propose(
                    None,
                    &ds,
                    &ds,
                    &prop_batch,
                    &prop_req,
                    None,
                    None,
                    None,
                    None,
                    read_all,
                )),
                "{label}: proposal replay must refuse with AuthorityChanged"
            );
            assert!(
                is_auth(execute_review(
                    None,
                    &ds,
                    &ds,
                    std::slice::from_ref(&rev_decision),
                    &rev_req,
                    read_all,
                )),
                "{label}: review replay must refuse with AuthorityChanged"
            );
            assert!(
                is_auth(execute_review(
                    None,
                    &ds,
                    &ds,
                    std::slice::from_ref(&match_decision),
                    &match_req,
                    read_all,
                )),
                "{label}: matching review replay must refuse with AuthorityChanged"
            );
            assert!(
                is_auth(execute_withdraw(
                    &ds,
                    &ds,
                    std::slice::from_ref(&wd_input),
                    &wd_req,
                    read_all,
                )),
                "{label}: withdrawal replay must refuse with AuthorityChanged"
            );
            assert!(
                is_auth(execute_propose(
                    None, &ds, &ds, &dry_batch, &dry_prop, None, None, None, None, read_all,
                )),
                "{label}: proposal dry run must refuse with AuthorityChanged"
            );
            assert!(
                is_auth(execute_review(
                    None,
                    &ds,
                    &ds,
                    std::slice::from_ref(&rev_decision),
                    &dry_rev,
                    read_all,
                )),
                "{label}: review dry run must refuse with AuthorityChanged"
            );
            assert!(
                is_auth(execute_withdraw(
                    &ds,
                    &ds,
                    std::slice::from_ref(&wd_input),
                    &dry_wd,
                    read_all,
                )),
                "{label}: withdrawal dry run must refuse with AuthorityChanged"
            );
        };

    // 2. Same-epoch revocation refuses every replay and dry-run preview (also test
    // direct underlying writers so replay/dry-run paths inside propose/review/withdraw
    // cannot leak receipts or previews if called without WriteContractRequest::preflight).
    revoked.store(true, Ordering::SeqCst);
    assert_eq!(registry.generation(), 0);
    assert_all_refused("same-epoch revocation", &mut read_all);

    let direct_prop_opts = prop_req.to_propose_options(None, None, None, None);
    assert!(matches!(
        evidence::propose(
            None,
            &ds,
            &ds,
            &prop_batch,
            &direct_prop_opts,
            &mut read_all,
            &Control::none(),
        ),
        Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged
    ));
    let direct_dry_prop_opts = dry_prop.to_propose_options(None, None, None, None);
    assert!(matches!(
        evidence::propose(
            None,
            &ds,
            &ds,
            &dry_batch,
            &direct_dry_prop_opts,
            &mut read_all,
            &Control::none(),
        ),
        Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged
    ));
    let direct_rev_opts = rev_req.to_review_options();
    assert!(matches!(
        evidence::review(
            None,
            &ds,
            &ds,
            "main",
            1,
            std::slice::from_ref(&rev_decision),
            &direct_rev_opts,
            &mut read_all,
            &Control::none(),
        ),
        Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged
    ));
    let direct_match_opts = match_req.to_review_options();
    assert!(matches!(
        evidence::review(
            None,
            &ds,
            &ds,
            "people",
            1,
            std::slice::from_ref(&match_decision),
            &direct_match_opts,
            &mut read_all,
            &Control::none(),
        ),
        Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged
    ));
    let direct_wd_opts = wd_req.to_review_options();
    assert!(matches!(
        evidence::withdraw(
            &ds,
            &ds,
            std::slice::from_ref(&wd_input),
            &direct_wd_opts,
            &mut read_all,
            &Control::none(),
        ),
        Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged
    ));

    // 3. Generation drift refuses every replay and dry-run preview too.
    revoked.store(false, Ordering::SeqCst);
    drop(registry.begin_update());
    assert_eq!(registry.generation(), 2);
    assert_all_refused("generation drift", &mut read_all);
}

#[test]
fn bitemporal_cutoff_requires_claim_publication_time_and_authenticated_source_revision() {
    let (_dir, ds) = configured_persistent_dataset();
    let t1 = ds.store().head_commit().timestamp_ms + 60_000;
    let t2 = t1 + 10 * 86_400_000;
    let t3 = t2 + 10 * 86_400_000;
    let clock = Arc::new(AtomicI64::new(t1));
    let c = clock.clone();
    ds.store()
        .set_clock(Arc::new(move || c.load(Ordering::SeqCst)));

    let principal = iri("urn:x-sparkles:principal:alice");
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));
    let write_req = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::unrestricted(),
    );

    // At T1: propose revision rev1 + claim1.
    let p1 = execute_propose(
        None,
        &ds,
        &ds,
        &claim_batch("src-shared-rev", "occ-early", Some(jan_validity())),
        &write_req,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("early proposal");
    let rev1_iri = p1
        .payload
        .records
        .iter()
        .find(|r| r.key == "rev")
        .unwrap()
        .iri
        .clone();
    let claim1_iri = p1
        .payload
        .records
        .iter()
        .find(|r| r.key == "claim")
        .unwrap()
        .iri
        .clone();

    // At T2 > T1: propose a LATER claim citing the ALREADY-EXISTING earlier rev1!
    clock.store(t2, Ordering::SeqCst);
    let late_claim_batch = EvidenceInput {
        claims: vec![ClaimInput {
            version: RecordVersion::V1,
            key: key("claim"),
            occurrence_key: key("occ-late-same-rev"),
            proposition: Triple::new(
                iri("https://example.org/subject"),
                iri("https://example.org/status"),
                Literal::new_simple_literal("occ-late-same-rev"),
            ),
            kind: ClaimKind::Reported,
            polarity: Polarity::Positive,
            revision: RecordRef::Existing(rev1_iri),
            attributed_author: iri("urn:x-sparkles:author:alice"),
            scope: BTreeMap::new(),
            confidence: Default::default(),
            validity: Some(jan_validity()),
        }],
        ..EvidenceInput::default()
    };
    let p2 = execute_propose(
        None,
        &ds,
        &ds,
        &late_claim_batch,
        &write_req,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("later claim citing earlier revision");
    let claim2_iri = p2
        .payload
        .records
        .iter()
        .find(|r| r.key == "claim")
        .unwrap()
        .iri
        .clone();

    // Under cutoff T1, claim1 is admitted (published at T1), while claim2 (published at
    // T2 citing earlier rev1 at T1) MUST be excluded instead of inheriting rev1's T1 time.
    let mut req = ReadContractRequest::new(StatePin::head(), ActiveGrants::unrestricted());
    req.policies.review_policy = Some(PolicyTarget::named("main"));
    req.bitemporal.max_first_available_ms = Some(t1);
    let mut prepared = prepare_read_contract(&ds, &ds, &req).expect("cutoff read");
    let states = prepared
        .claim_states(&[claim1_iri.clone(), claim2_iri.clone()])
        .expect("claim states");
    assert_eq!(
        states[0]
            .as_ref()
            .expect("claim1 admitted")
            .first_available_ms,
        Some(t1)
    );
    assert!(
        states[1].is_none(),
        "later claim citing earlier revision must not bypass cutoff T1"
    );

    // Without cutoff, claim2's authenticated availability is T2 (its own publication time).
    req.bitemporal.max_first_available_ms = None;
    let mut prepared_all = prepare_read_contract(&ds, &ds, &req).expect("uncapped read");
    let states_all = prepared_all
        .claim_states(&[claim1_iri.clone(), claim2_iri.clone()])
        .expect("all claim states");
    assert_eq!(states_all[0].as_ref().unwrap().first_available_ms, Some(t1));
    assert_eq!(states_all[1].as_ref().unwrap().first_available_ms, Some(t2));

    // Detach and reprotect SOURCES (giving SOURCES a new protection nonce). Existing rev1
    // no longer authenticates under the new nonce, so availability cannot be proved.
    clock.store(t3, Ordering::SeqCst);
    evidence::detach(&ds, SOURCES).expect("detach sources");
    evidence::configure(&ds, &settings(1), &Control::none()).expect("reprotect sources");

    let mut cutoff_after_reprotect =
        ReadContractRequest::new(StatePin::head(), ActiveGrants::unrestricted());
    cutoff_after_reprotect.policies.review_policy = Some(PolicyTarget::named("main"));
    cutoff_after_reprotect.bitemporal.max_first_available_ms = Some(t3);
    let mut prepared_reprot =
        prepare_read_contract(&ds, &ds, &cutoff_after_reprotect).expect("read after reprotect");
    let after_reprot = prepared_reprot
        .claim_states(&[claim1_iri.clone(), claim2_iri.clone()])
        .expect("states after reprotect");
    assert!(
        after_reprot[0].is_none() && after_reprot[1].is_none(),
        "reprotected source revision must fail closed under availability cutoff"
    );

    // Without a cutoff, unauthenticated/reprotected source records never fabricate a
    // first_available_ms timestamp.
    cutoff_after_reprotect.bitemporal.max_first_available_ms = None;
    let mut prepared_reprot_open = prepare_read_contract(&ds, &ds, &cutoff_after_reprotect)
        .expect("open read after reprotect");
    let open_states = prepared_reprot_open
        .claim_states(&[claim1_iri, claim2_iri])
        .expect("open states");
    assert_eq!(open_states[0].as_ref().unwrap().first_available_ms, None);
    assert_eq!(open_states[1].as_ref().unwrap().first_available_ms, None);
}

#[test]
fn review_replay_preserves_original_policy_output_after_same_version_reconfiguration() {
    const OUTPUT_B: &str = "urn:ev:accepted-b";
    const MAP_B: &str = "urn:ev:map-b";

    let settings_with_outputs =
        |rev_out: &str, alt_rev_out: &str, map_out: &str, alt_map_out: &str| -> Settings {
            let mut s = settings(1);
            s.projections = vec![OUTPUT.into(), OUTPUT_B.into(), MAP.into(), MAP_B.into()];
            let mut alt_rev = s.policies.get("main").unwrap().clone();
            s.policies.get_mut("main").unwrap().output = rev_out.into();
            alt_rev.output = alt_rev_out.into();
            s.policies.insert("alt-rev".to_string(), alt_rev);

            let mut alt_match = s.matching_policies.get("people").unwrap().clone();
            s.matching_policies.get_mut("people").unwrap().output = map_out.into();
            alt_match.output = alt_map_out.into();
            s.matching_policies
                .insert("alt-match".to_string(), alt_match);
            s
        };

    let dir = tempfile::tempdir().unwrap();
    {
        let ds = Dataset::open(dir.path()).unwrap();
        evidence::configure(
            &ds,
            &settings_with_outputs(OUTPUT, OUTPUT_B, MAP, MAP_B),
            &Control::none(),
        )
        .unwrap();
    }
    sparkles::migrate::activate_configuration_history(dir.path(), false, &prep_64m()).unwrap();
    let ds = Dataset::open(dir.path()).unwrap();

    let principal = iri("urn:x-sparkles:principal:alice");
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));
    let write_all = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::unrestricted(),
    );

    let prop = execute_propose(
        None,
        &ds,
        &ds,
        &claim_batch("src-rp", "occ-rp", None),
        &write_all,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("proposal");
    let claim_rec = prop
        .payload
        .records
        .iter()
        .find(|r| r.key == "claim")
        .unwrap()
        .clone();

    let id_prop = execute_propose(
        None,
        &ds,
        &ds,
        &EvidenceInput {
            identities: vec![IdentityInput {
                version: RecordVersion::V1,
                key: key("id-rp"),
                occurrence_key: key("id-occ-rp"),
                entities: vec![iri("urn:p:1"), iri("urn:p:2")],
                relation: IdentityRelation::PossibleMatch,
                preferred: Some(iri("urn:p:1")),
                attributed_author: iri("urn:matcher"),
                method: Some(MethodRef {
                    method: iri("urn:method:names"),
                    version: key("1"),
                }),
            }],
            ..Default::default()
        },
        &write_all,
        None,
        None,
        Some(iri(IDENTITIES)),
        None,
        &mut read_all,
    )
    .expect("identity proposal");
    let id_rec = id_prop
        .payload
        .records
        .iter()
        .find(|r| r.key == "id-rp")
        .unwrap()
        .clone();

    let rev_decision = DecisionInput {
        key: "d-rp".into(),
        target: claim_rec.iri.clone(),
        target_digest: claim_rec.digest,
        disposition: Disposition::Accepted,
        supersedes: None,
    };
    let mut rev_req = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::unrestricted(),
    );
    rev_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    rev_req.precondition.expected_policy = Some(PolicyTarget::versioned("main", 1));
    rev_req.precondition.idempotency_key = Some("rev-replay-same-ver".into());
    let first_rev = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&rev_decision),
        &rev_req,
        &mut read_all,
    )
    .expect("first review");
    assert_eq!(first_rev.policy.as_ref().unwrap().output, iri(OUTPUT));

    let match_decision = DecisionInput {
        key: "m-rp".into(),
        target: id_rec.iri.clone(),
        target_digest: id_rec.digest,
        disposition: Disposition::Accepted,
        supersedes: None,
    };
    let mut match_req =
        WriteContractRequest::new(principal, BranchPin::main(), ActiveGrants::unrestricted());
    match_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    match_req.precondition.expected_policy = Some(PolicyTarget::versioned("people", 1));
    match_req.precondition.idempotency_key = Some("match-replay-same-ver".into());
    let first_match = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&match_decision),
        &match_req,
        &mut read_all,
    )
    .expect("first matching review");
    assert_eq!(first_match.policy.as_ref().unwrap().output, iri(MAP));

    // Reconfigure BOTH policies to new output graphs while keeping version = 1 and
    // keeping all four projection graphs in the projections role.
    evidence::configure(
        &ds,
        &settings_with_outputs(OUTPUT_B, OUTPUT, MAP_B, MAP),
        &Control::none(),
    )
    .expect("same-version output reconfiguration");

    // Replaying both reviews must return the ORIGINAL output graphs bound at their
    // original commits, NOT the new retry-time outputs OUTPUT_B / MAP_B.
    let replayed_rev = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&rev_decision),
        &rev_req,
        &mut read_all,
    )
    .expect("replayed review");
    assert!(replayed_rev.replayed);
    assert_eq!(
        replayed_rev.coordinates.commit,
        first_rev.coordinates.commit
    );
    assert_eq!(
        replayed_rev.coordinates.commit_time_ms,
        first_rev.coordinates.commit_time_ms
    );
    assert_eq!(
        replayed_rev
            .policy
            .as_ref()
            .expect("original review policy")
            .output,
        iri(OUTPUT)
    );

    let replayed_match = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&match_decision),
        &match_req,
        &mut read_all,
    )
    .expect("replayed matching review");
    assert!(replayed_match.replayed);
    assert_eq!(
        replayed_match.coordinates.commit,
        first_match.coordinates.commit
    );
    assert_eq!(
        replayed_match.coordinates.commit_time_ms,
        first_match.coordinates.commit_time_ms
    );
    assert_eq!(
        replayed_match
            .policy
            .as_ref()
            .expect("original matching policy")
            .output,
        iri(MAP)
    );
}

#[test]
fn shared_preparation_allowance_bounds_configured_policy_claim_read() {
    let ds = Dataset::memory();
    ds.store()
        .activate_memory_configuration_history(&prep_64m())
        .unwrap();
    // Build a substantial Settings payload (~25 KiB JSON) so controlled settings
    // decoding and retention take a measurable share of the shared C29 Preparation
    // budget alongside the bound evidence view and triple mask.
    let pad = "x".repeat(200);
    let mut big_settings = settings(1);
    for i in 0..100 {
        let g = format!("urn:ev:extra-source:{pad}:{i:04}");
        big_settings.source_records.push(g);
    }
    evidence::configure(&ds, &big_settings, &Control::none()).unwrap();

    let principal = iri("urn:x-sparkles:principal:alice");
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));
    let write_req =
        WriteContractRequest::new(principal, BranchPin::main(), ActiveGrants::unrestricted());
    let proposed = execute_propose(
        None,
        &ds,
        &ds,
        &claim_batch("src-cap", "occ-cap", Some(jan_validity())),
        &write_req,
        Some(iri(SOURCES)),
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("proposal");
    let claim_iri = proposed
        .payload
        .records
        .iter()
        .find(|r| r.key == "claim")
        .unwrap()
        .iri
        .clone();

    // Insert enough protected triples so mask construction uses substantial memory
    // alongside the evidence view and retained parsed settings.
    let mut insert = String::from("INSERT DATA { GRAPH <urn:g:other> {\n");
    for i in 0..600 {
        insert.push_str(&format!(
            "  <urn:s:{i}> <urn:p:secret> \"val-{i}\" ; <urn:p:public> \"pub-{i}\" .\n"
        ));
    }
    insert.push_str("} }");
    ds.update(&insert).unwrap();
    let snap = ds.store().snapshot();

    let secret_prot = Arc::new(Protection {
        name: "secret".into(),
        predicates: Some(vec!["urn:p:secret".into()]),
        classes: None,
        subclasses: false,
        graphs: None,
        pattern: None,
        prefixes: BTreeMap::new(),
        hide_inferences: false,
    });
    let masked_access = Arc::new(GraphAccess::with_triples(
        Graphs::All,
        Graphs::none(),
        TripleRules {
            rules: vec![Rule {
                protection: secret_prot,
                read: Graphs::none(),
                write: Graphs::none(),
            }],
            caller: Caller::default(),
            limits: Limits::default(),
        },
    ));

    let max_remaining = |prep: &Preparation, cap: u64| -> u64 {
        let mut lo = 0u64;
        let mut hi = cap;
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if prep.reserve(mid).is_ok() {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        lo
    };

    // 1. Prove the parsed `Settings` object is charged to and retained on the shared
    // `Preparation` (strictly reducing remaining headroom compared to `evidence_view`
    // alone by at least the serialized settings size, and `claim_states` reuses it
    // without allocating a fresh uncharged copy or separate 16 MiB preparation).
    let probe_cap = 32u64 << 20;
    let view_prep = Preparation::new(Control::none(), probe_cap).unwrap();
    let _ev_view = ds
        .store()
        .evidence_view_with_branch(ds.store(), &At::Head, &view_prep)
        .unwrap();
    let rem_view_only = max_remaining(&view_prep, probe_cap);

    let mut unmasked_req = ReadContractRequest::new(
        StatePin::head(),
        ActiveGrants::read_only(None, Arc::new(GraphAccess::all()), None, Some(probe_cap)),
    );
    unmasked_req.preparation_bytes = probe_cap;
    unmasked_req.policies.review_policy = Some(PolicyTarget::versioned("main", 1));
    let mut unmasked_prepared =
        prepare_read_contract(&ds, &ds, &unmasked_req).expect("unmasked policy read");
    let rem_with_settings = max_remaining(unmasked_prepared.preparation(), probe_cap);
    assert!(
        rem_view_only > rem_with_settings + 20 * 1024,
        "retained parsed settings must consume shared Preparation room (view-only rem {rem_view_only} vs contract rem {rem_with_settings})"
    );
    let states = unmasked_prepared
        .claim_states(std::slice::from_ref(&claim_iri))
        .expect("claim states on shared preparation");
    assert!(states[0].is_some());
    assert_eq!(
        max_remaining(unmasked_prepared.preparation(), probe_cap),
        rem_with_settings,
        "claim_states must reuse the single charged Arc<Settings> without leaking reservations"
    );

    // 2. Prove the combined budget bounds view + retained settings + triple mask + claim
    // reads together, failing closed with `BudgetExceeded` below the combined minimum.
    let mask_only_fits = |cap: u64| -> bool {
        Preparation::new(Control::none(), cap)
            .and_then(|prep| masked_access.masked_controlled(&snap, &prep))
            .is_ok()
    };
    let policy_read_fits = |cap: u64, access: Arc<GraphAccess>| -> sparkles::Result<()> {
        let mut req = ReadContractRequest::new(
            StatePin::head(),
            ActiveGrants::read_only(None, access, None, Some(cap)),
        );
        req.preparation_bytes = cap;
        req.policies.review_policy = Some(PolicyTarget::versioned("main", 1));
        let mut prepared = prepare_read_contract(&ds, &ds, &req)?;
        let states = prepared.claim_states(std::slice::from_ref(&claim_iri))?;
        assert!(states[0].is_some());
        Ok(())
    };
    let find_min = |pred: &dyn Fn(u64) -> bool| -> u64 {
        let mut lo = 1024u64;
        let mut hi = 64u64 << 20;
        assert!(pred(hi), "64 MiB must fit");
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if pred(mid) {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        lo
    };

    let min_mask = find_min(&mask_only_fits);
    let min_masked_policy = find_min(&|cap| policy_read_fits(cap, masked_access.clone()).is_ok());
    assert!(
        min_masked_policy > min_mask,
        "masked policy claim read ({min_masked_policy}) must exceed mask alone ({min_mask})"
    );
    assert!(matches!(
        policy_read_fits(min_masked_policy - 1024, masked_access),
        Err(Error::BudgetExceeded(_))
    ));
}

#[test]
fn read_contract_releases_authority_hold_before_caller_callbacks() {
    let (_dir, ds) = configured_persistent_dataset();
    let registry = Arc::new(AuthorityRegistry::default());
    let revoked = Arc::new(AtomicBool::new(false));
    let principal = iri("urn:x-sparkles:principal:alice");
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));
    let write_req =
        WriteContractRequest::new(principal, BranchPin::main(), ActiveGrants::unrestricted());
    let proposed = execute_propose(
        None,
        &ds,
        &ds,
        &claim_batch("src-cb", "occ-cb", None),
        &write_req,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("proposal");
    let claim_iri = proposed
        .payload
        .records
        .iter()
        .find(|r| r.key == "claim")
        .unwrap()
        .iri
        .clone();

    let grants = ActiveGrants::read_only(
        Some("user:alice".into()),
        Arc::new(GraphAccess::all()),
        Some(registry.generation()),
        Some(64 << 20),
    )
    .bound_to(ds.dataset_id(), ds.store().branch_id());
    let fence: Arc<dyn AuthorityFence> = Arc::new(LiveAuthorityFence {
        registry: registry.clone(),
        grants: grants.clone(),
        revoked: revoked.clone(),
    });

    // 1. Inside `with_unfiltered_review_claims`, both a re-entrant authority-checked read
    // AND an exclusive `begin_revocation()` on the same `AuthorityRegistry` succeed
    // without deadlocking because no `AuthorityHold` is held across `f`.
    let mut req = ReadContractRequest::new(StatePin::head(), grants.clone());
    req.authority = Some(fence.clone());
    req.policies.review_policy = Some(PolicyTarget::versioned("main", 1));
    let prepared = prepare_read_contract(&ds, &ds, &req).expect("prepared read");
    let states = prepared
        .with_unfiltered_review_claims(|claims| {
            // Re-entrant authority-checked read on the same registry.
            let inner = prepare_read_contract(&ds, &ds, &req)?;
            let _ = inner.into_envelope(())?;
            // Exclusive revocation guard on the same thread would deadlock if the outer
            // call still held `AuthorityHold`.
            drop(registry.begin_revocation());
            claims.states(std::slice::from_ref(&claim_iri))
        })
        .expect("callback must run without holding AuthorityHold");
    assert!(states[0].is_some());

    // If the callback triggers revocation mid-flight, the post-callback check refuses.
    let err = prepared
        .with_unfiltered_review_claims(|claims| {
            let _rev = registry.begin_revocation();
            revoked.store(true, Ordering::SeqCst);
            drop(_rev);
            claims.states(std::slice::from_ref(&claim_iri))
        })
        .unwrap_err();
    assert!(matches!(
        err,
        Error::Managed(m) if m.kind == ManagedErrorKind::AuthorityChanged
    ));

    // 2. During `prepare_read_contract`, a graph guard callback can also take an
    // exclusive revocation guard on the same registry without deadlocking, and if it
    // revokes the credential, the post-preparation authority check refuses.
    revoked.store(false, Ordering::SeqCst);
    struct RevokingDecider {
        registry: Arc<AuthorityRegistry>,
        revoked: Arc<AtomicBool>,
        revoke_now: bool,
    }
    impl GuardDecision for RevokingDecider {
        fn exempt(&self, _snap: &Arc<Snapshot>) -> Vec<String> {
            Vec::new()
        }
        fn exempt_controlled(
            &self,
            _snap: &sparkles::access::GuardSnapshot<'_>,
            preparation: &Preparation,
        ) -> sparkles::Result<sparkles::access::Exemptions> {
            let _rev = self.registry.begin_revocation();
            if self.revoke_now {
                self.revoked.store(true, Ordering::SeqCst);
            }
            drop(_rev);
            sparkles::access::Exemptions::new(preparation)
        }
    }

    let make_guarded_req = |revoke_now: bool| -> ReadContractRequest {
        let access = Arc::new(GraphAccess::graphs(
            Graphs::All.guarded_by(
                "urn:x-guarded:*",
                Decider(Arc::new(RevokingDecider {
                    registry: registry.clone(),
                    revoked: revoked.clone(),
                    revoke_now,
                })),
            ),
            Graphs::none(),
        ));
        let g = ActiveGrants::read_only(
            Some("user:alice".into()),
            access,
            Some(registry.generation()),
            Some(64 << 20),
        )
        .bound_to(ds.dataset_id(), ds.store().branch_id());
        let mut r = ReadContractRequest::new(StatePin::head(), g);
        r.authority = Some(fence.clone());
        r.policies.review_policy = Some(PolicyTarget::versioned("main", 1));
        r
    };

    // Guard runs exclusive revocation lock without revoking -> succeeds without deadlock.
    let ok_prep = prepare_read_contract(&ds, &ds, &make_guarded_req(false))
        .expect("guard callback must not deadlock against AuthorityRegistry");
    assert!(ok_prep.into_envelope(()).is_ok());

    // Guard revokes credential during preparation -> post-prep check refuses.
    let revoked_prep = match prepare_read_contract(&ds, &ds, &make_guarded_req(true)) {
        Ok(_) => panic!("revocation during guard callback must be caught before returning"),
        Err(e) => e,
    };
    assert!(matches!(
        revoked_prep,
        Error::Managed(m) if m.kind == ManagedErrorKind::AuthorityChanged
    ));
}

#[test]
fn mid_replay_authority_change_refuses_proposal_review_and_matching_replays() {
    let (_dir, ds) = configured_persistent_dataset();
    let principal = iri("urn:x-sparkles:principal:alice");
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));
    let open_write = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::unrestricted(),
    );

    // 1. Seed a committed proposal, identity proposal, ordinary review, and matching
    // review, each with an idempotency key.
    let prop_batch = claim_batch("src-mid-rep", "occ-mid-rep", None);
    let mut prop_seed = open_write.clone();
    prop_seed.precondition.idempotency_key = Some("mid-rep-prop".into());
    let proposed = execute_propose(
        None,
        &ds,
        &ds,
        &prop_batch,
        &prop_seed,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("seed proposal");
    let claim_rec = proposed
        .payload
        .records
        .iter()
        .find(|r| r.key == "claim")
        .unwrap()
        .clone();

    let id_prop = execute_propose(
        None,
        &ds,
        &ds,
        &EvidenceInput {
            identities: vec![IdentityInput {
                version: RecordVersion::V1,
                key: key("id-mid"),
                occurrence_key: key("id-occ-mid"),
                entities: vec![iri("urn:m:a"), iri("urn:m:b")],
                relation: IdentityRelation::PossibleMatch,
                preferred: Some(iri("urn:m:a")),
                attributed_author: iri("urn:matcher"),
                method: Some(MethodRef {
                    method: iri("urn:method:names"),
                    version: key("1"),
                }),
            }],
            ..Default::default()
        },
        &open_write,
        None,
        None,
        Some(iri(IDENTITIES)),
        None,
        &mut read_all,
    )
    .expect("seed identity proposal");
    let id_rec = id_prop
        .payload
        .records
        .iter()
        .find(|r| r.key == "id-mid")
        .unwrap()
        .clone();

    let rev_decision = DecisionInput {
        key: "d-mid".into(),
        target: claim_rec.iri.clone(),
        target_digest: claim_rec.digest,
        disposition: Disposition::Accepted,
        supersedes: None,
    };
    let mut rev_seed = open_write.clone();
    rev_seed.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    rev_seed.precondition.expected_policy = Some(PolicyTarget::versioned("main", 1));
    rev_seed.precondition.idempotency_key = Some("mid-rep-rev".into());
    execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&rev_decision),
        &rev_seed,
        &mut read_all,
    )
    .expect("seed review");

    let match_decision = DecisionInput {
        key: "m-mid".into(),
        target: id_rec.iri.clone(),
        target_digest: id_rec.digest,
        disposition: Disposition::Accepted,
        supersedes: None,
    };
    let mut match_seed = open_write;
    match_seed.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    match_seed.precondition.expected_policy = Some(PolicyTarget::versioned("people", 1));
    match_seed.precondition.idempotency_key = Some("mid-rep-match".into());
    execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&match_decision),
        &match_seed,
        &mut read_all,
    )
    .expect("seed matching review");

    // Fence that allows `mutate_on_entry` entries, then mutates authority (either
    // same-epoch revocation or generation update) immediately after releasing its short
    // hold so the post-reconstruction authority check MUST catch it.
    struct MidReplayMutatingFence {
        registry: Arc<AuthorityRegistry>,
        grants: ActiveGrants,
        revoked: Arc<AtomicBool>,
        enters: Arc<AtomicUsize>,
        mutate_on_entry: usize,
        advance_epoch: bool,
    }
    impl AuthorityFence for MidReplayMutatingFence {
        fn enter(&self) -> sparkles::Result<Box<dyn std::any::Any>> {
            let hold = self.grants.begin_authorized_hold(&self.registry)?;
            if self.revoked.load(Ordering::SeqCst) {
                return Err(ManagedError::error(
                    ManagedErrorKind::AuthorityChanged,
                    "credential revoked mid-replay",
                ));
            }
            let n = self.enters.fetch_add(1, Ordering::SeqCst);
            if n == self.mutate_on_entry {
                drop(hold);
                if self.advance_epoch {
                    drop(self.registry.begin_update());
                } else {
                    let _rev = self.registry.begin_revocation();
                    self.revoked.store(true, Ordering::SeqCst);
                }
                return Ok(Box::new(()));
            }
            Ok(Box::new(hold))
        }
    }

    for advance_epoch in [false, true] {
        let mode = if advance_epoch {
            "generation drift"
        } else {
            "same-epoch revocation"
        };
        let make_fence =
            |mutate_on_entry: usize| -> (ActiveGrants, Arc<dyn AuthorityFence>, Arc<AtomicUsize>) {
                let registry = Arc::new(AuthorityRegistry::default());
                let revoked = Arc::new(AtomicBool::new(false));
                let enters = Arc::new(AtomicUsize::new(0));
                let grants = ActiveGrants::read_write(
                    Some("user:alice".into()),
                    Arc::new(GraphAccess::all()),
                    Some(registry.generation()),
                    Some(64 << 20),
                )
                .bound_to(ds.dataset_id(), ds.store().branch_id());
                let fence: Arc<dyn AuthorityFence> = Arc::new(MidReplayMutatingFence {
                    registry,
                    grants: grants.clone(),
                    revoked,
                    enters: enters.clone(),
                    mutate_on_entry,
                    advance_epoch,
                });
                (grants, fence, enters)
            };

        // Contract replay paths: entry 0 = preflight, entry 1 = pre-replay (mutates),
        // entry 2 = post-reconstruction final check (MUST refuse).
        let (g, f, enters) = make_fence(1);
        let mut req = WriteContractRequest::new(principal.clone(), BranchPin::main(), g);
        req.authority = Some(f);
        req.precondition.idempotency_key = Some("mid-rep-prop".into());
        assert!(
            matches!(
                execute_propose(None, &ds, &ds, &prop_batch, &req, None, None, None, None, &mut read_all),
                Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged
            ),
            "{mode}: contract proposal replay must recheck authority after reconstruction"
        );
        assert_eq!(enters.load(Ordering::SeqCst), 2);

        let (g, f, enters) = make_fence(1);
        let mut req = WriteContractRequest::new(principal.clone(), BranchPin::main(), g);
        req.authority = Some(f);
        req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
        req.precondition.expected_policy = Some(PolicyTarget::versioned("main", 1));
        req.precondition.idempotency_key = Some("mid-rep-rev".into());
        assert!(
            matches!(
                execute_review(None, &ds, &ds, std::slice::from_ref(&rev_decision), &req, &mut read_all),
                Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged
            ),
            "{mode}: contract review replay must recheck authority after historical policy resolution"
        );
        assert_eq!(enters.load(Ordering::SeqCst), 2);

        let (g, f, enters) = make_fence(1);
        let mut req = WriteContractRequest::new(principal.clone(), BranchPin::main(), g);
        req.authority = Some(f);
        req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
        req.precondition.expected_policy = Some(PolicyTarget::versioned("people", 1));
        req.precondition.idempotency_key = Some("mid-rep-match".into());
        assert!(
            matches!(
                execute_review(None, &ds, &ds, std::slice::from_ref(&match_decision), &req, &mut read_all),
                Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged
            ),
            "{mode}: contract matching replay must recheck authority after historical policy resolution"
        );
        assert_eq!(enters.load(Ordering::SeqCst), 2);

        // Direct writer replay paths: entry 0 = pre-replay (mutates), entry 1 = post-replay
        // final check (MUST refuse).
        let (g, f, enters) = make_fence(0);
        let mut req = WriteContractRequest::new(principal.clone(), BranchPin::main(), g);
        req.authority = Some(f);
        req.precondition.idempotency_key = Some("mid-rep-prop".into());
        let direct_opts = req.to_propose_options(None, None, None, None);
        assert!(
            matches!(
                evidence::propose(None, &ds, &ds, &prop_batch, &direct_opts, &mut read_all, &Control::none()),
                Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged
            ),
            "{mode}: direct proposal replay must recheck authority after receipt reads"
        );
        assert_eq!(enters.load(Ordering::SeqCst), 1);

        let (g, f, enters) = make_fence(0);
        let mut req = WriteContractRequest::new(principal.clone(), BranchPin::main(), g);
        req.authority = Some(f);
        req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
        req.precondition.idempotency_key = Some("mid-rep-rev".into());
        let direct_rev_opts = req.to_review_options();
        assert!(
            matches!(
                evidence::review(None, &ds, &ds, "main", 1, std::slice::from_ref(&rev_decision), &direct_rev_opts, &mut read_all, &Control::none()),
                Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged
            ),
            "{mode}: direct review replay must recheck authority before returning"
        );
        assert_eq!(enters.load(Ordering::SeqCst), 1);

        let (g, f, enters) = make_fence(0);
        let mut req = WriteContractRequest::new(principal.clone(), BranchPin::main(), g);
        req.authority = Some(f);
        req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
        req.precondition.idempotency_key = Some("mid-rep-match".into());
        let direct_match_opts = req.to_review_options();
        assert!(
            matches!(
                evidence::review(None, &ds, &ds, "people", 1, std::slice::from_ref(&match_decision), &direct_match_opts, &mut read_all, &Control::none()),
                Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged
            ),
            "{mode}: direct matching replay must recheck authority before returning"
        );
        assert_eq!(enters.load(Ordering::SeqCst), 1);

        // Under-writer proposal replay path (`propose.rs:685`): reference an existing
        // revision so `resolution.all` invokes our `read` callback strictly AFTER the
        // first snapshot probe (where the idempotency key is absent) and BEFORE the
        // writer lock's second probe. Inside `read`, publish the competing identical
        // proposal so execution hits the under-writer replay path directly.
        let existing_rev_iri = proposed
            .payload
            .records
            .iter()
            .find(|r| r.key == "rev")
            .unwrap()
            .iri
            .clone();
        let make_race_batch = |tag: &str| EvidenceInput {
            claims: vec![ClaimInput {
                version: RecordVersion::V1,
                key: key("claim"),
                occurrence_key: key(tag),
                proposition: Triple::new(
                    iri("https://example.org/subject"),
                    iri("https://example.org/status"),
                    Literal::new_simple_literal(tag),
                ),
                kind: ClaimKind::Reported,
                polarity: Polarity::Positive,
                revision: RecordRef::Existing(existing_rev_iri.clone()),
                attributed_author: iri("urn:x-sparkles:author:alice"),
                scope: BTreeMap::new(),
                confidence: Default::default(),
                validity: None,
            }],
            ..EvidenceInput::default()
        };

        // First confirm the race setup genuinely hits the under-writer replay path when
        // authority stays valid (only once on the first arm).
        if !advance_epoch {
            let ok_key = "mid-rep-under-writer-ok";
            let ok_batch = make_race_batch("occ-under-writer-ok");
            let fired = Arc::new(AtomicBool::new(false));
            let fired_ref = fired.clone();
            let ds_comp = ds.clone();
            let principal_comp = principal.clone();
            let batch_comp = ok_batch.clone();
            let mut racing_read = move |_: &Dataset, _: &str| {
                if !fired_ref.swap(true, Ordering::SeqCst) {
                    let mut comp_req = WriteContractRequest::new(
                        principal_comp.clone(),
                        BranchPin::main(),
                        ActiveGrants::unrestricted(),
                    );
                    comp_req.precondition.idempotency_key = Some(ok_key.into());
                    let mut inner_read = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));
                    let comp = execute_propose(
                        None,
                        &ds_comp,
                        &ds_comp,
                        &batch_comp,
                        &comp_req,
                        None,
                        None,
                        None,
                        None,
                        &mut inner_read,
                    )
                    .expect("competing proposal commits during reference resolution");
                    assert!(comp.committed);
                }
                Some(Arc::new(GraphAccess::all()))
            };
            let mut ok_req = WriteContractRequest::new(
                principal.clone(),
                BranchPin::main(),
                ActiveGrants::unrestricted(),
            );
            ok_req.precondition.idempotency_key = Some(ok_key.into());
            let under_writer = execute_propose(
                None,
                &ds,
                &ds,
                &ok_batch,
                &ok_req,
                None,
                None,
                None,
                None,
                &mut racing_read,
            )
            .expect("under-writer replay succeeds while authority is live");
            assert!(fired.load(Ordering::SeqCst));
            assert!(under_writer.replayed && !under_writer.committed);
        }

        // Contract under-writer proposal replay: entry 0 = preflight, entry 1 = under-writer
        // pre-replay (mutates), entry 2 = under-writer post-reconstruction (MUST refuse).
        {
            let tag = if advance_epoch {
                "occ-uw-contract-drift"
            } else {
                "occ-uw-contract-revoke"
            };
            let uw_key = format!("key-{tag}");
            let uw_batch = make_race_batch(tag);
            let fired = Arc::new(AtomicBool::new(false));
            let fired_ref = fired.clone();
            let ds_comp = ds.clone();
            let principal_comp = principal.clone();
            let batch_comp = uw_batch.clone();
            let key_comp = uw_key.clone();
            let mut racing_read = move |_: &Dataset, _: &str| {
                if !fired_ref.swap(true, Ordering::SeqCst) {
                    let mut comp_req = WriteContractRequest::new(
                        principal_comp.clone(),
                        BranchPin::main(),
                        ActiveGrants::unrestricted(),
                    );
                    comp_req.precondition.idempotency_key = Some(key_comp.clone());
                    let mut inner_read = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));
                    execute_propose(
                        None,
                        &ds_comp,
                        &ds_comp,
                        &batch_comp,
                        &comp_req,
                        None,
                        None,
                        None,
                        None,
                        &mut inner_read,
                    )
                    .expect("competing proposal");
                }
                Some(Arc::new(GraphAccess::all()))
            };
            let (g, f, enters) = make_fence(1);
            let mut req = WriteContractRequest::new(principal.clone(), BranchPin::main(), g);
            req.authority = Some(f);
            req.precondition.idempotency_key = Some(uw_key);
            assert!(
                matches!(
                    execute_propose(
                        None,
                        &ds,
                        &ds,
                        &uw_batch,
                        &req,
                        None,
                        None,
                        None,
                        None,
                        &mut racing_read,
                    ),
                    Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged
                ),
                "{mode}: contract under-writer proposal replay must recheck authority after receipt reads"
            );
            assert!(fired.load(Ordering::SeqCst));
            assert_eq!(enters.load(Ordering::SeqCst), 2);
        }

        // Direct under-writer proposal replay: entry 0 = under-writer pre-replay (mutates),
        // entry 1 = under-writer post-reconstruction (MUST refuse).
        {
            let tag = if advance_epoch {
                "occ-uw-direct-drift"
            } else {
                "occ-uw-direct-revoke"
            };
            let uw_key = format!("key-{tag}");
            let uw_batch = make_race_batch(tag);
            let fired = Arc::new(AtomicBool::new(false));
            let fired_ref = fired.clone();
            let ds_comp = ds.clone();
            let principal_comp = principal.clone();
            let batch_comp = uw_batch.clone();
            let key_comp = uw_key.clone();
            let mut racing_read = move |_: &Dataset, _: &str| {
                if !fired_ref.swap(true, Ordering::SeqCst) {
                    let mut comp_req = WriteContractRequest::new(
                        principal_comp.clone(),
                        BranchPin::main(),
                        ActiveGrants::unrestricted(),
                    );
                    comp_req.precondition.idempotency_key = Some(key_comp.clone());
                    let mut inner_read = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));
                    execute_propose(
                        None,
                        &ds_comp,
                        &ds_comp,
                        &batch_comp,
                        &comp_req,
                        None,
                        None,
                        None,
                        None,
                        &mut inner_read,
                    )
                    .expect("competing proposal");
                }
                Some(Arc::new(GraphAccess::all()))
            };
            let (g, f, enters) = make_fence(0);
            let mut req = WriteContractRequest::new(principal.clone(), BranchPin::main(), g);
            req.authority = Some(f);
            req.precondition.idempotency_key = Some(uw_key);
            let direct_opts = req.to_propose_options(None, None, None, None);
            assert!(
                matches!(
                    evidence::propose(
                        None,
                        &ds,
                        &ds,
                        &uw_batch,
                        &direct_opts,
                        &mut racing_read,
                        &Control::none(),
                    ),
                    Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged
                ),
                "{mode}: direct under-writer proposal replay must recheck authority after receipt reads"
            );
            assert!(fired.load(Ordering::SeqCst));
            assert_eq!(enters.load(Ordering::SeqCst), 1);
        }
    }
}

#[test]
fn preactivation_ordinary_and_matching_replays_succeed_after_history_activation() {
    let dir = tempfile::tempdir().unwrap();
    let principal = iri("urn:x-sparkles:principal:alice");
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));

    let (
        rev_decision,
        match_decision,
        first_rev_commit,
        first_rev_ts,
        first_match_commit,
        first_match_ts,
    ) = {
        let ds = Dataset::open(dir.path()).unwrap();
        evidence::configure(&ds, &settings(1), &Control::none()).unwrap();
        let write_all = WriteContractRequest::new(
            principal.clone(),
            BranchPin::main(),
            ActiveGrants::unrestricted(),
        );
        let prop = execute_propose(
            None,
            &ds,
            &ds,
            &claim_batch("src-preact", "occ-preact", None),
            &write_all,
            None,
            None,
            None,
            None,
            &mut read_all,
        )
        .expect("pre-activation proposal");
        let claim_rec = prop
            .payload
            .records
            .iter()
            .find(|r| r.key == "claim")
            .unwrap()
            .clone();

        let id_prop = execute_propose(
            None,
            &ds,
            &ds,
            &EvidenceInput {
                identities: vec![IdentityInput {
                    version: RecordVersion::V1,
                    key: key("id-pre"),
                    occurrence_key: key("id-occ-pre"),
                    entities: vec![iri("urn:pre:1"), iri("urn:pre:2")],
                    relation: IdentityRelation::PossibleMatch,
                    preferred: Some(iri("urn:pre:1")),
                    attributed_author: iri("urn:matcher"),
                    method: Some(MethodRef {
                        method: iri("urn:method:names"),
                        version: key("1"),
                    }),
                }],
                ..Default::default()
            },
            &write_all,
            None,
            None,
            Some(iri(IDENTITIES)),
            None,
            &mut read_all,
        )
        .expect("pre-activation identity proposal");
        let id_rec = id_prop
            .payload
            .records
            .iter()
            .find(|r| r.key == "id-pre")
            .unwrap()
            .clone();

        let rev_decision = DecisionInput {
            key: "d-pre".into(),
            target: claim_rec.iri.clone(),
            target_digest: claim_rec.digest,
            disposition: Disposition::Accepted,
            supersedes: None,
        };
        let mut rev_req = write_all.clone();
        rev_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
        rev_req.precondition.expected_policy = Some(PolicyTarget::versioned("main", 1));
        rev_req.precondition.idempotency_key = Some("preact-rev-key".into());
        let first_rev = execute_review(
            None,
            &ds,
            &ds,
            std::slice::from_ref(&rev_decision),
            &rev_req,
            &mut read_all,
        )
        .expect("pre-activation review");

        let match_decision = DecisionInput {
            key: "m-pre".into(),
            target: id_rec.iri.clone(),
            target_digest: id_rec.digest,
            disposition: Disposition::Accepted,
            supersedes: None,
        };
        let mut match_req = write_all;
        match_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
        match_req.precondition.expected_policy = Some(PolicyTarget::versioned("people", 1));
        match_req.precondition.idempotency_key = Some("preact-match-key".into());
        let first_match = execute_review(
            None,
            &ds,
            &ds,
            std::slice::from_ref(&match_decision),
            &match_req,
            &mut read_all,
        )
        .expect("pre-activation matching review");

        (
            rev_decision,
            match_decision,
            first_rev.coordinates.commit,
            first_rev.coordinates.commit_time_ms,
            first_match.coordinates.commit,
            first_match.coordinates.commit_time_ms,
        )
    };

    // Activate configuration history AFTER those commits (preserving them as LegacyUnbound).
    sparkles::migrate::activate_configuration_history(dir.path(), false, &prep_64m()).unwrap();
    let ds = Dataset::open(dir.path()).unwrap();

    // Verify exact evidence view on the pre-activation commits really is LegacyUnbound.
    assert!(matches!(
        ds.store()
            .evidence_view_with_branch(ds.store(), &At::Commit(first_rev_commit), &prep_64m()),
        Err(Error::Managed(m)) if m.kind == ManagedErrorKind::EvidenceUnavailable
    ));

    // Contract replays of BOTH ordinary and matching pre-activation commits MUST succeed
    // and omit optional policy metadata (`None`) rather than failing with EvidenceUnavailable.
    let mut rev_replay_req = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::unrestricted(),
    );
    rev_replay_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    rev_replay_req.precondition.expected_policy = Some(PolicyTarget::versioned("main", 1));
    rev_replay_req.precondition.idempotency_key = Some("preact-rev-key".into());
    let replayed_rev = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&rev_decision),
        &rev_replay_req,
        &mut read_all,
    )
    .expect("post-activation ordinary review replay of LegacyUnbound commit must succeed");
    assert!(replayed_rev.replayed);
    assert_eq!(replayed_rev.coordinates.commit, first_rev_commit);
    assert_eq!(replayed_rev.coordinates.commit_time_ms, first_rev_ts);
    assert!(replayed_rev.policy.is_none());

    let mut match_replay_req =
        WriteContractRequest::new(principal, BranchPin::main(), ActiveGrants::unrestricted());
    match_replay_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    match_replay_req.precondition.expected_policy = Some(PolicyTarget::versioned("people", 1));
    match_replay_req.precondition.idempotency_key = Some("preact-match-key".into());
    let replayed_match = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&match_decision),
        &match_replay_req,
        &mut read_all,
    )
    .expect("post-activation matching review replay of LegacyUnbound commit must succeed");
    assert!(replayed_match.replayed);
    assert_eq!(replayed_match.coordinates.commit, first_match_commit);
    assert_eq!(replayed_match.coordinates.commit_time_ms, first_match_ts);
    assert!(replayed_match.policy.is_none());

    // Established payload-only `evidence::review` entry point also replays both cleanly
    // without touching historical policy metadata.
    let direct_rev_opts = rev_replay_req.to_review_options();
    let direct_rev = evidence::review(
        None,
        &ds,
        &ds,
        "main",
        1,
        std::slice::from_ref(&rev_decision),
        &direct_rev_opts,
        &mut read_all,
        &Control::none(),
    )
    .expect("direct ordinary review replay");
    assert!(direct_rev.replayed);
    assert_eq!(direct_rev.commit, first_rev_commit);

    let direct_match_opts = match_replay_req.to_review_options();
    let direct_match = evidence::review(
        None,
        &ds,
        &ds,
        "people",
        1,
        std::slice::from_ref(&match_decision),
        &direct_match_opts,
        &mut read_all,
        &Control::none(),
    )
    .expect("direct matching review replay");
    assert!(direct_match.replayed);
    assert_eq!(direct_match.commit, first_match_commit);
}

#[test]
fn replay_policy_metadata_enforces_original_graph_visibility_and_omits_when_unprovable() {
    const DECISIONS_B: &str = "urn:ev:decisions-b";
    const OUTPUT_B: &str = "urn:ev:accepted-b";

    let settings_with = |main_decisions: &str, main_output: &str, alt_output: &str| -> Settings {
        let mut s = settings(1);
        s.decisions = vec![DECISIONS.into(), DECISIONS_B.into()];
        s.projections = vec![OUTPUT.into(), OUTPUT_B.into(), MAP.into()];
        let mut alt = s.policies.get("main").unwrap().clone();
        let main_p = s.policies.get_mut("main").unwrap();
        main_p.decisions = main_decisions.into();
        main_p.output = main_output.into();
        alt.decisions = DECISIONS_B.into();
        alt.output = alt_output.into();
        s.policies.insert("alt".to_string(), alt);
        s
    };

    let principal = iri("urn:x-sparkles:principal:alice");
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));
    // Caller authorized for NEW decisions graph (DECISIONS_B), SUPPORTS, both outputs,
    // and proposals/sources, but NOT the original hidden DECISIONS graph.
    let new_only_access = Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new(
            [SOURCES, CLAIMS, DECISIONS_B, SUPPORTS, OUTPUT, OUTPUT_B],
            &[],
        )),
        Graphs::Only(GraphRule::new(
            [SOURCES, CLAIMS, DECISIONS_B, SUPPORTS, OUTPUT, OUTPUT_B],
            &[],
        )),
    ));
    let mut read_new_only = |_: &Dataset, _: &str| Some(new_only_access.clone());
    let new_only_grants =
        ActiveGrants::read_write(Some("user:bob".into()), new_only_access.clone(), None, None);

    // Part A: Unactivated configuration history — policy moves decisions (DECISIONS ->
    // DECISIONS_B), supports (SUPPORTS -> SUPPORTS_B), and output (OUTPUT -> OUTPUT_B)
    // at version = 1. Replay fallback must enforce caller visibility on the graphs holding
    // authenticated decision (`projection_note`) and support (`support`, `conflictsWith`)
    // metadata, refusing uniformly with `Invalid` whenever either graph is hidden, while
    // succeeding with omitted unprovable `policy` metadata (`None`) for callers authorized
    // on both original graphs.
    {
        const SUPPORTS_B: &str = "urn:ev:supports-b";
        let settings_a = |main_decisions: &str,
                          main_supports: &str,
                          main_output: &str,
                          alt_output: &str|
         -> Settings {
            let mut s = settings_with(main_decisions, main_output, alt_output);
            s.supports = vec![SUPPORTS.into(), SUPPORTS_B.into()];
            s.policies.get_mut("main").unwrap().supports = main_supports.into();
            s.policies.get_mut("alt").unwrap().supports = SUPPORTS_B.into();
            s
        };

        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        evidence::configure(
            &ds,
            &settings_a(DECISIONS, SUPPORTS, OUTPUT, OUTPUT_B),
            &Control::none(),
        )
        .unwrap();
        let write_all = WriteContractRequest::new(
            principal.clone(),
            BranchPin::main(),
            ActiveGrants::unrestricted(),
        );
        let prop_pos = execute_propose(
            None,
            &ds,
            &ds,
            &claim_batch("src-vis-pos", "occ-vis-pos", None),
            &write_all,
            None,
            None,
            None,
            None,
            &mut read_all,
        )
        .expect("positive claim proposal");
        let pos_rec = prop_pos
            .payload
            .records
            .iter()
            .find(|r| r.key == "claim")
            .unwrap()
            .clone();

        let mut neg_batch = claim_batch("src-vis-neg", "occ-vis-neg", None);
        neg_batch.claims[0].polarity = Polarity::Negative;
        let prop_neg = execute_propose(
            None,
            &ds,
            &ds,
            &neg_batch,
            &write_all,
            None,
            None,
            None,
            None,
            &mut read_all,
        )
        .expect("negative claim proposal");
        let neg_rec = prop_neg
            .payload
            .records
            .iter()
            .find(|r| r.key == "claim")
            .unwrap()
            .clone();

        let decisions = vec![
            DecisionInput {
                key: "d-vis-pos".into(),
                target: pos_rec.iri.clone(),
                target_digest: pos_rec.digest,
                disposition: Disposition::Accepted,
                supersedes: None,
            },
            DecisionInput {
                key: "d-vis-neg".into(),
                target: neg_rec.iri.clone(),
                target_digest: neg_rec.digest,
                disposition: Disposition::Accepted,
                supersedes: None,
            },
        ];
        let mut first_req = write_all.clone();
        first_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
        first_req.precondition.expected_policy = Some(PolicyTarget::versioned("main", 1));
        first_req.precondition.idempotency_key = Some("vis-unact-key".into());
        let first = execute_review(None, &ds, &ds, &decisions, &first_req, &mut read_all)
            .expect("first review");
        assert_eq!(first.policy.as_ref().unwrap().output, iri(OUTPUT));
        assert!(first.payload.decisions[0].support.is_some());
        assert_eq!(first.payload.decisions[0].conflicts, vec![neg_rec.iri]);
        assert!(first.payload.decisions[1].support.is_none());
        assert_eq!(
            first.payload.decisions[1].not_projected,
            Some("the claim is not positive")
        );

        // Same-version reconfiguration moving decisions, supports, and output while
        // keeping the old DECISIONS and SUPPORTS graphs registered and protected.
        evidence::configure(
            &ds,
            &settings_a(DECISIONS_B, SUPPORTS_B, OUTPUT_B, OUTPUT),
            &Control::none(),
        )
        .unwrap();

        // A1: Caller authorized for new policy graphs + original SUPPORTS, but NOT
        // original DECISIONS, must receive uniform Invalid refusal (no projectionNote leak).
        let no_orig_decisions_access = Arc::new(GraphAccess::graphs(
            Graphs::Only(GraphRule::new(
                [
                    SOURCES,
                    CLAIMS,
                    DECISIONS_B,
                    SUPPORTS,
                    SUPPORTS_B,
                    OUTPUT,
                    OUTPUT_B,
                ],
                &[],
            )),
            Graphs::Only(GraphRule::new(
                [
                    SOURCES,
                    CLAIMS,
                    DECISIONS_B,
                    SUPPORTS,
                    SUPPORTS_B,
                    OUTPUT,
                    OUTPUT_B,
                ],
                &[],
            )),
        ));
        let mut read_no_orig_decisions =
            |_: &Dataset, _: &str| Some(no_orig_decisions_access.clone());
        let mut replay_no_dec = WriteContractRequest::new(
            principal.clone(),
            BranchPin::main(),
            ActiveGrants::read_write(
                Some("user:bob".into()),
                no_orig_decisions_access.clone(),
                None,
                None,
            ),
        );
        replay_no_dec.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
        replay_no_dec.precondition.expected_policy = Some(PolicyTarget::versioned("main", 1));
        replay_no_dec.precondition.idempotency_key = Some("vis-unact-key".into());
        let err_no_dec = execute_review(
            None,
            &ds,
            &ds,
            &decisions,
            &replay_no_dec,
            &mut read_no_orig_decisions,
        )
        .unwrap_err();
        assert!(
            matches!(err_no_dec, Error::Invalid(_)),
            "unactivated replay lacking original DECISIONS must return uniform Invalid refusal, got {err_no_dec:?}"
        );

        // A2: Caller authorized for original DECISIONS + new policy graphs, but NOT
        // original SUPPORTS, must receive uniform Invalid refusal (no support/conflictsWith leak).
        let no_orig_supports_access = Arc::new(GraphAccess::graphs(
            Graphs::Only(GraphRule::new(
                [
                    SOURCES,
                    CLAIMS,
                    DECISIONS,
                    DECISIONS_B,
                    SUPPORTS_B,
                    OUTPUT,
                    OUTPUT_B,
                ],
                &[],
            )),
            Graphs::Only(GraphRule::new(
                [
                    SOURCES,
                    CLAIMS,
                    DECISIONS,
                    DECISIONS_B,
                    SUPPORTS_B,
                    OUTPUT,
                    OUTPUT_B,
                ],
                &[],
            )),
        ));
        let mut read_no_orig_supports =
            |_: &Dataset, _: &str| Some(no_orig_supports_access.clone());
        let mut replay_no_sup = WriteContractRequest::new(
            principal.clone(),
            BranchPin::main(),
            ActiveGrants::read_write(
                Some("user:bob".into()),
                no_orig_supports_access.clone(),
                None,
                None,
            ),
        );
        replay_no_sup.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
        replay_no_sup.precondition.expected_policy = Some(PolicyTarget::versioned("main", 1));
        replay_no_sup.precondition.idempotency_key = Some("vis-unact-key".into());
        let err_no_sup = execute_review(
            None,
            &ds,
            &ds,
            &decisions,
            &replay_no_sup,
            &mut read_no_orig_supports,
        )
        .unwrap_err();
        assert!(
            matches!(err_no_sup, Error::Invalid(_)),
            "unactivated replay lacking original SUPPORTS must return uniform Invalid refusal, got {err_no_sup:?}"
        );

        // A3: Caller authorized on BOTH original DECISIONS and SUPPORTS (plus current
        // policy graphs) receives the authenticated replay payload with projectionNote,
        // support, and conflictsWith intact, while still omitting unprovable policy metadata.
        let mut replay_full = write_all;
        replay_full.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
        replay_full.precondition.expected_policy = Some(PolicyTarget::versioned("main", 1));
        replay_full.precondition.idempotency_key = Some("vis-unact-key".into());
        let replayed = execute_review(None, &ds, &ds, &decisions, &replay_full, &mut read_all)
            .expect("authorized unactivated replay succeeds with omitted unprovable policy ref");
        assert!(replayed.replayed);
        assert_eq!(replayed.coordinates.commit, first.coordinates.commit);
        assert_eq!(replayed.payload.decisions, first.payload.decisions);
        assert!(
            replayed.policy.is_none(),
            "replay without bound historical config must omit policy metadata instead of leaking unverified output"
        );
    }

    // Part B: Activated configuration history — historical config proves DECISIONS was
    // required by the original policy. Caller lacking DECISIONS gets uniform Invalid
    // refusal, while a caller with full access gets the original OUTPUT.
    {
        let dir = tempfile::tempdir().unwrap();
        {
            let ds = Dataset::open(dir.path()).unwrap();
            evidence::configure(
                &ds,
                &settings_with(DECISIONS, OUTPUT, OUTPUT_B),
                &Control::none(),
            )
            .unwrap();
        }
        sparkles::migrate::activate_configuration_history(dir.path(), false, &prep_64m()).unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        let write_all = WriteContractRequest::new(
            principal.clone(),
            BranchPin::main(),
            ActiveGrants::unrestricted(),
        );
        let prop = execute_propose(
            None,
            &ds,
            &ds,
            &claim_batch("src-vis-b", "occ-vis-b", None),
            &write_all,
            None,
            None,
            None,
            None,
            &mut read_all,
        )
        .expect("prop");
        let claim_rec = prop
            .payload
            .records
            .iter()
            .find(|r| r.key == "claim")
            .unwrap()
            .clone();
        let decision = DecisionInput {
            key: "d-vis-b".into(),
            target: claim_rec.iri.clone(),
            target_digest: claim_rec.digest,
            disposition: Disposition::Accepted,
            supersedes: None,
        };
        let mut first_req = write_all.clone();
        first_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
        first_req.precondition.expected_policy = Some(PolicyTarget::versioned("main", 1));
        first_req.precondition.idempotency_key = Some("vis-act-key".into());
        execute_review(
            None,
            &ds,
            &ds,
            std::slice::from_ref(&decision),
            &first_req,
            &mut read_all,
        )
        .expect("first review");

        evidence::configure(
            &ds,
            &settings_with(DECISIONS_B, OUTPUT_B, OUTPUT),
            &Control::none(),
        )
        .unwrap();

        let mut hidden_replay_req =
            WriteContractRequest::new(principal, BranchPin::main(), new_only_grants);
        hidden_replay_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
        hidden_replay_req.precondition.expected_policy = Some(PolicyTarget::versioned("main", 1));
        hidden_replay_req.precondition.idempotency_key = Some("vis-act-key".into());
        let err = execute_review(
            None,
            &ds,
            &ds,
            std::slice::from_ref(&decision),
            &hidden_replay_req,
            &mut read_new_only,
        )
        .unwrap_err();
        assert!(
            matches!(err, Error::Invalid(_)),
            "hidden historical decisions graph must fail closed with uniform Invalid, got {err:?}"
        );

        let full_replay = execute_review(
            None,
            &ds,
            &ds,
            std::slice::from_ref(&decision),
            &first_req,
            &mut read_all,
        )
        .expect("caller with original + current access succeeds");
        assert!(full_replay.replayed);
        assert_eq!(full_replay.policy.as_ref().unwrap().output, iri(OUTPUT));
    }
}

#[test]
fn short_iri_settings_decode_peak_is_bounded_by_shared_preparation() {
    let ds = Dataset::memory();
    ds.store()
        .activate_memory_configuration_history(&prep_64m())
        .unwrap();
    let mut sources = Vec::with_capacity(1019);
    for i in 0..1000 {
        sources.push(format!("urn:g:{i:03}"));
    }
    for i in 0..19 {
        sources.push(format!("urn:h:{i:03}"));
    }
    let compact_short = Settings {
        enabled: true,
        source_records: sources,
        proposals: vec!["urn:p:000".into()],
        decisions: vec!["urn:d:000".into()],
        supports: vec!["urn:s:000".into()],
        projections: vec!["urn:o:000".into()],
        policies: [(
            "main".to_string(),
            Policy {
                version: 1,
                admitted_kinds: vec![ClaimKind::Reported],
                required_scope: Vec::new(),
                conflicts: ConflictMode::Refuse,
                boundary: vec!["urn:g:000".into(), "urn:p:000".into()],
                decisions: "urn:d:000".into(),
                supports: "urn:s:000".into(),
                output: "urn:o:000".into(),
            },
        )]
        .into_iter()
        .collect(),
        ..Settings::default()
    };
    evidence::configure(&ds, &compact_short, &Control::none()).unwrap();
    let canonical = compact_short
        .canonical(&Control::none())
        .expect("canonical compact short-IRI settings");
    let json_bytes = canonical.bytes().len() as u64;

    // 1. Measure baseline retained usage of `evidence_view` alone on a shared ledger.
    let probe_cap = 32u64 << 20;
    let view_prep = Preparation::new(Control::none(), probe_cap).unwrap();
    let _ev_view = ds
        .store()
        .evidence_view_with_branch(ds.store(), &At::Head, &view_prep)
        .unwrap();
    let view_used = view_prep.used();

    // 2. A cap that covers `evidence_view` plus only the naive 2x JSON size must fail
    // closed with `BudgetExceeded` because short-IRI Vec<String> capacity + validation
    // decode peak exceeds 2x the raw JSON length.
    let mut naive_req = ReadContractRequest::new(
        StatePin::head(),
        ActiveGrants::read_only(
            None,
            Arc::new(GraphAccess::all()),
            None,
            Some(view_used + json_bytes * 2 + 4096),
        ),
    );
    naive_req.preparation_bytes = view_used + json_bytes * 2 + 4096;
    naive_req.policies.review_policy = Some(PolicyTarget::versioned("main", 1));
    assert!(matches!(
        prepare_read_contract(&ds, &ds, &naive_req),
        Err(Error::BudgetExceeded(_))
    ));

    // 3. With sufficient cap for the decode peak, `prepare_read_contract` succeeds AND
    // releases unused pre-decode headroom back to the shared `Preparation` ledger so
    // retained usage reflects actual retained allocations (Vec capacities + strings +
    // BTreeMap node + Arc<Settings>) rather than leaving worst-case pre-decode bounds
    // pinned for subsequent `claim_states` work.
    let mut ok_req = ReadContractRequest::new(
        StatePin::head(),
        ActiveGrants::read_only(None, Arc::new(GraphAccess::all()), None, Some(probe_cap)),
    );
    ok_req.preparation_bytes = probe_cap;
    ok_req.policies.review_policy = Some(PolicyTarget::versioned("main", 1));
    let mut prepared = prepare_read_contract(&ds, &ds, &ok_req).expect("bounded policy read");
    assert_eq!(
        prepared.metadata().review_policy.as_ref().unwrap().version,
        1
    );
    let contract_used = prepared.preparation().used();
    let settings_retained_delta = contract_used.saturating_sub(view_used);
    // 1,019 nine-byte IRIs -> Vec capacity 1024*24 (24,576) + 1019*(9+16) (25,475) +
    // BTreeMap leaf node (~2.8 KiB) + Arc<Settings> ≈ 54 KiB retained (well below the
    // ~175 KiB worst-case pre-decode retained_bound and ~413 KiB total decode peak).
    assert!(
        settings_retained_delta >= 50 * 1024,
        "retained settings charge ({settings_retained_delta}) must cover actual Vec capacities, strings, BTreeMap node, and Arc<Settings>"
    );
    assert!(
        settings_retained_delta < 100 * 1024,
        "unused pre-decode credit must be released after parsing (retained delta {settings_retained_delta} should stay near actual ~54 KiB, not worst-case ~175 KiB)"
    );
    // Subsequent claim_states runs cleanly inside the shared ledger without leaking credit.
    let empty_states = prepared
        .claim_states(&[])
        .expect("claim_states on shared ledger");
    assert!(empty_states.is_empty());
    assert_eq!(prepared.preparation().used(), contract_used);

    // Released headroom is genuinely available to subsequent reservations on the same
    // shared Preparation.
    let shared_prep = prepared.preparation().clone();
    let remaining_after = probe_cap.saturating_sub(contract_used);
    let extra = shared_prep
        .reserve(remaining_after)
        .expect("released decode headroom must be available on the shared ledger");
    drop(extra);
    drop(prepared);
    // Dropping `PreparedReadContract` drops `recorded_settings` and `evidence_view`
    // before releasing their reservations back to the shared `Preparation`.
    assert!(shared_prep.used() < view_used);
}

#[test]
fn same_version_policy_kind_change_enforces_original_visibility_and_kind_on_replay() {
    const DECISIONS_B: &str = "urn:ev:decisions-b";
    const OUTPUT_B: &str = "urn:ev:accepted-b";

    // Initial settings: "shared" is an ordinary review policy v1 on DECISIONS / SUPPORTS / OUTPUT.
    let initial_settings = || -> Settings {
        let mut s = settings(1);
        s.decisions = vec![DECISIONS.into(), DECISIONS_B.into()];
        s.projections = vec![OUTPUT.into(), OUTPUT_B.into(), MAP.into()];
        s.policies.clear();
        s.matching_policies.clear();
        s.policies.insert(
            "shared".to_string(),
            Policy {
                version: 1,
                admitted_kinds: vec![ClaimKind::Reported],
                required_scope: Vec::new(),
                conflicts: ConflictMode::AdmitLabelled,
                boundary: vec![SOURCES.into(), CLAIMS.into()],
                decisions: DECISIONS.into(),
                supports: SUPPORTS.into(),
                output: OUTPUT.into(),
            },
        );
        s.policies.insert(
            "alt-rev".to_string(),
            Policy {
                version: 1,
                admitted_kinds: vec![ClaimKind::Reported],
                required_scope: Vec::new(),
                conflicts: ConflictMode::AdmitLabelled,
                boundary: vec![SOURCES.into(), CLAIMS.into()],
                decisions: DECISIONS_B.into(),
                supports: SUPPORTS.into(),
                output: OUTPUT_B.into(),
            },
        );
        s.matching_policies.insert(
            "alt-match".to_string(),
            MatchingPolicy {
                version: 1,
                boundary: vec![IDENTITIES.into()],
                decisions: DECISIONS_B.into(),
                maps: MAPS.into(),
                output: MAP.into(),
            },
        );
        s
    };

    // Reconfigured settings: "shared" keeps version 1 but changes kind from Review to
    // Matching (using DECISIONS_B, MAPS, MAP), while DECISIONS and SUPPORTS stay managed
    // and "alt-rev" keeps OUTPUT/OUTPUT_B in projections.
    let swapped_settings = || -> Settings {
        let mut s = settings(1);
        s.decisions = vec![DECISIONS.into(), DECISIONS_B.into()];
        s.projections = vec![OUTPUT.into(), OUTPUT_B.into(), MAP.into()];
        s.policies.clear();
        s.matching_policies.clear();
        s.policies.insert(
            "alt-rev-a".to_string(),
            Policy {
                version: 1,
                admitted_kinds: vec![ClaimKind::Reported],
                required_scope: Vec::new(),
                conflicts: ConflictMode::AdmitLabelled,
                boundary: vec![SOURCES.into(), CLAIMS.into()],
                decisions: DECISIONS_B.into(),
                supports: SUPPORTS.into(),
                output: OUTPUT.into(),
            },
        );
        s.policies.insert(
            "alt-rev-b".to_string(),
            Policy {
                version: 1,
                admitted_kinds: vec![ClaimKind::Reported],
                required_scope: Vec::new(),
                conflicts: ConflictMode::AdmitLabelled,
                boundary: vec![SOURCES.into(), CLAIMS.into()],
                decisions: DECISIONS_B.into(),
                supports: SUPPORTS.into(),
                output: OUTPUT_B.into(),
            },
        );
        s.matching_policies.insert(
            "shared".to_string(),
            MatchingPolicy {
                version: 1,
                boundary: vec![IDENTITIES.into()],
                decisions: DECISIONS_B.into(),
                maps: MAPS.into(),
                output: MAP.into(),
            },
        );
        s
    };

    let dir = tempfile::tempdir().unwrap();
    {
        let ds = Dataset::open(dir.path()).unwrap();
        evidence::configure(&ds, &initial_settings(), &Control::none()).unwrap();
    }
    sparkles::migrate::activate_configuration_history(dir.path(), false, &prep_64m()).unwrap();
    let ds = Dataset::open(dir.path()).unwrap();

    let principal = iri("urn:x-sparkles:principal:alice");
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));
    let write_all = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::unrestricted(),
    );

    let prop = execute_propose(
        None,
        &ds,
        &ds,
        &claim_batch("src-kind-swap", "occ-kind-swap", None),
        &write_all,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("proposal");
    let claim_rec = prop
        .payload
        .records
        .iter()
        .find(|r| r.key == "claim")
        .unwrap()
        .clone();
    let decision = DecisionInput {
        key: "d-kind-swap".into(),
        target: claim_rec.iri.clone(),
        target_digest: claim_rec.digest,
        disposition: Disposition::Accepted,
        supersedes: None,
    };

    let mut first_req = write_all;
    first_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    first_req.precondition.expected_policy = Some(PolicyTarget::versioned("shared", 1));
    first_req.precondition.idempotency_key = Some("kind-swap-idem".into());
    let first = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&decision),
        &first_req,
        &mut read_all,
    )
    .expect("initial ordinary review under shared v1");
    assert_eq!(first.policy.as_ref().unwrap().kind, PolicyKind::Review);
    assert_eq!(first.policy.as_ref().unwrap().output, iri(OUTPUT));

    // Replace ordinary review policy "shared" v1 with matching policy "shared" v1.
    evidence::configure(&ds, &swapped_settings(), &Control::none()).unwrap();

    // 1. Restricted caller authorized for EVERY graph of the new matching policy
    // (DECISIONS_B, MAPS, MAP, IDENTITIES) plus SUPPORTS/OUTPUT/CLAIMS/SOURCES, but NOT
    // the original hidden DECISIONS graph, MUST receive uniform Invalid refusal rather
    // than bypassing original review policy visibility via the retry-time matching path.
    let restricted_access = Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new(
            [
                SOURCES,
                CLAIMS,
                DECISIONS_B,
                SUPPORTS,
                OUTPUT,
                OUTPUT_B,
                IDENTITIES,
                MAPS,
                MAP,
            ],
            &[],
        )),
        Graphs::Only(GraphRule::new(
            [
                SOURCES,
                CLAIMS,
                DECISIONS_B,
                SUPPORTS,
                OUTPUT,
                OUTPUT_B,
                IDENTITIES,
                MAPS,
                MAP,
            ],
            &[],
        )),
    ));
    let mut read_restricted = |_: &Dataset, _: &str| Some(restricted_access.clone());
    let mut restricted_req = WriteContractRequest::new(
        principal,
        BranchPin::main(),
        ActiveGrants::read_write(
            Some("user:bob".into()),
            restricted_access.clone(),
            None,
            None,
        ),
    );
    restricted_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    restricted_req.precondition.expected_policy = Some(PolicyTarget::versioned("shared", 1));
    restricted_req.precondition.idempotency_key = Some("kind-swap-idem".into());
    let err = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&decision),
        &restricted_req,
        &mut read_restricted,
    )
    .unwrap_err();
    assert!(
        matches!(err, Error::Invalid(_)),
        "restricted caller lacking original review DECISIONS graph must get uniform Invalid refusal across kind change, got {err:?}"
    );

    // 2. Full-access caller receives the replay with the ORIGINAL historical kind
    // (`PolicyKind::Review`) and original output (`OUTPUT`), not `Matching` / `MAP` / `None`.
    first_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    let full_replay = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&decision),
        &first_req,
        &mut read_all,
    )
    .expect("full-access replay across same-version kind change");
    assert!(full_replay.replayed);
    assert_eq!(full_replay.coordinates.commit, first.coordinates.commit);
    assert_eq!(
        full_replay.coordinates.commit_time_ms,
        first.coordinates.commit_time_ms
    );
    let policy = full_replay
        .policy
        .as_ref()
        .expect("historical configuration proves original review policy");
    assert_eq!(policy.kind, PolicyKind::Review);
    assert_eq!(policy.version, 1);
    assert_eq!(policy.output, iri(OUTPUT));
}

#[test]
fn unactivated_matching_replay_enforces_decision_graph_visibility() {
    const DECISIONS_B: &str = "urn:ev:decisions-b";
    const MAPS_B: &str = "urn:ev:maps-b";
    const MAP_B: &str = "urn:ev:map-b";
    const EV_RECEIPT: &str = "urn:x-sparkles:evidence:availabilityReceipt";
    const PROV_GENERATED_BY: &str = "http://www.w3.org/ns/prov#wasGeneratedBy";

    let matching_settings =
        |decisions_graph: &str, maps_graph: &str, map_output: &str, alt_output: &str| -> Settings {
            let mut s = settings(1);
            s.decisions = vec![DECISIONS.into(), DECISIONS_B.into()];
            s.identity = vec![IDENTITIES.into(), MAPS.into(), MAPS_B.into()];
            s.projections = vec![OUTPUT.into(), MAP.into(), MAP_B.into()];
            let mut alt = s.matching_policies.get("people").unwrap().clone();
            let mp = s.matching_policies.get_mut("people").unwrap();
            mp.decisions = decisions_graph.into();
            mp.maps = maps_graph.into();
            mp.output = map_output.into();
            alt.decisions = DECISIONS_B.into();
            alt.maps = MAPS_B.into();
            alt.output = alt_output.into();
            s.matching_policies.insert("alt-people".to_string(), alt);
            s
        };

    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    evidence::configure(
        &ds,
        &matching_settings(DECISIONS, MAPS, MAP, MAP_B),
        &Control::none(),
    )
    .unwrap();

    let principal = iri("urn:x-sparkles:principal:alice");
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));
    let write_all = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::unrestricted(),
    );

    let prop = execute_propose(
        None,
        &ds,
        &ds,
        &EvidenceInput {
            identities: vec![IdentityInput {
                version: RecordVersion::V1,
                key: key("id-unact"),
                occurrence_key: key("id-unact-occ"),
                entities: vec![iri("urn:person:x"), iri("urn:person:y")],
                relation: IdentityRelation::PossibleMatch,
                preferred: Some(iri("urn:person:x")),
                attributed_author: iri("urn:matcher"),
                method: Some(MethodRef {
                    method: iri("urn:method:names"),
                    version: key("1"),
                }),
            }],
            ..Default::default()
        },
        &write_all,
        None,
        None,
        Some(iri(IDENTITIES)),
        None,
        &mut read_all,
    )
    .expect("identity proposal");
    let id_rec = prop
        .payload
        .records
        .iter()
        .find(|r| r.key == "id-unact")
        .unwrap()
        .clone();
    let decision = DecisionInput {
        key: "d-match-unact".into(),
        target: id_rec.iri.clone(),
        target_digest: id_rec.digest,
        disposition: Disposition::Accepted,
        supersedes: None,
    };

    let mut first_req = write_all.clone();
    first_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    first_req.precondition.expected_policy = Some(PolicyTarget::versioned("people", 1));
    first_req.precondition.idempotency_key = Some("match-unact-vis-key".into());
    let first = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&decision),
        &first_req,
        &mut read_all,
    )
    .expect("initial matching review");
    assert_eq!(first.policy.as_ref().unwrap().kind, PolicyKind::Matching);
    assert!(first.payload.map_revision.is_some());

    // Reconfigure matching policy at same version = 1 moving decisions to DECISIONS_B,
    // maps to MAPS_B, and output to MAP_B while keeping DECISIONS and MAPS registered
    // and protected.
    evidence::configure(
        &ds,
        &matching_settings(DECISIONS_B, MAPS_B, MAP_B, MAP),
        &Control::none(),
    )
    .unwrap();

    let replay_head = ds.store().head_commit().seq;
    let make_req = |grants: ActiveGrants| {
        let mut req = WriteContractRequest::new(principal.clone(), BranchPin::main(), grants);
        req.precondition.head = HeadPrecondition::at(replay_head);
        req.precondition.expected_policy = Some(PolicyTarget::versioned("people", 1));
        req.precondition.idempotency_key = Some("match-unact-vis-key".into());
        req
    };

    // 1. Caller authorized on current matching policy graphs (DECISIONS_B, MAPS_B,
    // MAP_B, IDENTITIES) plus MAPS but lacking original DECISIONS must receive uniform
    // Invalid refusal.
    let no_orig_decisions = Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new(
            [
                SOURCES,
                CLAIMS,
                IDENTITIES,
                DECISIONS_B,
                MAPS,
                MAPS_B,
                MAP,
                MAP_B,
                OUTPUT,
            ],
            &[],
        )),
        Graphs::Only(GraphRule::new(
            [
                SOURCES,
                CLAIMS,
                IDENTITIES,
                DECISIONS_B,
                MAPS,
                MAPS_B,
                MAP,
                MAP_B,
                OUTPUT,
            ],
            &[],
        )),
    ));
    let mut read_no_orig_dec = |_: &Dataset, _: &str| Some(no_orig_decisions.clone());
    let err = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&decision),
        &make_req(ActiveGrants::read_write(
            Some("user:bob".into()),
            no_orig_decisions.clone(),
            None,
            None,
        )),
        &mut read_no_orig_dec,
    )
    .unwrap_err();
    assert!(
        matches!(err, Error::Invalid(_)),
        "unactivated matching replay lacking original DECISIONS must return uniform Invalid refusal, got {err:?}"
    );

    // 2. Caller authorized on original DECISIONS and current matching policy graphs
    // (including new MAPS_B) but lacking original MAPS must receive uniform Invalid
    // refusal rather than dropping map_revision or disclosing MAPS.
    let no_orig_maps = Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new(
            [
                SOURCES,
                CLAIMS,
                IDENTITIES,
                DECISIONS,
                DECISIONS_B,
                MAPS_B,
                MAP,
                MAP_B,
                OUTPUT,
            ],
            &[],
        )),
        Graphs::Only(GraphRule::new(
            [
                SOURCES,
                CLAIMS,
                IDENTITIES,
                DECISIONS,
                DECISIONS_B,
                MAPS_B,
                MAP,
                MAP_B,
                OUTPUT,
            ],
            &[],
        )),
    ));
    let mut read_no_orig_maps = |_: &Dataset, _: &str| Some(no_orig_maps.clone());
    let err = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&decision),
        &make_req(ActiveGrants::read_write(
            Some("user:carol".into()),
            no_orig_maps.clone(),
            None,
            None,
        )),
        &mut read_no_orig_maps,
    )
    .unwrap_err();
    assert!(
        matches!(err, Error::Invalid(_)),
        "unactivated matching replay lacking original MAPS after maps move must return uniform Invalid refusal, got {err:?}"
    );

    // 3. Readable MAPS with visible map rdf:type but masked publication association
    // (ev:availabilityReceipt and/or prov:wasGeneratedBy) must receive uniform Invalid
    // refusal, independently on the branch read grant and the write grant.
    let mask_maps_predicates = |name: &str, predicates: &[&str]| -> Arc<GraphAccess> {
        Arc::new(GraphAccess::with_triples(
            Graphs::All,
            Graphs::All,
            TripleRules {
                rules: vec![Rule {
                    protection: Arc::new(Protection {
                        name: name.into(),
                        predicates: Some(predicates.iter().map(|p| (*p).to_string()).collect()),
                        classes: None,
                        subclasses: false,
                        graphs: Some(Graphs::Only(GraphRule::new([MAPS], &[]))),
                        pattern: None,
                        prefixes: BTreeMap::new(),
                        hide_inferences: false,
                    }),
                    read: Graphs::none(),
                    write: Graphs::All,
                }],
                caller: Caller::default(),
                limits: Limits::default(),
            },
        ))
    };

    for (label, predicates) in [
        (
            "both-publication-predicates",
            &[EV_RECEIPT, PROV_GENERATED_BY][..],
        ),
        ("receipt-only", &[EV_RECEIPT][..]),
        ("was-generated-by-only", &[PROV_GENERATED_BY][..]),
    ] {
        let masked_grant = mask_maps_predicates(label, predicates);

        // 3a. Masked on branch read grant, unrestricted write grant.
        let mut read_masked = |_: &Dataset, _: &str| Some(masked_grant.clone());
        let err = execute_review(
            None,
            &ds,
            &ds,
            std::slice::from_ref(&decision),
            &make_req(ActiveGrants::unrestricted()),
            &mut read_masked,
        )
        .unwrap_err();
        assert!(
            matches!(err, Error::Invalid(_)),
            "matching replay with {label} masked on branch read grant must return uniform Invalid refusal, got {err:?}"
        );

        // 3b. Unrestricted branch read grant, masked on write grant.
        let err = execute_review(
            None,
            &ds,
            &ds,
            std::slice::from_ref(&decision),
            &make_req(ActiveGrants::read_write(
                Some("user:dave".into()),
                masked_grant.clone(),
                None,
                None,
            )),
            &mut read_all,
        )
        .unwrap_err();
        assert!(
            matches!(err, Error::Invalid(_)),
            "matching replay with {label} masked on write grant must return uniform Invalid refusal, got {err:?}"
        );
    }

    // 4. Caller authorized on both original (DECISIONS, MAPS) and current (DECISIONS_B,
    // MAPS_B, MAP_B, IDENTITIES) graphs receives the authenticated replay with the
    // original map_revision preserved even after MatchingPolicy::maps moved.
    let replayed = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&decision),
        &make_req(ActiveGrants::unrestricted()),
        &mut read_all,
    )
    .expect("authorized unactivated matching replay succeeds after maps move");
    assert!(replayed.replayed);
    assert_eq!(replayed.coordinates.commit, first.coordinates.commit);
    assert_eq!(replayed.payload.map_revision, first.payload.map_revision);
    assert!(replayed.policy.is_none());
}

#[test]
fn stale_bound_graph_only_grant_is_refused_on_unactivated_replay() {
    const DECISIONS_B: &str = "urn:ev:decisions-b";
    const OUTPUT_B: &str = "urn:ev:accepted-b";

    struct CommitAwareGuard {
        allow_commit: u64,
        graph: &'static str,
    }

    impl GuardDecision for CommitAwareGuard {
        fn exempt(&self, snap: &Arc<Snapshot>) -> Vec<String> {
            if snap.commit == self.allow_commit {
                vec![self.graph.into()]
            } else {
                Vec::new()
            }
        }

        fn exempt_controlled(
            &self,
            snap: &sparkles::access::GuardSnapshot<'_>,
            preparation: &Preparation,
        ) -> sparkles::Result<sparkles::access::Exemptions> {
            let mut out = sparkles::access::Exemptions::new(preparation)?;
            if snap.commit() == self.allow_commit {
                out.push(self.graph)?;
            }
            Ok(out)
        }
    }

    let review_settings = |decisions_graph: &str, output_graph: &str, alt_output: &str| {
        let mut s = settings(1);
        s.decisions = vec![DECISIONS.into(), DECISIONS_B.into()];
        s.projections = vec![OUTPUT.into(), OUTPUT_B.into(), MAP.into()];
        let mut alt = s.policies.get("main").unwrap().clone();
        let main_pol = s.policies.get_mut("main").unwrap();
        main_pol.decisions = decisions_graph.into();
        main_pol.output = output_graph.into();
        alt.decisions = DECISIONS_B.into();
        alt.output = alt_output.into();
        s.policies.insert("alt".to_string(), alt);
        s
    };

    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    evidence::configure(
        &ds,
        &review_settings(DECISIONS, OUTPUT, OUTPUT_B),
        &Control::none(),
    )
    .unwrap();

    let principal = iri("urn:x-sparkles:principal:alice");
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));
    let write_all = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::unrestricted(),
    );

    let prop = execute_propose(
        None,
        &ds,
        &ds,
        &claim_batch("src-stale", "occ-stale", None),
        &write_all,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("proposal");
    let claim = prop
        .payload
        .records
        .iter()
        .find(|r| r.key == "claim")
        .unwrap()
        .clone();
    let decision = DecisionInput {
        key: "d-stale".into(),
        target: claim.iri.clone(),
        target_digest: claim.digest,
        disposition: Disposition::Accepted,
        supersedes: None,
    };

    let mut first_req = write_all.clone();
    first_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    first_req.precondition.expected_policy = Some(PolicyTarget::versioned("main", 1));
    first_req.precondition.idempotency_key = Some("stale-bound-guard-key".into());
    let first = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&decision),
        &first_req,
        &mut read_all,
    )
    .expect("initial review");
    let snap_at_review = ds.store().snapshot();
    let review_commit = snap_at_review.commit;

    // Build a graph-only grant (no triple masks) whose guard exempts DECISIONS only at
    // `review_commit`. Binding it against `snap_at_review` bakes in that exemption.
    let guard = Decider(Arc::new(CommitAwareGuard {
        allow_commit: review_commit,
        graph: DECISIONS,
    }));
    let all_review_graphs = [
        SOURCES,
        CLAIMS,
        DECISIONS,
        DECISIONS_B,
        SUPPORTS,
        OUTPUT,
        OUTPUT_B,
    ];
    let guarded = Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new(all_review_graphs, &[])).guarded_by(DECISIONS, guard.clone()),
        Graphs::Only(GraphRule::new(all_review_graphs, &[])).guarded_by(DECISIONS, guard),
    ));
    let stale_bound = guarded.bound(&snap_at_review);
    assert!(
        !stale_bound.hides_triples(),
        "test requires a purely graph-only grant with no triple masks"
    );
    assert!(
        stale_bound.readable(Some(&oxrdf::Term::NamedNode(iri(DECISIONS)))),
        "stale pre-bound grant carries the exemption evaluated at review_commit"
    );

    // Reconfigure policy "main" v1 moving decisions to DECISIONS_B and output to
    // OUTPUT_B, and commit a subsequent change advancing head past `review_commit` so
    // the guard exemption no longer applies at the replay head.
    evidence::configure(
        &ds,
        &review_settings(DECISIONS_B, OUTPUT_B, OUTPUT),
        &Control::none(),
    )
    .unwrap();
    ds.update("INSERT DATA { <urn:advance> <urn:p> \"1\" }")
        .unwrap();
    let replay_head = ds.store().head_commit().seq;
    assert!(replay_head > review_commit);

    let make_req = |grants: ActiveGrants| {
        let mut req = WriteContractRequest::new(principal.clone(), BranchPin::main(), grants);
        req.precondition.head = HeadPrecondition::at(replay_head);
        req.precondition.expected_policy = Some(PolicyTarget::versioned("main", 1));
        req.precondition.idempotency_key = Some("stale-bound-guard-key".into());
        req
    };

    // 1. Stale graph-only bound grant on branch read callback must be refused without
    // returning replay data.
    let mut read_stale = |_: &Dataset, _: &str| Some(stale_bound.clone());
    let err = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&decision),
        &make_req(ActiveGrants::unrestricted()),
        &mut read_stale,
    )
    .unwrap_err();
    assert!(
        matches!(err, Error::Invalid(_)),
        "stale graph-only bound grant on branch read callback must be refused, got {err:?}"
    );

    // 2. Stale graph-only bound grant on write grant must also be refused without
    // returning replay data.
    let err = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&decision),
        &make_req(ActiveGrants::read_write(
            Some("user:eve".into()),
            stale_bound.clone(),
            None,
            None,
        )),
        &mut read_all,
    )
    .unwrap_err();
    assert!(
        matches!(err, Error::Invalid(_)),
        "stale graph-only bound grant on write grant must be refused, got {err:?}"
    );

    // 3. Re-evaluating the fresh unbound guarded grant at `replay_head` denies DECISIONS
    // and returns uniform Invalid refusal.
    let mut read_fresh_guarded = |_: &Dataset, _: &str| Some(guarded.clone());
    let err = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&decision),
        &make_req(ActiveGrants::unrestricted()),
        &mut read_fresh_guarded,
    )
    .unwrap_err();
    assert!(
        matches!(err, Error::Invalid(_)),
        "fresh unbound guard whose exemption no longer holds at replay head must be refused, got {err:?}"
    );

    // 4. An authorized grant still succeeds with the authenticated replay.
    let replayed = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&decision),
        &make_req(ActiveGrants::unrestricted()),
        &mut read_all,
    )
    .expect("authorized replay succeeds");
    assert!(replayed.replayed);
    assert_eq!(replayed.coordinates.commit, first.coordinates.commit);
    assert!(replayed.policy.is_none());
}

#[test]
fn fallback_matching_replay_handles_detached_graphs_truncation_and_masked_candidates() {
    const DECISIONS_B: &str = "urn:ev:decisions-b";
    const MAPS_B: &str = "urn:ev:maps-b";
    const MAPS_C: &str = "urn:ev:maps-c";
    const DETACHED_ID: &str = "urn:ev:detached-id";
    const MAP_B: &str = "urn:ev:map-b";
    const EV_RECEIPT: &str = "urn:x-sparkles:evidence:availabilityReceipt";
    const EV_RES_MAP: &str = "urn:x-sparkles:evidence:ResolutionMap";
    const PROV_GENERATED_BY: &str = "http://www.w3.org/ns/prov#wasGeneratedBy";

    let make_settings = |decisions_graph: &str,
                         maps_graph: &str,
                         map_output: &str,
                         alt_output: &str,
                         extra_identity: &[&str]|
     -> Settings {
        let mut s = settings(1);
        s.decisions = vec![DECISIONS.into(), DECISIONS_B.into()];
        s.identity = vec![IDENTITIES.into(), MAPS.into(), MAPS_B.into()];
        for g in extra_identity {
            s.identity.push((*g).into());
        }
        s.projections = vec![OUTPUT.into(), MAP.into(), MAP_B.into()];
        let mut alt = s.matching_policies.get("people").unwrap().clone();
        let mp = s.matching_policies.get_mut("people").unwrap();
        mp.decisions = decisions_graph.into();
        mp.maps = maps_graph.into();
        mp.output = map_output.into();
        alt.decisions = DECISIONS_B.into();
        alt.maps = MAPS_B.into();
        alt.output = alt_output.into();
        s.matching_policies.insert("alt-people".to_string(), alt);
        s
    };

    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    evidence::configure(
        &ds,
        &make_settings(DECISIONS, MAPS, MAP, MAP_B, &[DETACHED_ID]),
        &Control::none(),
    )
    .unwrap();

    let principal = iri("urn:x-sparkles:principal:alice");
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));
    let write_all = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::unrestricted(),
    );

    let prop = execute_propose(
        None,
        &ds,
        &ds,
        &EvidenceInput {
            identities: vec![IdentityInput {
                version: RecordVersion::V1,
                key: key("id-fallback"),
                occurrence_key: key("id-fallback-occ"),
                entities: vec![iri("urn:person:a"), iri("urn:person:b")],
                relation: IdentityRelation::PossibleMatch,
                preferred: Some(iri("urn:person:a")),
                attributed_author: iri("urn:matcher"),
                method: Some(MethodRef {
                    method: iri("urn:method:names"),
                    version: key("1"),
                }),
            }],
            ..Default::default()
        },
        &write_all,
        None,
        None,
        Some(iri(IDENTITIES)),
        None,
        &mut read_all,
    )
    .expect("identity proposal");
    let id_rec = prop
        .payload
        .records
        .iter()
        .find(|r| r.key == "id-fallback")
        .unwrap()
        .clone();
    let decision = DecisionInput {
        key: "d-match-fallback".into(),
        target: id_rec.iri.clone(),
        target_digest: id_rec.digest,
        disposition: Disposition::Accepted,
        supersedes: None,
    };

    let mut first_req = write_all.clone();
    first_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    first_req.precondition.expected_policy = Some(PolicyTarget::versioned("people", 1));
    first_req.precondition.idempotency_key = Some("match-fallback-edge-key".into());
    let first = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&decision),
        &first_req,
        &mut read_all,
    )
    .expect("initial matching review");
    let op_iri = first.operation.as_str().to_string();
    assert!(first.payload.map_revision.is_some());

    // Move MatchingPolicy::maps from MAPS to MAPS_B while keeping MAPS protected.
    evidence::configure(
        &ds,
        &make_settings(DECISIONS_B, MAPS_B, MAP_B, MAP, &[DETACHED_ID]),
        &Control::none(),
    )
    .unwrap();

    // 1. Detach unrelated identity graph DETACHED_ID and write an unauthenticated
    // ResolutionMap candidate referencing `op_iri` into it. Fallback search must skip
    // detached graphs and still return the authenticated map_revision from protected MAPS.
    evidence::detach(&ds, DETACHED_ID).expect("detach unrelated identity graph");
    ds.update(&format!(
        "INSERT DATA {{ GRAPH <{DETACHED_ID}> {{ \
            <urn:map:detached-junk> a <{EV_RES_MAP}> ; \
                <{EV_RECEIPT}> <{op_iri}> ; \
                <{PROV_GENERATED_BY}> <{op_iri}> . \
        }} }}"
    ))
    .expect("plant candidate in detached graph");

    let make_req = |ds: &Dataset, grants: ActiveGrants| {
        let mut req = WriteContractRequest::new(principal.clone(), BranchPin::main(), grants);
        req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
        req.precondition.expected_policy = Some(PolicyTarget::versioned("people", 1));
        req.precondition.idempotency_key = Some("match-fallback-edge-key".into());
        req
    };

    let replayed = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&decision),
        &make_req(&ds, ActiveGrants::unrestricted()),
        &mut read_all,
    )
    .expect("unrelated detached identity graph must not block authentic fallback replay");
    assert!(replayed.replayed);
    assert_eq!(replayed.payload.map_revision, first.payload.map_revision);

    // 2. Plant > MAX_DECISIONS (1005) non-map decoy triples sharing `ev:availabilityReceipt`
    // plus an unauthenticated ResolutionMap candidate `<urn:z-map:hidden-conflict>` into
    // MAPS_C before registering and protecting MAPS_C in settings.identity.
    let mut insert = format!("INSERT DATA {{ GRAPH <{MAPS_C}> {{ ");
    for i in 0..1005 {
        insert.push_str(&format!("<urn:decoy:{i:04}> <{EV_RECEIPT}> <{op_iri}> . "));
    }
    insert.push_str(&format!(
        "<urn:z-map:hidden-conflict> a <{EV_RES_MAP}> ; \
            <{EV_RECEIPT}> <{op_iri}> ; \
            <{PROV_GENERATED_BY}> <{op_iri}> . \
        }} }}"
    ));
    ds.update(&insert)
        .expect("plant decoys and unauthenticated map candidate into MAPS_C");

    evidence::configure(
        &ds,
        &make_settings(DECISIONS_B, MAPS_B, MAP_B, MAP, &[DETACHED_ID, MAPS_C]),
        &Control::none(),
    )
    .unwrap();
    // `evidence::configure` re-protects listed graphs; keep DETACHED_ID detached so only
    // MAPS_C carries the protected unauthenticated candidate for step 2.
    evidence::detach(&ds, DETACHED_ID).expect("keep DETACHED_ID detached");

    // 2a. With publication association masked on readable protected MAPS_C (while rdf:type
    // stays visible), replay must return uniform Error::Invalid and MUST NOT disclose
    // `<urn:z-map:hidden-conflict>` via an ImmutableRecordConflict error, independently on
    // the branch read grant and write grant.
    let mask_maps_c = |name: &str, predicates: &[&str]| -> Arc<GraphAccess> {
        Arc::new(GraphAccess::with_triples(
            Graphs::All,
            Graphs::All,
            TripleRules {
                rules: vec![Rule {
                    protection: Arc::new(Protection {
                        name: name.into(),
                        predicates: Some(predicates.iter().map(|p| (*p).to_string()).collect()),
                        classes: None,
                        subclasses: false,
                        graphs: Some(Graphs::Only(GraphRule::new([MAPS_C], &[]))),
                        pattern: None,
                        prefixes: BTreeMap::new(),
                        hide_inferences: false,
                    }),
                    read: Graphs::none(),
                    write: Graphs::All,
                }],
                caller: Caller::default(),
                limits: Limits::default(),
            },
        ))
    };

    for (label, predicates) in [
        ("receipt-only", &[EV_RECEIPT][..]),
        ("was-generated-by-only", &[PROV_GENERATED_BY][..]),
    ] {
        let masked_grant = mask_maps_c(label, predicates);

        let mut read_masked = |_: &Dataset, _: &str| Some(masked_grant.clone());
        let err = execute_review(
            None,
            &ds,
            &ds,
            std::slice::from_ref(&decision),
            &make_req(&ds, ActiveGrants::unrestricted()),
            &mut read_masked,
        )
        .unwrap_err();
        assert!(
            matches!(err, Error::Invalid(_)),
            "masked unauthenticated map candidate ({label}, read grant) must return uniform Invalid, got {err:?}"
        );
        assert!(
            !err.to_string().contains("hidden-conflict"),
            "masked unauthenticated candidate error must not disclose revision IRI: {err:?}"
        );

        let err = execute_review(
            None,
            &ds,
            &ds,
            std::slice::from_ref(&decision),
            &make_req(
                &ds,
                ActiveGrants::read_write(
                    Some("user:masked-writer".into()),
                    masked_grant.clone(),
                    None,
                    None,
                ),
            ),
            &mut read_all,
        )
        .unwrap_err();
        assert!(
            matches!(err, Error::Invalid(_)),
            "masked unauthenticated map candidate ({label}, write grant) must return uniform Invalid, got {err:?}"
        );
        assert!(
            !err.to_string().contains("hidden-conflict"),
            "masked unauthenticated candidate error must not disclose revision IRI: {err:?}"
        );
    }

    // 2b. With unrestricted access, the 1005 non-map decoys must NOT truncate the map scan:
    // the conflicting unauthenticated candidate `<urn:z-map:hidden-conflict>` is found and
    // fails closed with ImmutableRecordConflict.
    let err = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&decision),
        &make_req(&ds, ActiveGrants::unrestricted()),
        &mut read_all,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            Error::Managed(ref m) if m.kind == ManagedErrorKind::ImmutableRecordConflict
        ),
        "conflicting map candidate behind 1005 decoys must fail closed with ImmutableRecordConflict, got {err:?}"
    );

    // 3. Remove MAPS_C from settings, detach the ORIGINAL MAPS graph, AND remove MAPS
    // from `settings.identity` (leaving every remaining identity graph protected). The
    // retry reaches the map verifier via the authenticated DECISIONS operation copy and
    // must still fail closed rather than silently dropping `map_revision` to None.
    evidence::detach(&ds, MAPS_C).expect("detach MAPS_C");
    evidence::configure(
        &ds,
        &make_settings(DECISIONS_B, MAPS_B, MAP_B, MAP, &[]),
        &Control::none(),
    )
    .unwrap();
    evidence::detach(&ds, MAPS).expect("detach original MAPS");
    let mut without_orig_maps = make_settings(DECISIONS_B, MAPS_B, MAP_B, MAP, &[]);
    without_orig_maps.identity.retain(|g| g != MAPS);
    evidence::configure(&ds, &without_orig_maps, &Control::none()).unwrap();

    let err = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&decision),
        &make_req(&ds, ActiveGrants::unrestricted()),
        &mut read_all,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            Error::Managed(ref m)
                if m.kind == ManagedErrorKind::ImmutableRecordConflict
                    && m.message.contains("map revision")
        ),
        "removing detached original MAPS from settings.identity must fail closed in map verifier, got {err:?}"
    );
}

#[test]
fn fallback_matching_rejection_replay_preserves_none_map_with_unrelated_detached_graph() {
    const UNUSED_ID: &str = "urn:ev:unused-identity";

    let mut s = settings(1);
    s.identity = vec![IDENTITIES.into(), MAPS.into(), UNUSED_ID.into()];

    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    evidence::configure(&ds, &s, &Control::none()).unwrap();

    let principal = iri("urn:x-sparkles:principal:alice");
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));
    let write_all = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::unrestricted(),
    );

    let prop = execute_propose(
        None,
        &ds,
        &ds,
        &EvidenceInput {
            identities: vec![IdentityInput {
                version: RecordVersion::V1,
                key: key("id-reject-none"),
                occurrence_key: key("id-reject-none-occ"),
                entities: vec![iri("urn:person:r1"), iri("urn:person:r2")],
                relation: IdentityRelation::PossibleMatch,
                preferred: Some(iri("urn:person:r1")),
                attributed_author: iri("urn:matcher"),
                method: Some(MethodRef {
                    method: iri("urn:method:names"),
                    version: key("1"),
                }),
            }],
            ..Default::default()
        },
        &write_all,
        None,
        None,
        Some(iri(IDENTITIES)),
        None,
        &mut read_all,
    )
    .expect("identity proposal");
    let id_rec = prop
        .payload
        .records
        .iter()
        .find(|r| r.key == "id-reject-none")
        .unwrap()
        .clone();
    let rejection = DecisionInput {
        key: "d-match-reject".into(),
        target: id_rec.iri.clone(),
        target_digest: id_rec.digest,
        disposition: Disposition::Rejected,
        supersedes: None,
    };

    let mut first_req = write_all.clone();
    first_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    first_req.precondition.expected_policy = Some(PolicyTarget::versioned("people", 1));
    first_req.precondition.idempotency_key = Some("match-reject-none-key".into());
    let first = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&rejection),
        &first_req,
        &mut read_all,
    )
    .expect("initial rejecting matching review");
    assert!(
        first.payload.map_revision.is_none(),
        "a non-superseding rejection publishes no map revision"
    );

    // Detach the unused identity graph while leaving it listed in `settings.identity`.
    // On inactive-history fallback, retrying the rejection must preserve `map_revision: None`.
    evidence::detach(&ds, UNUSED_ID).expect("detach unused identity graph");

    let mut retry_req = write_all.clone();
    retry_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    retry_req.precondition.expected_policy = Some(PolicyTarget::versioned("people", 1));
    retry_req.precondition.idempotency_key = Some("match-reject-none-key".into());
    let replayed = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&rejection),
        &retry_req,
        &mut read_all,
    )
    .expect("unrelated detached identity graph must not block rejection replay with no map");
    assert!(replayed.replayed);
    assert_eq!(replayed.coordinates.commit, first.coordinates.commit);
    assert!(replayed.payload.map_revision.is_none());
    assert!(replayed.policy.is_none());

    // Publish a second keyed rejection superseding the first rejection (also publishes
    // no map revision). Then place an unrelated triple whose subject is the first
    // decision IRI into an unrelated graph outside the policy boundary, add and protect
    // that graph as an identity-role graph, and verify retrying the second review still
    // succeeds with `map_revision: None` both while protected and after detaching it.
    let first_decision_iri = first.payload.decisions[0].iri.clone();
    let second_rejection = DecisionInput {
        key: "d-match-reject-2".into(),
        target: id_rec.iri,
        target_digest: id_rec.digest,
        disposition: Disposition::Rejected,
        supersedes: Some(first_decision_iri.clone()),
    };
    let mut second_req = write_all.clone();
    second_req.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    second_req.precondition.expected_policy = Some(PolicyTarget::versioned("people", 1));
    second_req.precondition.idempotency_key = Some("match-reject-supersede-key".into());
    let second = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&second_rejection),
        &second_req,
        &mut read_all,
    )
    .expect("second superseding rejecting matching review");
    assert!(
        second.payload.map_revision.is_none(),
        "superseding a rejection with a rejection publishes no map revision"
    );

    const UNRELATED_ID: &str = "urn:ev:unrelated-subject-graph";
    ds.update(&format!(
        "INSERT DATA {{ GRAPH <{UNRELATED_ID}> {{ <{}> <urn:note> \"unrelated\" . }} }}",
        first_decision_iri.as_str()
    ))
    .expect("insert unrelated triple mentioning first decision");
    let mut s_with_unrelated = settings(1);
    s_with_unrelated.identity = vec![
        IDENTITIES.into(),
        MAPS.into(),
        UNUSED_ID.into(),
        UNRELATED_ID.into(),
    ];
    evidence::configure(&ds, &s_with_unrelated, &Control::none()).unwrap();

    // 1. Unrelated graph registered and protected as an identity-role graph.
    let mut retry_second = write_all.clone();
    retry_second.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    retry_second.precondition.expected_policy = Some(PolicyTarget::versioned("people", 1));
    retry_second.precondition.idempotency_key = Some("match-reject-supersede-key".into());
    let replayed_second = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&second_rejection),
        &retry_second,
        &mut read_all,
    )
    .expect("protected unrelated graph mentioning superseded rejection must not block replay");
    assert!(replayed_second.replayed);
    assert_eq!(
        replayed_second.coordinates.commit,
        second.coordinates.commit
    );
    assert!(replayed_second.payload.map_revision.is_none());
    assert!(replayed_second.policy.is_none());

    // 2. Same unrelated graph detached while remaining listed in `settings.identity`.
    evidence::detach(&ds, UNRELATED_ID).expect("detach unrelated subject graph");
    let mut retry_second_detached = write_all;
    retry_second_detached.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    retry_second_detached.precondition.expected_policy = Some(PolicyTarget::versioned("people", 1));
    retry_second_detached.precondition.idempotency_key = Some("match-reject-supersede-key".into());
    let replayed_second_detached = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&second_rejection),
        &retry_second_detached,
        &mut read_all,
    )
    .expect("detached unrelated graph mentioning superseded rejection must not block replay");
    assert!(replayed_second_detached.replayed);
    assert_eq!(
        replayed_second_detached.coordinates.commit,
        second.coordinates.commit
    );
    assert!(replayed_second_detached.payload.map_revision.is_none());
    assert!(replayed_second_detached.policy.is_none());
}

#[test]
fn early_policy_checks_validate_stale_bounds_and_evaluate_undecided_guards_at_head() {
    struct CommitAwareGuard {
        allow_commit: u64,
        graph: &'static str,
    }

    impl GuardDecision for CommitAwareGuard {
        fn exempt(&self, snap: &Arc<Snapshot>) -> Vec<String> {
            if snap.commit == self.allow_commit {
                vec![self.graph.into()]
            } else {
                Vec::new()
            }
        }

        fn exempt_controlled(
            &self,
            snap: &sparkles::access::GuardSnapshot<'_>,
            preparation: &Preparation,
        ) -> sparkles::Result<sparkles::access::Exemptions> {
            let mut out = sparkles::access::Exemptions::new(preparation)?;
            if snap.commit() == self.allow_commit {
                out.push(self.graph)?;
            }
            Ok(out)
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    evidence::configure(&ds, &settings(1), &Control::none()).unwrap();

    let principal = iri("urn:x-sparkles:principal:alice");
    let mut read_all = |_: &Dataset, _: &str| Some(Arc::new(GraphAccess::all()));
    let write_all = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::unrestricted(),
    );

    // Propose one claim and one identity proposal, and perform initial reviews under
    // ordinary policy "main" v1 and matching policy "people" v1.
    let prop_claim = execute_propose(
        None,
        &ds,
        &ds,
        &claim_batch("src-early", "occ-early", None),
        &write_all,
        None,
        None,
        None,
        None,
        &mut read_all,
    )
    .expect("claim proposal");
    let claim_rec = prop_claim
        .payload
        .records
        .iter()
        .find(|r| r.key == "claim")
        .unwrap()
        .clone();
    let claim_decision = DecisionInput {
        key: "d-early-claim".into(),
        target: claim_rec.iri.clone(),
        target_digest: claim_rec.digest,
        disposition: Disposition::Accepted,
        supersedes: None,
    };

    let mut req_claim = write_all.clone();
    req_claim.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    req_claim.precondition.expected_policy = Some(PolicyTarget::versioned("main", 1));
    req_claim.precondition.idempotency_key = Some("early-claim-key".into());
    let first_claim = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&claim_decision),
        &req_claim,
        &mut read_all,
    )
    .expect("initial claim review");

    let prop_id = execute_propose(
        None,
        &ds,
        &ds,
        &EvidenceInput {
            identities: vec![IdentityInput {
                version: RecordVersion::V1,
                key: key("id-early"),
                occurrence_key: key("id-early-occ"),
                entities: vec![iri("urn:person:e1"), iri("urn:person:e2")],
                relation: IdentityRelation::PossibleMatch,
                preferred: Some(iri("urn:person:e1")),
                attributed_author: iri("urn:matcher"),
                method: Some(MethodRef {
                    method: iri("urn:method:names"),
                    version: key("1"),
                }),
            }],
            ..Default::default()
        },
        &write_all,
        None,
        None,
        Some(iri(IDENTITIES)),
        None,
        &mut read_all,
    )
    .expect("identity proposal");
    let id_rec = prop_id
        .payload
        .records
        .iter()
        .find(|r| r.key == "id-early")
        .unwrap()
        .clone();
    let match_decision = DecisionInput {
        key: "d-early-match".into(),
        target: id_rec.iri.clone(),
        target_digest: id_rec.digest,
        disposition: Disposition::Accepted,
        supersedes: None,
    };

    let mut req_match = write_all.clone();
    req_match.precondition.head = HeadPrecondition::at(ds.store().head_commit().seq);
    req_match.precondition.expected_policy = Some(PolicyTarget::versioned("people", 1));
    req_match.precondition.idempotency_key = Some("early-match-key".into());
    let first_match = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&match_decision),
        &req_match,
        &mut read_all,
    )
    .expect("initial matching review");

    let snap_at_v1 = ds.store().snapshot();
    let c1 = snap_at_v1.commit;
    let all_graphs = [
        SOURCES, CLAIMS, IDENTITIES, DECISIONS, SUPPORTS, OUTPUT, MAPS, MAP,
    ];

    // Part A: Undecided graph-only guard on a CURRENT required graph whose exemption holds
    // at `head` (`c1`). Raw `GraphAccess::readable` returns false while undecided, yet
    // both ordinary and matching retries must evaluate the guard at `head` and succeed.
    let guard_decisions = Decider(Arc::new(CommitAwareGuard {
        allow_commit: c1,
        graph: DECISIONS,
    }));
    let undecided_decisions = Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new(all_graphs, &[]))
            .guarded_by(DECISIONS, guard_decisions.clone()),
        Graphs::Only(GraphRule::new(all_graphs, &[])).guarded_by(DECISIONS, guard_decisions),
    ));
    assert!(
        !undecided_decisions.readable(Some(&oxrdf::Term::NamedNode(iri(DECISIONS)))),
        "raw readable() must treat undecided guard as denied before binding to head"
    );

    let mut read_undecided_dec = |_: &Dataset, _: &str| Some(undecided_decisions.clone());
    let mut replay_claim_req = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::read_write(
            Some("user:guarded-claim".into()),
            undecided_decisions.clone(),
            None,
            None,
        ),
    );
    replay_claim_req.precondition.head = HeadPrecondition::at(c1);
    replay_claim_req.precondition.expected_policy = Some(PolicyTarget::versioned("main", 1));
    replay_claim_req.precondition.idempotency_key = Some("early-claim-key".into());
    let replayed_claim = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&claim_decision),
        &replay_claim_req,
        &mut read_undecided_dec,
    )
    .expect("undecided guard holding at head must allow ordinary review replay");
    assert!(replayed_claim.replayed);
    assert_eq!(
        replayed_claim.coordinates.commit,
        first_claim.coordinates.commit
    );

    let guard_maps = Decider(Arc::new(CommitAwareGuard {
        allow_commit: c1,
        graph: MAPS,
    }));
    let undecided_maps = Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new(all_graphs, &[])).guarded_by(MAPS, guard_maps.clone()),
        Graphs::Only(GraphRule::new(all_graphs, &[])).guarded_by(MAPS, guard_maps),
    ));
    assert!(
        !undecided_maps.readable(Some(&oxrdf::Term::NamedNode(iri(MAPS)))),
        "raw readable() must treat undecided guard as denied before binding to head"
    );

    let mut read_undecided_maps = |_: &Dataset, _: &str| Some(undecided_maps.clone());
    let mut replay_match_req = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::read_write(
            Some("user:guarded-match".into()),
            undecided_maps.clone(),
            None,
            None,
        ),
    );
    replay_match_req.precondition.head = HeadPrecondition::at(c1);
    replay_match_req.precondition.expected_policy = Some(PolicyTarget::versioned("people", 1));
    replay_match_req.precondition.idempotency_key = Some("early-match-key".into());
    let replayed_match = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&match_decision),
        &replay_match_req,
        &mut read_undecided_maps,
    )
    .expect("undecided guard holding at head must allow matching review replay");
    assert!(replayed_match.replayed);
    assert_eq!(
        replayed_match.payload.map_revision,
        first_match.payload.map_revision
    );

    // Part B: Stale graph-only bound exemption on a CURRENT required graph must refuse
    // before disclosing PolicyChanged (current version = 2) for both ordinary and matching
    // policies, independently on the branch read grant and the write grant.
    let stale_decisions = undecided_decisions.bound(&snap_at_v1);
    let stale_maps = undecided_maps.bound(&snap_at_v1);
    assert!(stale_decisions.readable(Some(&oxrdf::Term::NamedNode(iri(DECISIONS)))));
    assert!(stale_maps.readable(Some(&oxrdf::Term::NamedNode(iri(MAPS)))));

    let mut v2 = settings(2);
    v2.matching_policies.get_mut("people").unwrap().version = 2;
    evidence::configure(&ds, &v2, &Control::none()).unwrap();
    ds.update("INSERT DATA { <urn:early:advance> <urn:p> \"2\" }")
        .unwrap();
    let c2 = ds.store().head_commit().seq;
    assert!(c2 > c1);

    // Ordinary policy "main" (current version = 2, requested version = 1):
    let mut req_v1_claim = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::unrestricted(),
    );
    req_v1_claim.precondition.head = HeadPrecondition::at(c2);
    req_v1_claim.precondition.expected_policy = Some(PolicyTarget::versioned("main", 1));
    req_v1_claim.precondition.idempotency_key = Some("early-claim-key".into());

    let mut read_stale_dec = |_: &Dataset, _: &str| Some(stale_decisions.clone());
    let err = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&claim_decision),
        &req_v1_claim,
        &mut read_stale_dec,
    )
    .unwrap_err();
    assert!(
        matches!(err, Error::Invalid(_)),
        "stale exemption on current review graph (read grant) must refuse before PolicyChanged, got {err:?}"
    );
    assert!(
        !err.to_string().contains("version 2"),
        "stale exemption error must not disclose current policy version: {err:?}"
    );

    let mut req_v1_claim_write = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::read_write(
            Some("user:stale-claim-write".into()),
            stale_decisions.clone(),
            None,
            None,
        ),
    );
    req_v1_claim_write.precondition.head = HeadPrecondition::at(c2);
    req_v1_claim_write.precondition.expected_policy = Some(PolicyTarget::versioned("main", 1));
    req_v1_claim_write.precondition.idempotency_key = Some("early-claim-key".into());
    let err = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&claim_decision),
        &req_v1_claim_write,
        &mut read_all,
    )
    .unwrap_err();
    assert!(
        matches!(err, Error::Invalid(_)),
        "stale exemption on current review graph (write grant) must refuse before PolicyChanged, got {err:?}"
    );
    assert!(
        !err.to_string().contains("version 2"),
        "stale exemption error must not disclose current policy version: {err:?}"
    );

    // Matching policy "people" (current version = 2, requested version = 1):
    let mut req_v1_match = WriteContractRequest::new(
        principal.clone(),
        BranchPin::main(),
        ActiveGrants::unrestricted(),
    );
    req_v1_match.precondition.head = HeadPrecondition::at(c2);
    req_v1_match.precondition.expected_policy = Some(PolicyTarget::versioned("people", 1));
    req_v1_match.precondition.idempotency_key = Some("early-match-key".into());

    let mut read_stale_maps = |_: &Dataset, _: &str| Some(stale_maps.clone());
    let err = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&match_decision),
        &req_v1_match,
        &mut read_stale_maps,
    )
    .unwrap_err();
    assert!(
        matches!(err, Error::Invalid(_)),
        "stale exemption on current matching graph (read grant) must refuse before PolicyChanged, got {err:?}"
    );
    assert!(
        !err.to_string().contains("version 2"),
        "stale exemption error must not disclose current matching version: {err:?}"
    );

    let mut req_v1_match_write = WriteContractRequest::new(
        principal,
        BranchPin::main(),
        ActiveGrants::read_write(
            Some("user:stale-match-write".into()),
            stale_maps.clone(),
            None,
            None,
        ),
    );
    req_v1_match_write.precondition.head = HeadPrecondition::at(c2);
    req_v1_match_write.precondition.expected_policy = Some(PolicyTarget::versioned("people", 1));
    req_v1_match_write.precondition.idempotency_key = Some("early-match-key".into());
    let err = execute_review(
        None,
        &ds,
        &ds,
        std::slice::from_ref(&match_decision),
        &req_v1_match_write,
        &mut read_all,
    )
    .unwrap_err();
    assert!(
        matches!(err, Error::Invalid(_)),
        "stale exemption on current matching graph (write grant) must refuse before PolicyChanged, got {err:?}"
    );
    assert!(
        !err.to_string().contains("version 2"),
        "stale exemption error must not disclose current matching version: {err:?}"
    );
}

#[test]
fn cloned_physical_fallback_view_retains_historical_snapshot_credit_after_contract_drop() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();

    // Commit 1: write enough quads that a privately materialized historical WAL replay
    // carries a clearly measurable retained delta charge on the ledger.
    let mut insert = String::from("INSERT DATA { ");
    for i in 0..80 {
        insert.push_str(&format!("<urn:s:{i}> <urn:p> \"val-{i}\" . "));
    }
    insert.push('}');
    ds.update(&insert).unwrap();
    let hist_commit = ds.store().head_commit().seq;

    // Commit 2: advance head so `At::Commit(hist_commit)` privately materializes the
    // historical state rather than reusing the shared live head snapshot.
    ds.update("INSERT DATA { <urn:later> <urn:p> \"after\" . }")
        .unwrap();

    let head_req = ReadContractRequest {
        allow_unactivated_fallback: true,
        ..Default::default()
    };
    let head_prepared = prepare_read_contract(&ds, &ds, &head_req).expect("head fallback");
    let head_used = head_prepared.preparation().used();
    drop(head_prepared);

    let mut hist_req = ReadContractRequest::new(
        StatePin::at_commit(BranchPin::main(), hist_commit),
        ActiveGrants::read_only(None, Arc::new(GraphAccess::all()), None, Some(16 << 20)),
    );
    hist_req.allow_unactivated_fallback = true;
    hist_req.preparation_bytes = 16 << 20;

    let prepared = prepare_read_contract(&ds, &ds, &hist_req).expect("historical fallback");
    let prep = prepared.preparation().clone();
    let used_while_contract_alive = prep.used();
    assert!(
        used_while_contract_alive > head_used + 32 * 1024,
        "privately materialized historical fallback snapshot ({used_while_contract_alive} B) must charge substantially more than live head ({head_used} B)"
    );

    // Clone the public PreparedView, then drop the PreparedReadContract. The core
    // PreparedView owner must keep the full snapshot selection + view charge alive
    // until the final cloned handle drops.
    let cloned_view = prepared.prepared_view().clone();
    drop(prepared);
    assert_eq!(
        prep.used(),
        used_while_contract_alive,
        "dropping PreparedReadContract while a cloned PreparedView survives must retain the full historical snapshot charge"
    );

    let empty_prep_used = Preparation::new(Control::none(), 16 << 20).unwrap().used();
    drop(cloned_view);
    assert_eq!(
        prep.used(),
        empty_prep_used,
        "dropping the final cloned PreparedView must release all snapshot and view credits back to the bare Preparation header"
    );
}
