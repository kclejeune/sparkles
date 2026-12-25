//! Durable jobs: the acceptance cases of C26 §8 that a single process shows (A1, A4, A6,
//! A9, A12) and, under `failpoints`, the crash cases (A2, A3, A5, A7).

use super::*;
use crate::Dataset;
use oxrdf::{GraphName, Literal, NamedNode, Quad};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

const G: &str = "urn:g";

fn principal(name: &str) -> NamedNode {
    NamedNode::new_unchecked(format!("urn:x-sparkles:principal:{name}"))
}

fn admin() -> Caller {
    Caller::admin(principal("ops"))
}

fn worker(name: &str) -> Caller {
    Caller::user(principal(name))
}

fn settings() -> Settings {
    let mut s = Settings {
        enabled: true,
        ..Settings::default()
    };
    s.definitions
        .insert("collect".into(), Definition::quads(vec![G.into()]));
    s
}

fn configured(ds: &Dataset) {
    ds.jobs().configure(&settings()).unwrap();
}

fn quad(k: u32) -> Quad {
    Quad::new(
        NamedNode::new_unchecked(format!("urn:s{k}")),
        NamedNode::new_unchecked("urn:p"),
        Literal::new_simple_literal(format!("v{k}")),
        GraphName::NamedNode(NamedNode::new_unchecked(G)),
    )
}

fn has(ds: &Dataset, k: u32) -> bool {
    ds.ask(&format!(
        "ASK {{ GRAPH <{G}> {{ <urn:s{k}> <urn:p> \"v{k}\" }} }}"
    ))
    .unwrap()
}

#[track_caller]
fn code<T: std::fmt::Debug>(r: Result<T>) -> String {
    match r {
        Err(e) => e.code().to_string(),
        Ok(v) => panic!("succeeded: {v:?}"),
    }
}

fn submit(ds: &Dataset, key: &str) -> Submitted {
    ds.jobs()
        .submit(
            &Submission::new("collect", serde_json::json!({"page": 1}), key),
            &admin(),
        )
        .unwrap()
}

fn claim(ds: &Dataset, w: &Caller) -> Claimed {
    ds.jobs().claim(&[], w).unwrap().expect("a run is eligible")
}

fn publication(op: Uuid, k: u32) -> Publication {
    let mut p = Publication::new(op);
    p.insert.push(quad(k));
    p.checkpoint = Some(format!("cursor-{k}"));
    p
}

/// Make the lease this process granted for `run` expire now.
fn expire(ds: &Dataset, run: Uuid) {
    // The test moves a deadline without committing a new lease version.
    *ds.jobs().runtime().index.lock() = Default::default();
    if let Some(v) = ds.jobs().runtime().leases.lock().get_mut(&run) {
        for l in v {
            l.deadline = Instant::now() - Duration::from_millis(1);
        }
    }
}

/// The epoch recovery of a restart writes the interrupted leases in as many frames as
/// their records need, so long principal IRIs never make one frame too large.
#[test]
fn a_restart_interrupts_leases_whose_records_pass_one_frame() {
    let dir = tempfile::tempdir().unwrap();
    let long = |who: &str| {
        NamedNode::new_unchecked(format!(
            "urn:x-sparkles:principal:{who}-{}",
            "p".repeat(500_000)
        ))
    };
    let runs: Vec<Uuid> = {
        let ds = Dataset::open(dir.path()).unwrap();
        let mut s = settings();
        s.definitions.get_mut("collect").unwrap().concurrency = 40;
        ds.jobs().configure(&s).unwrap();
        let submitter = Caller::admin(long("s"));
        let w = Caller::admin(long("w"));
        (0..40)
            .map(|k| {
                ds.jobs()
                    .submit(
                        &Submission::new(
                            "collect",
                            serde_json::json!({ "k": k }),
                            &format!("k{k}"),
                        ),
                        &submitter,
                    )
                    .unwrap();
                ds.jobs().claim(&[], &w).unwrap().unwrap().run
            })
            .collect()
    };
    let ds = Dataset::open(dir.path()).unwrap();
    let r = ds.jobs().recover().unwrap();
    assert!(r.installed);
    assert_eq!(r.interrupted.len(), runs.len());
    for run in runs {
        assert_ne!(
            ds.jobs().get(run, &admin()).unwrap().unwrap().state,
            State::Leased
        );
    }
}

/// `maxControlBytes` counts every record a submission stages, so a principal's IRI
/// that the run and its operation record both carry counts twice.
#[test]
fn the_control_bound_counts_every_staged_record() {
    let ds = Dataset::memory();
    let mut s = settings();
    s.max_control_bytes = 1 << 20;
    ds.jobs().configure(&s).unwrap();
    let long = Caller::admin(NamedNode::new_unchecked(format!(
        "urn:x-sparkles:principal:{}",
        "p".repeat(600_000)
    )));
    let r = ds.jobs().submit(
        &Submission::new("collect", serde_json::json!({"page": 1}), "k1"),
        &long,
    );
    assert_eq!(code(r), "jobs-overloaded");
    // an ordinary submission still fits
    submit(&ds, "k2");
}

#[test]
fn configuration_enables_the_control_keyspace() {
    let ds = Dataset::memory();
    let status = ds.jobs().settings().unwrap();
    assert!(!status.settings.enabled);
    assert!(status.digest.is_none());
    assert!(!status.control);
    configured(&ds);
    let status = ds.jobs().settings().unwrap();
    assert!(status.control);
    assert!(status.revisions.contains_key("collect"));
    // the jobs owner owns no graph, so an ordinary write anywhere stays ordinary
    ds.update("INSERT DATA { GRAPH <urn:x-sparkles:jobs:ledger> { <urn:x> <urn:y> <urn:z> } }")
        .unwrap();
    assert!(
        ds.store()
            .managed_graphs()
            .unwrap()
            .is_none_or(|g| g.owner_of("urn:x-sparkles:jobs:ledger").is_none())
    );
    // disabled settings of an unconfigured dataset write nothing, and an unknown
    // definition kind is refused
    let fresh = Dataset::memory();
    fresh.jobs().configure(&Settings::default()).unwrap();
    assert!(fresh.jobs().settings().unwrap().digest.is_none());
    let mut bad = settings();
    bad.definitions.get_mut("collect").unwrap().kind = "shell".into();
    assert!(fresh.jobs().configure(&bad).is_err());
    // operations before enablement are refused
    assert_eq!(code(submit_result(&fresh, "k")), "unsupported-profile");
}

fn submit_result(ds: &Dataset, key: &str) -> Result<Submitted> {
    ds.jobs().submit(
        &Submission::new("collect", serde_json::json!({"page": 1}), key),
        &admin(),
    )
}

/// The ledger lies outside the RDF dataset: no quad, graph, count or commit of the
/// dataset shows a record, and a transition that changes no quad makes no commit (spec
/// C26 §2.1 and §2.3).
#[test]
fn no_quad_count_or_history_surface_sees_the_ledger() {
    let ds = Dataset::memory();
    ds.update("INSERT DATA { <urn:a> <urn:b> <urn:c> }")
        .unwrap();
    let head = ds.store().head_commit();
    let quads = ds.store().snapshot().len();
    configured(&ds);
    let s = submit(&ds, "k1");
    let w = worker("w");
    let c = claim(&ds, &w);
    ds.jobs().renew(c.run, &c.token, None, None, &w).unwrap();
    // configuration, submission, claim and renewal are no commits
    assert_eq!(ds.store().head_commit(), head);
    assert!(!s.replayed);
    assert_eq!(
        s.commit, head.seq,
        "the submission names the head it follows"
    );
    assert_eq!(ds.store().snapshot().len(), quads);
    let graphs = ds
        .query("SELECT DISTINCT ?g WHERE { GRAPH ?g { ?s ?p ?o } }")
        .unwrap()
        .rows()
        .unwrap();
    assert_eq!(graphs.len(), 0, "no named graph holds a record");
    let count = ds
        .query("SELECT (COUNT(*) AS ?n) WHERE { { ?s ?p ?o } UNION { GRAPH ?g { ?s ?p ?o } } }")
        .unwrap()
        .rows()
        .unwrap();
    assert_eq!(count.len(), 1);
    // the publication is one commit whose counts are its business quads alone
    let p = ds
        .jobs()
        .publish(c.run, &c.token, &publication(Uuid::new_v4(), 1), &w)
        .unwrap();
    assert!(p.committed);
    let after = ds.store().head_commit();
    assert_eq!(
        (after.seq, after.inserted, after.deleted),
        (head.seq + 1, 1, 0)
    );
    assert_eq!(ds.store().snapshot().len(), quads + 1);
    // the typed inspection reads the record
    let view = ds.jobs().get(c.run, &admin()).unwrap().unwrap();
    assert_eq!(view.state, State::Succeeded);
    assert_eq!(view.publication.unwrap().commit, after.seq);
}

/// A result that changes no quad makes no commit: the publication record names the
/// head it follows, the receipt says so, and a retry returns the same receipt (spec C26
/// §4.3).
#[test]
fn a_publication_that_changes_no_quad_makes_no_commit() {
    let ds = Dataset::memory();
    configured(&ds);
    submit(&ds, "k1");
    let w = worker("w");
    let c = claim(&ds, &w);
    let head = ds.store().head_commit();
    let op = Uuid::new_v4();
    let mut p = Publication::new(op);
    p.checkpoint = Some("cursor".into());
    let r = ds.jobs().publish(c.run, &c.token, &p, &w).unwrap();
    assert!(!r.committed);
    assert_eq!(r.commit, head.seq);
    assert_eq!(ds.store().head_commit(), head);
    let again = ds.jobs().publish(c.run, &c.token, &p, &w).unwrap();
    assert!(again.replayed);
    assert_eq!((again.commit, again.committed), (head.seq, false));
    let view = ds.jobs().get(c.run, &admin()).unwrap().unwrap();
    assert_eq!(view.state, State::Succeeded);
    assert_eq!(view.checkpoint.as_deref(), Some("cursor"));
    assert!(!view.publication.unwrap().committed);
}

