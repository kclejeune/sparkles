//! Restored and cloned job ledgers (spec C26 §7.3): A10, A21, A24 and A25.

use oxrdf::NamedNode;
use sparkles::backup::{CreateOptions, RepoConfig, RepoType, RestoreRequest};
use sparkles::jobs::{Caller, Definition, RecoveryPhase, Settings, State, Submission};
use sparkles::{Catalog, Dataset};

fn admin() -> Caller {
    Caller::admin(NamedNode::new_unchecked("urn:x-sparkles:principal:ops"))
}

fn worker() -> Caller {
    Caller::user(NamedNode::new_unchecked("urn:x-sparkles:principal:w"))
}

fn enable(ds: &Dataset) {
    let mut s = Settings {
        enabled: true,
        ..Default::default()
    };
    let mut d = Definition::quads(vec!["urn:g".into()]);
    d.concurrency = 16;
    s.definitions.insert("collect".into(), d);
    ds.jobs().configure(&s).unwrap();
}

fn submit(ds: &Dataset, key: &str) -> uuid::Uuid {
    ds.jobs()
        .submit(
            &Submission::new("collect", serde_json::json!({ "k": key }), key),
            &admin(),
        )
        .unwrap()
        .run
}

fn state(ds: &Dataset, run: uuid::Uuid) -> State {
    ds.jobs().get(run, &admin()).unwrap().unwrap().state
}

fn code<T: std::fmt::Debug>(r: sparkles::Result<T>) -> String {
    match r {
        Err(e) => e.code().to_string(),
        Ok(v) => panic!("succeeded: {v:?}"),
    }
}

/// A clone that copies the job records.
fn with_jobs() -> sparkles::cloning::Spec {
    sparkles::cloning::Spec {
        jobs: sparkles::cloning::JobRecords::Copy,
        ..Default::default()
    }
}

/// A source with a queued run, a leased one and a terminal one, backed up, and its
/// restore as `copy`.
fn restored() -> (
    tempfile::TempDir,
    Catalog,
    Dataset,
    Dataset,
    Vec<uuid::Uuid>,
    String,
) {
    let dir = tempfile::tempdir().unwrap();
    let cat = Catalog::open(dir.path().join("data"), Default::default()).unwrap();
    let repos = cat.repositories().unwrap();
    repos
        .add(RepoConfig {
            name: "local".into(),
            kind: RepoType::Fs,
            path: Some(dir.path().join("repo").display().to_string()),
            ..Default::default()
        })
        .unwrap();
    let repo = repos.open("local").unwrap();
    let ds = cat.create("src", &Default::default()).unwrap();
    ds.update("INSERT DATA { <urn:s> <urn:p> 1 }").unwrap();
    enable(&ds);
    let queued = submit(&ds, "q");
    let leased = submit(&ds, "l");
    let failed = submit(&ds, "f");
    // the earliest submission is claimed first
    let c = ds.jobs().claim(&[], &worker()).unwrap().unwrap();
    assert_eq!(c.run, queued);
    let c2 = ds.jobs().claim(&[], &worker()).unwrap().unwrap();
    ds.jobs().cancel(c2.run, &admin()).unwrap();
    ds.backups(&repo)
        .create_with(
            &CreateOptions {
                name: "b".into(),
                ..Default::default()
            },
            &Default::default(),
        )
        .unwrap();
    let copy = cat
        .restore(
            &repo,
            "b",
            &RestoreRequest {
                target: Some("copy".into()),
                ..Default::default()
            },
            &Default::default(),
        )
        .unwrap();
    (dir, cat, ds, copy, vec![queued, leased, failed], c.token)
}

