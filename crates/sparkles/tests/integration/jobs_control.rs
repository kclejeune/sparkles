//! The job ledger lies in the dataset's control keyspace, outside the RDF dataset (spec
//! C26 §2.1 and §2.3). A15: control-only and control-carrying transactions that
//! interleave with ordinary commits leave history, the change feed, commit numbers and
//! counts, export, a compaction and a branch's base as a store given only the business
//! writes has them.

use oxrdf::{GraphName, Literal, NamedNode, Quad};
use sparkles::Dataset;
use sparkles::commit::CommitRange;
use sparkles::jobs::{Caller, Definition, Publication, Settings, Submission};

const G: &str = "urn:g";

fn enable(ds: &Dataset) {
    let mut s = Settings {
        enabled: true,
        ..Default::default()
    };
    s.definitions
        .insert("collect".into(), Definition::quads(vec![G.into()]));
    ds.jobs().configure(&s).unwrap();
}

fn quad(k: u32) -> Quad {
    Quad::new(
        NamedNode::new_unchecked(format!("urn:s{k}")),
        NamedNode::new_unchecked("urn:p"),
        Literal::new_simple_literal(format!("v{k}")),
        GraphName::NamedNode(NamedNode::new_unchecked(G)),
    )
}

fn business(ds: &Dataset, k: u32) {
    ds.update(&format!(
        "INSERT DATA {{ GRAPH <{G}> {{ <urn:b{k}> <urn:p> {k} }} }}"
    ))
    .unwrap();
}

/// The business writes, with a job's transitions between them on `jobs`.
fn workload(ds: &Dataset, jobs: bool) {
    let admin = Caller::admin(NamedNode::new_unchecked("urn:x-sparkles:principal:ops"));
    let w = Caller::user(NamedNode::new_unchecked("urn:x-sparkles:principal:w"));
    business(ds, 1);
    if jobs {
        enable(ds);
        for k in 0..3 {
            ds.jobs()
                .submit(
                    &Submission::new("collect", serde_json::json!({ "k": k }), &format!("k{k}")),
                    &admin,
                )
                .unwrap();
        }
    }
    business(ds, 2);
    if jobs {
        let c = ds.jobs().claim(&[], &w).unwrap().unwrap();
        ds.jobs().renew(c.run, &c.token, None, None, &w).unwrap();
        let mut p = Publication::new(uuid::Uuid::new_v4());
        p.insert.push(quad(1));
        ds.jobs().publish(c.run, &c.token, &p, &w).unwrap();
        // a publication with no quads makes no commit
        let c = ds.jobs().claim(&[], &w).unwrap().unwrap();
        let p = Publication::new(uuid::Uuid::new_v4());
        ds.jobs().publish(c.run, &c.token, &p, &w).unwrap();
        let c = ds.jobs().claim(&[], &w).unwrap().unwrap();
        ds.jobs().cancel(c.run, &admin).unwrap();
    } else {
        ds.update(&format!(
            "INSERT DATA {{ GRAPH <{G}> {{ <urn:s1> <urn:p> \"v1\" }} }}"
        ))
        .unwrap();
    }
    business(ds, 3);
}

/// The change feed's commits and counts, `None` when a compaction made its start
/// unreconstructable.
type Feed = Option<Vec<(u64, u64, u64)>>;

/// Each commit's number and counts, the change feed and the sorted export.
type Observed = (Vec<(u64, u64, u64, u64)>, Feed, Vec<String>);

/// What A15 compares: each commit's number, kind and counts, the change feed's counts
/// and the dataset's export.
fn observed(ds: &Dataset) -> Observed {
    let mut commits: Vec<_> = ds
        .history()
        .commits(CommitRange::Latest, 1000)
        .commits
        .iter()
        .map(|c| (c.seq, c.inserted, c.deleted, c.quads))
        .collect();
    commits.sort();
    let changes = ds.history().changes(0, &Default::default()).ok().map(|f| {
        f.commits
            .iter()
            .map(|c| (c.commit.seq, c.added, c.removed))
            .collect()
    });
    let mut out = Vec::new();
    ds.dump(&mut out, oxrdfio::RdfFormat::NQuads).unwrap();
    let mut lines: Vec<String> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    lines.sort();
    (commits, changes, lines)
}

#[test]
fn a15_control_transactions_leave_every_business_surface_unchanged() {
    let (with, without) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let a = Dataset::open(with.path()).unwrap();
    let b = Dataset::open(without.path()).unwrap();
    workload(&a, true);
    workload(&b, false);
    assert!(observed(&a).1.is_some());
    assert_eq!(observed(&a), observed(&b));
    assert_eq!(a.store().head_commit().seq, b.store().head_commit().seq);
    // a compaction and a reopen keep them equal
    a.compact().unwrap();
    b.compact().unwrap();
    assert_eq!(observed(&a), observed(&b));
    drop((a, b));
    let a = Dataset::open(with.path()).unwrap();
    let b = Dataset::open(without.path()).unwrap();
    assert_eq!(observed(&a), observed(&b));
    // a branch's base holds the business quads alone
    for ds in [&a, &b] {
        ds.create_branch("side", &Default::default()).unwrap();
    }
    assert_eq!(
        observed(&a.branch("side").unwrap()).2,
        observed(&b.branch("side").unwrap()).2
    );
    // the ledger is still there for its typed inspection
    let runs = a
        .jobs()
        .list(
            &Default::default(),
            &Caller::admin(NamedNode::new_unchecked("urn:x")),
        )
        .unwrap();
    assert_eq!(runs.len(), 3);
}