#[test]
fn a1_submission_is_idempotent_by_key_and_payload() {
    let ds = Dataset::memory();
    configured(&ds);
    let first = submit(&ds, "advisory-1");
    assert!(!first.replayed);
    assert_eq!(first.state, State::Queued);
    let again = ds
        .jobs()
        .submit(
            // member order and whitespace do not change the digest
            &Submission::new("collect", serde_json::json!({"page": 1}), "advisory-1"),
            &admin(),
        )
        .unwrap();
    assert!(again.replayed);
    assert_eq!(again.run, first.run);
    let changed = ds.jobs().submit(
        &Submission::new("collect", serde_json::json!({"page": 2}), "advisory-1"),
        &admin(),
    );
    assert_eq!(code(changed), "idempotency-conflict");
    // another principal's key is another scope
    let other = ds
        .jobs()
        .submit(
            &Submission::new("collect", serde_json::json!({"page": 1}), "advisory-1"),
            &Caller::admin(principal("other")),
        )
        .unwrap();
    assert_ne!(other.run, first.run);
    let view = ds.jobs().get(first.run, &admin()).unwrap().unwrap();
    assert_eq!(view.version, 1);
    assert_eq!(view.attempts, 0);
    assert_eq!(
        ds.jobs()
            .list(&ListFilter::default(), &admin())
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn claim_publish_and_replay_commit_business_quads_checkpoint_and_state_together() {
    let ds = Dataset::memory();
    configured(&ds);
    let s = submit(&ds, "k1");
    let w = worker("w1");
    let c = claim(&ds, &w);
    assert_eq!(c.run, s.run);
    assert_eq!(c.generation, 1);
    assert_eq!(c.number, 1);
    assert_eq!(c.payload, serde_json::json!({"page": 1}));
    assert_eq!(c.graphs, vec![G.to_string()]);
    assert!(
        ds.jobs().claim(&[], &worker("w2")).unwrap().is_none(),
        "concurrency 1"
    );
    let renewed = ds
        .jobs()
        .renew(c.run, &c.token, Some(5_000), Some(c.version), &w)
        .unwrap();
    assert_eq!(renewed.version, c.version + 1);
    let stale = ds.jobs().renew(c.run, &c.token, None, Some(c.version), &w);
    assert!(matches!(stale, Err(Error::PreconditionFailed(_))));
    let op = Uuid::new_v4();
    let head = ds.store().head_commit().seq;
    let p = ds
        .jobs()
        .publish(c.run, &c.token, &publication(op, 1), &w)
        .unwrap();
    assert!(!p.replayed);
    assert_eq!(
        p.commit,
        head + 1,
        "one commit holds the quads and the ledger"
    );
    assert!(has(&ds, 1));
    let view = ds.jobs().get(c.run, &admin()).unwrap().unwrap();
    assert_eq!(view.state, State::Succeeded);
    assert_eq!(view.checkpoint.as_deref(), Some("cursor-1"));
    assert_eq!(view.publication.as_ref().unwrap().commit, p.commit);
    assert_eq!(
        view.attempt.as_ref().unwrap().state,
        ledger::AttemptState::Published
    );
    // the same operation returns the original receipt even after the lease is gone
    let again = ds
        .jobs()
        .publish(c.run, &c.token, &publication(op, 1), &w)
        .unwrap();
    assert!(again.replayed);
    assert_eq!(again.commit, p.commit);
    assert_eq!(ds.store().head_commit().seq, p.commit);
    let other = ds.jobs().publish(c.run, &c.token, &publication(op, 2), &w);
    assert_eq!(code(other), "publication-conflict");
    assert!(!has(&ds, 2));
    // the receipt is the worker's own: a stranger with the operation id learns nothing,
    // as for an unknown run, the worker with a wrong token learns that its lease is
    // lost, and a run the worker never worked on is unknown to it
    let stranger = worker("stranger");
    assert_eq!(
        code(
            ds.jobs()
                .publish(c.run, &c.token, &publication(op, 1), &stranger)
        ),
        "not-found"
    );
    assert_eq!(
        code(
            ds.jobs()
                .publish(Uuid::new_v4(), &c.token, &publication(op, 1), &stranger)
        ),
        "not-found"
    );
    assert_eq!(
        code(ds.jobs().publish(c.run, "wrong", &publication(op, 1), &w)),
        "lease-lost"
    );
    let s2 = submit(&ds, "k2");
    assert_eq!(
        code(ds.jobs().publish(s2.run, &c.token, &publication(op, 1), &w)),
        "not-found"
    );
    assert_eq!(
        code(ds.jobs().renew(s2.run, &c.token, None, None, &stranger)),
        "not-found"
    );
    assert_eq!(
        code(ds.jobs().renew(s2.run, &c.token, None, None, &admin())),
        "lease-lost",
        "the submitter learns the state"
    );
    // a new operation under the finished lease is fenced
    let late = ds
        .jobs()
        .publish(c.run, &c.token, &publication(Uuid::new_v4(), 3), &w);
    assert_eq!(code(late), "lease-lost");
    assert_eq!(
        code(ds.jobs().renew(c.run, &c.token, None, None, &w)),
        "lease-lost"
    );
}

#[test]
fn a4_an_expired_worker_cannot_renew_publish_or_fail_after_another_claims() {
    let ds = Dataset::memory();
    configured(&ds);
    submit(&ds, "k1");
    let a = worker("a");
    let b = worker("b");
    let ca = claim(&ds, &a);
    assert!(
        ds.jobs().claim(&[], &b).unwrap().is_none(),
        "the lease is live"
    );
    expire(&ds, ca.run);
    // the expired attempt may have had an effect, so the run follows its retry policy
    // before another worker takes it over (C26 §4.2)
    assert!(ds.jobs().claim(&[], &b).unwrap().is_none());
    let view = ds.jobs().get(ca.run, &admin()).unwrap().unwrap();
    assert_eq!(view.state, State::RetryWait);
    assert_eq!(
        view.attempt.as_ref().unwrap().state,
        ledger::AttemptState::Expired
    );
    assert!(view.reason.unwrap().contains("the lease expired"));
    assert!(view.next_eligible_ms.unwrap() > ledger::now_ms() - 1_000);
    force_eligible(&ds, ca.run);
    let cb = claim(&ds, &b);
    assert_eq!(cb.run, ca.run);
    assert_eq!(cb.generation, 2);
    assert_eq!(cb.number, 2);
    assert_eq!(
        code(ds.jobs().renew(ca.run, &ca.token, None, None, &a)),
        "lease-lost"
    );
    assert_eq!(
        code(
            ds.jobs()
                .publish(ca.run, &ca.token, &publication(Uuid::new_v4(), 1), &a)
        ),
        "lease-lost"
    );
    let f = Failure {
        transient: true,
        reason: "stalled".into(),
        retry_after_ms: None,
    };
    assert_eq!(
        code(ds.jobs().fail(ca.run, &ca.token, &f, None, &a)),
        "lease-lost"
    );
    assert!(!has(&ds, 1));
    // b's token used by a is refused too
    assert_eq!(
        code(ds.jobs().renew(cb.run, &cb.token, None, None, &a)),
        "lease-lost"
    );
    let p = ds
        .jobs()
        .publish(cb.run, &cb.token, &publication(Uuid::new_v4(), 2), &b)
        .unwrap();
    assert!(has(&ds, 2));
    let view = ds.jobs().get(p.run, &admin()).unwrap().unwrap();
    assert_eq!(view.attempts, 2);
    assert_eq!(view.attempt.unwrap().worker, principal("b").as_str());
}

#[test]
fn a6_cancellation_fences_publication_and_a_terminal_run_is_immutable() {
    let ds = Dataset::memory();
    configured(&ds);
    let s = submit(&ds, "k1");
    let w = worker("w");
    let c = claim(&ds, &w);
    let view = ds.jobs().cancel(c.run, &admin()).unwrap();
    assert_eq!(view.state, State::Cancelled);
    assert!(view.reason.unwrap().contains("may still take effect"));
    assert_eq!(
        code(
            ds.jobs()
                .publish(c.run, &c.token, &publication(Uuid::new_v4(), 1), &w)
        ),
        "lease-lost"
    );
    assert!(!has(&ds, 1));
    assert!(matches!(
        ds.jobs().cancel(c.run, &admin()),
        Err(Error::Conflict(_))
    ));
    // the submitter may cancel a queued run, a stranger cannot see it
    let s2 = submit(&ds, "k2");
    assert!(
        ds.jobs()
            .get(s2.run, &worker("stranger"))
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        ds.jobs().cancel(s2.run, &worker("stranger")),
        Err(Error::NotFound(_))
    ));
    ds.jobs().cancel(s2.run, &admin()).unwrap();
    // an explicit retry makes a new run that links the old one
    let r = ds.jobs().retry(s.run, "k1-retry", &admin()).unwrap();
    assert_ne!(r.run, s.run);
    let view = ds.jobs().get(r.run, &admin()).unwrap().unwrap();
    assert_eq!(view.retry_of, Some(s.run));
    assert_eq!(view.state, State::Queued);
    assert!(matches!(
        ds.jobs().retry(r.run, "again", &admin()),
        Err(Error::Conflict(_))
    ));
}

#[test]
fn failures_retry_with_backoff_within_attempts_and_end_otherwise() {
    let ds = Dataset::memory();
    let mut s = settings();
    s.definitions.get_mut("collect").unwrap().attempts = 2;
    ds.jobs().configure(&s).unwrap();
    submit(&ds, "k1");
    let w = worker("w");
    let c = claim(&ds, &w);
    let transient = Failure {
        transient: true,
        reason: "503 from the source\u{0007}".into(),
        retry_after_ms: Some(30_000),
    };
    let view = ds
        .jobs()
        .fail(c.run, &c.token, &transient, None, &w)
        .unwrap();
    assert_eq!(view.state, State::RetryWait);
    let next = view.next_eligible_ms.unwrap();
    assert!(next >= ledger::now_ms() + 29_000, "Retry-After is honored");
    let a = view.attempt.unwrap();
    assert_eq!(a.state, ledger::AttemptState::Failed);
    assert_eq!(a.diagnostic.as_deref(), Some("503 from the source"));
    assert!(
        ds.jobs().claim(&[], &w).unwrap().is_none(),
        "not yet eligible"
    );
    assert_eq!(
        code(ds.jobs().renew(c.run, &c.token, None, None, &w)),
        "lease-lost"
    );
    // make it eligible now and exhaust the attempts
    force_eligible(&ds, c.run);
    let c2 = claim(&ds, &w);
    assert_eq!(c2.number, 2);
    let view = ds
        .jobs()
        .fail(c2.run, &c2.token, &transient, None, &w)
        .unwrap();
    assert_eq!(view.state, State::Failed);
    assert!(view.reason.unwrap().contains("exhausted"));
    // a permanent failure ends a run at once
    submit(&ds, "k2");
    let c3 = claim(&ds, &w);
    let permanent = Failure {
        transient: false,
        reason: "schema rejected".into(),
        retry_after_ms: None,
    };
    let view = ds
        .jobs()
        .fail(c3.run, &c3.token, &permanent, None, &w)
        .unwrap();
    assert_eq!(view.state, State::Failed);
    assert_eq!(view.attempts, 1);
    let failed = ds
        .jobs()
        .list(
            &ListFilter {
                state: Some(State::Failed),
                ..Default::default()
            },
            &admin(),
        )
        .unwrap();
    assert_eq!(failed.len(), 2);
}

/// Move a waiting run's eligibility into the past through the typed path a test owns:
/// an administrator's cancel and retry would make a new run, so this rewrites the one
/// value under the capability, as a clock change in a later process would.
fn force_eligible(ds: &Dataset, run: Uuid) {
    let store = ds.store();
    let cap = store
        .control_writer(crate::store::ControlOwner::Jobs)
        .unwrap();
    let mut t = store.write();
    t.set_control(cap).unwrap();
    let base = t.control_base().unwrap();
    let mut l = ledger::Ledger::new(&base);
    let old = l.run_header(run).unwrap().unwrap();
    let mut ch = ledger::Changes::default();
    ch.run(&old).next_eligible_ms = Some(0);
    ch.apply(&mut t).unwrap();
    t.commit().unwrap();
}

#[test]
fn a12_invalid_results_publish_nothing_and_overload_stores_no_run() {
    let ds = Dataset::memory();
    let mut s = settings();
    s.max_queued = 1;
    s.definitions.get_mut("collect").unwrap().max_output_quads = 1;
    ds.jobs().configure(&s).unwrap();
    submit(&ds, "k1");
    assert_eq!(code(submit_result(&ds, "k2")), "jobs-overloaded");
    let w = worker("w");
    let c = claim(&ds, &w);
    let head = ds.store().head_commit().seq;
    // too many quads
    let mut p = publication(Uuid::new_v4(), 1);
    p.insert.push(quad(2));
    assert!(matches!(
        ds.jobs().publish(c.run, &c.token, &p, &w),
        Err(Error::Invalid(_))
    ));
    // a graph outside the definition
    let mut p = Publication::new(Uuid::new_v4());
    p.insert.push(Quad::new(
        NamedNode::new_unchecked("urn:s"),
        NamedNode::new_unchecked("urn:p"),
        Literal::new_simple_literal("v"),
        GraphName::NamedNode(NamedNode::new_unchecked("urn:elsewhere")),
    ));
    assert!(matches!(
        ds.jobs().publish(c.run, &c.token, &p, &w),
        Err(Error::NotPermitted(_))
    ));
    assert_eq!(
        ds.store().head_commit().seq,
        head,
        "refusals commit nothing"
    );
    let view = ds.jobs().get(c.run, &admin()).unwrap().unwrap();
    assert_eq!(
        view.state,
        State::Leased,
        "the lease survives a refused result"
    );
    let ok = ds
        .jobs()
        .publish(c.run, &c.token, &publication(Uuid::new_v4(), 1), &w)
        .unwrap();
    assert!(!ok.replayed);
    assert!(has(&ds, 1));
    // the queue has room again
    submit(&ds, "k2");
}

#[test]
fn a_changed_definition_stops_claims_and_a_worker_grant_restricts_them() {
    let ds = Dataset::memory();
    let mut s = settings();
    s.definitions.get_mut("collect").unwrap().workers = vec![principal("w").as_str().into()];
    ds.jobs().configure(&s).unwrap();
    submit(&ds, "k1");
    assert!(ds.jobs().claim(&[], &worker("other")).unwrap().is_none());
    assert!(
        ds.jobs()
            .claim(&["other-def".into()], &worker("w"))
            .unwrap()
            .is_none()
    );
    // editing the definition changes its revision, so the accepted run waits
    s.definitions.get_mut("collect").unwrap().attempts = 3;
    ds.jobs().configure(&s).unwrap();
    assert!(ds.jobs().claim(&[], &worker("w")).unwrap().is_none());
    let view = ds
        .jobs()
        .get(submit(&ds, "k1").run, &admin())
        .unwrap()
        .unwrap();
    assert_eq!(view.state, State::Queued);
    // restoring it lets the run go
    s.definitions.get_mut("collect").unwrap().attempts = 8;
    ds.jobs().configure(&s).unwrap();
    assert!(ds.jobs().claim(&[], &worker("w")).unwrap().is_some());
    // jobs cannot be disabled under a live run
    let mut off = s.clone();
    off.enabled = false;
    assert!(matches!(ds.jobs().configure(&off), Err(Error::Conflict(_))));
}

#[test]
fn a_removed_disabled_or_edited_definition_fences_the_lease() {
    let ds = Dataset::memory();
    let mut s = settings();
    s.definitions.get_mut("collect").unwrap().workers = vec![principal("w").as_str().into()];
    ds.jobs().configure(&s).unwrap();
    submit(&ds, "k1");
    let w = worker("w");
    let f = Failure {
        transient: true,
        reason: "stalled".into(),
        retry_after_ms: None,
    };
    let fenced = |c: &Claimed| {
        let head = ds.store().head_commit().seq;
        assert_eq!(
            code(ds.jobs().renew(c.run, &c.token, None, None, &w)),
            "lease-lost"
        );
        assert_eq!(
            code(
                ds.jobs()
                    .publish(c.run, &c.token, &publication(Uuid::new_v4(), 1), &w)
            ),
            "lease-lost"
        );
        assert_eq!(
            code(ds.jobs().fail(c.run, &c.token, &f, None, &w)),
            "lease-lost"
        );
        assert!(!has(&ds, 1));
        assert_eq!(
            ds.store().head_commit().seq,
            head,
            "refusals commit nothing"
        );
        let view = ds.jobs().get(c.run, &admin()).unwrap().unwrap();
        assert_eq!(view.state, State::Leased);
    };
    // the worker is removed from the definition
    let c = claim(&ds, &w);
    let mut revoked = s.clone();
    revoked.definitions.get_mut("collect").unwrap().workers =
        vec![principal("other").as_str().into()];
    ds.jobs().configure(&revoked).unwrap();
    fenced(&c);
    // restoring the definition restores the lease, and disabling it fences again
    ds.jobs().configure(&s).unwrap();
    ds.jobs().renew(c.run, &c.token, None, None, &w).unwrap();
    let mut disabled = s.clone();
    disabled.definitions.get_mut("collect").unwrap().enabled = false;
    ds.jobs().configure(&disabled).unwrap();
    fenced(&c);
    // an edit of the definition's bounds is another revision
    let mut edited = s.clone();
    edited
        .definitions
        .get_mut("collect")
        .unwrap()
        .graphs
        .push("urn:h".into());
    ds.jobs().configure(&edited).unwrap();
    fenced(&c);
    // and its removal
    let mut removed = s.clone();
    removed.definitions.clear();
    ds.jobs().configure(&removed).unwrap();
    fenced(&c);
    ds.jobs().configure(&s).unwrap();
    ds.jobs()
        .publish(c.run, &c.token, &publication(Uuid::new_v4(), 1), &w)
        .unwrap();
    assert!(has(&ds, 1));
}

#[test]
fn equal_definitions_and_retries_have_separate_operation_scopes() {
    let ds = Dataset::memory();
    let mut s = settings();
    let same = s.definitions["collect"].clone();
    s.definitions.insert("collect2".into(), same);
    ds.jobs().configure(&s).unwrap();
    let a = submit(&ds, "k1");
    let b = ds
        .jobs()
        .submit(
            &Submission::new("collect2", serde_json::json!({"page": 1}), "k1"),
            &admin(),
        )
        .unwrap();
    assert!(
        !b.replayed,
        "an equal definition under another name is another scope"
    );
    assert_ne!(a.run, b.run);
    // a retry under the predecessor's key is a new run, not the predecessor's receipt
    ds.jobs().cancel(a.run, &admin()).unwrap();
    let r = ds.jobs().retry(a.run, "k1", &admin()).unwrap();
    assert!(!r.replayed);
    assert_ne!(r.run, a.run);
    assert_eq!(r.state, State::Queued);
    let again = ds.jobs().retry(a.run, "k1", &admin()).unwrap();
    assert!(again.replayed);
    assert_eq!(again.run, r.run);
    // a retry of another predecessor of the same definition under the same key is a
    // conflict, not a replay
    let a2 = submit(&ds, "k2");
    ds.jobs().cancel(a2.run, &admin()).unwrap();
    assert_eq!(
        code(ds.jobs().retry(a2.run, "k1", &admin())),
        "idempotency-conflict"
    );
    // and another definition's retry is another scope
    ds.jobs().cancel(b.run, &admin()).unwrap();
    assert!(!ds.jobs().retry(b.run, "k1", &admin()).unwrap().replayed);
}

#[test]
fn a_changed_checkpoint_or_input_set_under_a_known_key_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    ds.update("INSERT DATA { <urn:a> <urn:b> <urn:c> }")
        .unwrap();
    ds.update("INSERT DATA { <urn:a> <urn:b> <urn:d> }")
        .unwrap();
    configured(&ds);
    let branch = ds.store().branch_id();
    let input = |seq| crate::branch::CommitRef {
        branch_id: branch,
        seq,
    };
    let mut sub = Submission::new("collect", serde_json::json!({"page": 1}), "k1");
    sub.checkpoint = Some("cursor-0".into());
    sub.inputs = vec![input(2), input(1)];
    let first = ds.jobs().submit(&sub, &admin()).unwrap();
    // the input order is not part of the request
    let mut reordered = sub.clone();
    reordered.inputs = vec![input(1), input(2), input(2)];
    let again = ds.jobs().submit(&reordered, &admin()).unwrap();
    assert!(again.replayed);
    assert_eq!(again.run, first.run);
    let mut other_checkpoint = sub.clone();
    other_checkpoint.checkpoint = Some("cursor-1".into());
    assert_eq!(
        code(ds.jobs().submit(&other_checkpoint, &admin())),
        "idempotency-conflict"
    );
    let mut no_checkpoint = sub.clone();
    no_checkpoint.checkpoint = None;
    assert_eq!(
        code(ds.jobs().submit(&no_checkpoint, &admin())),
        "idempotency-conflict"
    );
    let mut empty_checkpoint = sub.clone();
    empty_checkpoint.checkpoint = Some(String::new());
    assert_eq!(
        code(ds.jobs().submit(&empty_checkpoint, &admin())),
        "idempotency-conflict"
    );
    let mut fewer_inputs = sub.clone();
    fewer_inputs.inputs = vec![input(1)];
    assert_eq!(
        code(ds.jobs().submit(&fewer_inputs, &admin())),
        "idempotency-conflict"
    );
    // refused submissions leave no hold under a run that does not exist
    let holds = ds.store().source_holds().unwrap();
    assert_eq!(holds.len(), 1);
    assert_eq!(holds[0].id, first.run);
    // a publication's absent checkpoint is not an empty one
    let mut absent = Publication::new(Uuid::new_v4());
    absent.insert.push(quad(1));
    let mut empty = absent.clone();
    empty.checkpoint = Some(String::new());
    assert_ne!(absent.digest(), empty.digest());
    // more inputs than a run may pin are refused before anything is held
    let mut many = Submission::new("collect", serde_json::json!({}), "k-many");
    many.inputs = (0..=sparkles_core::jobs::MAX_INPUTS as u64)
        .map(|i| crate::branch::CommitRef {
            branch_id: Uuid::new_v4(),
            seq: i,
        })
        .collect();
    assert!(matches!(
        ds.jobs().submit(&many, &admin()),
        Err(Error::Invalid(_))
    ));
    assert_eq!(ds.store().source_holds().unwrap().len(), 1);
}

#[test]
fn a_submitter_whose_view_cannot_write_a_definition_graph_is_refused() {
    let ds = Dataset::memory();
    configured(&ds);
    use crate::access::{GraphAccess, GraphRule, Graphs};
    let only = |g: &str| {
        Arc::new(GraphAccess::graphs(
            Graphs::All,
            Graphs::Only(GraphRule::new([g], &[])),
        ))
    };
    let mut restricted = Caller::user(principal("narrow"));
    restricted.write = Some(only("urn:other"));
    assert!(matches!(
        ds.jobs().submit(
            &Submission::new("collect", serde_json::json!({}), "k1"),
            &restricted
        ),
        Err(Error::NotPermitted(_))
    ));
    restricted.write = Some(only(G));
    ds.jobs()
        .submit(
            &Submission::new("collect", serde_json::json!({}), "k1"),
            &restricted,
        )
        .unwrap();
}

#[test]
fn an_expired_lease_and_an_overdue_retry_end_at_the_horizon() {
    let ds = Dataset::memory();
    let mut s = settings();
    s.definitions.get_mut("collect").unwrap().retry_horizon_ms = 1_500;
    ds.jobs().configure(&s).unwrap();
    let w = worker("w");
    // a transient failure waits within the horizon, and a claim after the horizon ends
    // the run instead of taking it
    submit(&ds, "k1");
    let c = claim(&ds, &w);
    let f = Failure {
        transient: true,
        reason: String::new(),
        retry_after_ms: None,
    };
    let view = ds.jobs().fail(c.run, &c.token, &f, None, &w).unwrap();
    assert_eq!(view.state, State::RetryWait);
    force_eligible(&ds, c.run);
    std::thread::sleep(Duration::from_millis(1_600));
    assert!(ds.jobs().claim(&[], &w).unwrap().is_none());
    let view = ds.jobs().get(c.run, &admin()).unwrap().unwrap();
    assert_eq!(view.state, State::Failed);
    assert!(view.reason.unwrap().contains("horizon"));
    // an expired lease past the horizon ends the run too
    submit(&ds, "k2");
    let c2 = claim(&ds, &w);
    std::thread::sleep(Duration::from_millis(1_600));
    expire(&ds, c2.run);
    assert!(ds.jobs().claim(&[], &w).unwrap().is_none());
    let view = ds.jobs().get(c2.run, &admin()).unwrap().unwrap();
    assert_eq!(view.state, State::Failed);
    assert_eq!(view.attempt.unwrap().state, ledger::AttemptState::Expired);
}

#[test]
fn a_requested_delay_past_the_horizon_fails_instead_of_scheduling_in_the_past() {
    let ds = Dataset::memory();
    configured(&ds);
    let w = worker("w");
    for delay in [
        u64::MAX,
        i64::MAX as u64 + 1,
        i64::MAX as u64,
        48 * 3_600_000,
    ] {
        let s = submit(&ds, &format!("k-{delay}"));
        let c = claim(&ds, &w);
        assert_eq!(c.run, s.run);
        let f = Failure {
            transient: true,
            reason: "slow".into(),
            retry_after_ms: Some(delay),
        };
        let view = ds.jobs().fail(c.run, &c.token, &f, None, &w).unwrap();
        assert_eq!(view.state, State::Failed, "delay {delay}");
        assert!(view.next_eligible_ms.is_none());
        assert!(view.reason.unwrap().contains("passes the retry horizon"));
    }
    // a delay within the horizon is honored
    let s = submit(&ds, "k-fine");
    let c = claim(&ds, &w);
    assert_eq!(c.run, s.run);
    let f = Failure {
        transient: true,
        reason: String::new(),
        retry_after_ms: Some(3_600_000),
    };
    let view = ds.jobs().fail(c.run, &c.token, &f, None, &w).unwrap();
    assert_eq!(view.state, State::RetryWait);
    assert!(view.next_eligible_ms.unwrap() >= ledger::now_ms() + 3_599_000);
}

#[test]
fn a_run_header_carries_no_payload_or_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    ds.update("INSERT DATA { <urn:a> <urn:b> <urn:c> }")
        .unwrap();
    configured(&ds);
    let mut sub = Submission::new("collect", serde_json::json!({"big": "x"}), "k1");
    sub.checkpoint = Some("c".repeat(1024));
    sub.inputs.push(crate::branch::CommitRef {
        branch_id: ds.store().branch_id(),
        seq: ds.store().head_commit().seq,
    });
    let s = ds.jobs().submit(&sub, &admin()).unwrap();
    let state = ds.store().control_state().unwrap();
    let mut l = ledger::Ledger::new(&state);
    let header = l.run_header(s.run).unwrap().unwrap();
    assert!(header.payload.is_empty());
    assert!(header.inputs.is_empty());
    assert!(header.checkpoint.is_none());
    assert_eq!(header.state, State::Queued);
    let full = l.run(s.run).unwrap().unwrap();
    assert_eq!(full.payload, r#"{"big":"x"}"#);
    assert_eq!(full.inputs.len(), 1);
    assert_eq!(full.checkpoint.as_deref().map(str::len), Some(1024));
    assert_eq!(full.payload_digest, header.payload_digest);
}

/// `f` on a new thread, whose next renewal or failure of `ds` pauses after its commit
/// returned, when the writer is released and before the runtime sees the outcome, with
/// the channel that says it paused and the one that resumes it.
fn paused<T: Send + 'static>(
    ds: &Dataset,
    f: impl FnOnce() -> T + Send + 'static,
) -> (
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::Sender<()>,
    std::thread::JoinHandle<T>,
) {
    let (ready, ready_rx) = std::sync::mpsc::channel();
    let (resume_tx, resume) = std::sync::mpsc::channel::<()>();
    *ds.jobs().runtime().after_commit.lock() = Some(Box::new(move || {
        let _ = ready.send(());
        let _ = resume.recv_timeout(Duration::from_secs(30));
    }));
    (ready_rx, resume_tx, std::thread::spawn(f))
}

fn lease_ms(ds: &Dataset, ms: u64) {
    let mut s = settings();
    s.definitions.get_mut("collect").unwrap().lease_ms = ms;
    ds.jobs().configure(&s).unwrap();
}

#[cfg(feature = "failpoints")]
#[test]
fn a_refused_renewal_paused_after_the_writer_does_not_extend_the_lease() {
    let ds = Dataset::memory();
    // long enough that a loaded machine reaches the renewal's commit within the lease
    lease_ms(&ds, 1500);
    submit(&ds, "k");
    let c = claim(&ds, &worker("w"));
    ds.store()
        .refuse_next_control_frame(|| Error::Conflict("refused under the writer".into()));
    let (d, run, token) = (ds.clone(), c.run, c.token.clone());
    let (ready, resume, h) = paused(&ds, move || {
        d.jobs()
            .renew(run, &token, Some(60_000), None, &worker("w"))
    });
    if ready.recv_timeout(Duration::from_secs(30)).is_err() {
        panic!("the renewal did not reach its commit: {:?}", h.join());
    }
    // past the committed deadline, while the refused renewal has not returned
    std::thread::sleep(Duration::from_millis(1600));
    let published = ds.jobs().publish(
        c.run,
        &c.token,
        &publication(Uuid::new_v4(), 1),
        &worker("w"),
    );
    resume.send(()).unwrap();
    assert!(h.join().unwrap().is_err());
    assert!(
        code(published).contains("lease-lost"),
        "a refused renewal authorized a publication past the committed deadline"
    );
}

#[cfg(feature = "failpoints")]
#[test]
fn two_refused_renewals_do_not_revive_an_abandoned_deadline() {
    let ds = Dataset::memory();
    lease_ms(&ds, 1500);
    submit(&ds, "k");
    let c = claim(&ds, &worker("w"));
    let renew = |ds: &Dataset| {
        let (d, run, token) = (ds.clone(), c.run, c.token.clone());
        paused(ds, move || {
            d.jobs()
                .renew(run, &token, Some(60_000), None, &worker("w"))
        })
    };
    ds.store()
        .refuse_next_control_frame(|| Error::Conflict("refused under the writer".into()));
    let (a_ready, a_resume, a) = renew(&ds);
    if a_ready.recv_timeout(Duration::from_secs(30)).is_err() {
        panic!("renewal a did not reach its commit: {:?}", a.join());
    }
    ds.store()
        .refuse_next_control_frame(|| Error::Conflict("refused under the writer".into()));
    let (b_ready, b_resume, b) = renew(&ds);
    if b_ready.recv_timeout(Duration::from_secs(30)).is_err() {
        panic!("renewal b did not reach its commit: {:?}", b.join());
    }
    a_resume.send(()).unwrap();
    assert!(a.join().unwrap().is_err());
    b_resume.send(()).unwrap();
    assert!(b.join().unwrap().is_err());
    std::thread::sleep(Duration::from_millis(1600));
    assert!(
        code(ds.jobs().renew(c.run, &c.token, None, None, &worker("w"))).contains("lease-lost"),
        "two refused renewals left an extension of the expired lease"
    );
}