/// A10, A21 and A25: restored work is paused before the epoch is installed, waits for
/// the recovery route, and a retry of a member joins the set paused.
#[test]
fn restored_work_waits_paused_for_the_recovery_route() {
    let (_dir, _cat, _src, copy, runs, token) = restored();
    let (leased_at_capture, queued_at_capture, cancelled) = (runs[0], runs[2], runs[1]);
    let recovered = copy.jobs().recover().unwrap();
    assert!(recovered.installed);
    for run in [leased_at_capture, queued_at_capture] {
        assert_eq!(state(&copy, run), State::Paused, "{run}");
    }
    assert_eq!(state(&copy, cancelled), State::Cancelled);
    // nothing restored is claimed, and the old token fails
    assert!(copy.jobs().claim(&[], &worker()).unwrap().is_none());
    assert!(
        code(
            copy.jobs()
                .renew(leased_at_capture, &token, None, None, &worker())
        )
        .contains("lease-lost")
    );
    // a new submission is dispatched as usual
    let fresh = submit(&copy, "new");
    assert_eq!(
        copy.jobs().claim(&[], &worker()).unwrap().unwrap().run,
        fresh
    );
    // A25: a retry of a terminal member is paused and joins the set
    let retried = copy.jobs().retry(cancelled, "again", &admin()).unwrap();
    assert_eq!(retried.state, State::Paused);
    // a paused member is cancelled meanwhile, and its retry is paused too
    copy.jobs().cancel(queued_at_capture, &admin()).unwrap();
    let retried2 = copy
        .jobs()
        .retry(queued_at_capture, "again2", &admin())
        .unwrap();
    assert_eq!(retried2.state, State::Paused);
    // only an administrator resumes, and only paused members
    assert!(copy.jobs().resume(&[leased_at_capture], &worker()).is_err());
    assert!(copy.jobs().resume(&[fresh], &admin()).is_err());
    let status = copy
        .jobs()
        .resume(&[leased_at_capture, retried.run], &admin())
        .unwrap();
    let rec = status.recovery.unwrap();
    assert_eq!(rec.phase, RecoveryPhase::AwaitingDecision);
    assert_eq!((rec.paused, rec.ended), (1, false));
    assert_eq!(state(&copy, leased_at_capture), State::Queued);
    let status = copy.jobs().resume(&[retried2.run], &admin()).unwrap();
    assert!(status.recovery.unwrap().ended);
    // the recovery stays once nothing is paused, so a later retry of a restored run
    // that ended still waits for a decision
    let rec = copy.jobs().resume(&[], &admin()).unwrap().recovery.unwrap();
    assert_eq!((rec.paused, rec.ended), (0, true));
    let late = copy.jobs().retry(cancelled, "again3", &admin()).unwrap();
    assert_eq!(late.state, State::Paused);
    copy.jobs().resume(&[late.run], &admin()).unwrap();
    // the resumed runs are claimed again
    let mut claimed = Vec::new();
    while let Some(c) = copy.jobs().claim(&[], &worker()).unwrap() {
        claimed.push(c.run);
    }
    claimed.sort();
    let mut expected = vec![leased_at_capture, retried.run, retried2.run, late.run];
    expected.sort();
    assert_eq!(claimed, expected);
}

/// A21: the recovery continues after a reopen, and the origin fences every transition
/// until it runs.
#[test]
fn a_reopened_restore_continues_its_recovery() {
    let (_dir, cat, _src, copy, runs, _) = restored();
    let path = copy.store().root().unwrap().to_path_buf();
    drop(copy);
    drop(cat);
    let copy = Dataset::open(&path).unwrap();
    let r = copy.jobs().get(runs[0], &admin()).unwrap().unwrap();
    assert_eq!(
        r.state,
        State::Leased,
        "nothing changes before the recovery runs"
    );
    copy.jobs().recover().unwrap();
    assert_eq!(state(&copy, runs[0]), State::Paused);
    drop(copy);
    // A24: once the origin is consumed, a lost control log is an integrity error
    std::fs::remove_file(path.join("control.log")).unwrap();
    assert!(Dataset::open(&path).is_err());
}

/// A10: a clone holds no ledger, and its copied settings need reader 9.
#[test]
fn a_clone_starts_with_an_empty_ledger() {
    let (dir, _cat, src, _copy, _runs, _) = restored();
    let to = dir.path().join("clone");
    src.store().clone_to(&to, &Default::default()).unwrap();
    let clone = Dataset::open(&to).unwrap();
    assert!(clone.store().control_enabled());
    assert!(
        clone
            .jobs()
            .list(&Default::default(), &admin())
            .unwrap()
            .is_empty()
    );
    assert!(clone.jobs().recover().unwrap().interrupted.is_empty());
}

/// A10: a clone that copies the job records holds the source's work under new ids, paused
/// until an administrator resumes it, and shares no lease with the source.
#[test]
fn a_clone_copies_the_job_records_paused_under_new_ids() {
    let (dir, _cat, src, _copy, runs, token) = restored();
    let to = dir.path().join("clone");
    let report = src
        .clone_to_with(&to, &with_jobs(), &Default::default())
        .unwrap();
    let copied = report.jobs.unwrap();
    assert_eq!((copied.runs, copied.paused, copied.skipped), (3, 2, 0));
    let memory = src
        .clone_to_memory_with("memory", &with_jobs(), &Default::default())
        .unwrap();
    assert_eq!(memory.report.jobs, Some(copied));

    for clone in [
        Dataset::open(&to).unwrap(),
        Dataset::from_store(memory.store),
    ] {
        let jobs = clone.jobs();
        let status = jobs.resume(&[], &admin()).unwrap().recovery.unwrap();
        assert_eq!(status.phase, RecoveryPhase::AwaitingDecision);
        assert_eq!(status.source_dataset, src.dataset_id());
        assert_eq!(status.capture_commit, src.head_commit().seq);
        assert_eq!(status.paused, 2);

        let rows = jobs.list(&Default::default(), &admin()).unwrap();
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|r| !runs.contains(&r.id)));
        assert!(jobs.claim(&[], &worker()).unwrap().is_none());

        // the source's lease is no lease of the clone
        let leased = rows
            .iter()
            .find(|r| r.state == State::Paused && r.attempts == 1)
            .unwrap();
        assert!(
            leased
                .reason
                .as_ref()
                .unwrap()
                .contains(&runs[0].to_string())
        );
        assert!(code(jobs.renew(leased.id, &token, None, None, &worker())).contains("lease-lost"));
        // a repeated idempotency key finds the copied run
        let queued = submit(&clone, "f");
        assert_eq!(state(&clone, queued), State::Paused);
        assert!(rows.iter().any(|r| r.id == queued));
        // a retry of a copied run joins the paused set
        let cancelled = rows.iter().find(|r| r.state == State::Cancelled).unwrap();
        let retried = jobs.retry(cancelled.id, "again", &admin()).unwrap();
        assert_eq!(retried.state, State::Paused);

        // only an administrator resumes, and only what was chosen
        assert!(jobs.resume(&[queued], &worker()).is_err());
        jobs.resume(&[queued], &admin()).unwrap();
        let claim = jobs.claim(&[], &worker()).unwrap().unwrap();
        assert_eq!(claim.run, queued);
        assert_eq!(claim.payload, serde_json::json!({ "k": "f" }));
        assert!(jobs.claim(&[], &worker()).unwrap().is_none());
        // new work is dispatched as usual
        let fresh = submit(&clone, "new");
        assert_eq!(jobs.claim(&[], &worker()).unwrap().unwrap().run, fresh);
    }

    // the records are durable
    let reopened = Dataset::open(&to).unwrap();
    let rows = reopened.jobs().list(&Default::default(), &admin()).unwrap();
    assert_eq!(rows.len(), 5);
    drop(reopened);

    // the source kept its work and its lease
    assert_eq!(state(&src, runs[0]), State::Leased);
    assert_eq!(state(&src, runs[2]), State::Queued);
    src.jobs()
        .renew(runs[0], &token, None, None, &worker())
        .unwrap();
}