mod analysis {
    use super::*;
    use sparkles::jobs::analysis::{Conclusion, Executor, Freshness, Plan};
    use sparkles::jobs::{Claimed, Jobs};
    use sparkles::task::Control;
    use uuid::Uuid;

    fn owner() -> Caller {
        Caller::admin(NamedNode::new_unchecked("urn:analyst"))
    }

    fn configure(ds: &Dataset) {
        let mut settings = Settings {
            enabled: true,
            ..Default::default()
        };
        settings.definitions.insert(
            "inventory".into(),
            Definition::analysis("urn:analyst".into(), vec![G.into()]),
        );
        ds.jobs().configure(&settings).unwrap();
    }

    fn plan() -> Plan {
        Plan {
            executor: Executor::Count {
                predicate: Some("urn:p".into()),
            },
            automatic: true,
            valid_for_ms: None,
            destination: None,
        }
    }

    fn claim(jobs: &Jobs, key: &str) -> Claimed {
        let submitted = jobs
            .submit_analysis("inventory", &plan(), key, &owner())
            .unwrap();
        let claim = jobs.claim(&[], &owner()).unwrap().unwrap();
        assert_eq!(claim.run, submitted.run);
        claim
    }

    #[test]
    fn generic_inspection_requires_current_unrestricted_analysis_ownership() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        configure(&ds);
        let jobs = ds.jobs();
        let c = claim(&jobs, "private");
        let prepared = jobs
            .compute_analysis(&c, &owner(), &Control::none())
            .unwrap();
        let operation = Uuid::new_v4();
        jobs.publish_analysis(&c, operation, &prepared, &owner())
            .unwrap();
        let check = |who: &Caller, visible| {
            assert_eq!(jobs.get(c.run, who).unwrap().is_some(), visible);
            assert_eq!(jobs.payload(c.run, who).unwrap().is_some(), visible);
            assert_eq!(jobs.analysis_status(c.run, who).unwrap().is_some(), visible);
            assert_eq!(
                jobs.list(&Default::default(), who).unwrap().len(),
                usize::from(visible)
            );
        };
        check(&owner(), true);
        let other = Caller::admin(NamedNode::new_unchecked("urn:other"));
        check(&other, false);
        check(&Caller::user(owner().principal), false);
        let mut restricted = owner();
        restricted.read = crate::common::evidence::read_graphs_write_all(&[G]);
        check(&restricted, false);
        let mut settings = jobs.settings().unwrap().settings;
        settings.definitions.insert(
            "inventory".into(),
            Definition::analysis("urn:other".into(), vec![G.into()]),
        );
        jobs.configure(&settings).unwrap();
        assert!(
            jobs.publish_analysis(&c, operation, &prepared, &owner())
                .is_err()
        );
        check(&owner(), false);
        check(&other, false);
    }

    #[test]
    fn cancellation_outlives_private_analysis_inspection_rights() {
        let other = Caller::admin(NamedNode::new_unchecked("urn:other"));
        let mut restricted = owner();
        restricted.read = crate::common::evidence::read_graphs_write_all(&[G]);
        // The new administrator can cancel after reassignment or removal.
        // The original submitter can still cancel after losing privileges.
        for (definition_owner, caller) in [
            (Some(other.clone()), other.clone()),
            (None, other),
            (Some(owner()), Caller::user(owner().principal)),
            (Some(owner()), restricted),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let ds = Dataset::open(dir.path()).unwrap();
            configure(&ds);
            let jobs = ds.jobs();
            let id = jobs
                .submit_analysis("inventory", &plan(), "private", &owner())
                .unwrap()
                .run;
            let mut settings = jobs.settings().unwrap().settings;
            settings.definitions.clear();
            if let Some(principal) = &definition_owner {
                settings.definitions.insert(
                    "inventory".into(),
                    Definition::analysis(principal.principal.as_str().into(), vec![G.into()]),
                );
            }
            jobs.configure(&settings).unwrap();
            let stranger = Caller::user(NamedNode::new_unchecked("urn:stranger"));
            assert!(matches!(
                jobs.cancel(id, &stranger),
                Err(sparkles::Error::NotFound(_))
            ));
            assert!(jobs.get(id, &caller).unwrap().is_none());
            assert!(jobs.payload(id, &caller).unwrap().is_none());
            assert_eq!(ds.store().source_holds().unwrap()[0].id, id);
            let receipt = jobs.cancel(id, &caller).unwrap();
            assert_eq!(
                serde_json::to_value(receipt).unwrap(),
                serde_json::json!({
                    "id": id, "state": "cancelled", "definition": "", "revision": "", "kind": "",
                    "kindVersion": 0, "principal": "", "version": 0, "attempts": 0, "generation": 0,
                    "submittedMs": 0, "submittedCommit": 0, "payloadDigest": "", "operation": Uuid::nil(),
                    "inputs": []
                })
            );
            assert!(jobs.get(id, &caller).unwrap().is_none());
            assert!(jobs.payload(id, &caller).unwrap().is_none());
            assert!(jobs.analysis_status(id, &caller).unwrap().is_none());
            assert!(ds.store().source_holds().unwrap().is_empty());
            assert!(matches!(
                jobs.cancel(id, &caller),
                Err(sparkles::Error::Conflict(_))
            ));
            settings.enabled = false;
            jobs.configure(&settings).unwrap();
            let next = definition_owner.unwrap_or_else(owner);
            settings.enabled = true;
            settings.definitions.insert(
                "inventory".into(),
                Definition::analysis(next.principal.as_str().into(), vec![G.into()]),
            );
            jobs.configure(&settings).unwrap();
            let fresh = jobs
                .submit_analysis("inventory", &plan(), "new", &next)
                .unwrap();
            assert_ne!(id, fresh.run);
            assert_eq!(ds.store().source_holds().unwrap()[0].id, fresh.run);
            let full = jobs.cancel(fresh.run, &next).unwrap();
            assert_eq!(full, jobs.get(fresh.run, &next).unwrap().unwrap());
        }
    }

    #[test]
    fn a_fenced_edit_sees_another_administrators_private_run() {
        use sparkles::jobs::SettingsFence;
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        configure(&ds);
        let jobs = ds.jobs();
        let other = Caller::admin(NamedNode::new_unchecked("urn:other"));
        let read = jobs.settings().unwrap();
        let run = jobs
            .submit_analysis("inventory", &plan(), "private", &owner())
            .unwrap()
            .run;
        // the other administrator sees no run, so only the store can refuse the edit
        assert!(jobs.list(&Default::default(), &other).unwrap().is_empty());
        let mut edited = read.settings.clone();
        edited.definitions.insert(
            "inventory".into(),
            Definition::analysis("urn:analyst".into(), vec![G.into(), "urn:more".into()]),
        );
        let fence = SettingsFence {
            revision: Some(read.revision),
            idle_analysis: Some("inventory".into()),
        };
        let refused = |fence: &SettingsFence| {
            let e = jobs.configure_when(&edited, fence).unwrap_err();
            assert!(matches!(e, sparkles::Error::Conflict(_)), "{e}");
            assert!(!e.to_string().contains(&run.to_string()), "{e}");
            assert_eq!(jobs.settings().unwrap(), read);
        };
        refused(&fence);
        let c = jobs.claim(&[], &owner()).unwrap().unwrap();
        refused(&fence);
        let prepared = jobs
            .compute_analysis(&c, &owner(), &Control::none())
            .unwrap();
        jobs.publish_analysis(&c, Uuid::new_v4(), &prepared, &owner())
            .unwrap();
        // settings derived from an earlier revision are refused as well
        refused(&SettingsFence {
            revision: Some(read.revision + 1),
            ..fence.clone()
        });
        let changed = jobs.configure_when(&edited, &fence).unwrap();
        assert_eq!(changed.settings, edited);
        assert!(jobs.configure_when(&read.settings, &fence).is_err());
    }

    #[test]
    fn a_fenced_edit_and_a_submission_never_strand_a_run() {
        use sparkles::jobs::SettingsFence;
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        configure(&ds);
        let jobs = ds.jobs();
        for round in 0..20 {
            let read = jobs.settings().unwrap();
            let mut edited = read.settings.clone();
            edited.definitions.insert(
                "inventory".into(),
                Definition::analysis("urn:analyst".into(), vec![G.into(), format!("urn:{round}")]),
            );
            let fence = SettingsFence {
                revision: Some(read.revision),
                idle_analysis: Some("inventory".into()),
            };
            let start = std::sync::Barrier::new(2);
            let (run, edit) = std::thread::scope(|s| {
                let submitting = s.spawn(|| {
                    start.wait();
                    ds.jobs()
                        .submit_analysis("inventory", &plan(), &format!("k{round}"), &owner())
                });
                start.wait();
                let edit = jobs.configure_when(&edited, &fence);
                (submitting.join().unwrap(), edit)
            });
            if let Ok(run) = run {
                let revision = &jobs.settings().unwrap().revisions["inventory"];
                let view = jobs.get(run.run, &owner()).unwrap().unwrap();
                assert_eq!(view.revision, *revision, "round {round}: {edit:?}");
                jobs.cancel(run.run, &owner()).unwrap();
            }
        }
    }

    #[test]
    fn a_fenced_submission_follows_only_the_expected_run_and_revision() {
        use sparkles::jobs::SubmissionFence;
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        configure(&ds);
        let jobs = ds.jobs();
        let revision = jobs.settings().unwrap().revisions["inventory"].clone();
        let submit = |key: &str, revision: &str, predecessor| {
            let submission =
                Submission::new("inventory", serde_json::to_value(plan()).unwrap(), key);
            let fence = SubmissionFence {
                revision: Some(revision.into()),
                predecessor,
            };
            jobs.submit_when(&submission, &owner(), true, &fence)
        };
        // no run was requested yet, so none can be the predecessor
        assert!(submit("early", &revision, Some(Uuid::new_v4())).is_err());
        let first = submit("first", &revision, None).unwrap().run;
        jobs.cancel(first, &owner()).unwrap();
        let second = submit("second", &revision, Some(first)).unwrap();
        assert!(!second.replayed);
        jobs.cancel(second.run, &owner()).unwrap();
        for (revision, predecessor) in [
            (revision.as_str(), Some(first)),
            ("sha256:other", Some(second.run)),
        ] {
            let e = submit("late", revision, predecessor).unwrap_err();
            assert!(matches!(e, sparkles::Error::Conflict(_)), "{e}");
        }
        // a removed definition is a mismatch to a caller that names its revision
        let read = jobs.settings().unwrap().settings;
        let mut removed = read.clone();
        removed.definitions.clear();
        jobs.configure(&removed).unwrap();
        let e = submit("late", &revision, None).unwrap_err();
        assert!(matches!(e, sparkles::Error::Conflict(_)), "{e}");
        let unfenced = Submission::new("inventory", serde_json::to_value(plan()).unwrap(), "late");
        let e = jobs.submit(&unfenced, &owner()).unwrap_err();
        assert!(matches!(e, sparkles::Error::NotFound(_)), "{e}");
        jobs.configure(&read).unwrap();
        // the refusals released their input holds and a known key still replays
        assert!(ds.store().source_holds().unwrap().is_empty());
        assert_eq!(
            submit("second", &revision, Some(first)).unwrap().run,
            second.run
        );
    }

    #[test]
    fn retry_cannot_transfer_an_analysis_plan_to_a_replacement_definition() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        configure(&ds);
        let jobs = ds.jobs();
        let id = jobs
            .submit_analysis("inventory", &plan(), "first", &owner())
            .unwrap()
            .run;
        let payload = jobs.payload(id, &owner()).unwrap().unwrap();
        jobs.cancel(id, &owner()).unwrap();
        let retry = jobs.retry(id, "compatible", &owner()).unwrap();
        jobs.cancel(retry.run, &owner()).unwrap();
        let mut settings = jobs.settings().unwrap().settings;
        for def in [
            Definition::analysis("urn:analyst".into(), vec!["urn:changed".into()]),
            Definition::quads(vec![G.into()]),
        ] {
            settings.definitions.insert("inventory".into(), def);
            jobs.configure(&settings).unwrap();
            assert!(jobs.retry(id, "incompatible", &owner()).is_err());
            let mut direct = Submission::new("inventory", payload.clone(), "direct");
            direct.retry_of = Some(id);
            assert!(jobs.submit(&direct, &owner()).is_err());
            assert!(jobs.claim(&[], &owner()).unwrap().is_none());
        }
    }

    #[test]
    fn negative_results_reconcile_and_replay_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let run = {
            let ds = Dataset::open(dir.path()).unwrap();
            configure(&ds);
            let jobs = ds.jobs();
            let c = claim(&jobs, "absent");
            let prepared = jobs
                .compute_analysis(&c, &owner(), &Control::none())
                .unwrap();
            assert!(
                jobs.publish(c.run, &c.token, &Publication::new(Uuid::new_v4()), &owner())
                    .is_err()
            );
            jobs.renew(c.run, &c.token, None, None, &owner()).unwrap();
            ds.update("INSERT DATA { GRAPH <urn:other> { <urn:s> <urn:p> 1 } }")
                .unwrap();
            let op = Uuid::new_v4();
            let r = jobs.publish_analysis(&c, op, &prepared, &owner()).unwrap();
            assert!(!r.committed);
            let status = jobs.analysis("inventory", &owner()).unwrap().unwrap();
            assert_eq!(status.freshness, Freshness::Current);
            assert!(status.checked_commit > status.manifest.commit);
            assert_eq!(
                status.assessment.unwrap().conclusion,
                Conclusion::Count { value: 0 }
            );
            assert!(
                jobs.analysis(
                    "inventory",
                    &Caller::admin(NamedNode::new_unchecked("urn:other"))
                )
                .unwrap()
                .is_none()
            );
            let mut restricted = owner();
            restricted.read = Some(std::sync::Arc::new(sparkles::access::GraphAccess::all()));
            assert!(jobs.analysis("inventory", &restricted).unwrap().is_none());
            business(&ds, 1);
            assert_eq!(
                jobs.analysis("inventory", &owner())
                    .unwrap()
                    .unwrap()
                    .freshness,
                Freshness::Stale
            );
            assert!(
                jobs.publish_analysis(&c, op, &prepared, &owner())
                    .unwrap()
                    .replayed
            );
            assert!(
                jobs.submit_analysis("inventory", &plan(), "absent", &owner())
                    .unwrap()
                    .replayed
            );
            c.run
        };
        let ds = Dataset::open(dir.path()).unwrap();
        let jobs = ds.jobs();
        assert_eq!(
            jobs.analysis("inventory", &owner())
                .unwrap()
                .unwrap()
                .freshness,
            Freshness::Stale
        );
        let refresh = jobs
            .reconcile_analysis("inventory", &owner())
            .unwrap()
            .unwrap();
        assert!(
            jobs.reconcile_analysis("inventory", &owner())
                .unwrap()
                .is_none()
        );
        assert!(
            jobs.claim_kind_with_fence(&[], &owner(), sparkles::jobs::KIND_QUADS, |_, _| Ok(Some(
                ()
            )))
            .unwrap()
            .is_none()
        );
        let c = jobs
            .claim_kind_with_fence(&[], &owner(), sparkles::jobs::KIND_ANALYSIS, |_, _| {
                Ok(Some(()))
            })
            .unwrap()
            .unwrap();
        assert_eq!(c.run, refresh.run);
        let prepared = jobs
            .compute_analysis(&c, &owner(), &Control::none())
            .unwrap();
        jobs.publish_analysis(&c, Uuid::new_v4(), &prepared, &owner())
            .unwrap();
        let status = jobs.analysis("inventory", &owner()).unwrap().unwrap();
        assert_eq!(
            status.assessment.unwrap().conclusion,
            Conclusion::Count { value: 1 }
        );
        assert_eq!(status.manifest.previous, Some(run));
        assert_eq!(
            jobs.analysis_status(run, &owner())
                .unwrap()
                .unwrap()
                .freshness,
            Freshness::Superseded
        );
    }

    #[test]
    fn input_race_and_authority_refusal_leave_no_publication() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        configure(&ds);
        let jobs = ds.jobs();
        let c = claim(&jobs, "run");
        let prepared = jobs
            .compute_analysis(&c, &owner(), &Control::none())
            .unwrap();
        let op = Uuid::new_v4();
        assert!(
            jobs.publish_analysis_with_fence(&c, op, &prepared, &owner(), || Err::<(), _>(
                sparkles::Error::Cancelled
            ))
            .is_err()
        );
        assert!(jobs.analysis("inventory", &owner()).unwrap().is_none());
        business(&ds, 2);
        let err = jobs
            .publish_analysis(&c, op, &prepared, &owner())
            .unwrap_err();
        assert!(err.to_string().contains("analysis-input-unverified"));
        assert!(jobs.analysis("inventory", &owner()).unwrap().is_none());
        assert!(
            jobs.get(c.run, &owner())
                .unwrap()
                .unwrap()
                .publication
                .is_none()
        );
    }

    fn enable_transitions(jobs: &Jobs, graph: &str) {
        let mut settings = jobs.settings().unwrap().settings;
        settings.definitions.insert(
            "inventory".into(),
            Definition::analysis("urn:analyst".into(), vec![graph.into()]),
        );
        settings.profile = sparkles::jobs::DELIVERY_PROFILE;
        settings.destinations.insert(
            "sink".into(),
            sparkles::jobs::Destination {
                channel: "webhook".into(),
                recipient: "urn:recipient".into(),
                definitions: vec!["inventory".into()],
            },
        );
        jobs.configure(&settings).unwrap();
    }

    #[test]
    fn projection_count_transition_requires_access_to_supports() {
        use crate::common::evidence::{
            CLAIMS, OUTPUT, affected, all, claim_batch, decision, iri, persistent_with_history,
            propose_all, read_graphs_write_all, record_of, review_at_head, standard_settings,
        };
        use sparkles::evidence::{Disposition, Polarity, ProposeOptions, ReviewOptions};
        use sparkles::jobs::DeliveryReadAccess;
        let (_dir, ds) = persistent_with_history(Some(&standard_settings(1)));
        let input = claim_batch(
            "source",
            "first",
            affected(),
            Polarity::Positive,
            "urn:author",
            "content",
            None,
        );
        let mut options = ProposeOptions::new(iri("urn:importer"));
        options.proposal_graph = Some(iri(CLAIMS));
        let target = record_of(&propose_all(&ds, &input, &options).unwrap(), "claim");
        review_at_head(
            &ds,
            "main",
            1,
            &[decision("accept", &target, Disposition::Accepted, None)],
            &ReviewOptions::new(iri("urn:principal:reviewer")),
            all(),
        )
        .unwrap();
        configure(&ds);
        let jobs = ds.jobs();
        enable_transitions(&jobs, OUTPUT);
        let mut p = plan();
        p.executor = Executor::Count { predicate: None };
        p.destination = Some("sink".into());
        jobs.submit_analysis("inventory", &p, "projection", &owner())
            .unwrap();
        let c = jobs.claim(&[], &owner()).unwrap().unwrap();
        let candidate = jobs
            .compute_analysis(&c, &owner(), &Control::none())
            .unwrap();
        jobs.publish_analysis(&c, Uuid::new_v4(), &candidate, &owner())
            .unwrap();
        let delivery = jobs.claim_delivery(&owner()).unwrap().unwrap();
        let event = jobs.delivery_event(&delivery, &owner()).unwrap().unwrap();
        let scoped = DeliveryReadAccess::Graphs(read_graphs_write_all(&[OUTPUT]).unwrap());
        assert!(scoped.allows(&event.graphs));
        assert!(!scoped.allows_event(&event));
        assert!(DeliveryReadAccess::All.allows_event(&event));
    }

    #[test]
    fn transition_delivery_is_atomic_and_unchanged_recomputation_is_silent() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        configure(&ds);
        let jobs = ds.jobs();
        enable_transitions(&jobs, G);
        let mut p = plan();
        p.destination = Some("sink".into());
        let publish = |key| {
            jobs.submit_analysis("inventory", &p, key, &owner())
                .unwrap();
            let c = jobs.claim(&[], &owner()).unwrap().unwrap();
            let prepared = jobs
                .compute_analysis(&c, &owner(), &Control::none())
                .unwrap();
            let op = Uuid::new_v4();
            jobs.publish_analysis(&c, op, &prepared, &owner()).unwrap();
            assert!(
                jobs.publish_analysis(&c, op, &prepared, &owner())
                    .unwrap()
                    .replayed
            );
        };
        publish("first");
        publish("same");
        assert_eq!(jobs.deliveries(None, 100, &owner()).unwrap().len(), 1);
        business(&ds, 1);
        publish("changed");
        assert_eq!(jobs.deliveries(None, 100, &owner()).unwrap().len(), 2);
        let delivery = jobs.claim_delivery(&owner()).unwrap().unwrap();
        let event = jobs.delivery_event(&delivery, &owner()).unwrap().unwrap();
        let scoped = sparkles::jobs::DeliveryReadAccess::Graphs(
            crate::common::evidence::read_graphs_write_all(&[G]).unwrap(),
        );
        assert!(scoped.allows_event(&event));
    }

    #[test]
    fn a_lost_pin_and_inference_inputs_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        configure(&ds);
        let jobs = ds.jobs();
        let c = claim(&jobs, "original");
        let prepared = jobs
            .compute_analysis(&c, &owner(), &Control::none())
            .unwrap();
        ds.store()
            .release_holds(sparkles::managed::OwnerKind::Jobs, &[c.run])
            .unwrap();
        assert!(
            jobs.publish_analysis(&c, Uuid::new_v4(), &prepared, &owner())
                .unwrap_err()
                .to_string()
                .contains("analysis-input-unverified")
        );
        assert!(jobs.analysis("inventory", &owner()).unwrap().is_none());
        let failure = sparkles::jobs::Failure {
            transient: false,
            reason: sparkles::jobs::analysis::LOST_PIN.into(),
            retry_after_ms: None,
        };
        jobs.fail(c.run, &c.token, &failure, None, &owner())
            .unwrap();
        assert!(
            jobs.reconcile_analysis("inventory", &owner())
                .unwrap()
                .is_some()
        );
        let mut settings = jobs.settings().unwrap().settings;
        settings.definitions.insert(
            "inferences".into(),
            Definition::analysis(
                "urn:analyst".into(),
                vec![sparkles::access::triples::INFERRED_GRAPH.into()],
            ),
        );
        jobs.configure(&settings).unwrap();
        assert!(
            jobs.submit_analysis("inferences", &plan(), "stale", &owner())
                .is_err()
        );
    }

    #[test]
    fn one_evaluation_clock_survives_replay_and_lease_recomputation() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        configure(&ds);
        let jobs = ds.jobs();
        let mut timed = plan();
        timed.valid_for_ms = Some(60_000);
        let submitted = jobs
            .submit_analysis("inventory", &timed, "clock", &owner())
            .unwrap();
        let original = jobs
            .analysis_status(submitted.run, &owner())
            .unwrap()
            .unwrap()
            .manifest;
        assert_eq!(original.expires_ms, Some(original.evaluated_ms + 60_000));
        let c = jobs.claim(&[], &owner()).unwrap().unwrap();
        let candidate = jobs
            .compute_analysis(&c, &owner(), &Control::none())
            .unwrap();
        let replay = jobs
            .submit_analysis("inventory", &timed, "clock", &owner())
            .unwrap();
        assert!(replay.replayed);
        assert_eq!(submitted.run, replay.run);
        let repeated = jobs
            .compute_analysis(&c, &owner(), &Control::none())
            .unwrap();
        let op = Uuid::new_v4();
        jobs.publish_analysis(&c, op, &candidate, &owner()).unwrap();
        assert!(
            jobs.publish_analysis(&c, op, &repeated, &owner())
                .unwrap()
                .replayed
        );
        assert_eq!(
            jobs.analysis("inventory", &owner())
                .unwrap()
                .unwrap()
                .manifest,
            original
        );
    }

    #[test]
    fn legacy_manifest_without_a_deadline_refreshes_once_after_expiry() {
        fn replace_manifest(ds: &Dataset, manifest: &sparkles::jobs::analysis::Manifest) {
            use sparkles::store::ControlOwner;
            let key = format!("jobs/analysis/manifest/{}", manifest.run);
            let store = ds.store();
            let cap = store.control_writer(ControlOwner::Jobs).unwrap();
            let mut tx = store.write();
            tx.set_control(cap).unwrap();
            let mut record = vec![1];
            serde_json::to_writer(&mut record, manifest).unwrap();
            tx.control_put(key.as_bytes(), record.into()).unwrap();
            tx.commit().unwrap();
        }

        use std::time::{Duration, SystemTime, UNIX_EPOCH};
        let dir = tempfile::tempdir().unwrap();
        let (old, due) = {
            let ds = Dataset::open(dir.path()).unwrap();
            configure(&ds);
            let due = SystemTime::now() + Duration::from_secs(3);
            let deadline = due.duration_since(UNIX_EPOCH).unwrap().as_millis() as i64;
            ds.update(&format!(r#"INSERT DATA {{ GRAPH <urn:g> {{
                <urn:obs> <urn:x-sparkles:valid-time:expiresAt> "{}"^^<http://www.w3.org/2001/XMLSchema#dateTime>
            }} }}"#, sparkles::commit::rfc3339_ms(deadline))).unwrap();
            let jobs = ds.jobs();
            let c = claim(&jobs, "legacy");
            let result = jobs
                .compute_analysis(&c, &owner(), &Control::none())
                .unwrap();
            jobs.publish_analysis(&c, Uuid::new_v4(), &result, &owner())
                .unwrap();

            // Recreate the old ledger entry from a run evaluated before the
            // observation expired. The v1 writer only consulted validForMs.
            let mut old = jobs
                .analysis("inventory", &owner())
                .unwrap()
                .unwrap()
                .manifest;
            assert_eq!(old.plan.valid_for_ms, None);
            assert_eq!(old.expires_ms, Some(deadline));
            old.profile_version = 1;
            old.expires_ms = None;
            replace_manifest(&ds, &old);
            (old, due)
        };
        if let Ok(delay) = due.duration_since(SystemTime::now()) {
            std::thread::sleep(delay);
        }
        let ds = Dataset::open(dir.path()).unwrap();
        let jobs = ds.jobs();
        let status = jobs.analysis("inventory", &owner()).unwrap().unwrap();
        assert_eq!(status.manifest, old);
        assert_eq!(status.freshness, Freshness::Stale);
        let next = jobs
            .reconcile_analysis("inventory", &owner())
            .unwrap()
            .unwrap();
        assert!(
            jobs.reconcile_analysis("inventory", &owner())
                .unwrap()
                .is_none()
        );
        let c = jobs.claim(&[], &owner()).unwrap().unwrap();
        assert_eq!(next.run, c.run);
        let result = jobs
            .compute_analysis(&c, &owner(), &Control::none())
            .unwrap();
        jobs.publish_analysis(&c, Uuid::new_v4(), &result, &owner())
            .unwrap();
        let current = jobs.analysis("inventory", &owner()).unwrap().unwrap();
        assert_eq!(current.freshness, Freshness::Current);
        assert_eq!(current.manifest.profile_version, 2);
        assert_eq!(current.manifest.previous, Some(old.run));
        assert_eq!(current.manifest.expires_ms, None);
        assert!(
            jobs.reconcile_analysis("inventory", &owner())
                .unwrap()
                .is_none()
        );
        assert_eq!(
            jobs.analysis_status(old.run, &owner())
                .unwrap()
                .unwrap()
                .manifest,
            old
        );

        let mut unknown = current.manifest;
        unknown.profile_version = 3;
        replace_manifest(&ds, &unknown);
        assert!(matches!(
            jobs.analysis("inventory", &owner()),
            Err(sparkles::Error::Corrupt(_))
        ));
    }

    #[test]
    fn observation_expiry_recovers_once_and_fences_a_cancelled_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let (old, deadline, commit) = {
            let ds = Dataset::open(dir.path()).unwrap();
            configure(&ds);
            let jobs = ds.jobs();
            let deadline = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64
                + 1800;
            ds.update(&format!(r#"PREFIX vt: <urn:x-sparkles:valid-time:>
                PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
                INSERT DATA {{
                    GRAPH <urn:g> {{ <urn:observation> vt:expiresAt "{}"^^xsd:dateTime ;
                        <urn:p> "original" . <urn:later> vt:expiresAt "2099-01-01T00:00:00Z"^^xsd:dateTime }}
                    GRAPH <urn:other> {{ <urn:ignored> vt:expiresAt "invalid" }}
                }}"#, sparkles::commit::rfc3339_ms(deadline))).unwrap();
            let c = claim(&jobs, "timer");
            let first = jobs
                .analysis_status(c.run, &owner())
                .unwrap()
                .unwrap()
                .manifest;
            assert_eq!(first.expires_ms, Some(deadline));
            let candidate = jobs
                .compute_analysis(&c, &owner(), &Control::none())
                .unwrap();
            jobs.publish_analysis(&c, Uuid::new_v4(), &candidate, &owner())
                .unwrap();
            assert!(
                jobs.reconcile_analysis("inventory", &owner())
                    .unwrap()
                    .is_none()
            );
            (first, deadline, ds.head_commit().seq)
        };
        let due = std::time::UNIX_EPOCH + std::time::Duration::from_millis(deadline as u64);
        if let Ok(delay) = due.duration_since(std::time::SystemTime::now()) {
            std::thread::sleep(delay);
        }
        let refresh = {
            let ds = Dataset::open(dir.path()).unwrap();
            let jobs = ds.jobs();
            let status = jobs.analysis("inventory", &owner()).unwrap().unwrap();
            assert_eq!(status.freshness, Freshness::Stale);
            assert_eq!(status.manifest, old);
            let mut settings = jobs.settings().unwrap().settings;
            settings.enabled = false;
            jobs.configure(&settings).unwrap();
            assert!(
                jobs.reconcile_analysis("inventory", &owner())
                    .unwrap()
                    .is_none()
            );
            settings.enabled = true;
            jobs.configure(&settings).unwrap();
            let forged = format!("analysis-refresh/{}", old.run);
            assert!(
                jobs.submit_analysis("inventory", &plan(), &forged, &owner())
                    .is_err()
            );
            assert!(
                jobs.reconcile_analysis_with_fence("inventory", &owner(), || Err::<(), _>(
                    sparkles::Error::Cancelled
                ))
                .is_err()
            );
            assert!(jobs.claim(&[], &owner()).unwrap().is_none());
            let next = jobs
                .reconcile_analysis("inventory", &owner())
                .unwrap()
                .unwrap();
            assert!(
                jobs.reconcile_analysis("inventory", &owner())
                    .unwrap()
                    .is_none()
            );
            next.run
        };
        let ds = Dataset::open(dir.path()).unwrap();
        let jobs = ds.jobs();
        assert!(
            jobs.reconcile_analysis("inventory", &owner())
                .unwrap()
                .is_none()
        );
        let c = jobs.claim(&[], &owner()).unwrap().unwrap();
        assert_eq!(c.run, refresh);
        let candidate = jobs
            .compute_analysis(&c, &owner(), &Control::none())
            .unwrap();
        jobs.cancel(refresh, &owner()).unwrap();
        assert!(
            jobs.reconcile_analysis("inventory", &owner())
                .unwrap()
                .is_none()
        );
        let replacement = claim(&jobs, "corrected");
        let new = jobs
            .compute_analysis(&replacement, &owner(), &Control::none())
            .unwrap();
        jobs.publish_analysis(&replacement, Uuid::new_v4(), &new, &owner())
            .unwrap();
        assert!(
            jobs.publish_analysis(&c, Uuid::new_v4(), &candidate, &owner())
                .is_err()
        );
        assert!(jobs.retry(refresh, "late", &owner()).is_err());
        let status = jobs.analysis("inventory", &owner()).unwrap().unwrap();
        assert_eq!(status.manifest.run, replacement.run);
        assert_eq!(status.manifest.previous, Some(old.run));
        assert_eq!(status.manifest.expires_ms, Some(4070908800000));
        assert_eq!(status.freshness, Freshness::Current);
        assert_eq!(
            jobs.analysis_status(old.run, &owner())
                .unwrap()
                .unwrap()
                .manifest,
            old
        );
        assert_eq!(ds.head_commit().seq, commit);
    }

    #[test]
    fn invalid_deadline_cannot_silently_publish_a_fresh_assessment() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        configure(&ds);
        ds.update(r#"INSERT DATA { GRAPH <urn:g> { <urn:observation> <urn:x-sparkles:valid-time:expiresAt> "2026-01-01" } }"#).unwrap();
        assert!(
            ds.jobs()
                .submit_analysis("inventory", &plan(), "bad", &owner())
                .is_err()
        );
        assert!(ds.jobs().analysis("inventory", &owner()).unwrap().is_none());
    }

    #[test]
    fn expiry_is_checked_before_the_timer_runs_and_survives_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let (expires, run) = {
            let ds = Dataset::open(dir.path()).unwrap();
            configure(&ds);
            let jobs = ds.jobs();
            let mut timed = plan();
            timed.valid_for_ms = Some(1000);
            jobs.submit_analysis("inventory", &timed, "deadline", &owner())
                .unwrap();
            let c = jobs.claim(&[], &owner()).unwrap().unwrap();
            let candidate = jobs
                .compute_analysis(&c, &owner(), &Control::none())
                .unwrap();
            jobs.publish_analysis(&c, Uuid::new_v4(), &candidate, &owner())
                .unwrap();
            let status = jobs.analysis("inventory", &owner()).unwrap().unwrap();
            assert_eq!(status.freshness, Freshness::Current);
            (status.manifest.expires_ms.unwrap(), c.run)
        };
        let deadline = std::time::UNIX_EPOCH + std::time::Duration::from_millis(expires as u64);
        if let Ok(delay) = deadline.duration_since(std::time::SystemTime::now()) {
            std::thread::sleep(delay);
        }
        let ds = Dataset::open(dir.path()).unwrap();
        let jobs = ds.jobs();
        assert_eq!(
            jobs.analysis("inventory", &owner())
                .unwrap()
                .unwrap()
                .freshness,
            Freshness::Stale
        );
        let next = jobs
            .reconcile_analysis("inventory", &owner())
            .unwrap()
            .unwrap();
        assert_ne!(next.run, run);
        assert_eq!(
            jobs.analysis_status(next.run, &owner())
                .unwrap()
                .unwrap()
                .manifest
                .previous,
            Some(run)
        );
    }

    #[test]
    fn a_change_window_beyond_the_proof_budget_cannot_advance_the_frontier() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        configure(&ds);
        let jobs = ds.jobs();
        let c = claim(&jobs, "baseline");
        let result = jobs
            .compute_analysis(&c, &owner(), &Control::none())
            .unwrap();
        jobs.publish_analysis(&c, Uuid::new_v4(), &result, &owner())
            .unwrap();
        for n in 0..129 {
            ds.update(&format!(
                "INSERT DATA {{ GRAPH <urn:other> {{ <urn:s> <urn:p> {n} }} }}"
            ))
            .unwrap();
        }
        let lagged = jobs.analysis("inventory", &owner()).unwrap().unwrap();
        assert_eq!(lagged.freshness, Freshness::Unknown);
        assert_eq!(lagged.checked_commit, lagged.manifest.commit);
        let refresh = jobs
            .reconcile_analysis("inventory", &owner())
            .unwrap()
            .unwrap();
        assert_eq!(
            jobs.analysis_status(refresh.run, &owner())
                .unwrap()
                .unwrap()
                .manifest
                .commit,
            lagged.head
        );
        assert_eq!(
            jobs.analysis("inventory", &owner())
                .unwrap()
                .unwrap()
                .manifest
                .run,
            c.run
        );
    }
}