#[cfg(feature = "failpoints")]
#[test]
fn a_refused_or_unwinding_lease_commit_leaves_the_deadlines_of_committed_leases() {
    // the runtime by itself: a deadline counts only at the version it was recorded
    // under, a grant that is not kept removes only its own entry, and a kept one drops
    // the older versions
    let rt = Runtime::default();
    let run = Uuid::new_v4();
    let a = rt.grant(run, 2, 60_000);
    assert!(
        rt.lease_expired(run, 1),
        "a deadline of an uncommitted version"
    );
    drop(a);
    let b = rt.grant(run, 2, 60_000);
    b.keep();
    assert!(!rt.lease_expired(run, 2));
    let c = rt.grant(run, 3, 120_000);
    drop(c);
    assert!(!rt.lease_expired(run, 2), "c's rollback left b's deadline");
    assert!(rt.lease_expired(run, 3));
    // two pending grants of one version: the later replaces the earlier, and neither
    // rollback revives anything
    let d = rt.grant(run, 3, 120_000);
    let e = rt.grant(run, 3, 120_000);
    drop(d);
    drop(e);
    assert!(rt.lease_expired(run, 3));
    assert!(!rt.lease_expired(run, 2));
    let f = rt.grant(run, 3, 60_000);
    f.keep();
    assert!(
        rt.lease_expired(run, 2),
        "a kept grant drops the older versions"
    );
    let g = rt.grant(Uuid::new_v4(), 1, 60_000);
    let other = g.run;
    drop(g);
    assert!(
        rt.lease_expired(other, 1),
        "a fresh grant that is not kept is gone"
    );
    // a claim whose commit is refused leaves no deadline, and the next claim takes
    // the run with a live lease
    let ds = Dataset::memory();
    configured(&ds);
    submit(&ds, "k1");
    ds.store()
        .refuse_next_control_frame(|| Error::Conflict("refused under the writer".into()));
    assert!(matches!(
        ds.jobs().claim(&[], &worker("a")),
        Err(Error::Conflict(_))
    ));
    let cb = claim(&ds, &worker("b"));
    assert_eq!(cb.generation, 1);
    ds.jobs()
        .renew(cb.run, &cb.token, None, None, &worker("b"))
        .unwrap();
    // a renewal that unwinds does not extend the lease
    let ds = Dataset::memory();
    let mut s = settings();
    s.definitions.get_mut("collect").unwrap().lease_ms = 200;
    ds.jobs().configure(&s).unwrap();
    submit(&ds, "k1");
    let w = worker("w");
    let c = claim(&ds, &w);
    ds.store()
        .refuse_next_control_frame(|| panic!("the frame unwinds"));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ds.jobs().renew(c.run, &c.token, Some(60_000), None, &w)
    }));
    assert!(r.is_err());
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(
        code(ds.jobs().renew(c.run, &c.token, None, None, &w)),
        "lease-lost",
        "the uncommitted extension did not survive"
    );
    // and a refused renewal keeps the previous deadline
    submit(&ds, "k2");
    let c2 = claim(&ds, &w);
    ds.store()
        .refuse_next_control_frame(|| Error::Conflict("refused under the writer".into()));
    assert!(matches!(
        ds.jobs().renew(c2.run, &c2.token, Some(60_000), None, &w),
        Err(Error::Conflict(_))
    ));
    ds.jobs().renew(c2.run, &c2.token, None, None, &w).unwrap();
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(
        code(ds.jobs().renew(c2.run, &c2.token, None, None, &w)),
        "lease-lost"
    );
}

#[test]
fn an_expired_run_keeps_the_retry_policy_it_was_accepted_with() {
    let ds = Dataset::memory();
    let mut original = settings();
    original.definitions.get_mut("collect").unwrap().workers = vec![principal("w").as_str().into()];
    ds.jobs().configure(&original).unwrap();
    let r = submit(&ds, "k1");
    let w = worker("w");
    let c = claim(&ds, &w);
    assert_eq!(c.run, r.run);
    // the definition now allows one attempt, which the accepted run does not adopt
    let mut edited = original.clone();
    edited.definitions.get_mut("collect").unwrap().attempts = 1;
    ds.jobs().configure(&edited).unwrap();
    expire(&ds, r.run);
    assert!(
        ds.jobs()
            .claim(&["other".into()], &worker("unadmitted"))
            .unwrap()
            .is_none()
    );
    let view = ds.jobs().get(r.run, &admin()).unwrap().unwrap();
    assert_eq!(view.state, State::RetryWait, "{view:?}");
    assert_eq!(view.attempts, 1);
    // a removed definition leaves the run waiting too, and restoring it lets it go on
    let mut removed = original.clone();
    removed.definitions.clear();
    ds.jobs().configure(&removed).unwrap();
    force_eligible(&ds, r.run);
    assert!(ds.jobs().claim(&[], &w).unwrap().is_none());
    assert_eq!(
        ds.jobs().get(r.run, &admin()).unwrap().unwrap().state,
        State::RetryWait
    );
    ds.jobs().configure(&original).unwrap();
    let c2 = claim(&ds, &w);
    assert_eq!(c2.run, r.run);
    assert_eq!(c2.number, 2);
    // a restart under a removed definition waits as well
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    ds.jobs().configure(&original).unwrap();
    let r = submit(&ds, "k1");
    claim(&ds, &w);
    ds.jobs().configure(&removed).unwrap();
    drop(ds);
    let ds = Dataset::open(dir.path()).unwrap();
    assert_eq!(ds.jobs().recover().unwrap().interrupted, vec![r.run]);
    assert_eq!(
        ds.jobs().get(r.run, &admin()).unwrap().unwrap().state,
        State::RetryWait
    );
}

#[cfg(feature = "failpoints")]
#[test]
fn a_refused_submission_commit_releases_its_hold() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    ds.update("INSERT DATA { <urn:a> <urn:b> <urn:c> }")
        .unwrap();
    configured(&ds);
    let mut sub = Submission::new("collect", serde_json::json!({}), "k1");
    sub.inputs.push(crate::branch::CommitRef {
        branch_id: ds.store().branch_id(),
        seq: ds.store().head_commit().seq,
    });
    ds.store()
        .refuse_next_control_frame(|| Error::Conflict("refused under the writer".into()));
    assert!(matches!(
        ds.jobs().submit(&sub, &admin()),
        Err(Error::Conflict(_))
    ));
    assert!(ds.store().source_holds().unwrap().is_empty());
    assert!(
        ds.jobs()
            .list(&ListFilter::default(), &admin())
            .unwrap()
            .is_empty()
    );
    let s = ds.jobs().submit(&sub, &admin()).unwrap();
    assert_eq!(ds.store().source_holds().unwrap()[0].id, s.run);
}

#[cfg(feature = "failpoints")]
#[test]
fn a_storage_or_managed_refusal_of_a_submission_releases_its_hold() {
    let refusals: [fn() -> Error; 2] = [
        || Error::StorageFull("the reserve would be exceeded".into()),
        || {
            crate::managed::ManagedError::error(
                crate::managed::ManagedErrorKind::Protected,
                "a managed graph",
            )
        },
    ];
    for (i, refusal) in refusals.into_iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update("INSERT DATA { <urn:a> <urn:b> <urn:c> }")
            .unwrap();
        configured(&ds);
        let mut sub = Submission::new("collect", serde_json::json!({}), "k1");
        sub.inputs.push(crate::branch::CommitRef {
            branch_id: ds.store().branch_id(),
            seq: ds.store().head_commit().seq,
        });
        ds.store().refuse_next_control_frame(refusal);
        let r = ds.jobs().submit(&sub, &admin());
        assert!(r.is_err(), "refusal {i}");
        assert!(
            ds.store().source_holds().unwrap().is_empty(),
            "refusal {i} left the hold of {r:?}"
        );
    }
}

#[test]
fn inputs_are_held_until_the_run_is_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    ds.update("INSERT DATA { <urn:a> <urn:b> <urn:c> }")
        .unwrap();
    configured(&ds);
    let head = ds.store().head_commit().seq;
    let mut sub = Submission::new("collect", serde_json::json!({}), "k1");
    sub.inputs.push(crate::branch::CommitRef {
        branch_id: ds.store().branch_id(),
        seq: head,
    });
    let s = ds.jobs().submit(&sub, &admin()).unwrap();
    let holds = ds.store().source_holds().unwrap();
    assert_eq!(holds.len(), 1);
    assert_eq!(holds[0].id, s.run);
    assert_eq!(holds[0].owner, OwnerKind::Jobs);
    assert!(
        ds.jobs().reconcile_holds(0).unwrap().is_empty(),
        "a live run keeps its hold"
    );
    let w = worker("w");
    let c = claim(&ds, &w);
    assert_eq!(c.inputs.len(), 1);
    ds.jobs()
        .publish(c.run, &c.token, &publication(Uuid::new_v4(), 1), &w)
        .unwrap();
    assert!(ds.store().source_holds().unwrap().is_empty());
}

#[test]
fn an_enablement_interrupted_after_the_reader_rose_reopens_and_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    ds.update("INSERT DATA { <urn:a> <urn:b> <urn:c> }")
        .unwrap();
    ds.store().require_dataset_reader(READER).unwrap();
    drop(ds);
    let ds = Dataset::open(dir.path()).unwrap();
    assert!(ds.ask("ASK { <urn:a> <urn:b> <urn:c> }").unwrap());
    configured(&ds);
    submit(&ds, "k1");
}

#[test]
fn the_dataset_reader_rises_to_nine_and_the_branch_handle_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    configured(&ds);
    let file: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("dataset.json")).unwrap()).unwrap();
    assert_eq!(file["minimumReader"], READER);
    assert!(dir.path().join("jobs.json").exists());
    ds.create_branch("dev", &Default::default()).unwrap();
    let dev = ds.branch("dev").unwrap();
    assert!(matches!(dev.jobs().settings(), Err(Error::Invalid(_))));
    assert!(matches!(submit_result(&dev, "k"), Err(Error::Invalid(_))));
}

#[cfg(feature = "failpoints")]
mod crashes {
    use super::*;
    use std::sync::Arc;

    fn crash<T>(ds: &Dataset, at: &'static str, f: impl FnOnce() -> Result<T>) {
        ds.store()
            .set_failpoint(at, Some(Arc::new(|_| panic!("crash"))));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        assert!(r.is_err(), "{at} was reached");
        ds.store().set_failpoint(at, None);
    }