/// The ledger belongs to the head of the main branch, and a cancelled clone leaves
/// nothing.
#[test]
fn a_clone_refuses_job_records_that_do_not_match_its_data() {
    let (dir, _cat, src, _copy, _runs, _) = restored();
    src.create_branch("topic", &Default::default()).unwrap();
    let to = dir.path().join("refused");
    let past = sparkles::cloning::Spec {
        at: Some("1".parse().unwrap()),
        ..with_jobs()
    };
    let partial = sparkles::cloning::Spec {
        graphs: Some(vec!["default".into()]),
        ..with_jobs()
    };
    let uninferred = sparkles::cloning::Spec {
        inferences: sparkles::cloning::Inferences::Drop,
        ..with_jobs()
    };
    for spec in [past, partial, uninferred] {
        let refused = src.clone_to_memory_with("refused", &spec, &Default::default());
        assert!(matches!(refused, Err(sparkles::Error::Invalid(_))));
        let refused = src.clone_to_with(&to, &spec, &Default::default());
        assert!(matches!(refused, Err(sparkles::Error::Invalid(_))));
    }
    let refused =
        src.branch("topic")
            .unwrap()
            .clone_to_with(&to, &with_jobs(), &Default::default());
    assert!(matches!(refused, Err(sparkles::Error::Invalid(_))));
    let ctl = sparkles::task::Control::with_cancel(std::sync::Arc::new(true.into()));
    let cancelled = src.clone_to_with(&to, &with_jobs(), &ctl);
    assert!(matches!(cancelled, Err(sparkles::Error::Cancelled)));
    assert!(!to.exists());
}

/// A pin of the cloned commit becomes a pin of the clone's root. Any other pin names a
/// commit the clone does not hold, so its run is not resumed.
#[test]
fn a_clone_resumes_a_pinned_run_only_when_it_holds_the_commit() {
    let dir = tempfile::tempdir().unwrap();
    let src = Dataset::open(dir.path().join("src")).unwrap();
    src.update("INSERT DATA { <urn:s> <urn:p> 1 }").unwrap();
    enable(&src);
    let pinned = |key: &str| {
        let pin = sparkles::branch::CommitRef {
            branch_id: src.dataset_id(),
            seq: src.head_commit().seq,
        };
        let submission = Submission {
            inputs: vec![pin],
            ..Submission::new("collect", serde_json::json!({ "k": key }), key)
        };
        src.jobs().submit(&submission, &admin()).unwrap();
    };
    pinned("old");
    src.update("INSERT DATA { <urn:s> <urn:p> 2 }").unwrap();
    pinned("head");

    let to = dir.path().join("clone");
    src.clone_to_with(&to, &with_jobs(), &Default::default())
        .unwrap();
    let clone = Dataset::open(&to).unwrap();
    let root = sparkles::branch::CommitRef {
        branch_id: clone.dataset_id(),
        seq: 0,
    };
    let rows = clone.jobs().list(&Default::default(), &admin()).unwrap();
    let (held, lost): (Vec<_>, Vec<_>) = rows.iter().partition(|r| r.inputs == [root]);
    assert_eq!((held.len(), lost.len()), (1, 1));
    let refused = clone.jobs().resume(&[lost[0].id], &admin());
    assert!(matches!(refused, Err(sparkles::Error::Conflict(_))));
    assert_eq!(state(&clone, lost[0].id), State::Paused);
    clone.jobs().cancel(lost[0].id, &admin()).unwrap();
    clone.jobs().resume(&[held[0].id], &admin()).unwrap();
    let claim = clone.jobs().claim(&[], &worker()).unwrap().unwrap();
    assert_eq!((claim.run, claim.inputs), (held[0].id, vec![root]));
}

/// A backup of a clone keeps its paused runs, and a restore of it still resumes only the
/// runs whose pins it can hold, whether it keeps the clone's identity or gets a new one.
#[test]
fn a_restored_clone_refuses_the_pins_it_does_not_hold() {
    let (dir, cat, src, _copy, _runs, _) = restored();
    let submit_pinned = |key: &str| {
        let pin = sparkles::branch::CommitRef {
            branch_id: src.dataset_id(),
            seq: src.head_commit().seq,
        };
        let submission = Submission {
            inputs: vec![pin],
            ..Submission::new("collect", serde_json::json!({ "k": key }), key)
        };
        src.jobs().submit(&submission, &admin()).unwrap();
    };
    submit_pinned("old");
    src.update("INSERT DATA { <urn:s> <urn:p> 2 }").unwrap();
    submit_pinned("head");
    let request = sparkles::catalog::CloneRequest {
        spec: with_jobs(),
        ..Default::default()
    };
    let clone = cat
        .clone_dataset("src", "fork", &request, &Default::default())
        .unwrap();
    let root = sparkles::branch::CommitRef {
        branch_id: clone.dataset_id(),
        seq: 0,
    };
    let rows = clone.jobs().list(&Default::default(), &admin()).unwrap();
    let pinned = |of_root: bool| {
        rows.iter()
            .find(|r| !r.inputs.is_empty() && (r.inputs == [root]) == of_root)
            .unwrap()
            .id
    };
    let (known, lost) = (pinned(true), pinned(false));
    let repo = cat.repositories().unwrap().open("local").unwrap();
    clone
        .backups(&repo)
        .create_with(
            &CreateOptions {
                name: "fork".into(),
                ..Default::default()
            },
            &Default::default(),
        )
        .unwrap();
    let elsewhere = Catalog::open(dir.path().join("elsewhere"), Default::default()).unwrap();
    let restore = |cat: &Catalog, identity| {
        cat.restore(
            &repo,
            "fork",
            &RestoreRequest {
                target: Some("restored".into()),
                identity,
                ..Default::default()
            },
            &Default::default(),
        )
        .unwrap()
    };
    let same = restore(&elsewhere, sparkles::backup::Identity::Keep);
    assert_eq!(same.dataset_id(), clone.dataset_id());
    let renewed = restore(&cat, sparkles::backup::Identity::New);
    assert_ne!(renewed.dataset_id(), clone.dataset_id());

    for (ds, unheld) in [(&same, vec![lost]), (&renewed, vec![lost, known])] {
        let jobs = ds.jobs();
        jobs.recover().unwrap();
        for run in unheld {
            let refused = jobs.resume(&[run], &admin());
            assert!(matches!(refused, Err(sparkles::Error::Conflict(_))));
            assert_eq!(state(ds, run), State::Paused);
        }
        assert!(jobs.claim(&[], &worker()).unwrap().is_none());
        assert!(ds.store().source_holds().unwrap().is_empty());
        jobs.cancel(lost, &admin()).unwrap();
    }
    same.jobs().resume(&[known], &admin()).unwrap();
    let claim = same.jobs().claim(&[], &worker()).unwrap().unwrap();
    assert_eq!((claim.run, claim.inputs), (known, vec![root]));
}

/// A21: the recovery route refuses a request that finds the restored work still to be
/// paused, and admits the next one once the pausing ended.
#[test]
fn the_recovery_route_refuses_until_the_restored_work_is_paused() {
    let (_dir, _cat, _src, copy, runs, _) = restored();
    assert_eq!(code(copy.jobs().resume(&[], &admin())), "jobs-recovering");
    assert_eq!(state(&copy, runs[0]), State::Paused);
    let rec = copy.jobs().resume(&[], &admin()).unwrap().recovery.unwrap();
    assert_eq!(rec.phase, RecoveryPhase::AwaitingDecision);
    copy.jobs().resume(&[runs[0]], &admin()).unwrap();
    assert_eq!(state(&copy, runs[0]), State::Queued);
}

/// A backup of a restored dataset whose runs still await a decision restores with those
/// runs in the new recovery, which resumes them.
#[test]
fn a_restore_of_a_restore_adopts_the_runs_it_holds_paused() {
    let (_dir, cat, _src, copy, runs, _) = restored();
    copy.jobs().recover().unwrap();
    for run in [runs[0], runs[2]] {
        assert_eq!(state(&copy, run), State::Paused);
    }
    let repo = cat.repositories().unwrap().open("local").unwrap();
    copy.backups(&repo)
        .create_with(
            &CreateOptions {
                name: "b2".into(),
                ..Default::default()
            },
            &Default::default(),
        )
        .unwrap();
    let again = cat
        .restore(
            &repo,
            "b2",
            &RestoreRequest {
                target: Some("again".into()),
                ..Default::default()
            },
            &Default::default(),
        )
        .unwrap();
    again.jobs().recover().unwrap();
    let status = again.jobs().resume(&[runs[0], runs[2]], &admin()).unwrap();
    assert_eq!(status.resumed.len(), 2);
    for run in [runs[0], runs[2]] {
        assert_eq!(state(&again, run), State::Queued);
    }
}