    #[test]
    fn a2_a_submission_that_stops_before_its_commit_leaves_no_run() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        configured(&ds);
        crash(&ds, "jobs-before-commit", || submit_result(&ds, "k1"));
        drop(ds);
        let ds = Dataset::open(dir.path()).unwrap();
        assert!(
            ds.jobs()
                .list(&ListFilter::default(), &admin())
                .unwrap()
                .is_empty()
        );
        let s = submit(&ds, "k1");
        assert!(!s.replayed);
    }

    #[test]
    fn a2_a_submission_that_stops_after_its_commit_is_replayed() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        configured(&ds);
        crash(&ds, "jobs-committed", || submit_result(&ds, "k1"));
        drop(ds);
        let ds = Dataset::open(dir.path()).unwrap();
        let runs = ds.jobs().list(&ListFilter::default(), &admin()).unwrap();
        assert_eq!(runs.len(), 1);
        let s = submit(&ds, "k1");
        assert!(s.replayed);
        assert_eq!(s.run, runs[0].id);
    }

    #[test]
    fn a_crash_between_the_hold_and_the_commit_leaves_an_orphan_that_reconciles() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update("INSERT DATA { <urn:a> <urn:b> <urn:c> }")
            .unwrap();
        configured(&ds);
        let mut sub = Submission::new("collect", serde_json::json!({}), "k1");
        sub.inputs.push(crate::branch::CommitRef {
            branch_id: ds.store().branch_id(),
            seq: ds.store().head_commit().seq,
        });
        crash(&ds, "jobs-held", || ds.jobs().submit(&sub, &admin()));
        drop(ds);
        let ds = Dataset::open(dir.path()).unwrap();
        assert_eq!(ds.store().source_holds().unwrap().len(), 1);
        assert!(ds.jobs().reconcile_holds(3_600_000).unwrap().is_empty());
        assert_eq!(ds.jobs().reconcile_holds(0).unwrap().len(), 1);
        assert!(ds.store().source_holds().unwrap().is_empty());
    }

    fn held_submission(ds: &Dataset, key: &str) -> Submission {
        let mut sub = Submission::new("collect", serde_json::json!({}), key);
        sub.inputs.push(crate::branch::CommitRef {
            branch_id: ds.store().branch_id(),
            seq: ds.store().head_commit().seq,
        });
        sub
    }

    /// Run `f` once, the first time the failpoint `at` is reached.
    fn once_at(ds: &Dataset, at: &'static str, f: impl Fn() + Send + Sync + 'static) {
        let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        ds.store().set_failpoint(
            at,
            Some(Arc::new(move |_| {
                if !fired.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    f();
                }
            })),
        );
    }

    #[test]
    fn a_restart_keeps_the_source_hold_of_a_retryable_run_and_releases_an_ended_one() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update("INSERT DATA { <urn:a> <urn:b> <urn:c> }")
            .unwrap();
        configured(&ds);
        let s = ds
            .jobs()
            .submit(&held_submission(&ds, "k1"), &admin())
            .unwrap();
        let w = worker("w");
        let c = claim(&ds, &w);
        assert_eq!(c.run, s.run);
        drop(ds);
        let ds = Dataset::open(dir.path()).unwrap();
        let recovered = ds.jobs().recover().unwrap();
        assert_eq!(recovered.interrupted, vec![s.run]);
        let view = ds.jobs().get(s.run, &admin()).unwrap().unwrap();
        assert_eq!(view.state, State::RetryWait);
        let holds = ds.store().source_holds().unwrap();
        assert_eq!(holds.len(), 1, "a run that will retry keeps its inputs");
        assert_eq!(holds[0].id, s.run);
        // the next attempt still reads the pinned inputs
        force_eligible(&ds, s.run);
        let c2 = claim(&ds, &w);
        assert_eq!(c2.inputs.len(), 1);
        // a run whose attempts ran out at a claim releases its hold
        let mut s2 = settings();
        s2.definitions.get_mut("collect").unwrap().attempts = 2;
        ds.jobs().configure(&s2).unwrap();
        let cancelled = ds.jobs().cancel(s.run, &admin()).unwrap();
        assert_eq!(cancelled.state, State::Cancelled);
        assert!(ds.store().source_holds().unwrap().is_empty());
        let s3 = ds
            .jobs()
            .submit(&held_submission(&ds, "k3"), &admin())
            .unwrap();
        let c3 = claim(&ds, &w);
        assert_eq!(c3.run, s3.run);
        expire(&ds, c3.run);
        assert!(ds.jobs().claim(&[], &w).unwrap().is_none());
        assert_eq!(ds.store().source_holds().unwrap().len(), 1);
        force_eligible(&ds, s3.run);
        let c4 = claim(&ds, &w);
        assert_eq!(c4.number, 2);
        expire(&ds, c4.run);
        assert!(ds.jobs().claim(&[], &w).unwrap().is_none());
        let view = ds.jobs().get(s3.run, &admin()).unwrap().unwrap();
        assert_eq!(view.state, State::Failed);
        assert!(view.reason.unwrap().contains("exhausted"));
        assert!(ds.store().source_holds().unwrap().is_empty());
        // a restart that ends a run releases its hold too
        let mut s4 = settings();
        s4.definitions.get_mut("collect").unwrap().attempts = 1;
        ds.jobs().configure(&s4).unwrap();
        let s5 = ds
            .jobs()
            .submit(&held_submission(&ds, "k5"), &admin())
            .unwrap();
        claim(&ds, &w);
        drop(ds);
        let ds = Dataset::open(dir.path()).unwrap();
        assert_eq!(ds.jobs().recover().unwrap().interrupted, vec![s5.run]);
        assert_eq!(
            ds.jobs().get(s5.run, &admin()).unwrap().unwrap().state,
            State::Failed
        );
        assert!(ds.store().source_holds().unwrap().is_empty());
    }

    fn held(ds: &Dataset) -> std::collections::BTreeSet<Uuid> {
        let holds = ds.store().source_holds().unwrap();
        holds.iter().map(|h| h.id).collect()
    }

    /// A clone whose only run is paused and pins the clone's root commit.
    fn paused_clone(dir: &std::path::Path) -> (Dataset, Uuid) {
        let ds = Dataset::open(dir.join("src")).unwrap();
        ds.update("INSERT DATA { <urn:a> <urn:b> <urn:c> }")
            .unwrap();
        configured(&ds);
        ds.jobs()
            .submit(&held_submission(&ds, "k1"), &admin())
            .unwrap();
        let spec = crate::cloning::Spec {
            jobs: crate::cloning::JobRecords::Copy,
            ..Default::default()
        };
        ds.clone_to_with(dir.join("clone"), &spec, &Default::default())
            .unwrap();
        let clone = Dataset::open(dir.join("clone")).unwrap();
        clone.jobs().recover().unwrap();
        let run = clone.jobs().list(&ListFilter::default(), &admin()).unwrap()[0].id;
        (clone, run)
    }

    #[test]
    fn a_resume_that_meets_a_cancellation_leaves_no_hold() {
        let dir = tempfile::tempdir().unwrap();
        let (ds, run) = paused_clone(dir.path());
        assert!(held(&ds).is_empty());
        // the cancellation commits and releases before the resume takes the hold
        let other = ds.clone();
        once_at(&ds, "jobs-resume-holding", move || {
            other.jobs().cancel(run, &admin()).unwrap();
        });
        let refused = ds.jobs().resume(&[run], &admin());
        ds.store().set_failpoint("jobs-resume-holding", None);
        assert!(matches!(refused, Err(Error::Conflict(_))), "{refused:?}");
        let view = ds.jobs().get(run, &admin()).unwrap().unwrap();
        assert_eq!(view.state, State::Cancelled);
        assert!(held(&ds).is_empty());
    }

    #[test]
    fn a_refused_resume_leaves_a_paused_run_that_can_be_resumed_or_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let (ds, run) = paused_clone(dir.path());
        let refused = ds.jobs().resume(&[run, Uuid::new_v4()], &admin());
        assert!(matches!(refused, Err(Error::NotFound(_))), "{refused:?}");
        ds.jobs().resume(&[run], &admin()).unwrap();
        assert!(held(&ds).contains(&run));
        let c = claim(&ds, &worker("w"));
        assert_eq!((c.run, c.inputs.len()), (run, 1));
        ds.jobs().cancel(run, &admin()).unwrap();
        assert!(held(&ds).is_empty());
    }

    #[test]
    fn a_recovery_stopped_between_frames_leaves_no_hold_of_an_ended_run() {
        for reopen in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            // records of this size put a few of the ten runs into each frame
            let long = |who: &str| {
                Caller::admin(NamedNode::new_unchecked(format!(
                    "urn:x-sparkles:principal:{who}-{}",
                    "p".repeat(500_000)
                )))
            };
            let mut exhausted = Vec::new();
            let mut retryable = std::collections::BTreeSet::new();
            {
                let ds = Dataset::open(dir.path()).unwrap();
                ds.update("INSERT DATA { <urn:a> <urn:b> <urn:c> }")
                    .unwrap();
                let mut s = settings();
                let once = s.definitions.get_mut("collect").unwrap();
                once.concurrency = 10;
                let mut again = once.clone();
                once.attempts = 1;
                again.attempts = 3;
                s.definitions.insert("again".into(), again);
                ds.jobs().configure(&s).unwrap();
                for k in 0..10 {
                    let mut sub = held_submission(&ds, &format!("k{k}"));
                    if k < 2 {
                        sub.definition = "again".into();
                    }
                    let run = ds.jobs().submit(&sub, &long("s")).unwrap().run;
                    if k < 2 {
                        retryable.insert(run);
                    } else {
                        exhausted.push(run);
                    }
                    claim(&ds, &long("w"));
                }
            }
            let mut ds = Dataset::open(dir.path()).unwrap();
            assert_eq!(held(&ds).len(), 10);
            let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
            {
                let cancel = cancel.clone();
                once_at(&ds, "jobs-recovery-frame", move || {
                    cancel.store(true, std::sync::atomic::Ordering::Release);
                });
            }
            let stop = crate::guard::WriteOptions {
                cancel: Some(cancel),
                ..Default::default()
            };
            let r = ds.jobs().recover_under(&stop);
            assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
            ds.store().set_failpoint("jobs-recovery-frame", None);
            // the first frame ended some runs and left others leased
            let state = |ds: &Dataset, run: &Uuid| {
                let view = ds.jobs().get(*run, &admin()).unwrap();
                view.unwrap().state
            };
            let ended = exhausted
                .iter()
                .filter(|run| state(&ds, run) == State::Failed)
                .count();
            assert!(0 < ended && ended < exhausted.len(), "{ended}");
            if reopen {
                drop(ds);
                ds = Dataset::open(dir.path()).unwrap();
            }
            assert!(ds.jobs().recover().unwrap().installed);
            assert!(exhausted.iter().all(|run| state(&ds, run) == State::Failed));
            assert!(
                retryable
                    .iter()
                    .all(|run| state(&ds, run) == State::RetryWait)
            );
            assert_eq!(held(&ds), retryable, "reopened: {reopen}");
        }
    }

    #[test]
    fn a_publication_in_progress_does_not_hold_a_stopped_recovery() {
        for reopen in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let w = worker("w");
            let c = {
                let ds = Dataset::open(dir.path()).unwrap();
                ds.update("INSERT DATA { <urn:a> <urn:b> <urn:c> }")
                    .unwrap();
                let mut s = settings();
                s.definitions.get_mut("collect").unwrap().attempts = 1;
                ds.jobs().configure(&s).unwrap();
                ds.jobs()
                    .submit(&held_submission(&ds, "k1"), &admin())
                    .unwrap();
                claim(&ds, &w)
            };
            let mut ds = Dataset::open(dir.path()).unwrap();
            let guard = ds
                .store()
                .hold_publication(OwnerKind::Jobs, c.run, &c.inputs)
                .unwrap();
            let mut p = publication(Uuid::new_v4(), 1);
            p.deadline = Some(Instant::now() + Duration::from_secs(2));
            let start = Instant::now();
            let r = ds.jobs().publish(c.run, &c.token, &p, &w);
            assert!(matches!(r, Err(Error::Timeout)), "{r:?}");
            assert!(start.elapsed() < Duration::from_secs(30));
            let view = ds.jobs().get(c.run, &admin()).unwrap().unwrap();
            assert_eq!(view.state, State::Failed);
            // later operations do not wait for the publication either
            assert!(ds.jobs().claim(&[], &w).unwrap().is_none());
            assert_eq!(held(&ds).len(), 1);
            // retention keeps the record that the deferred release is repeated from
            let later = ledger::now_ms() + RETENTION_MS + 1;
            assert_eq!(ds.jobs().collect_at(later, None).unwrap().removed, 0);
            assert!(ds.jobs().get(c.run, &admin()).unwrap().is_some());
            assert_eq!(held(&ds).len(), 1);
            drop(guard);
            if reopen {
                drop(ds);
                ds = Dataset::open(dir.path()).unwrap();
            }
            ds.jobs().recover().unwrap();
            assert!(held(&ds).is_empty(), "reopened: {reopen}");
            // and collects it once the hold is gone
            assert_eq!(ds.jobs().collect_at(later, None).unwrap().removed, 1);
            assert!(ds.jobs().get(c.run, &admin()).unwrap().is_none());
        }
    }

    #[test]
    fn a_committed_publication_returns_while_another_keeps_its_hold() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update("INSERT DATA { <urn:a> <urn:b> <urn:c> }")
            .unwrap();
        configured(&ds);
        let w = worker("w");
        ds.jobs()
            .submit(&held_submission(&ds, "k1"), &admin())
            .unwrap();
        let c = claim(&ds, &w);
        let guard = ds
            .store()
            .hold_publication(OwnerKind::Jobs, c.run, &c.inputs)
            .unwrap();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut p = publication(Uuid::new_v4(), 1);
        p.stop = Some(stop.clone());
        // the stop arrives after the commit
        once_at(&ds, "holds-release-waiting", move || {
            stop.store(true, std::sync::atomic::Ordering::Release);
        });
        let receipt = ds.jobs().publish(c.run, &c.token, &p, &w).unwrap();
        ds.store().set_failpoint("holds-release-waiting", None);
        assert!(!receipt.replayed);
        assert!(has(&ds, 1));
        assert_eq!(held(&ds).len(), 1);
        drop(guard);
        assert!(ds.jobs().claim(&[], &w).unwrap().is_none());
        assert!(held(&ds).is_empty());
    }

    #[test]
    fn reconciliation_cannot_drop_the_hold_of_a_submission_that_commits() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update("INSERT DATA { <urn:a> <urn:b> <urn:c> }")
            .unwrap();
        configured(&ds);
        // A reconciliation that runs between the hold and the commit, with no grace,
        // sees no run and releases the hold. The commit then finds its hold gone and
        // refuses, so no run exists without its inputs pinned.
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        {
            let ds = ds.clone();
            let seen = seen.clone();
            once_at(&ds.clone(), "jobs-before-commit", move || {
                seen.lock()
                    .push(ds.jobs().reconcile_holds(0).unwrap().len());
            });
        }
        let r = ds.jobs().submit(&held_submission(&ds, "k1"), &admin());
        assert_eq!(code(r), "hold-conflict");
        assert_eq!(*seen.lock(), vec![1]);
        assert!(ds.store().source_holds().unwrap().is_empty());
        assert!(
            ds.jobs()
                .list(&ListFilter::default(), &admin())
                .unwrap()
                .is_empty()
        );
        ds.store().set_failpoint("jobs-before-commit", None);
        // A reconciliation right after the commit reads the committed run and keeps the
        // hold.
        {
            let ds = ds.clone();
            let seen = seen.clone();
            once_at(&ds.clone(), "jobs-committed", move || {
                seen.lock()
                    .push(ds.jobs().reconcile_holds(0).unwrap().len());
            });
        }
        let s = ds
            .jobs()
            .submit(&held_submission(&ds, "k1"), &admin())
            .unwrap();
        assert_eq!(*seen.lock(), vec![1, 0]);
        let holds = ds.store().source_holds().unwrap();
        assert_eq!(holds.len(), 1);
        assert_eq!(holds[0].id, s.run);
        ds.store().set_failpoint("jobs-committed", None);
    }

    #[test]
    fn a_submission_is_revalidated_against_the_settings_admitted_under_the_writer() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update("INSERT DATA { <urn:a> <urn:b> <urn:c> }")
            .unwrap();
        configured(&ds);
        // the submitter is revoked after the request was checked and before the writer
        {
            let ds = ds.clone();
            once_at(&ds.clone(), "jobs-held", move || {
                let mut s = settings();
                s.definitions.get_mut("collect").unwrap().submitters =
                    vec![principal("someone-else").as_str().into()];
                ds.jobs().configure(&s).unwrap();
            });
        }
        let r = ds.jobs().submit(&held_submission(&ds, "k1"), &admin());
        assert!(matches!(r, Err(Error::Conflict(_))), "{r:?}");
        assert!(
            ds.jobs()
                .list(&ListFilter::default(), &admin())
                .unwrap()
                .is_empty()
        );
        assert!(
            ds.store().source_holds().unwrap().is_empty(),
            "a refused submission leaves no hold"
        );
        ds.store().set_failpoint("jobs-held", None);
        assert!(matches!(
            ds.jobs().submit(&held_submission(&ds, "k1"), &admin()),
            Err(Error::NotPermitted(_))
        ));
    }

    #[test]
    fn a_configuration_refused_under_the_writer_changes_no_format() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        let reader = {
            let path = dir.path().join("dataset.json");
            move || -> u64 {
                let file: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                file["minimumReader"].as_u64().unwrap()
            }
        };
        // `f` changes the registry after a configuration read it and before that
        // configuration has the writer, and the reader it leaves is returned
        let raced = |new: &Settings, f: Box<dyn Fn(&Dataset) + Send + Sync>| {
            let left = Arc::new(parking_lot::Mutex::new(0));
            {
                let (ds, left, reader) = (ds.clone(), left.clone(), reader.clone());
                once_at(&ds.clone(), "jobs-before-configure", move || {
                    f(&ds);
                    *left.lock() = reader();
                });
            }
            assert_eq!(code(ds.jobs().configure(new)), "conflict");
            ds.store().set_failpoint("jobs-before-configure", None);
            let left = *left.lock();
            assert_ne!(left, 0, "the race ran");
            left
        };

        // the first configuration loses to another owner's
        let evidence = crate::evidence::Settings {
            enabled: true,
            source_records: vec!["urn:sources".into()],
            proposals: vec!["urn:claims".into()],
            ..Default::default()
        };
        let left = raced(
            &settings(),
            Box::new(move |ds| {
                crate::evidence::configure(ds, &evidence, &crate::task::Control::none()).unwrap();
            }),
        );
        assert!(left < u64::from(READER), "{left}");
        assert_eq!(reader(), left);
        assert!(!ds.store().control_enabled());
        for file in ["control.bin", "control.log", "jobs.json"] {
            assert!(!dir.path().join(file).exists(), "{file}");
        }

        // a later one that needs a newer reader loses to another jobs configuration
        configured(&ds);
        let mut delivery = settings();
        delivery.profile = sparkles_core::jobs::DELIVERY_PROFILE;
        let left = raced(
            &delivery,
            Box::new(|ds| {
                let mut rival = settings();
                rival.max_queued += 1;
                ds.jobs().configure(&rival).unwrap();
            }),
        );
        assert_eq!(left, u64::from(READER));
        assert_eq!(reader(), left);

        // admitted, both take effect before the settings do
        ds.jobs().configure(&delivery).unwrap();
        assert_eq!(reader(), u64::from(delivery.required_reader()));
        drop(ds);
        let ds = Dataset::open(dir.path()).unwrap();
        assert_eq!(ds.jobs().settings().unwrap().settings, delivery);
        submit(&ds, "k1");
    }

    #[test]
    fn disabling_jobs_keeps_a_run_that_slipped_in() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        configured(&ds);
        // a submission commits after the check of active runs and before the registry
        // change that disables jobs
        let slipped = Arc::new(parking_lot::Mutex::new(None));
        {
            let ds = ds.clone();
            let slipped = slipped.clone();
            once_at(&ds.clone(), "jobs-before-disable", move || {
                *slipped.lock() = Some(submit(&ds, "k1").run);
            });
        }
        let mut off = settings();
        off.enabled = false;
        let status = ds.jobs().configure(&off).unwrap();
        ds.store().set_failpoint("jobs-before-disable", None);
        let run = slipped.lock().unwrap();
        assert!(!status.settings.enabled);
        assert!(status.control, "disabling keeps the control keyspace");
        // nothing is admitted or claimed while jobs are disabled, and the run waits
        assert_eq!(code(submit_result(&ds, "k2")), "unsupported-profile");
        assert_eq!(
            code(ds.jobs().claim(&[], &worker("w"))),
            "unsupported-profile"
        );
        // enabling again dispatches the run
        configured(&ds);
        let view = ds.jobs().get(run, &admin()).unwrap().unwrap();
        assert_eq!(view.state, State::Queued);
        let c = claim(&ds, &worker("w"));
        assert_eq!(c.run, run);
    }

    #[test]
    fn a3_a7_a_publication_that_stops_around_its_commit_is_all_or_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        configured(&ds);
        submit(&ds, "k1");
        let w = worker("w");
        let c = claim(&ds, &w);
        let op = Uuid::new_v4();
        crash(&ds, "jobs-before-publish-commit", || {
            ds.jobs().publish(c.run, &c.token, &publication(op, 1), &w)
        });
        drop(ds);
        let ds = Dataset::open(dir.path()).unwrap();
        assert!(!has(&ds, 1));
        let view = ds.jobs().get(c.run, &admin()).unwrap().unwrap();
        assert_eq!(
            view.state,
            State::Leased,
            "nothing of the publication is visible"
        );
        assert!(view.publication.is_none());
        // A5: the new process fences the old token before any claim
        let recovered = ds.jobs().recover().unwrap();
        assert!(recovered.installed);
        assert_eq!(recovered.interrupted, vec![c.run]);
        assert_eq!(
            code(ds.jobs().publish(c.run, &c.token, &publication(op, 1), &w)),
            "lease-lost"
        );
        let view = ds.jobs().get(c.run, &admin()).unwrap().unwrap();
        assert_eq!(view.state, State::RetryWait);
        assert_eq!(
            view.attempt.unwrap().state,
            ledger::AttemptState::Interrupted
        );
        force_eligible(&ds, c.run);
        let c2 = claim(&ds, &w);
        assert_eq!(c2.generation, 2);
        // the retry publishes under the same operation id and stops after the commit
        crash(&ds, "jobs-published", || {
            ds.jobs()
                .publish(c2.run, &c2.token, &publication(op, 1), &w)
        });
        drop(ds);
        let ds = Dataset::open(dir.path()).unwrap();
        assert!(has(&ds, 1));
        let view = ds.jobs().get(c2.run, &admin()).unwrap().unwrap();
        assert_eq!(view.state, State::Succeeded);
        assert_eq!(view.checkpoint.as_deref(), Some("cursor-1"));
        // the lost response resolves by publication id, with any token state
        let again = ds
            .jobs()
            .publish(c2.run, &c2.token, &publication(op, 1), &w)
            .unwrap();
        assert!(again.replayed);
        assert_eq!(again.commit, view.publication.unwrap().commit);
        assert_eq!(
            code(
                ds.jobs()
                    .publish(c2.run, &c2.token, &publication(op, 2), &w)
            ),
            "publication-conflict"
        );
    }

    #[test]
    fn a_claim_that_stops_before_its_commit_leaves_the_run_queued() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        configured(&ds);
        let s = submit(&ds, "k1");
        let w = worker("w");
        crash(&ds, "jobs-before-claim-commit", || ds.jobs().claim(&[], &w));
        drop(ds);
        let ds = Dataset::open(dir.path()).unwrap();
        let view = ds.jobs().get(s.run, &admin()).unwrap().unwrap();
        assert_eq!(view.state, State::Queued);
        assert_eq!(view.attempts, 0);
        assert_eq!(view.generation, 0);
        assert!(view.attempt.is_none());
        let c = claim(&ds, &w);
        assert_eq!(c.run, s.run);
        assert_eq!(c.generation, 1);
        assert_eq!(c.number, 1);
    }

    #[test]
    fn a_claim_that_stops_after_its_commit_holds_a_lease_the_restart_interrupts() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        configured(&ds);
        let s = submit(&ds, "k1");
        let w = worker("w");
        crash(&ds, "jobs-claim-committed", || ds.jobs().claim(&[], &w));
        drop(ds);
        let ds = Dataset::open(dir.path()).unwrap();
        let view = ds.jobs().get(s.run, &admin()).unwrap().unwrap();
        assert_eq!(view.state, State::Leased, "the claim committed");
        assert_eq!(view.attempts, 1);
        assert_eq!(view.generation, 1);
        let recovered = ds.jobs().recover().unwrap();
        assert_eq!(recovered.interrupted, vec![s.run]);
        let view = ds.jobs().get(s.run, &admin()).unwrap().unwrap();
        assert_eq!(view.state, State::RetryWait);
        assert_eq!(
            view.attempt.unwrap().state,
            ledger::AttemptState::Interrupted
        );
    }

    #[test]
    fn a5_a_restart_fences_the_old_token_before_a_new_claim() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        configured(&ds);
        submit(&ds, "k1");
        let w = worker("w");
        let c = claim(&ds, &w);
        drop(ds);
        let ds = Dataset::open(dir.path()).unwrap();
        // the first operation of the new process installs its epoch
        assert_eq!(
            code(ds.jobs().renew(c.run, &c.token, None, None, &w)),
            "lease-lost"
        );
        let view = ds.jobs().get(c.run, &admin()).unwrap().unwrap();
        assert_eq!(view.state, State::RetryWait);
        assert!(
            !ds.jobs().recover().unwrap().installed,
            "installed once per open"
        );
        force_eligible(&ds, c.run);
        let c2 = claim(&ds, &w);
        assert_eq!(c2.generation, 2);
        assert_eq!(
            code(ds.jobs().renew(c.run, &c.token, None, None, &w)),
            "lease-lost"
        );
        ds.jobs().renew(c2.run, &c2.token, None, None, &w).unwrap();
    }
}

#[test]
fn a_failed_attempt_keeps_the_lease_of_the_claim_that_follows_it() {
    let ds = Dataset::memory();
    configured(&ds);
    submit(&ds, "k");
    let first = claim(&ds, &worker("w"));
    let (d, token, run) = (ds.clone(), first.token.clone(), first.run);
    // the failure stops after its commit has released the writer, before its cleanup
    let (ready_rx, resume, h) = paused(&ds, move || {
        d.jobs().fail(
            run,
            &token,
            &Failure {
                transient: true,
                reason: "retry".into(),
                retry_after_ms: None,
            },
            None,
            &worker("w"),
        )
    });
    if let Err(e) = ready_rx.recv_timeout(Duration::from_secs(30)) {
        panic!("the failure did not commit ({e}): {:?}", h.join());
    }
    force_eligible(&ds, run);
    let next = claim(&ds, &worker("w"));
    assert_eq!((next.run, next.generation), (run, first.generation + 1));
    resume.send(()).unwrap();
    h.join().unwrap().unwrap();
    let renewed = ds
        .jobs()
        .renew(next.run, &next.token, None, None, &worker("w"));
    assert!(
        renewed.is_ok(),
        "the failed attempt's cleanup ended the later lease: {renewed:?}"
    );
}

fn delivery_settings() -> Settings {
    let mut settings = settings();
    settings.profile = DELIVERY_PROFILE;
    settings.destinations.insert(
        "sink".into(),
        Destination {
            channel: "webhook".into(),
            recipient: principal("recipient").as_str().to_owned(),
            definitions: vec!["collect".into()],
        },
    );
    settings
}

fn event(destination: &str) -> DeliveryInput {
    DeliveryInput {
        destination: destination.into(),
        event_type: "collector.changed".into(),
        schema_version: 1,
        payload: serde_json::json!({"secretEvidence": "redact this"}),
        stream: Some("ordered".into()),
    }
}

#[test]
fn outbox_publication_refusal_and_replay_are_atomic() {
    let ds = Dataset::memory();
    let jobs = ds.jobs();
    jobs.configure(&delivery_settings()).unwrap();
    submit(&ds, "k");
    let worker = worker("alice");
    let run = claim(&ds, &worker);
    let mut p = publication(Uuid::new_v4(), 1);
    p.deliveries = vec![event("sink"), event("invalid")];
    assert!(jobs.publish(run.run, &run.token, &p, &worker).is_err());
    assert!(!has(&ds, 1));
    assert!(jobs.deliveries(None, 100, &admin()).unwrap().is_empty());

    p.deliveries.pop();
    assert!(
        jobs.publish_with_delivery_grants(
            run.run,
            &run.token,
            &p,
            &worker,
            &DeliveryReadAccess::Denied
        )
        .is_err()
    );
    assert!(!has(&ds, 1));
    assert!(jobs.deliveries(None, 100, &admin()).unwrap().is_empty());
    let receipt = jobs.publish(run.run, &run.token, &p, &worker).unwrap();
    assert!(has(&ds, 1));
    let rows = jobs.deliveries(None, 100, &admin()).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].commit, receipt.commit);
    assert!(
        jobs.publish(run.run, &run.token, &p, &worker)
            .unwrap()
            .replayed
    );
    p.deliveries[0].payload = serde_json::json!({"changed": true});
    assert_eq!(
        code(jobs.publish(run.run, &run.token, &p, &worker)),
        "publication-conflict"
    );
    assert_eq!(
        jobs.deliveries(None, 100, &admin()).unwrap()[0].id,
        rows[0].id
    );
    assert!(jobs.deliveries(None, 100, &worker).is_err());
}

#[test]
fn outbox_refuses_deliveries_from_a_profile_one_run() {
    let ds = Dataset::memory();
    configured(&ds);
    let submitted = submit(&ds, "profile-one");
    let jobs = ds.jobs();
    jobs.configure(&delivery_settings()).unwrap();
    let worker = worker("alice");
    let lease = claim(&ds, &worker);
    assert_eq!(lease.run, submitted.run);

    let mut p = publication(Uuid::new_v4(), 1);
    p.deliveries.push(event("sink"));
    assert!(matches!(
        jobs.publish(lease.run, &lease.token, &p, &worker),
        Err(Error::NotPermitted(_))
    ));
    assert!(!has(&ds, 1));
    assert!(jobs.deliveries(None, 1, &admin()).unwrap().is_empty());
    p.deliveries.clear();
    assert!(jobs.publish(lease.run, &lease.token, &p, &worker).is_ok());
}

#[test]
fn outbox_pauses_a_legacy_delivery_without_recorded_authority() {
    let ds = Dataset::memory();
    let jobs = ds.jobs();
    jobs.configure(&delivery_settings()).unwrap();
    submit(&ds, "legacy-header");
    let worker = worker("alice");
    let lease = claim(&ds, &worker);
    let mut p = publication(Uuid::new_v4(), 1);
    p.deliveries.push(event("sink"));
    jobs.publish(lease.run, &lease.token, &p, &worker).unwrap();
    let row = jobs.deliveries(None, 1, &admin()).unwrap().remove(0);

    let store = ds.store();
    let mut t = store.write();
    t.set_control(
        store
            .control_writer(crate::store::ControlOwner::Jobs)
            .unwrap(),
    )
    .unwrap();
    let base = t.control_base().unwrap();
    let (key, raw) = base
        .prefix(sparkles_core::jobs::DELIVERY_RECORD_PREFIX)
        .next()
        .unwrap();
    let mut record: serde_json::Value = ledger::decode(key, raw).unwrap();
    assert_eq!(
        record.as_object_mut().unwrap().remove("authority_recorded"),
        Some(serde_json::Value::Bool(true))
    );
    t.control_put(key, ledger::encode(&record)).unwrap();
    t.commit().unwrap();

    assert!(jobs.claim_delivery(&admin()).unwrap().is_none());
    let paused = jobs.deliveries(None, 1, &admin()).unwrap().remove(0);
    assert_eq!(paused.state, DeliveryState::Paused);
    assert_eq!(paused.attempts, 0);
    assert!(jobs.resolve_delivery(row.id, false, &admin()).is_err());
    let discarded = jobs.resolve_delivery(row.id, true, &admin()).unwrap();
    assert_eq!(discarded.state, DeliveryState::Discarded);
}