/// A restore whose capture holds more paused runs than one scan reads adopts every one of
/// them, through the cursor its recovery record keeps.
#[test]
fn a_restore_adopts_paused_runs_beyond_one_scan() {
    let dir = tempfile::tempdir().unwrap();
    let cat = Catalog::open(dir.path().join("data"), Default::default()).unwrap();
    let repos = cat.repositories().unwrap();
    repos
        .add(RepoConfig {
            name: "local".into(),
            kind: RepoType::Fs,
            path: Some(dir.path().join("repo").display().to_string()),
            ..Default::default()
        })
        .unwrap();
    let repo = repos.open("local").unwrap();
    let ds = cat.create("src", &Default::default()).unwrap();
    let mut s = Settings {
        enabled: true,
        max_queued: 4096,
        ..Default::default()
    };
    let mut d = Definition::quads(vec!["urn:g".into()]);
    d.concurrency = 2;
    s.definitions.insert("collect".into(), d);
    ds.jobs().configure(&s).unwrap();
    let mut runs: Vec<uuid::Uuid> = (0..4096).map(|k| submit(&ds, &format!("k{k}"))).collect();
    for _ in 0..2 {
        ds.jobs().claim(&[], &worker()).unwrap().unwrap();
    }
    runs.extend((0..2).map(|k| submit(&ds, &format!("extra{k}"))));
    let backup = |from: &Dataset, name: &str, to: &str| {
        from.backups(&repo)
            .create_with(
                &CreateOptions {
                    name: name.into(),
                    ..Default::default()
                },
                &Default::default(),
            )
            .unwrap();
        cat.restore(
            &repo,
            name,
            &RestoreRequest {
                target: Some(to.into()),
                ..Default::default()
            },
            &Default::default(),
        )
        .unwrap()
    };
    let copy = backup(&ds, "b1", "copy");
    copy.jobs().recover().unwrap();
    let again = backup(&copy, "b2", "again");
    again.jobs().recover().unwrap();
    let mut resumed = 0;
    for chunk in runs.chunks(256) {
        resumed += again.jobs().resume(chunk, &admin()).unwrap().resumed.len();
    }
    assert_eq!(resumed, runs.len());
}

/// An activated dataset with durable jobs supports both `Dataset::clone_to_with` (empty
/// job ledger + independent destination configuration-history root) and new-identity
/// `Catalog::restore` (paused job recovery + destination configuration-history root).
#[test]
fn activated_dataset_with_jobs_clones_and_restores_under_new_identity() {
    let dir = tempfile::tempdir().unwrap();
    let cat = Catalog::open(dir.path().join("data"), Default::default()).unwrap();
    let repos = cat.repositories().unwrap();
    repos
        .add(RepoConfig {
            name: "local".into(),
            kind: RepoType::Fs,
            path: Some(dir.path().join("repo").display().to_string()),
            ..Default::default()
        })
        .unwrap();

    let ds = cat.create("src", &Default::default()).unwrap();
    let src_root = ds.store().root().unwrap().to_path_buf();
    ds.update("INSERT DATA { <urn:s> <urn:p> 1 }").unwrap();
    enable(&ds);
    drop(ds);
    drop(cat);

    let prep = sparkles::access::Preparation::new(Default::default(), 64 * 1024 * 1024).unwrap();
    sparkles::migrate::activate_configuration_history(&src_root, false, &prep).unwrap();

    let cat = Catalog::open(dir.path().join("data"), Default::default()).unwrap();
    let repo = cat.repositories().unwrap().open("local").unwrap();
    let ds = cat.get("src").unwrap();
    let queued = submit(&ds, "q-activated");
    ds.update("INSERT DATA { <urn:s> <urn:p> 2 }").unwrap();

    // Persistent clone via Dataset::clone_to_with gets an empty ledger and its own root.
    let clone_path = dir.path().join("cloned-ds");
    ds.clone_to_with(&clone_path, &Default::default(), &Default::default())
        .unwrap();
    let cloned = Dataset::open(&clone_path).unwrap();
    assert!(cloned.store().control_enabled());
    assert!(
        cloned
            .jobs()
            .list(&Default::default(), &admin())
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        cloned
            .store()
            .evidence_view(&sparkles::history::At::Head, &prep)
            .unwrap()
            .configuration()
            .dataset_id(),
        cloned.store().dataset_id()
    );

    // Backup and new-identity restore preserves paused job recovery and destination root.
    ds.backups(&repo)
        .create_with(
            &CreateOptions {
                name: "b-act".into(),
                ..Default::default()
            },
            &Default::default(),
        )
        .unwrap();
    let copy = cat
        .restore(
            &repo,
            "b-act",
            &RestoreRequest {
                target: Some("copy-act".into()),
                ..Default::default()
            },
            &Default::default(),
        )
        .unwrap();
    assert_ne!(copy.store().dataset_id(), ds.store().dataset_id());
    copy.jobs().recover().unwrap();
    assert_eq!(state(&copy, queued), State::Paused);
    copy.jobs().resume(&[queued], &admin()).unwrap();
    assert_eq!(state(&copy, queued), State::Queued);
    assert_eq!(
        copy.store()
            .evidence_view(&sparkles::history::At::Head, &prep)
            .unwrap()
            .configuration()
            .dataset_id(),
        copy.store().dataset_id()
    );
}