#[test]
fn outbox_retry_dead_letter_stream_order_and_fencing() {
    let ds = Dataset::memory();
    let jobs = ds.jobs();
    let admin = admin();
    jobs.configure(&delivery_settings()).unwrap();
    submit(&ds, "k");
    let worker = worker("alice");
    let run = claim(&ds, &worker);
    let mut p = publication(Uuid::new_v4(), 1);
    p.deliveries = vec![event("sink"), event("sink")];
    jobs.publish(run.run, &run.token, &p, &worker).unwrap();
    let mut claim = jobs.claim_delivery(&admin).unwrap().unwrap();
    let first = claim.id;
    assert!(jobs.claim_delivery(&admin).unwrap().is_none());
    let stored = jobs.delivery_event(&claim, &admin).unwrap().unwrap();
    assert_eq!(stored.payload.get(), r#"{"secretEvidence":"redact this"}"#);
    assert!(
        !serde_json::to_string(&stored.delivery)
            .unwrap()
            .contains("secretEvidence")
    );

    for attempt in 1..=8 {
        let before = ledger::now_ms();
        let row = jobs
            .finish_delivery(
                &claim,
                &admin,
                DeliveryOutcome::Retry {
                    after_ms: Some(10_000),
                },
            )
            .unwrap();
        assert_eq!(row.attempts, attempt);
        assert_eq!(
            code(jobs.finish_delivery(&claim, &admin, DeliveryOutcome::Delivered)),
            "lease-lost"
        );
        if attempt == 8 {
            assert_eq!(row.state, DeliveryState::DeadLetter);
            break;
        }
        assert_eq!(row.state, DeliveryState::RetryWait);
        assert!(row.next_eligible_ms >= before + 10_000);
        assert!(
            jobs.claim_delivery_at(&admin, row.next_eligible_ms - 1)
                .unwrap()
                .is_none()
        );
        claim = jobs
            .claim_delivery_at(&admin, row.next_eligible_ms)
            .unwrap()
            .unwrap();
        assert_eq!(claim.id, first);
    }
    assert!(jobs.claim_delivery(&admin).unwrap().is_none());
    let row = jobs.resolve_delivery(first, false, &admin).unwrap();
    assert_eq!(row.attempts, 8);
    let redelivery = jobs.claim_delivery(&admin).unwrap().unwrap();
    assert_eq!(redelivery.id, first);
    assert_eq!(
        code(jobs.finish_delivery(&claim, &admin, DeliveryOutcome::Delivered)),
        "lease-lost"
    );
    jobs.finish_delivery(&redelivery, &admin, DeliveryOutcome::Delivered)
        .unwrap();
    assert_ne!(jobs.claim_delivery(&admin).unwrap().unwrap().id, first);
}

fn interval(overlap: Overlap, catch_up: usize) -> RecurringDefinition {
    RecurringDefinition {
        definition: "collect".into(),
        principal: principal("ops"),
        schedule: Schedule::Interval { every_ms: 1000 },
        payload: serde_json::json!({"page": 1}),
        catch_up,
        overlap,
    }
}

#[test]
fn scheduler_coalesces_and_does_not_overlap() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    configured(&ds);
    let jobs = ds.jobs();
    let item = jobs
        .put_recurring("nightly", &interval(Overlap::Skip, 1), &admin())
        .unwrap();
    let due = item.next_ms + 5000;
    let run = jobs.schedule_at(due, |_| Some(admin())).unwrap()[0];
    assert!(jobs.schedule_at(due, |_| Some(admin())).unwrap().is_empty());
    assert_eq!(jobs.recurring(&admin()).unwrap()[0].skipped, 5);
    assert!(
        jobs.schedule_at(due + 1000, |_| Some(admin()))
            .unwrap()
            .is_empty()
    );
    assert_eq!(jobs.recurring(&admin()).unwrap()[0].skipped, 6);
    drop((jobs, ds));
    let ds = Dataset::open(dir.path()).unwrap();
    let jobs = ds.jobs();
    assert!(
        jobs.schedule_at(due + 1000, |_| Some(admin()))
            .unwrap()
            .is_empty()
    );
    jobs.cancel(run, &admin()).unwrap();
    assert_eq!(
        jobs.schedule_at(due + 2000, |_| Some(admin()))
            .unwrap()
            .len(),
        1
    );
    assert!(
        jobs.pause_recurring("nightly", true, &admin())
            .unwrap()
            .paused
    );
    assert!(
        jobs.schedule_at(due + 100_000, |_| Some(admin()))
            .unwrap()
            .is_empty()
    );
    assert!(
        !jobs
            .pause_recurring("nightly", false, &admin())
            .unwrap()
            .paused
    );
    jobs.delete_recurring("nightly", &admin()).unwrap();
    assert!(jobs.recurring(&admin()).unwrap().is_empty());
}

#[test]
fn scheduler_catch_up_is_bounded_and_uses_current_authority() {
    let ds = Dataset::memory();
    configured(&ds);
    let jobs = ds.jobs();
    let mut def = interval(Overlap::Allow, 2);
    def.schedule = Schedule::Cron {
        expression: "*/10 * * * * *".into(),
    };
    let item = jobs.put_recurring("schedule", &def, &admin()).unwrap();
    let due = item.next_ms + 60_000;
    assert_eq!(jobs.schedule_at(due, |_| Some(admin())).unwrap().len(), 2);
    assert!(jobs.schedule_at(due, |_| Some(admin())).unwrap().is_empty());
    assert_eq!(jobs.recurring(&admin()).unwrap()[0].skipped, 5);
    assert!(jobs.schedule_at(due + 10_000, |_| None).unwrap().is_empty());
    assert_eq!(jobs.recurring(&admin()).unwrap()[0].skipped, 6);
}

#[cfg(feature = "failpoints")]
#[test]
fn outbox_and_schedule_reopen_across_the_commit_boundary() {
    for committed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        let jobs = ds.jobs();
        jobs.configure(&delivery_settings()).unwrap();
        submit(&ds, "k");
        let w = worker("alice");
        let run = claim(&ds, &w);
        let mut p = publication(Uuid::new_v4(), 1);
        p.deliveries.push(event("sink"));
        let fail = if committed {
            "jobs-published"
        } else {
            "jobs-before-publish-commit"
        };
        ds.store()
            .set_failpoint(fail, Some(Arc::new(|_| panic!("simulated interruption"))));
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                jobs.publish(run.run, &run.token, &p, &w)
            }))
            .is_err()
        );
        drop((jobs, ds));
        let ds = Dataset::open(dir.path()).unwrap();
        let jobs = ds.jobs();
        let rows = jobs.deliveries(None, 100, &admin()).unwrap();
        assert_eq!(rows.len(), usize::from(committed));
        assert_eq!(has(&ds, 1), committed);
        if committed {
            assert!(jobs.publish(run.run, &run.token, &p, &w).unwrap().replayed);
            let claim = jobs.claim_delivery(&admin()).unwrap().unwrap();
            drop((jobs, ds));
            let ds = Dataset::open(dir.path()).unwrap();
            let jobs = ds.jobs();
            assert_eq!(
                code(jobs.finish_delivery(&claim, &admin(), DeliveryOutcome::Delivered)),
                "lease-lost"
            );
            assert!(jobs.claim_delivery(&admin()).unwrap().is_none());
            let row = &jobs.deliveries(None, 100, &admin()).unwrap()[0];
            let next = jobs
                .claim_delivery_at(&admin(), row.next_eligible_ms)
                .unwrap()
                .unwrap();
            assert_eq!(next.id, claim.id);
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    configured(&ds);
    let jobs = ds.jobs();
    let item = jobs
        .put_recurring("scheduler", &interval(Overlap::Skip, 1), &admin())
        .unwrap();
    ds.store().set_failpoint(
        "jobs-before-scheduled-commit",
        Some(Arc::new(|_| panic!("simulated interruption"))),
    );
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            jobs.schedule_at(item.next_ms, |_| Some(admin()))
        }))
        .is_err()
    );
    drop((jobs, ds));
    let ds = Dataset::open(dir.path()).unwrap();
    let jobs = ds.jobs();
    assert!(
        jobs.list(&ListFilter::default(), &admin())
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        jobs.schedule_at(item.next_ms, |_| Some(admin()))
            .unwrap()
            .len(),
        1
    );
    assert!(
        jobs.schedule_at(item.next_ms, |_| Some(admin()))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn outbox_reads_exact_payload_bytes_and_reclaims_terminal_payloads() {
    use sparkles_core::jobs::digest_hex;

    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let jobs = ds.jobs();
    let mut settings = delivery_settings();
    settings.max_control_bytes = 1 << 20;
    jobs.configure(&settings).unwrap();
    let w = worker("alice");
    let admin = admin();
    let mut input = event("sink");
    input.payload = serde_json::json!({
        "large": "a".repeat(60 << 10),
        "small": 1.151091206325409e-292_f64,
    });
    let canonical = canonical_json(&input.payload);
    let mut bytes = 0;
    for i in 0..20 {
        submit(&ds, &format!("payload-{i}"));
        let run = claim(&ds, &w);
        let mut p = Publication::new(Uuid::new_v4());
        p.deliveries.push(input.clone());
        jobs.publish(run.run, &run.token, &p, &w).unwrap();
        let lease = jobs.claim_delivery(&admin).unwrap().unwrap();
        let live = jobs.delivery_event(&lease, &admin).unwrap().unwrap();
        assert_eq!(live.payload.get().as_bytes(), canonical);
        assert_eq!(live.delivery.payload_digest, digest_hex(&canonical));
        bytes += canonical.len() as u64;
        if i % 2 == 0 {
            jobs.finish_delivery(&lease, &admin, DeliveryOutcome::Delivered)
                .unwrap();
        } else {
            jobs.finish_delivery(&lease, &admin, DeliveryOutcome::PermanentFailure)
                .unwrap();
            assert!(
                ds.store()
                    .control_state()
                    .unwrap()
                    .prefix(b"jobs/delivery-payload/")
                    .next()
                    .is_some()
            );
            jobs.resolve_delivery(lease.id, true, &admin).unwrap();
        }
        assert!(
            ds.store()
                .control_state()
                .unwrap()
                .prefix(b"jobs/delivery-payload/")
                .next()
                .is_none()
        );
    }
    assert!(bytes > settings.max_control_bytes);
    assert_eq!(jobs.deliveries(None, 0, &admin).unwrap().len(), 1);
    drop((jobs, ds));
    let reopened = Dataset::open(dir.path()).unwrap().jobs();
    reopened.recover().unwrap();
    assert_eq!(reopened.deliveries(None, 256, &admin).unwrap().len(), 20);
}

#[test]
fn outbox_pauses_a_changed_destination_after_claim_and_continues_other_work() {
    let ds = Dataset::memory();
    let jobs = ds.jobs();
    let mut settings = delivery_settings();
    settings
        .destinations
        .insert("other".into(), settings.destinations["sink"].clone());
    jobs.configure(&settings).unwrap();
    submit(&ds, "revocation");
    let w = worker("alice");
    let run = claim(&ds, &w);
    let mut p = Publication::new(Uuid::new_v4());
    p.deliveries = vec![event("sink"), event("sink"), event("other")];
    jobs.publish(run.run, &run.token, &p, &w).unwrap();

    let admin = admin();
    let first = jobs.claim_delivery(&admin).unwrap().unwrap();
    settings.destinations.get_mut("sink").unwrap().recipient = "urn:changed".into();
    jobs.configure(&settings).unwrap();
    assert!(jobs.delivery_event(&first, &admin).unwrap().is_none());
    assert_eq!(
        code(jobs.finish_delivery(&first, &admin, DeliveryOutcome::Delivered)),
        "lease-lost"
    );
    let next = jobs.claim_delivery(&admin).unwrap().unwrap();
    assert_eq!(
        jobs.delivery_event(&next, &admin)
            .unwrap()
            .unwrap()
            .delivery
            .destination,
        "other"
    );
    assert!(
        jobs.deliveries(None, 256, &admin)
            .unwrap()
            .into_iter()
            .any(|row| row.id == first.id && row.state == DeliveryState::Paused)
    );
}

#[test]
fn outbox_releases_before_send_without_spending_retries_and_accepts_late_ack() {
    let ds = Dataset::memory();
    let jobs = ds.jobs();
    jobs.configure(&delivery_settings()).unwrap();
    submit(&ds, "release");
    let w = worker("alice");
    let run = claim(&ds, &w);
    let mut p = Publication::new(Uuid::new_v4());
    p.deliveries.push(event("sink"));
    jobs.publish(run.run, &run.token, &p, &w).unwrap();
    let admin = admin();
    let mut lease = jobs.claim_delivery(&admin).unwrap().unwrap();
    for _ in 0..7 {
        let row = jobs
            .finish_delivery(&lease, &admin, DeliveryOutcome::Retry { after_ms: None })
            .unwrap();
        lease = jobs
            .claim_delivery_at(&admin, row.next_eligible_ms)
            .unwrap()
            .unwrap();
    }
    for _ in 0..3 {
        let row = jobs
            .finish_delivery(&lease, &admin, DeliveryOutcome::Release)
            .unwrap();
        assert_eq!(row.state, DeliveryState::Pending);
        let previous = lease;
        lease = jobs
            .claim_delivery_at(&admin, row.next_eligible_ms)
            .unwrap()
            .unwrap();
        assert_eq!(lease.id, previous.id);
        assert_eq!(
            code(jobs.finish_delivery(&previous, &admin, DeliveryOutcome::Delivered)),
            "lease-lost"
        );
    }
    expire(&ds, lease.id);
    assert_eq!(code(jobs.delivery_event(&lease, &admin)), "lease-lost");
    let row = jobs
        .finish_delivery(&lease, &admin, DeliveryOutcome::Delivered)
        .unwrap();
    assert_eq!(row.state, DeliveryState::Delivered);
    assert!(row.possible_duplicate);
}

#[test]
fn scheduler_skips_overlapping_catch_up_and_continues_after_a_bad_schedule() {
    let ds = Dataset::memory();
    let jobs = ds.jobs();
    configured(&ds);
    let operator = Caller::admin(principal("operator"));
    let bad = jobs
        .put_recurring("a-bad", &interval(Overlap::Allow, 1), &operator)
        .unwrap();
    let healthy = jobs
        .put_recurring("b-healthy", &interval(Overlap::Skip, 3), &operator)
        .unwrap();
    assert_eq!(
        healthy.updated_by.as_deref(),
        Some(operator.principal.as_str())
    );
    let store = ds.store();
    let mut txn = store.write();
    txn.set_control(
        store
            .control_writer(crate::store::ControlOwner::Jobs)
            .unwrap(),
    )
    .unwrap();
    txn.control_put(b"jobs/schedule/a-bad", Arc::from([0u8]))
        .unwrap();
    txn.commit().unwrap();

    let due = bad.next_ms.max(healthy.next_ms) + 2_000;
    let runs = jobs.schedule_at(due, |_| Some(admin())).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(
        jobs.get(runs[0], &admin()).unwrap().unwrap().principal,
        admin().principal.as_str()
    );
    assert!(jobs.schedule_at(due, |_| Some(admin())).unwrap().is_empty());

    jobs.delete_recurring("a-bad", &operator).unwrap();
    let row = &jobs.recurring(&operator).unwrap()[0];
    assert!(row.skipped >= 2);
    let editor = Caller::admin(principal("editor"));
    let row = jobs.pause_recurring("b-healthy", true, &editor).unwrap();
    assert_eq!(row.updated_by.as_deref(), Some(editor.principal.as_str()));
}

#[test]
fn disabled_outbox_and_schedules_are_idle_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let jobs = ds.jobs();
    let mut settings = delivery_settings();
    jobs.configure(&settings).unwrap();
    let slot = jobs
        .put_recurring("scheduler", &interval(Overlap::Skip, 1), &admin())
        .unwrap()
        .next_ms;
    submit(&ds, "pending");
    let w = worker("alice");
    let run = claim(&ds, &w);
    let mut p = Publication::new(Uuid::new_v4());
    p.deliveries.push(event("sink"));
    jobs.publish(run.run, &run.token, &p, &w).unwrap();
    settings.enabled = false;
    jobs.configure(&settings).unwrap();
    drop((jobs, ds));

    let jobs = Dataset::open(dir.path()).unwrap().jobs();
    assert!(jobs.claim_delivery(&admin()).unwrap().is_none());
    assert!(
        jobs.schedule_at(slot, |_| panic!("disabled schedule resolved its principal"))
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        jobs.deliveries(None, 1, &admin()).unwrap()[0].state,
        DeliveryState::Pending
    );
    settings.enabled = true;
    jobs.configure(&settings).unwrap();
    assert!(jobs.claim_delivery(&admin()).unwrap().is_some());
    assert_eq!(jobs.schedule_at(slot, |_| Some(admin())).unwrap().len(), 1);
}

/// The built-in `classify` kind (spec F24, item 589).
#[cfg(feature = "ontology")]
mod classify_kind {
    use super::*;
    use crate::handles::ontology::OntologyRequest;
    use crate::handles::ontology::classify::ClassifyRequest;
    use std::sync::atomic::AtomicBool;

    const TAXONOMY: &str = "urn:taxonomy";

    fn ontology(ds: &Dataset) {
        ds.update(
            "PREFIX owl: <http://www.w3.org/2002/07/owl#>
             PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
             PREFIX : <http://ex.org/>
             INSERT DATA {
               :A a owl:Class . :B a owl:Class . :C a owl:Class .
               :A rdfs:subClassOf :B . :B rdfs:subClassOf :C .
             }",
        )
        .unwrap();
    }

    fn classify_settings(graph: Option<&str>) -> Settings {
        let mut s = Settings {
            enabled: true,
            ..Settings::default()
        };
        s.definitions.insert(
            "classify".into(),
            Definition::classify(graph.map(str::to_string)),
        );
        s
    }

    fn submit_classify(ds: &Dataset, key: &str, payload: serde_json::Value) -> Result<Submitted> {
        ds.jobs()
            .submit(&Submission::new("classify", payload, key), &admin())
    }

    fn run(ds: &Dataset, stop: bool) -> ClassifyRun {
        let worker = Caller::builtin();
        let claimed = ds
            .jobs()
            .claim_builtin(&[], &worker)
            .unwrap()
            .expect("a classify run is eligible");
        ds.jobs()
            .run_classify(
                &claimed,
                &worker,
                Default::default(),
                &Arc::new(AtomicBool::new(stop)),
            )
            .unwrap()
    }

    fn in_taxonomy(ds: &Dataset, sub: &str, sup: &str) -> bool {
        ds.ask(&format!(
            "ASK {{ GRAPH <{TAXONOMY}> {{ <http://ex.org/{sub}> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <http://ex.org/{sup}> }} }}"
        ))
        .unwrap()
    }

    #[test]
    fn definitions_of_the_kind_are_checked() {
        let ds = Dataset::memory();
        let mut s = classify_settings(None);
        s.definitions.get_mut("classify").unwrap().graphs = vec!["urn:a".into(), "urn:b".into()];
        assert!(ds.jobs().configure(&s).is_err());
        let mut s = classify_settings(None);
        s.definitions.get_mut("classify").unwrap().workers =
            vec!["urn:x-sparkles:principal:w".into()];
        assert!(ds.jobs().configure(&s).is_err());
        let mut s = classify_settings(None);
        s.definitions.get_mut("classify").unwrap().concurrency = 2;
        assert!(ds.jobs().configure(&s).is_err());
        ds.jobs()
            .configure(&classify_settings(Some(TAXONOMY)))
            .unwrap();
    }

    #[test]
    fn a_submission_checks_its_payload_and_its_submitter_reads_every_graph() {
        let ds = Dataset::memory();
        ds.jobs()
            .configure(&classify_settings(Some(TAXONOMY)))
            .unwrap();
        for bad in [
            serde_json::json!({"unknown": 1}),
            serde_json::json!({"at": 1}),
            serde_json::json!({"elOnly": "yes"}),
            serde_json::json!({"threads": 5000}),
            serde_json::json!({"expansion": "lazy"}),
            serde_json::json!({"graph": [TAXONOMY]}),
            serde_json::json!([1]),
        ] {
            assert!(submit_classify(&ds, "k", bad.clone()).is_err(), "{bad}");
        }
        use crate::access::{GraphAccess, GraphRule, Graphs};
        let mut narrow = Caller::user(principal("narrow"));
        narrow.read = Some(Arc::new(GraphAccess::graphs(
            Graphs::Only(GraphRule::new(["urn:g"], &[])),
            Graphs::All,
        )));
        assert!(matches!(
            ds.jobs().submit(
                &Submission::new("classify", serde_json::json!({}), "k"),
                &narrow
            ),
            Err(Error::NotPermitted(_))
        ));
        submit_classify(
            &ds,
            "k",
            serde_json::json!({"elOnly": true, "graph": "default"}),
        )
        .unwrap();
    }