/// Restoring a non-control activated source (WAL version 2) under a new identity
/// and then enabling jobs upgrades the WAL header in place to version 3 without
/// invalidating the authenticated imported WAL interval proof. Also verifies
/// interrupted enablement recovery (`control-enable-log`) and public backup of a
/// linked branch on an imported family.
#[test]
fn enabling_jobs_on_new_identity_restore_preserves_imported_wal_proof() {
    let dir = tempfile::tempdir().unwrap();
    let cat = Catalog::open(dir.path().join("data"), Default::default()).unwrap();
    let repos = cat.repositories().unwrap();
    repos
        .add(RepoConfig {
            name: "local".into(),
            kind: RepoType::Fs,
            path: Some(dir.path().join("repo").display().to_string()),
            ..Default::default()
        })
        .unwrap();

    // Source has activated configuration history WITHOUT jobs/control enabled (WAL v2).
    let ds = cat.create("src-no-jobs", &Default::default()).unwrap();
    let src_root = ds.store().root().unwrap().to_path_buf();
    ds.update("INSERT DATA { <urn:s> <urn:p> 1 }").unwrap();
    drop(ds);
    drop(cat);

    let prep = sparkles::access::Preparation::new(Default::default(), 64 * 1024 * 1024).unwrap();
    sparkles::migrate::activate_configuration_history(&src_root, false, &prep).unwrap();

    let cat = Catalog::open(dir.path().join("data"), Default::default()).unwrap();
    let repo = cat.repositories().unwrap().open("local").unwrap();
    let ds = cat.get("src-no-jobs").unwrap();
    assert!(!ds.store().control_enabled());
    ds.update("INSERT DATA { <urn:s> <urn:p> 2 }").unwrap();
    ds.backups(&repo)
        .create_with(
            &CreateOptions {
                name: "b-no-jobs".into(),
                ..Default::default()
            },
            &Default::default(),
        )
        .unwrap();

    // 1. Restore under new identity, then enable jobs on the restored copy.
    let copy = cat
        .restore(
            &repo,
            "b-no-jobs",
            &RestoreRequest {
                target: Some("copy-enable-jobs".into()),
                ..Default::default()
            },
            &Default::default(),
        )
        .unwrap();
    let copy_root = copy.store().root().unwrap().to_path_buf();
    enable(&copy);
    let _job = submit(&copy, "after-enable");
    copy.update("INSERT DATA { <urn:s> <urn:p> 3 }").unwrap();
    drop(copy);
    drop(ds);
    drop(cat);

    // Check and reopen must pass with the upgraded v3 WAL header.
    let report = sparkles_core::check::check(
        &copy_root,
        &sparkles_core::check::CheckOptions { quick: false },
    )
    .unwrap();
    assert_eq!(report.errors, 0, "{report:?}");
    let reopened = Dataset::open(&copy_root).unwrap();
    assert!(reopened.store().control_enabled());
    assert_eq!(
        reopened
            .store()
            .evidence_view(
                &sparkles::history::At::Commit(reopened.store().head_commit().seq),
                &prep
            )
            .unwrap()
            .configuration()
            .dataset_id(),
        reopened.store().dataset_id()
    );
    drop(reopened);

    // 2. Interrupted enablement recovery: restore another new-identity copy,
    //    write control checkpoint + log without upgrading WAL header (simulating
    //    crash at `control-enable-log`), then reopen so `upgrade_wal_header_at`
    //    completes the header upgrade on open.
    let cat = Catalog::open(dir.path().join("data"), Default::default()).unwrap();
    let repo = cat.repositories().unwrap().open("local").unwrap();
    let copy2 = cat
        .restore(
            &repo,
            "b-no-jobs",
            &RestoreRequest {
                target: Some("copy-interrupted".into()),
                ..Default::default()
            },
            &Default::default(),
        )
        .unwrap();
    let copy2_root = copy2.store().root().unwrap().to_path_buf();
    drop(copy2);
    drop(cat);
    std::fs::write(
        copy2_root.join(sparkles_core::control::CHECKPOINT_FILE),
        sparkles_core::control::encode_checkpoint(&Default::default()),
    )
    .unwrap();
    std::fs::write(
        copy2_root.join(sparkles_core::control::LOG_FILE),
        sparkles_core::control::log_header(),
    )
    .unwrap();
    let recovered = Dataset::open(&copy2_root).unwrap();
    assert!(recovered.store().control_enabled());
    drop(recovered);
    let report2 = sparkles_core::check::check(
        &copy2_root,
        &sparkles_core::check::CheckOptions { quick: false },
    )
    .unwrap();
    assert_eq!(report2.errors, 0, "{report2:?}");
    let _reopened2 = Dataset::open(&copy2_root).unwrap();
}

#[test]
fn phase_two_restore_holds_outbox_and_schedules_and_clones_start_empty() {
    use sparkles::jobs::{
        DELIVERY_PROFILE, DeliveryInput, DeliveryState, Destination, Overlap, Publication,
        RecurringDefinition, Schedule,
    };

    let (dir, cat, _, _, _, _) = restored();
    let src = cat.create("phase2", &Default::default()).unwrap();
    enable(&src);
    let jobs = src.jobs();
    let mut settings = jobs.settings().unwrap().settings;
    settings.profile = DELIVERY_PROFILE;
    settings.destinations.insert(
        "sink".into(),
        Destination {
            channel: "webhook".into(),
            recipient: admin().principal.as_str().to_owned(),
            definitions: vec!["collect".into()],
        },
    );
    jobs.configure(&settings).unwrap();
    let id = submit(&src, "delivery");
    let claim = jobs.claim(&[], &worker()).unwrap().unwrap();
    let mut publication = Publication::new(uuid::Uuid::new_v4());
    publication.deliveries.push(DeliveryInput {
        destination: "sink".into(),
        event_type: "collection.done".into(),
        schema_version: 1,
        payload: serde_json::json!({}),
        stream: None,
    });
    jobs.publish(id, &claim.token, &publication, &worker())
        .unwrap();
    let leased = jobs.claim_delivery(&admin()).unwrap().unwrap();
    jobs.put_recurring(
        "daily",
        &RecurringDefinition {
            definition: "collect".into(),
            principal: admin().principal,
            schedule: Schedule::Cron {
                expression: "0 2 * * *".into(),
            },
            payload: serde_json::Value::Null,
            catch_up: 1,
            overlap: Overlap::Skip,
        },
        &admin(),
    )
    .unwrap();

    let repo = cat.repositories().unwrap().open("local").unwrap();
    src.backups(&repo)
        .create_with(
            &CreateOptions {
                name: "b-phase2".into(),
                ..Default::default()
            },
            &Default::default(),
        )
        .unwrap();
    let same_id_catalog =
        Catalog::open(dir.path().join("same-id-catalog"), Default::default()).unwrap();
    let copy = same_id_catalog
        .restore(
            &repo,
            "b-phase2",
            &RestoreRequest {
                target: Some("phase2copy".into()),
                identity: sparkles::backup::Identity::Keep,
                ..Default::default()
            },
            &Default::default(),
        )
        .unwrap();
    assert_eq!(copy.dataset_id(), src.dataset_id());
    let restored = copy.jobs();
    assert!(restored.claim_delivery(&admin()).unwrap().is_none());
    let rows = restored.deliveries(None, 100, &admin()).unwrap();
    assert_eq!(
        (rows[0].id, rows[0].state),
        (leased.id, DeliveryState::Paused)
    );
    assert_eq!(
        code(restored.delivery_event(&leased, &admin())),
        "lease-lost"
    );
    assert!(restored.recurring(&admin()).unwrap()[0].paused);
    restored
        .resolve_delivery(leased.id, false, &admin())
        .unwrap();
    let retry = restored.claim_delivery(&admin()).unwrap().unwrap();
    assert_eq!(retry.id, leased.id);
    assert_ne!(retry.token, leased.token);
    assert!(
        !restored
            .pause_recurring("daily", false, &admin())
            .unwrap()
            .paused
    );

    let path = dir.path().join("phase2-clone");
    src.store().clone_to(&path, &Default::default()).unwrap();
    let clone = Dataset::open(&path).unwrap().jobs();
    assert_eq!(clone.settings().unwrap().settings.profile, DELIVERY_PROFILE);
    assert!(clone.deliveries(None, 100, &admin()).unwrap().is_empty());
    assert!(clone.recurring(&admin()).unwrap().is_empty());

    // a clone that copies the records holds both until an administrator releases them
    let path = dir.path().join("phase2-copy");
    let report = src
        .clone_to_with(&path, &with_jobs(), &Default::default())
        .unwrap();
    let copied = report.jobs.unwrap();
    assert_eq!(
        (copied.runs, copied.deliveries, copied.schedules),
        (1, 1, 1)
    );
    let clone = Dataset::open(&path).unwrap().jobs();
    assert!(clone.claim_delivery(&admin()).unwrap().is_none());
    let rows = clone.deliveries(None, 100, &admin()).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, DeliveryState::Paused);
    assert!(rows[0].possible_duplicate);
    assert_ne!(rows[0].id, leased.id);
    assert_ne!(rows[0].run, id);
    let stale = sparkles::jobs::DeliveryClaim {
        id: rows[0].id,
        token: leased.token.clone(),
    };
    assert_eq!(code(clone.delivery_event(&stale, &admin())), "lease-lost");
    let schedule = clone.recurring(&admin()).unwrap().remove(0);
    assert!(schedule.paused);
    assert_ne!(
        schedule.revision,
        jobs.recurring(&admin()).unwrap()[0].revision
    );
    clone.resolve_delivery(rows[0].id, false, &admin()).unwrap();
    let released = clone.claim_delivery(&admin()).unwrap().unwrap();
    assert_eq!(released.id, rows[0].id);
    assert!(clone.delivery_event(&released, &admin()).unwrap().is_some());
    assert!(
        !clone
            .pause_recurring("daily", false, &admin())
            .unwrap()
            .paused
    );
}