    #[test]
    fn only_the_builtin_worker_claims_a_classify_run() {
        let ds = Dataset::memory();
        let mut s = classify_settings(None);
        s.definitions
            .insert("collect".into(), Definition::quads(vec![G.into()]));
        ds.jobs().configure(&s).unwrap();
        submit_classify(&ds, "k", serde_json::json!({})).unwrap();
        assert!(ds.jobs().claim(&[], &admin()).unwrap().is_none());
        assert!(
            ds.jobs()
                .claim(&["classify".into()], &worker("w"))
                .unwrap()
                .is_none()
        );
        // a built-in claim takes no run of an ordinary kind
        submit(&ds, "q");
        let c = ds
            .jobs()
            .claim_builtin(&[], &Caller::builtin())
            .unwrap()
            .unwrap();
        assert_eq!(c.kind, KIND_CLASSIFY);
        assert!(
            ds.jobs()
                .claim_builtin(&[], &Caller::builtin())
                .unwrap()
                .is_none()
        );
        assert_eq!(claim(&ds, &worker("w")).kind, KIND_QUADS);
    }

    #[test]
    fn a_run_publishes_the_taxonomy_and_keeps_the_classification_of_its_commit() {
        let ds = Dataset::memory();
        ds.jobs()
            .configure(&classify_settings(Some(TAXONOMY)))
            .unwrap();
        ontology(&ds);
        let submitted = submit_classify(&ds, "k1", serde_json::json!({})).unwrap();
        let head = ds.store().head_commit().seq;
        let ClassifyRun::Published {
            receipt,
            checkpoint,
        } = run(&ds, false)
        else {
            panic!("the run did not publish");
        };
        assert!(receipt.committed);
        assert_eq!(checkpoint.commit, head);
        assert!(checkpoint.complete);
        assert!(checkpoint.retained);
        assert_eq!(checkpoint.graph.as_deref(), Some(TAXONOMY));
        assert!(in_taxonomy(&ds, "A", "B") && in_taxonomy(&ds, "B", "C"));
        let view = ds.jobs().get(submitted.run, &admin()).unwrap().unwrap();
        assert_eq!(view.state, State::Succeeded);
        let recorded: super::super::ClassifyCheckpoint =
            serde_json::from_str(view.checkpoint.as_deref().unwrap()).unwrap();
        assert_eq!(recorded, checkpoint);
        // a later run replaces the taxonomy it published
        ds.update(
            "PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
             DELETE DATA { <http://ex.org/B> rdfs:subClassOf <http://ex.org/C> }",
        )
        .unwrap();
        submit_classify(&ds, "k2", serde_json::json!({})).unwrap();
        let ClassifyRun::Published { checkpoint, .. } = run(&ds, false) else {
            panic!("the second run did not publish");
        };
        assert_eq!(checkpoint.commit, ds.store().head_commit().seq - 1);
        assert!(
            !in_taxonomy(&ds, "B", "C"),
            "the earlier taxonomy is replaced"
        );
        assert!(in_taxonomy(&ds, "A", "B"));
        let comments = ds
            .query(&format!(
                "SELECT ?c WHERE {{ GRAPH <{TAXONOMY}> {{ <{TAXONOMY}> <http://www.w3.org/2000/01/rdf-schema#comment> ?c }} }}"
            ))
            .unwrap();
        assert_eq!(comments.len(), 1, "one provenance comment stays");
    }

    #[test]
    fn a_run_without_a_graph_publishes_its_checkpoint_alone() {
        let ds = Dataset::memory();
        ds.jobs().configure(&classify_settings(None)).unwrap();
        ontology(&ds);
        submit_classify(&ds, "k", serde_json::json!({"elOnly": true})).unwrap();
        let head = ds.store().head_commit().seq;
        let ClassifyRun::Published {
            receipt,
            checkpoint,
        } = run(&ds, false)
        else {
            panic!("the run did not publish");
        };
        assert!(!receipt.committed, "a checkpoint alone changes no quad");
        assert_eq!(checkpoint.commit, head);
        assert!(checkpoint.el_only);
        assert_eq!(checkpoint.assertions, Some(true));
        assert!(checkpoint.retained);
        assert_eq!(ds.store().head_commit().seq, head);
        let again = ds
            .ontology()
            .classify(
                &OntologyRequest::default(),
                &ClassifyRequest {
                    assertions: true,
                    el_only: true,
                    ..ClassifyRequest::default()
                },
                &Default::default(),
            )
            .unwrap();
        assert!(again.reused, "the head's kept classification answers");
    }

    #[test]
    fn a_cancelled_run_publishes_nothing() {
        let ds = Dataset::memory();
        ds.jobs()
            .configure(&classify_settings(Some(TAXONOMY)))
            .unwrap();
        ontology(&ds);
        let submitted = submit_classify(&ds, "k", serde_json::json!({})).unwrap();
        let worker = Caller::builtin();
        let claimed = ds.jobs().claim_builtin(&[], &worker).unwrap().unwrap();
        ds.jobs().cancel(submitted.run, &admin()).unwrap();
        let ended = ds
            .jobs()
            .run_classify(
                &claimed,
                &worker,
                Default::default(),
                &Arc::new(AtomicBool::new(false)),
            )
            .unwrap();
        assert!(matches!(ended, ClassifyRun::LeaseLost), "{ended:?}");
        assert!(!in_taxonomy(&ds, "B", "C"));
        assert_eq!(
            ds.jobs()
                .get(submitted.run, &admin())
                .unwrap()
                .unwrap()
                .state,
            State::Cancelled
        );
    }

    #[test]
    fn a_stopped_run_waits_for_its_retry() {
        let ds = Dataset::memory();
        ds.jobs()
            .configure(&classify_settings(Some(TAXONOMY)))
            .unwrap();
        ontology(&ds);
        let submitted = submit_classify(&ds, "k", serde_json::json!({})).unwrap();
        let ended = run(&ds, true);
        assert!(matches!(ended, ClassifyRun::Stopped), "{ended:?}");
        let view = ds.jobs().get(submitted.run, &admin()).unwrap().unwrap();
        assert_eq!(view.state, State::RetryWait);
        assert!(!in_taxonomy(&ds, "B", "C"));
        // the retry policy's backoff applies, and one attempt is spent
        assert_eq!(view.attempts, 1);
        assert!(
            ds.jobs()
                .claim_builtin(&[], &Caller::builtin())
                .unwrap()
                .is_none()
        );
        force_eligible(&ds, submitted.run);
        assert!(matches!(run(&ds, false), ClassifyRun::Published { .. }));
        assert!(in_taxonomy(&ds, "B", "C"));
    }

    #[test]
    fn an_interrupted_run_is_classified_again_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let run_id = {
            let ds = Dataset::open(dir.path()).unwrap();
            ds.jobs()
                .configure(&classify_settings(Some(TAXONOMY)))
                .unwrap();
            ontology(&ds);
            let submitted = submit_classify(&ds, "k", serde_json::json!({})).unwrap();
            let c = ds
                .jobs()
                .claim_builtin(&[], &Caller::builtin())
                .unwrap()
                .unwrap();
            assert_eq!(c.run, submitted.run);
            submitted.run
        };
        let ds = Dataset::open(dir.path()).unwrap();
        let r = ds.jobs().recover().unwrap();
        assert_eq!(r.interrupted, vec![run_id]);
        force_eligible(&ds, run_id);
        assert!(matches!(run(&ds, false), ClassifyRun::Published { .. }));
        assert!(in_taxonomy(&ds, "B", "C"));
        let view = ds.jobs().get(run_id, &admin()).unwrap().unwrap();
        assert_eq!(view.state, State::Succeeded);
        assert_eq!(view.attempts, 2);
    }