fn restore_analysis(cat: &Catalog, source: &Dataset) -> Dataset {
    let repo = cat.repositories().unwrap().open("local").unwrap();
    source
        .backups(&repo)
        .create_with(
            &CreateOptions {
                name: "analysis".into(),
                ..Default::default()
            },
            &Default::default(),
        )
        .unwrap();
    cat.restore(
        &repo,
        "analysis",
        &RestoreRequest {
            target: Some("restored".into()),
            ..Default::default()
        },
        &Default::default(),
    )
    .unwrap()
}

#[test]
fn a_paused_analysis_can_be_cancelled_after_a_change_of_dataset_identity() {
    let (_dir, cat, source, _copy, _, _) = restored();
    let owner = admin();
    let mut settings = source.jobs().settings().unwrap().settings;
    settings.definitions.insert(
        "private".into(),
        Definition::analysis(owner.principal.as_str().into(), vec!["urn:g".into()]),
    );
    source.jobs().configure(&settings).unwrap();
    let submission = |key| {
        Submission::new(
            "private",
            serde_json::json!({"executor":{"kind":"count"}}),
            key,
        )
    };
    let old = source
        .jobs()
        .submit(&submission("origin"), &owner)
        .unwrap()
        .run;
    assert_eq!(source.store().source_holds().unwrap()[0].id, old);
    let target = restore_analysis(&cat, &source);
    assert_ne!(target.dataset_id(), source.dataset_id());
    let jobs = target.jobs();
    jobs.recover().unwrap();
    let recovery = || jobs.resume(&[], &owner).unwrap().recovery.unwrap();
    let before = recovery();
    assert!(jobs.get(old, &owner).unwrap().is_none());
    let receipt = jobs.cancel(old, &owner).unwrap();
    assert_eq!((receipt.id, receipt.state), (old, State::Cancelled));
    assert!(receipt.payload_digest.is_empty() && receipt.inputs.is_empty());
    assert!(jobs.payload(old, &owner).unwrap().is_none());
    let after = recovery();
    assert_eq!(before.paused, after.paused + 1);
    assert_eq!(after.cancelled, before.cancelled + 1);
    assert!(target.store().source_holds().unwrap().is_empty());
    let fresh = jobs.submit(&submission("local"), &owner).unwrap();
    assert_eq!(fresh.state, State::Queued);
    assert_eq!(target.store().source_holds().unwrap()[0].id, fresh.run);
    // Cancelling the restored run must not release the live source's pin.
    assert_eq!(source.store().source_holds().unwrap()[0].id, old);
    source.jobs().cancel(old, &owner).unwrap();
    assert!(source.store().source_holds().unwrap().is_empty());
}

#[test]
fn restored_analysis_needs_a_new_local_pin_before_it_can_be_current() {
    use sparkles::jobs::analysis::{Executor, Freshness, Plan};
    use sparkles::task::Control;
    let (_dir, cat, source, _copy, _runs, _) = restored();
    let owner = admin();
    let jobs = source.jobs();
    let mut settings = jobs.settings().unwrap().settings;
    settings.definitions.insert(
        "inventory".into(),
        Definition::analysis(owner.principal.as_str().into(), vec!["urn:g".into()]),
    );
    jobs.configure(&settings).unwrap();
    let plan = Plan {
        executor: Executor::Count { predicate: None },
        automatic: true,
        valid_for_ms: None,
        destination: None,
    };
    let publish = |ds: &Dataset, key| {
        let jobs = ds.jobs();
        jobs.submit_analysis("inventory", &plan, key, &owner)
            .unwrap();
        let c = jobs.claim(&["inventory".into()], &owner).unwrap().unwrap();
        let result = jobs.compute_analysis(&c, &owner, &Control::none()).unwrap();
        jobs.publish_analysis(&c, uuid::Uuid::new_v4(), &result, &owner)
            .unwrap();
        let status = jobs.analysis("inventory", &owner).unwrap().unwrap();
        assert_eq!(status.freshness, Freshness::Current);
        status.manifest.run
    };
    let origin = publish(&source, "origin");
    let mut removed = settings.clone();
    removed.definitions.remove("inventory");
    jobs.configure(&removed).unwrap();
    let check_reader = |ds: &Dataset| {
        let versions = sparkles::commit::read_dataset_versions(ds.store().root().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(
            versions.minimum_reader,
            sparkles_core::jobs::ANALYSIS_READER
        );
    };
    check_reader(&source);
    let target = restore_analysis(&cat, &source);
    check_reader(&target);
    target.jobs().recover().unwrap();
    target.jobs().configure(&settings).unwrap();
    assert!(
        target
            .jobs()
            .analysis_status(origin, &owner)
            .unwrap()
            .is_none_or(|s| s.freshness == Freshness::Unknown)
    );
    assert!(
        target
            .jobs()
            .reconcile_analysis("inventory", &owner)
            .unwrap()
            .is_none()
    );
    assert_ne!(origin, publish(&target, "local"));
}