    #[test]
    fn an_edited_definition_fences_an_accepted_classify_run() {
        let ds = Dataset::memory();
        ds.jobs().configure(&classify_settings(None)).unwrap();
        ontology(&ds);
        submit_classify(&ds, "k", serde_json::json!({"graph": [TAXONOMY]})).unwrap();
        // the definition now names the graph the accepted payload reads, and its new
        // revision fences the run, so no claim takes it
        ds.jobs()
            .configure(&classify_settings(Some(TAXONOMY)))
            .unwrap();
        assert!(
            ds.jobs()
                .claim_builtin(&[], &Caller::builtin())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_run_that_imports_the_definition_graph_fails_and_keeps_it() {
        let ds = Dataset::memory();
        ds.jobs()
            .configure(&classify_settings(Some(TAXONOMY)))
            .unwrap();
        ontology(&ds);
        ds.update(&format!(
            "PREFIX owl: <http://www.w3.org/2002/07/owl#>
             INSERT DATA {{ <urn:o> a owl:Ontology ; owl:imports <{TAXONOMY}> .
                            GRAPH <{TAXONOMY}> {{ <{TAXONOMY}> a owl:Ontology .
                              <http://ex.org/X> a owl:Class }} }}"
        ))
        .unwrap();
        let submitted = submit_classify(&ds, "k", serde_json::json!({"imports": true})).unwrap();
        let ended = run(&ds, false);
        assert!(
            matches!(
                ended,
                ClassifyRun::Failed {
                    transient: false,
                    ..
                }
            ),
            "{ended:?}"
        );
        assert_eq!(
            ds.jobs()
                .get(submitted.run, &admin())
                .unwrap()
                .unwrap()
                .state,
            State::Failed
        );
        assert!(
            ds.ask(&format!(
                "ASK {{ GRAPH <{TAXONOMY}> {{ <http://ex.org/X> a ?t }} }}"
            ))
            .unwrap(),
            "the graph the run read is left as it was"
        );
    }

    #[test]
    fn unchanged_taxonomy_must_fit_the_worker_and_pool_through_digest_and_apply() {
        use crate::sparql::{QueryOptions, pool::QueryPool};
        use std::sync::atomic::{AtomicU64, Ordering};

        let ds = Dataset::from_store_with(
            crate::store::Store::in_memory(Default::default()),
            crate::DatasetOptions {
                pool: Some(QueryPool::new(128 << 20)),
                ..Default::default()
            },
        );
        // A long target name is stored once in the dictionary, but appears in
        // each owned quad and again in each line of the publication digest.
        let target = format!("urn:{}", "g".repeat(2048));
        ds.jobs()
            .configure(&classify_settings(Some(&target)))
            .unwrap();
        let mut body =
            String::from("INSERT DATA { <urn:parent> a <http://www.w3.org/2002/07/owl#Class> . ");
        for i in 0..1024 {
            body.push_str(&format!(
                "<urn:c{i}> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:parent> . "
            ));
        }
        body.push('}');
        ds.update(&body).unwrap();
        submit_classify(&ds, "initial", serde_json::json!({})).unwrap();
        let first = run(&ds, false);
        assert!(
            matches!(first, ClassifyRun::Published { ref receipt, .. } if receipt.inserted >= 1024),
            "{first:?}"
        );
        let head = ds.store().head_commit().seq;
        // Warm this exact commit so even the small budgets reach projection.
        let request = ClassifyPayload::parse(&serde_json::json!({})).unwrap();
        let warm = || {
            ds.ontology()
                .classify(
                    &request.request,
                    &request.classify_request(),
                    &Default::default(),
                )
                .unwrap()
        };
        assert!(warm().retained());
        assert!(warm().reused);

        let worker = Caller::builtin();
        let attempt = |key: &str, local, shared| {
            let id = submit_classify(&ds, key, serde_json::json!({}))
                .unwrap()
                .run;
            let claim = ds.jobs().claim_builtin(&[], &worker).unwrap().unwrap();
            let pool = QueryPool::new(shared);
            let grant = Arc::new(pool.empty_grant());
            // The pool grants whole granules. Sample actual live charges at
            // the worker's control checks, including every reservation.
            let peak = Arc::new(AtomicU64::new(0));
            let observe = peak.clone();
            let watched = grant.clone();
            let cancellation = crate::task::Cancellation::from_check(move || {
                observe.fetch_max(watched.used(), Ordering::Relaxed);
                false
            });
            let at_commit = grant.clone();
            ds.store().set_failpoint(
                "jobs-before-publish-commit",
                Some(Arc::new(move |_| {
                    assert!(
                        at_commit.used() >= 1024 * 2048,
                        "lost quad credit before commit"
                    );
                })),
            );
            let result = ds
                .jobs()
                .run_classify(
                    &claim,
                    &worker,
                    QueryOptions {
                        max_memory_bytes: Some(local),
                        grant: Some(grant.clone()),
                        cancellation: Some(cancellation),
                        ..Default::default()
                    },
                    &Arc::new(AtomicBool::new(false)),
                )
                .unwrap();
            ds.store().set_failpoint("jobs-before-publish-commit", None);
            assert_eq!(grant.used(), 0);
            let peak = peak.load(Ordering::Relaxed);
            drop(grant);
            assert_eq!(pool.granted(), 0);
            (id, result, peak)
        };
        // The difference alone fits either cap. The first cap stops output
        // construction, the second fits the quads but not their sorted lines.
        for cap in [1 << 20, 3 << 20] {
            for shared in [false, true] {
                let (local, pool) = if shared {
                    (64 << 20, cap)
                } else {
                    (cap, 64 << 20)
                };
                let (id, result, peak) = attempt(&format!("tight-{cap}-{shared}"), local, pool);
                let ClassifyRun::Failed {
                    transient: false,
                    reason,
                } = result
                else {
                    panic!("unexpected worker result {result:?}");
                };
                assert!(
                    reason.contains(if shared {
                        "whole query memory pool"
                    } else {
                        "memory budget"
                    }),
                    "{reason}"
                );
                assert!(
                    peak <= cap && peak > cap - (32 << 10),
                    "peak {peak} for cap {cap}"
                );
                assert_eq!(
                    ds.jobs().get(id, &admin()).unwrap().unwrap().state,
                    State::Failed
                );
                assert_eq!(ds.store().head_commit().seq, head);
            }
        }
        let (_, result, peak) = attempt("fits", 16 << 20, 16 << 20);
        assert!(
            matches!(result, ClassifyRun::Published { ref receipt, ref checkpoint } if checkpoint.reused && receipt.inserted <= 3 && receipt.deleted <= 3),
            "{result:?}"
        );
        assert!(
            peak > 4 << 20,
            "the output must still be held during hashing"
        );
    }

    #[test]
    fn a_taxonomy_past_the_output_bound_fails_without_writing() {
        let ds = Dataset::memory();
        let mut s = classify_settings(Some(TAXONOMY));
        s.definitions.get_mut("classify").unwrap().max_output_quads = 3;
        ds.jobs().configure(&s).unwrap();
        ontology(&ds);
        submit_classify(&ds, "k", serde_json::json!({})).unwrap();
        let ended = run(&ds, false);
        assert!(
            matches!(&ended, ClassifyRun::Failed { transient: false, reason } if reason.contains("quads")),
            "{ended:?}"
        );
        assert!(!in_taxonomy(&ds, "A", "B"));
    }

    #[test]
    fn a_long_run_renews_its_lease_and_publishes() {
        let ds = Dataset::memory();
        let mut s = classify_settings(Some(TAXONOMY));
        let d = s.definitions.get_mut("classify").unwrap();
        d.lease_ms = 300;
        d.max_lease_extension_ms = 300;
        ds.jobs().configure(&s).unwrap();
        ontology(&ds);
        submit_classify(&ds, "k", serde_json::json!({})).unwrap();
        let worker = Caller::builtin();
        let claimed = ds.jobs().claim_builtin(&[], &worker).unwrap().unwrap();
        *ds.jobs().runtime().classify_pause.lock() = Some(Duration::from_millis(1500));
        let ended = ds
            .jobs()
            .run_classify(
                &claimed,
                &worker,
                Default::default(),
                &Arc::new(AtomicBool::new(false)),
            )
            .unwrap();
        let ClassifyRun::Published { receipt, .. } = ended else {
            panic!("a run that outlives its lease length did not publish: {ended:?}");
        };
        // each renewal and the publication raise the run's version
        assert!(receipt.version > claimed.version + 2, "{receipt:?}");
        assert!(in_taxonomy(&ds, "A", "B"));
    }

    #[test]
    fn a_cancellation_stops_a_running_classification() {
        let ds = Dataset::memory();
        ds.jobs()
            .configure(&classify_settings(Some(TAXONOMY)))
            .unwrap();
        ontology(&ds);
        let submitted = submit_classify(&ds, "k", serde_json::json!({})).unwrap();
        let worker = Caller::builtin();
        let claimed = ds.jobs().claim_builtin(&[], &worker).unwrap().unwrap();
        *ds.jobs().runtime().classify_pause.lock() = Some(Duration::from_secs(30));
        let started = Instant::now();
        let ended = std::thread::scope(|scope| {
            let runner = scope.spawn(|| {
                ds.jobs()
                    .run_classify(
                        &claimed,
                        &worker,
                        Default::default(),
                        &Arc::new(AtomicBool::new(false)),
                    )
                    .unwrap()
            });
            std::thread::sleep(Duration::from_millis(300));
            ds.jobs().cancel(submitted.run, &admin()).unwrap();
            runner.join().unwrap()
        });
        assert!(matches!(ended, ClassifyRun::LeaseLost), "{ended:?}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the run stopped early"
        );
        assert!(!in_taxonomy(&ds, "A", "B"));
        assert_eq!(
            ds.jobs()
                .get(submitted.run, &admin())
                .unwrap()
                .unwrap()
                .state,
            State::Cancelled
        );
    }

    #[test]
    fn a_stop_during_a_run_records_a_transient_failure() {
        let ds = Dataset::memory();
        ds.jobs()
            .configure(&classify_settings(Some(TAXONOMY)))
            .unwrap();
        ontology(&ds);
        let submitted = submit_classify(&ds, "k", serde_json::json!({})).unwrap();
        let worker = Caller::builtin();
        let claimed = ds.jobs().claim_builtin(&[], &worker).unwrap().unwrap();
        *ds.jobs().runtime().classify_pause.lock() = Some(Duration::from_secs(30));
        let stop = Arc::new(AtomicBool::new(false));
        let ended = std::thread::scope(|scope| {
            let runner = scope.spawn(|| {
                ds.jobs()
                    .run_classify(&claimed, &worker, Default::default(), &stop)
                    .unwrap()
            });
            std::thread::sleep(Duration::from_millis(300));
            stop.store(true, std::sync::atomic::Ordering::Release);
            runner.join().unwrap()
        });
        assert!(matches!(ended, ClassifyRun::Stopped), "{ended:?}");
        let view = ds.jobs().get(submitted.run, &admin()).unwrap().unwrap();
        assert_eq!(view.state, State::RetryWait);
        assert!(view.next_eligible_ms.is_some());
    }

    #[test]
    fn a_submitter_whose_write_view_protects_triples_is_refused() {
        use crate::access::triples::{Caller as Viewer, Limits, Protection, Rule, TripleRules};
        use crate::access::{GraphAccess, GraphRule, Graphs};
        let ds = Dataset::memory();
        ds.jobs()
            .configure(&classify_settings(Some(TAXONOMY)))
            .unwrap();
        let mut masked = Caller::user(principal("masked"));
        masked.write = Some(Arc::new(GraphAccess::with_triples(
            Graphs::All,
            Graphs::All,
            TripleRules {
                rules: vec![Rule {
                    protection: Arc::new(Protection {
                        name: "labels".into(),
                        predicates: Some(vec!["http://www.w3.org/2000/01/rdf-schema#label".into()]),
                        classes: None,
                        subclasses: false,
                        graphs: Some(Graphs::Only(GraphRule::new([TAXONOMY], &[]))),
                        pattern: None,
                        prefixes: Default::default(),
                        hide_inferences: false,
                    }),
                    read: Graphs::All,
                    write: Graphs::none(),
                }],
                caller: Viewer::default(),
                limits: Limits::default(),
            },
        )));
        let refused = ds.jobs().submit(
            &Submission::new("classify", serde_json::json!({}), "k"),
            &masked,
        );
        assert!(
            matches!(refused, Err(Error::NotPermitted(_))),
            "{refused:?}"
        );
    }

    #[test]
    fn a_classify_submission_needs_a_durable_submitter() {
        let ds = Dataset::memory();
        ds.jobs()
            .configure(&classify_settings(Some(TAXONOMY)))
            .unwrap();
        let refused = ds.jobs().submit_with_delivery_authority(
            &Submission::new("classify", serde_json::json!({}), "k"),
            &admin(),
            false,
        );
        assert!(
            matches!(refused, Err(Error::NotPermitted(_))),
            "{refused:?}"
        );
        assert!(
            ds.jobs()
                .list(&ListFilter::default(), &admin())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_builtin_claim_needs_the_builtin_worker() {
        let ds = Dataset::memory();
        ds.jobs().configure(&classify_settings(None)).unwrap();
        let submitted = submit_classify(&ds, "k", serde_json::json!({})).unwrap();
        assert!(
            ds.jobs()
                .claim_builtin(&[], &worker("w"))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            ds.jobs()
                .get(submitted.run, &admin())
                .unwrap()
                .unwrap()
                .state,
            State::Queued
        );
        assert!(
            ds.jobs()
                .claim_builtin(&[], &Caller::builtin())
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn a_run_replaces_the_blank_nodes_of_its_graph() {
        let ds = Dataset::memory();
        ds.jobs()
            .configure(&classify_settings(Some(TAXONOMY)))
            .unwrap();
        ontology(&ds);
        ds.update(&format!(
            "INSERT DATA {{ GRAPH <{TAXONOMY}> {{ _:b <urn:p> \"stale\" . <urn:s> <urn:q> _:c }} }}"
        ))
        .unwrap();
        submit_classify(&ds, "k", serde_json::json!({})).unwrap();
        assert!(matches!(run(&ds, false), ClassifyRun::Published { .. }));
        assert!(in_taxonomy(&ds, "A", "B"));
        assert!(
            !ds.ask(&format!(
                "ASK {{ GRAPH <{TAXONOMY}> {{ {{ ?s <urn:p> ?o }} UNION {{ ?s <urn:q> ?o }} }} }}"
            ))
            .unwrap(),
            "the earlier content of the graph is replaced, blank nodes too"
        );
    }

    #[test]
    fn a_classification_rechecks_the_submitter_before_publication() {
        let ds = Dataset::memory();
        ds.jobs()
            .configure(&classify_settings(Some(TAXONOMY)))
            .unwrap();
        ontology(&ds);
        submit_classify(&ds, "revoked", serde_json::json!({})).unwrap();
        let worker = Caller::builtin();
        let claimed = ds.jobs().claim_builtin(&[], &worker).unwrap().unwrap();
        let head = ds.store().snapshot().commit;
        let checked = AtomicBool::new(false);
        let result = ds
            .jobs()
            .run_classify_with_fence(
                &claimed,
                &worker,
                Default::default(),
                &Arc::new(AtomicBool::new(false)),
                |_, graphs| {
                    assert_eq!(graphs, [TAXONOMY]);
                    checked.store(true, std::sync::atomic::Ordering::Release);
                    Err::<(), _>(Error::NotPermitted("classification grant revoked".into()))
                },
            )
            .unwrap();
        assert!(checked.load(std::sync::atomic::Ordering::Acquire));
        assert!(matches!(
            result,
            ClassifyRun::Failed {
                transient: false,
                ..
            }
        ));
        assert_eq!(ds.store().snapshot().commit, head);
        assert!(!in_taxonomy(&ds, "A", "B"));
    }

    #[test]
    fn classification_rechecks_the_lease_and_bounds_retries_under_graph_churn() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        for cancel in [true, false] {
            let ds = Dataset::memory();
            ds.jobs()
                .configure(&classify_settings(Some(TAXONOMY)))
                .unwrap();
            ontology(&ds);
            let id = submit_classify(&ds, "churn", serde_json::json!({}))
                .unwrap()
                .run;
            let tries = Arc::new(AtomicUsize::new(0));
            let attempts = tries.clone();
            let other = ds.clone();
            ds.store().set_failpoint(
                "jobs-before-publish-writer",
                Some(Arc::new(move |_| {
                    let n = attempts.fetch_add(1, Ordering::Relaxed);
                    assert!(n < ops::MAX_REPLACEMENT_ATTEMPTS);
                    other
                        .update(&format!(
                            "INSERT DATA {{ GRAPH <{TAXONOMY}> {{ <urn:late> <urn:p> {n} }} }}"
                        ))
                        .unwrap();
                    if cancel {
                        other.jobs().cancel(id, &admin()).unwrap();
                    }
                })),
            );
            let result = run(&ds, false);
            ds.store().set_failpoint("jobs-before-publish-writer", None);
            if cancel {
                assert!(matches!(result, ClassifyRun::LeaseLost), "{result:?}");
                assert_eq!(tries.load(Ordering::Relaxed), 1);
            } else {
                assert!(
                    matches!(
                        result,
                        ClassifyRun::Failed {
                            transient: true,
                            ..
                        }
                    ),
                    "{result:?}"
                );
                assert_eq!(tries.load(Ordering::Relaxed), ops::MAX_REPLACEMENT_ATTEMPTS);
                assert_eq!(
                    ds.jobs().get(id, &admin()).unwrap().unwrap().state,
                    State::RetryWait
                );
            }
            assert!(!in_taxonomy(&ds, "A", "B"));
        }
    }

    #[test]
    fn a_write_to_the_graph_during_a_run_is_replaced() {
        let ds = Dataset::memory();
        ds.jobs()
            .configure(&classify_settings(Some(TAXONOMY)))
            .unwrap();
        ontology(&ds);
        submit_classify(&ds, "k", serde_json::json!({})).unwrap();
        let worker = Caller::builtin();
        let claimed = ds.jobs().claim_builtin(&[], &worker).unwrap().unwrap();
        *ds.jobs().runtime().classify_pause.lock() = Some(Duration::from_millis(800));
        let ended = std::thread::scope(|scope| {
            let runner = scope.spawn(|| {
                ds.jobs()
                    .run_classify(
                        &claimed,
                        &worker,
                        Default::default(),
                        &Arc::new(AtomicBool::new(false)),
                    )
                    .unwrap()
            });
            std::thread::sleep(Duration::from_millis(300));
            ds.update(&format!(
                "INSERT DATA {{ GRAPH <{TAXONOMY}> {{ <urn:late> <urn:p> 1 }} }}"
            ))
            .unwrap();
            runner.join().unwrap()
        });
        assert!(matches!(ended, ClassifyRun::Published { .. }), "{ended:?}");
        assert!(in_taxonomy(&ds, "A", "B"));
        assert!(
            !ds.ask(&format!(
                "ASK {{ GRAPH <{TAXONOMY}> {{ <urn:late> ?p ?o }} }}"
            ))
            .unwrap(),
            "the publication replaces what the graph holds when it commits"
        );
    }

    #[test]
    fn a_steady_reclassification_counts_only_its_changes() {
        let ds = Dataset::memory();
        let mut s = classify_settings(Some(TAXONOMY));
        s.definitions.get_mut("classify").unwrap().max_output_quads = 64;
        ds.jobs().configure(&s).unwrap();
        ontology(&ds);
        submit_classify(&ds, "k1", serde_json::json!({})).unwrap();
        let ClassifyRun::Published { receipt: first, .. } = run(&ds, false) else {
            panic!("the first run did not publish");
        };
        submit_classify(&ds, "k2", serde_json::json!({})).unwrap();
        let ClassifyRun::Published { receipt, .. } = run(&ds, false) else {
            panic!("the second run did not publish");
        };
        // the header's run, time and commit change, and the taxonomy stays
        assert!(receipt.inserted < first.inserted, "{receipt:?} {first:?}");
        assert_eq!(receipt.inserted, receipt.deleted, "{receipt:?}");
        assert!(in_taxonomy(&ds, "A", "B") && in_taxonomy(&ds, "B", "C"));
    }

    #[test]
    fn a_recurring_classification_checks_its_payload() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.jobs()
            .configure(&classify_settings(Some(TAXONOMY)))
            .unwrap();
        let recurring = |payload: serde_json::Value| RecurringDefinition {
            definition: "classify".into(),
            principal: principal("ops"),
            schedule: Schedule::Interval { every_ms: 60_000 },
            payload,
            catch_up: 1,
            overlap: Overlap::Skip,
        };
        for bad in [
            serde_json::json!({"unknown": 1}),
            serde_json::json!({"graph": [TAXONOMY]}),
        ] {
            let refused = ds
                .jobs()
                .put_recurring("nightly", &recurring(bad.clone()), &admin());
            assert!(
                matches!(refused, Err(Error::Invalid(_))),
                "{bad}: {refused:?}"
            );
        }
        ds.jobs()
            .put_recurring(
                "nightly",
                &recurring(serde_json::json!({"elOnly": true})),
                &admin(),
            )
            .unwrap();
    }

    #[test]
    fn a_stop_before_the_publication_commits_records_a_transient_failure() {
        let ds = Dataset::memory();
        ds.jobs()
            .configure(&classify_settings(Some(TAXONOMY)))
            .unwrap();
        ontology(&ds);
        let submitted = submit_classify(&ds, "k", serde_json::json!({})).unwrap();
        let worker = Caller::builtin();
        let claimed = ds.jobs().claim_builtin(&[], &worker).unwrap().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let at_commit = stop.clone();
        ds.store().set_failpoint(
            "jobs-before-publish-commit",
            Some(Arc::new(move |_| {
                at_commit.store(true, std::sync::atomic::Ordering::Release)
            })),
        );
        let ended = ds
            .jobs()
            .run_classify(&claimed, &worker, Default::default(), &stop)
            .unwrap();
        ds.store().set_failpoint("jobs-before-publish-commit", None);
        assert!(matches!(ended, ClassifyRun::Stopped), "{ended:?}");
        let view = ds.jobs().get(submitted.run, &admin()).unwrap().unwrap();
        assert_eq!(view.state, State::RetryWait, "{view:?}");
        assert!(view.publication.is_none());
        assert!(
            !in_taxonomy(&ds, "A", "B"),
            "the stopped publication wrote nothing"
        );
    }

    #[test]
    fn the_lease_is_renewed_until_the_publication_takes_the_writer() {
        let ds = Dataset::memory();
        let mut s = classify_settings(Some(TAXONOMY));
        let d = s.definitions.get_mut("classify").unwrap();
        d.lease_ms = 300;
        d.max_lease_extension_ms = 300;
        ds.jobs().configure(&s).unwrap();
        ontology(&ds);
        submit_classify(&ds, "k", serde_json::json!({})).unwrap();
        let worker = Caller::builtin();
        let claimed = ds.jobs().claim_builtin(&[], &worker).unwrap().unwrap();
        // the publication waits past several lease lengths before it takes the writer
        ds.store().set_failpoint(
            "jobs-before-publish-writer",
            Some(Arc::new(|_| {
                std::thread::sleep(Duration::from_millis(1500))
            })),
        );
        let ended = ds
            .jobs()
            .run_classify(
                &claimed,
                &worker,
                Default::default(),
                &Arc::new(AtomicBool::new(false)),
            )
            .unwrap();
        ds.store().set_failpoint("jobs-before-publish-writer", None);
        let ClassifyRun::Published { receipt, .. } = ended else {
            panic!("a publication that waited past its lease length did not publish: {ended:?}");
        };
        assert!(receipt.version > claimed.version + 2, "{receipt:?}");
        assert!(in_taxonomy(&ds, "A", "B"));
    }

    #[test]
    fn a_live_lease_of_another_kind_holds_the_waiting_check_back() {
        let ds = Dataset::memory();
        // the definition is first an ordinary one with a live lease
        let mut s = classify_settings(None);
        s.definitions
            .insert("classify".into(), Definition::quads(vec![G.into()]));
        ds.jobs().configure(&s).unwrap();
        ds.jobs()
            .submit(
                &Submission::new("classify", serde_json::json!({}), "q"),
                &admin(),
            )
            .unwrap();
        let leased = ds
            .jobs()
            .claim(&[], &worker("w"))
            .unwrap()
            .expect("the ordinary run is claimed");
        // then a built-in one of the same name, whose run the lease's concurrency holds
        ds.jobs().configure(&classify_settings(None)).unwrap();
        submit_classify(&ds, "k", serde_json::json!({})).unwrap();
        let now = ledger::now_ms();
        assert!(!ds.jobs().builtin_waiting(now).unwrap());
        assert!(
            ds.jobs()
                .claim_builtin(&[], &Caller::builtin())
                .unwrap()
                .is_none()
        );
        ds.jobs().cancel(leased.run, &admin()).unwrap();
        assert!(ds.jobs().builtin_waiting(now).unwrap());
    }

    /// A guard that passes every commit and sets `stop` while it checks one, as a
    /// shutdown during the validation of a publication would.
    struct StopWhileValidating {
        stop: Arc<AtomicBool>,
        checked: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl crate::guard::CommitGuard for StopWhileValidating {
        fn check(
            &self,
            _: &crate::guard::Candidate<'_>,
        ) -> crate::Result<crate::guard::ValidationSummary> {
            use crate::guard::{GuardMode, GuardStatus, Severity, ValidationSummary};
            self.checked
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.stop.store(true, std::sync::atomic::Ordering::Release);
            Ok(ValidationSummary::empty(
                GuardStatus::Passed,
                GuardMode::Reject,
                Severity::Violation,
            ))
        }
        fn describe(&self) -> String {
            "stops while it validates".into()
        }
    }

    #[test]
    fn a_stop_during_the_commit_validation_publishes_nothing() {
        let ds = Dataset::memory();
        ds.jobs()
            .configure(&classify_settings(Some(TAXONOMY)))
            .unwrap();
        ontology(&ds);
        let submitted = submit_classify(&ds, "k", serde_json::json!({})).unwrap();
        let worker = Caller::builtin();
        let claimed = ds.jobs().claim_builtin(&[], &worker).unwrap().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let checked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        ds.store().set_guard(Some(Arc::new(StopWhileValidating {
            stop: stop.clone(),
            checked: checked.clone(),
        })));
        let ended = ds
            .jobs()
            .run_classify(&claimed, &worker, Default::default(), &stop)
            .unwrap();
        ds.store().set_guard(None);
        assert_eq!(
            checked.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the guard validated the publication"
        );
        assert!(matches!(ended, ClassifyRun::Stopped), "{ended:?}");
        let view = ds.jobs().get(submitted.run, &admin()).unwrap().unwrap();
        assert_eq!(view.state, State::RetryWait, "{view:?}");
        assert!(view.publication.is_none(), "{view:?}");
        assert!(
            !in_taxonomy(&ds, "A", "B"),
            "the stopped publication wrote nothing"
        );
    }

    #[test]
    fn a_submission_at_a_revision_refuses_a_changed_definition() {
        let ds = Dataset::memory();
        ds.jobs().configure(&classify_settings(None)).unwrap();
        let revision = ds.jobs().settings().unwrap().settings.definitions["classify"].revision();
        // the same name now registers an ordinary definition
        let mut s = classify_settings(None);
        s.definitions
            .insert("classify".into(), Definition::quads(vec![G.into()]));
        ds.jobs().configure(&s).unwrap();
        let refused = ds.jobs().submit_at_revision(
            &Submission::new("classify", serde_json::json!({}), "k"),
            &revision,
            &Caller::builtin(),
        );
        assert!(matches!(refused, Err(Error::Conflict(_))), "{refused:?}");
        assert!(
            ds.jobs()
                .list(&Default::default(), &admin())
                .unwrap()
                .is_empty()
        );
        // the current revision is admitted
        let current = ds.jobs().settings().unwrap().settings.definitions["classify"].revision();
        ds.jobs()
            .submit_at_revision(
                &Submission::new("classify", serde_json::json!({}), "k"),
                &current,
                &Caller::builtin(),
            )
            .unwrap();
    }

    #[test]
    fn durable_classify_reuses_persisted_kept_classification_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let commit1 = {
            let ds = Dataset::open(dir.path()).unwrap();
            ds.jobs().configure(&classify_settings(None)).unwrap();
            ontology(&ds);
            let _ = submit_classify(&ds, "k1", serde_json::json!({})).unwrap();
            let worker = Caller::builtin();
            let claimed = ds.jobs().claim_builtin(&[], &worker).unwrap().unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let ended = ds
                .jobs()
                .run_classify(&claimed, &worker, Default::default(), &stop)
                .unwrap();
            match ended {
                ClassifyRun::Published { checkpoint, .. } => {
                    assert!(checkpoint.retained, "{checkpoint:?}");
                    assert!(!checkpoint.reused, "{checkpoint:?}");
                    checkpoint.commit
                }
                other => panic!("expected Published, got {other:?}"),
            }
        };

        // Reopen the persistent dataset and run another durable classify at the same commit.
        let ds2 = Dataset::open(dir.path()).unwrap();
        let _ = submit_classify(&ds2, "k2", serde_json::json!({})).unwrap();
        let worker = Caller::builtin();
        let claimed = ds2.jobs().claim_builtin(&[], &worker).unwrap().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let ended = ds2
            .jobs()
            .run_classify(&claimed, &worker, Default::default(), &stop)
            .unwrap();
        match ended {
            ClassifyRun::Published { checkpoint, .. } => {
                assert_eq!(checkpoint.commit, commit1);
                assert!(checkpoint.retained, "{checkpoint:?}");
                assert!(
                    checkpoint.reused,
                    "durable classify after restart must reuse persisted kept classification: {checkpoint:?}"
                );
            }
            other => panic!("expected Published, got {other:?}"),
        }
    }

    #[test]
    fn the_waiting_scan_finds_an_older_run_behind_other_revisions() {
        let ds = Dataset::memory();
        ds.jobs().configure(&classify_settings(None)).unwrap();
        let first = ds.jobs().settings().unwrap().settings.definitions["classify"].revision();
        submit_classify(&ds, "older", serde_json::json!({})).unwrap();
        let mut s = classify_settings(None);
        s.definitions.get_mut("classify").unwrap().lease_ms += 1;
        ds.jobs().configure(&s).unwrap();
        let second = ds.jobs().settings().unwrap().settings.definitions["classify"].revision();
        for i in 0..300 {
            submit_classify(&ds, &format!("newer-{i}"), serde_json::json!({})).unwrap();
        }
        assert!(ds.jobs().waiting_at_revision("classify", &first).unwrap());
        assert!(ds.jobs().waiting_at_revision("classify", &second).unwrap());
        assert!(!ds.jobs().waiting_at_revision("other", &first).unwrap());
        assert!(
            !ds.jobs()
                .waiting_at_revision("classify", "unknown")
                .unwrap()
        );
    }
}

/// A `git-import` definition is the one Git sync registers, and no schedule
/// stages its runs, whatever principal it names.
#[test]
fn git_import_definitions_are_pinned_and_never_scheduled() {
    let ds = Dataset::memory();
    let mut s = settings();
    s.definitions
        .insert("git-sync".into(), Definition::git_import());
    ds.jobs().configure(&s).unwrap();
    let mut opened = s.clone();
    opened
        .definitions
        .get_mut("git-sync")
        .unwrap()
        .submitters
        .clear();
    assert_eq!(code(ds.jobs().configure(&opened)), "invalid");
    let mut paused = s.clone();
    paused.definitions.get_mut("git-sync").unwrap().enabled = false;
    assert_eq!(code(ds.jobs().configure(&paused)), "invalid");
    let recurring: RecurringDefinition = serde_json::from_value(serde_json::json!({
        "definition": "git-sync",
        "principal": GIT_IMPORT_SUBMITTER,
        "schedule": {"kind": "interval", "everyMs": 1000}
    }))
    .unwrap();
    assert_eq!(
        code(ds.jobs().put_recurring("sneaky", &recurring, &admin())),
        "invalid"
    );
}

/// The dispatcher's read-only probe finds a due retry behind more than a
/// list page of newer runs that are not due, and an expired lease.
#[test]
fn has_due_finds_an_older_due_retry_behind_newer_waiting_runs() {
    let ds = Dataset::memory();
    configured(&ds);
    let w = worker("w");
    let defs = ["collect".to_string()];
    assert!(!ds.jobs().has_due(&defs, &w).unwrap());
    let fail = |retry_after_ms| Failure {
        transient: true,
        reason: "later".into(),
        retry_after_ms: Some(retry_after_ms),
    };
    submit(&ds, "first");
    let c = claim(&ds, &w);
    // due once the newer runs below have been claimed and are waiting
    let first = ds
        .jobs()
        .fail(c.run, &c.token, &fail(5_000), None, &w)
        .unwrap();
    for i in 0..20 {
        submit(&ds, &format!("later-{i}"));
        let c = claim(&ds, &w);
        ds.jobs()
            .fail(c.run, &c.token, &fail(3_600_000), None, &w)
            .unwrap();
    }
    assert!(!ds.jobs().has_due(&defs, &w).unwrap());
    let due_at = first.next_eligible_ms.unwrap();
    let wait = due_at - ledger::now_ms();
    assert!(wait < 120_000, "the first retry is due within {wait} ms");
    if wait > 0 {
        std::thread::sleep(Duration::from_millis(wait as u64 + 5));
    }
    assert!(ds.jobs().has_due(&defs, &w).unwrap());
    // another worker of no definition sees nothing
    assert!(!ds.jobs().has_due(&["other".to_string()], &w).unwrap());
    let c = claim(&ds, &w);
    assert_eq!(c.run, first.id);
    assert!(!ds.jobs().has_due(&defs, &w).unwrap());
    expire(&ds, c.run);
    assert!(ds.jobs().has_due(&defs, &w).unwrap());
}

#[test]
fn queued_pages_skip_retained_history_and_survive_rebuild_and_cancellation() {
    let ds = Dataset::memory();
    configured(&ds);
    let jobs = ds.jobs();
    for i in 0..32 {
        let run = submit(&ds, &i.to_string());
        jobs.cancel(run.run, &admin()).unwrap();
    }
    let old = submit(&ds, "old");
    let new = submit(&ds, "new");
    *jobs.runtime().index.lock() = Default::default();
    let queued = ListFilter {
        state: Some(State::Queued),
        limit: Some(1),
        ..Default::default()
    };
    let page = jobs.list_page(&queued, &admin(), None).unwrap();
    assert_eq!(page.runs[0].id, new.run);
    assert_eq!(jobs.runtime().index.lock().queued.len(), 2);
    jobs.cancel(new.run, &admin()).unwrap();
    let page = jobs.list_page(&queued, &admin(), page.next_cursor).unwrap();
    assert_eq!(page.runs[0].id, old.run);
    assert!(page.next_cursor.is_none());
    let index = jobs.runtime().index.lock();
    assert_eq!(index.queued.len(), 1);
    assert_eq!(index.newest.len(), 34);
}

#[test]
fn dispatch_and_inspection_cross_a_recovery_page_and_rebuild() {
    let ds = Dataset::memory();
    let jobs = ds.jobs();
    let mut s = settings();
    s.max_queued = 4100;
    s.definitions
        .insert("other".into(), Definition::quads(vec![G.into()]));
    jobs.configure(&s).unwrap();
    let first = submit(&ds, "first");
    for i in 0..4096 {
        submit(&ds, &i.to_string());
    }
    let other = jobs
        .submit(
            &Submission::new("other", serde_json::Value::Null, "last"),
            &worker("other"),
        )
        .unwrap();
    *jobs.runtime().index.lock() = Default::default();
    assert_eq!(
        jobs.claim(&["other".into()], &admin())
            .unwrap()
            .unwrap()
            .run,
        other.run
    );
    assert_eq!(claim(&ds, &admin()).run, first.run);
    let filter = ListFilter {
        limit: Some(1000),
        ..Default::default()
    };
    let mut cursor = None;
    let mut seen = std::collections::HashSet::new();
    loop {
        let page = jobs.list_page(&filter, &admin(), cursor).unwrap();
        if cursor.is_none() {
            assert_eq!(page.runs[0].id, other.run);
            // A newer submission must not appear on a later page.
            submit(&ds, "newer");
        }
        for run in page.runs {
            assert!(seen.insert(run.id));
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen.len(), 4098);
    assert!(seen.contains(&first.run));
    let visible = jobs.list_page(&filter, &worker("other"), None).unwrap();
    assert_eq!(visible.runs.len(), 1);
    assert!(visible.next_cursor.is_none());
}

#[test]
fn principal_limits_include_retained_terminal_records() {
    let ds = Dataset::memory();
    let jobs = ds.jobs();
    let mut s = settings();
    s.max_queued_per_principal = Some(1);
    s.max_retained_per_principal = Some(2);
    jobs.configure(&s).unwrap();
    let first = submit(&ds, "one");
    assert_eq!(code(submit_result(&ds, "two")), "jobs-overloaded");
    assert!(submit(&ds, "one").replayed);
    jobs.cancel(first.run, &admin()).unwrap();
    let second = submit(&ds, "two");
    jobs.cancel(second.run, &admin()).unwrap();
    assert_eq!(code(submit_result(&ds, "three")), "jobs-overloaded");
    jobs.submit(
        &Submission::new("collect", serde_json::Value::Null, "three"),
        &worker("other"),
    )
    .unwrap();
    assert_eq!(jobs.list(&Default::default(), &admin()).unwrap().len(), 3);
}

#[test]
fn drain_and_submitter_authority_are_checked_at_commit() {
    let ds = Dataset::memory();
    configured(&ds);
    let jobs = ds.jobs();
    let run = submit(&ds, "first").run;
    let calls = std::cell::Cell::new(0);
    let worker = worker("worker");
    let result = jobs.claim_with_fence(&[], &worker, false, |id, graphs| {
        assert_eq!(id, &admin().principal);
        assert_eq!(graphs, [G]);
        calls.set(calls.get() + 1);
        if calls.get() == 1 {
            Ok(Some(()))
        } else {
            Err(Error::Cancelled)
        }
    });
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(jobs.get(run, &admin()).unwrap().unwrap().attempts, 0);
    // A shutdown leaves the run queued. Losing authority at the final
    // check instead ends it without creating an attempt.
    calls.set(0);
    assert!(
        jobs.claim_with_fence(&[], &worker, false, |_, _| {
            calls.set(calls.get() + 1);
            Ok((calls.get() == 1).then_some(()))
        })
        .unwrap()
        .is_none()
    );
    let denied = jobs.get(run, &admin()).unwrap().unwrap();
    assert_eq!(denied.state, State::Failed);
    assert_eq!(denied.attempts, 0);
    assert!(denied.reason.unwrap().contains("submitter"));
    let run = submit(&ds, "second").run;
    let mut restricted = worker.clone();
    use crate::access::{GraphAccess, GraphRule, Graphs};
    restricted.write = Some(Arc::new(GraphAccess::graphs(
        Graphs::All,
        Graphs::Only(GraphRule::new(["urn:elsewhere"], &[])),
    )));
    assert!(jobs.claim(&[], &restricted).unwrap().is_none());
    let lease = claim(&ds, &worker);
    let p = publication(Uuid::new_v4(), 81);
    let result = jobs.publish_with_delivery_fence(
        run,
        &lease.token,
        &p,
        &worker,
        &DeliveryReadAccess::All,
        |scope| {
            let (id, graphs) =
                scope.expect("a publication without deliveries still checks its submitter");
            assert_eq!(id, &admin().principal);
            assert_eq!(graphs, [G]);
            Err::<(), _>(Error::NotPermitted("revoked".into()))
        },
    );
    assert!(matches!(result, Err(Error::NotPermitted(_))));
    assert!(matches!(
        jobs.publish(run, &lease.token, &p, &restricted),
        Err(Error::NotPermitted(_))
    ));
    assert!(!has(&ds, 81));
    assert_eq!(
        jobs.get(run, &admin()).unwrap().unwrap().state,
        State::Leased
    );
    let state = jobs.published().unwrap();
    let header = ledger::Ledger::new(&state)
        .run_header(run)
        .unwrap()
        .unwrap();
    assert_eq!(header.granted_graphs.unwrap(), [G]);
    jobs.publish(run, &lease.token, &p, &worker).unwrap();
}

#[test]
fn collection_keeps_keys_and_unresolved_dead_letters_then_removes_the_whole_family() {
    let ds = Dataset::memory();
    let jobs = ds.jobs();
    jobs.configure(&delivery_settings()).unwrap();
    let id = submit(&ds, "keep").run;
    let w = worker("worker");
    let lease = claim(&ds, &w);
    let mut p = publication(Uuid::new_v4(), 71);
    let mut input = event("sink");
    input.stream = None;
    p.deliveries.push(input);
    jobs.publish(id, &lease.token, &p, &w).unwrap();
    let base = jobs.published().unwrap();
    let run = ledger::Ledger::new(&base).run_header(id).unwrap().unwrap();
    let horizon = run.terminal_ms.unwrap() + RETENTION_MS;
    assert_eq!(jobs.collect_at(horizon - 1, None).unwrap().removed, 0);
    assert!(
        jobs.claim_delivery_with_fence(&admin(), || false)
            .unwrap()
            .is_none()
    );
    let delivery = jobs.claim_delivery(&admin()).unwrap().unwrap();
    jobs.finish_delivery(&delivery, &admin(), DeliveryOutcome::PermanentFailure)
        .unwrap();
    assert!(!jobs.has_active_deliveries().unwrap());
    assert_eq!(jobs.collect_at(horizon, None).unwrap().removed, 0);
    assert!(submit(&ds, "keep").replayed);
    jobs.resolve_delivery(delivery.id, true, &admin()).unwrap();
    let gc = jobs.collect_at(horizon, None).unwrap();
    assert_eq!(gc.horizon_ms, run.terminal_ms.unwrap());
    assert_eq!(gc.removed, 1);
    let state = jobs.published().unwrap();
    assert_eq!(state.len(), 1, "only the boot epoch remains");
    assert!(state.get(ledger::EPOCH_KEY).is_some());
    assert!(has(&ds, 71));
    assert_ne!(submit(&ds, "keep").run, id);
}

#[test]
fn admission_reclaims_old_runs_without_crossing_the_control_bound() {
    let ds = Dataset::memory();
    let jobs = ds.jobs();
    let mut s = settings();
    s.max_control_bytes = 1 << 20;
    jobs.configure(&s).unwrap();
    let large = |key| Submission::new("collect", serde_json::json!("x".repeat(600_000)), key);
    let first = jobs.submit(&large("old"), &admin()).unwrap();
    jobs.cancel(first.run, &admin()).unwrap();
    assert_eq!(
        code(jobs.submit(&large("next"), &admin())),
        "jobs-overloaded"
    );
    let store = ds.store();
    let mut t = store.write();
    t.set_control(
        store
            .control_writer(crate::store::ControlOwner::Jobs)
            .unwrap(),
    )
    .unwrap();
    let base = t.control_base().unwrap();
    let run = ledger::Ledger::new(&base)
        .run_header(first.run)
        .unwrap()
        .unwrap();
    let mut ch = ledger::Changes::default();
    ch.run(&run).terminal_ms = Some(ledger::now_ms() - RETENTION_MS);
    ch.apply(&mut t).unwrap();
    t.commit().unwrap();
    jobs.submit(&large("next"), &admin()).unwrap();
    assert!(jobs.get(first.run, &admin()).unwrap().is_none());
    assert!(jobs.published().unwrap().bytes() <= s.max_control_bytes);
}

#[test]
fn git_lease_takeover_waits_for_an_admitted_effect_and_rejects_the_old_token() {
    let ds = Dataset::memory();
    let jobs = ds.jobs();
    let mut settings = settings();
    settings
        .definitions
        .insert("sync".into(), Definition::git_import());
    jobs.configure(&settings).unwrap();
    let submitter = Caller::user(NamedNode::new_unchecked(GIT_IMPORT_SUBMITTER));
    let worker = Caller::user(NamedNode::new_unchecked(GIT_IMPORT_WORKER));
    let id = jobs
        .submit(
            &Submission::new("sync", serde_json::Value::Null, "git"),
            &submitter,
        )
        .unwrap()
        .run;
    let lease = claim(&ds, &worker);
    let effect = jobs.runtime().effect_gate.write();
    jobs.check_lease_live(id, &lease.token, Some(lease.version), &worker)
        .unwrap();
    expire(&ds, id);
    let (start, started) = std::sync::mpsc::channel();
    let (done, finished) = std::sync::mpsc::channel();
    let other = jobs.clone();
    let w = worker.clone();
    let h = std::thread::spawn(move || {
        start.send(()).unwrap();
        let result = other.claim(&[], &w);
        done.send(()).unwrap();
        result
    });
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(finished.recv_timeout(Duration::from_millis(100)).is_err());
    assert_eq!(
        jobs.get(id, &admin()).unwrap().unwrap().state,
        State::Leased
    );
    drop(effect);
    assert!(h.join().unwrap().unwrap().is_none());
    force_eligible(&ds, id);
    let replacement = claim(&ds, &worker);
    assert!(replacement.generation > lease.generation);
    assert_eq!(
        code(jobs.check_lease_live(id, &lease.token, Some(lease.version), &worker)),
        "lease-lost"
    );
}

#[test]
fn retention_keeps_retry_evidence_and_dates_legacy_records_conservatively() {
    let ds = Dataset::memory();
    configured(&ds);
    let jobs = ds.jobs();
    let id = submit(&ds, "original").run;
    jobs.cancel(id, &admin()).unwrap();
    let store = ds.store();
    let key = ledger::run_key(id);
    let replace_header = |value| {
        let mut t = store.write();
        t.set_control(
            store
                .control_writer(crate::store::ControlOwner::Jobs)
                .unwrap(),
        )
        .unwrap();
        t.control_put(&key, value).unwrap();
        t.commit().unwrap();
    };
    let snapshot = jobs.published().unwrap();
    let bytes = snapshot.get(&key).unwrap();
    assert_eq!(bytes[0], 2);
    let mut unsupported = bytes.to_vec();
    unsupported[0] = 3;
    replace_header(unsupported.into());
    assert!(matches!(jobs.claim(&[], &admin()), Err(Error::Corrupt(_))));
    let mut legacy: serde_json::Value = serde_json::from_slice(&bytes[1..]).unwrap();
    legacy.as_object_mut().unwrap().remove("terminalMs");
    legacy.as_object_mut().unwrap().remove("grantedGraphs");
    replace_header(ledger::encode(&legacy));
    let observed = ledger::now_ms() + RETENTION_MS * 2;
    assert_eq!(jobs.collect_at(observed, None).unwrap().removed, 0);
    assert_eq!(
        jobs.collect_at(observed + RETENTION_MS - 1, None)
            .unwrap()
            .removed,
        0
    );
    let child = jobs.retry(id, "retry", &admin()).unwrap();
    assert_eq!(
        jobs.collect_at(observed + RETENTION_MS, None)
            .unwrap()
            .removed,
        0
    );
    assert!(jobs.get(id, &admin()).unwrap().is_some());
    jobs.cancel(child.run, &admin()).unwrap();
    assert_eq!(
        jobs.collect_at(observed + RETENTION_MS, None)
            .unwrap()
            .removed,
        1
    );
    assert_eq!(
        jobs.collect_at(observed + RETENTION_MS, None)
            .unwrap()
            .removed,
        1
    );
}

#[test]
fn recorded_grants_never_expand_to_the_workers_view() {
    let ds = Dataset::memory();
    configured(&ds);
    let jobs = ds.jobs();
    let id = submit(&ds, "restricted").run;
    let store = ds.store();
    let narrow = |id, graphs: Vec<String>| {
        let mut t = store.write();
        t.set_control(
            store
                .control_writer(crate::store::ControlOwner::Jobs)
                .unwrap(),
        )
        .unwrap();
        let base = t.control_base().unwrap();
        let run = ledger::Ledger::new(&base).run_header(id).unwrap().unwrap();
        let mut ch = ledger::Changes::default();
        ch.run(&run).granted_graphs = Some(graphs);
        ch.apply(&mut t).unwrap();
        t.commit().unwrap();
    };
    narrow(id, vec![]);
    assert!(jobs.claim(&[], &admin()).unwrap().is_none());
    assert_eq!(
        jobs.get(id, &admin()).unwrap().unwrap().state,
        State::Failed
    );
    let id = submit(&ds, "other").run;
    let lease = claim(&ds, &admin());
    narrow(id, vec![]);
    assert!(matches!(
        jobs.publish(
            id,
            &lease.token,
            &publication(Uuid::new_v4(), 901),
            &admin()
        ),
        Err(Error::NotPermitted(_))
    ));
    assert!(!has(&ds, 901));
}

#[test]
fn overdue_retries_end_without_an_eligible_worker_or_definition() {
    for removed in [false, true] {
        let ds = Dataset::memory();
        let jobs = ds.jobs();
        let mut s = settings();
        s.max_queued = 1;
        jobs.configure(&s).unwrap();
        let id = submit(&ds, "expired").run;
        let lease = claim(&ds, &admin());
        expire(&ds, id);
        assert!(jobs.claim(&[], &admin()).unwrap().is_none());
        assert_eq!(lease.run, id);
        if removed {
            s.definitions.clear();
        } else {
            s.definitions.get_mut("collect").unwrap().enabled = false;
        }
        jobs.configure(&s).unwrap();
        let ops::Begun { mut t, base, .. } = jobs.begin(Uuid::new_v4(), None, None).unwrap();
        let run = ledger::Ledger::new(&base).run_header(id).unwrap().unwrap();
        assert_eq!(run.state, State::RetryWait);
        let mut changes = ledger::Changes::default();
        let retry = changes.run(&run);
        retry.submitted_ms = 0;
        retry.next_eligible_ms = Some(1);
        changes.apply(&mut t).unwrap();
        t.commit().unwrap();

        if removed {
            assert!(
                jobs.claim(&["another".into()], &worker("other"))
                    .unwrap()
                    .is_none()
            );
        } else {
            jobs.collect_terminal().unwrap();
        }
        let view = jobs.get(id, &admin()).unwrap().unwrap();
        assert_eq!(view.state, State::Failed);
        assert!(view.reason.unwrap().contains("horizon"));
        let mut restored = settings();
        restored.max_queued = 1;
        jobs.configure(&restored).unwrap();
        submit(&ds, "replacement");
    }
}

#[test]
fn collection_crosses_a_pinned_page_even_when_the_index_rebuilds() {
    let ds = Dataset::memory();
    configured(&ds);
    let jobs = ds.jobs();
    let mut parents = Vec::new();
    for i in 0..257 {
        let parent = submit(&ds, &format!("parent-{i}")).run;
        jobs.cancel(parent, &admin()).unwrap();
        jobs.retry(parent, &format!("child-{i}"), &admin()).unwrap();
        parents.push(parent);
    }
    let last = submit(&ds, "last").run;
    jobs.cancel(last, &admin()).unwrap();
    // Order the last record strictly after every pinned parent, even if the
    // last two cancellations shared a millisecond.
    let ops::Begun { mut t, base, .. } = jobs.begin(Uuid::new_v4(), None, None).unwrap();
    let run = ledger::Ledger::new(&base)
        .run_header(last)
        .unwrap()
        .unwrap();
    let last_ms = ledger::now_ms() + 1;
    let mut changes = ledger::Changes::default();
    changes.run(&run).terminal_ms = Some(last_ms);
    changes.apply(&mut t).unwrap();
    t.commit().unwrap();
    let now = last_ms + RETENTION_MS;
    assert_eq!(jobs.collect_at(now, None).unwrap().removed, 0);
    jobs.runtime().index.lock().force_reconcile();
    assert_eq!(jobs.collect_at(now, None).unwrap().removed, 1);
    assert!(jobs.get(last, &admin()).unwrap().is_none());
    assert!(
        parents
            .iter()
            .all(|&id| jobs.get(id, &admin()).unwrap().is_some())
    );
}

#[test]
fn recovery_counts_every_paused_run_beyond_the_scan_limit() {
    let ds = Dataset::memory();
    let jobs = ds.jobs();
    let mut s = settings();
    s.max_queued = 4100;
    jobs.configure(&s).unwrap();
    let ids: Vec<_> = (0..4100).map(|i| submit(&ds, &i.to_string()).run).collect();
    // Reopen the epoch at the point after a restore consumed its origin.
    let ops::Begun { mut t, base, .. } = jobs.begin(Uuid::new_v4(), None, None).unwrap();
    let mut changes = ledger::Changes::default();
    changes.recovery(Some(&ledger::Recovery {
        id: Uuid::new_v4(),
        source_dataset: Uuid::new_v4(),
        capture_commit: 0,
        capture_label: None,
        capture_ms: 0,
        checkpoint_seq: base.seq,
        phase: RecoveryPhase::Pausing,
        started_ms: ledger::now_ms(),
        paused: 0,
        resumed: 0,
        cancelled: 0,
        adopted_through: None,
        adopted: false,
    }));
    changes.apply(&mut t).unwrap();
    t.commit().unwrap();
    jobs.runtime()
        .installed
        .store(false, std::sync::atomic::Ordering::Release);
    jobs.recover().unwrap();
    let status = jobs.resume(&[], &admin()).unwrap().recovery.unwrap();
    assert_eq!(status.paused, 4100);
    jobs.cancel(ids[0], &admin()).unwrap();
    let status = jobs
        .resume(&[ids[1], ids[1]], &admin())
        .unwrap()
        .recovery
        .unwrap();
    assert_eq!(
        (status.paused, status.cancelled, status.resumed),
        (4098, 1, 1)
    );
    assert!(!status.ended);
}

#[test]
fn idle_close_refuses_recurring_outbox_retry_and_retention_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let cat = crate::Catalog::open(dir.path(), Default::default()).unwrap();
    let (due, retry, open) = {
        let ds = cat.create("ds", &Default::default()).unwrap();
        let jobs = ds.jobs();
        jobs.configure(&delivery_settings()).unwrap();
        let due = jobs
            .put_recurring("nightly", &interval(Overlap::Skip, 1), &admin())
            .unwrap()
            .next_ms;
        submit(&ds, "k");
        let worker = worker("alice");
        let run = claim(&ds, &worker);
        let mut p = publication(Uuid::new_v4(), 1);
        p.deliveries.push(event("sink"));
        jobs.publish(run.run, &run.token, &p, &worker).unwrap();
        let claim = jobs.claim_delivery(&admin()).unwrap().unwrap();
        let retry = jobs
            .finish_delivery(
                &claim,
                &admin(),
                DeliveryOutcome::Retry {
                    after_ms: Some(10_000),
                },
            )
            .unwrap()
            .next_eligible_ms;
        (due, retry, ds.state().open_id)
    };
    assert!(!cat.unload_idle("ds", open, |_, _| panic!()).unwrap());
    drop(cat);
    let (cat, _) = crate::Catalog::open_deferred(dir.path(), Default::default()).unwrap();
    assert!(!cat.defer_registered("ds").unwrap());
    cat.open_registered("ds").unwrap();
    let open = {
        let ds = cat.get("ds").unwrap();
        let jobs = ds.jobs();
        assert!(jobs.claim_delivery_at(&admin(), retry).unwrap().is_some());
        assert_eq!(
            jobs.schedule_at(due + 5000, |_| Some(admin()))
                .unwrap()
                .len(),
            1
        );
        ds.state().open_id
    };
    assert!(!cat.unload_idle("ds", open, |_, _| panic!()).unwrap());
}
