//! Merge gates (spec C31, roadmap item 1136) at the library level: a protected branch
//! that requires gate suites refuses every merge without an installed gate, refuses a
//! failing candidate unless a bound override covers it, writes the run record in the
//! merge commit, and keeps run records out of other branches' merges.

use super::branch_tests::{apply, dump, dump_snap, has, setup};
use super::*;
use crate::branch::{BranchOptions, MAIN, MergeOptions, MergeOutcome};
use crate::guard::{
    GateOptions, GateOverride, GateRecordContext, GateVerdict, MergeGate, RUNS_GRAPH, SuiteVerdict,
};
use oxrdf::{GraphName, Literal, NamedNode, Quad};
use std::sync::atomic::AtomicUsize;

const SUITE: &str = "urn:example:suite";
const CHECK: &str = "urn:example:suite#no-bad";

fn revision() -> String {
    format!("sha256:{}", "a".repeat(64))
}

/// A gate whose one suite fails when the candidate holds `<urn:bad>`.
#[derive(Default)]
struct Fake {
    calls: AtomicUsize,
    cancel: bool,
    error: bool,
}

impl MergeGate for Fake {
    fn check(
        &self,
        base: &Arc<Snapshot>,
        candidate: &Arc<Snapshot>,
        required: &[RequiredSuite],
        _opts: &GateOptions,
    ) -> Result<GateVerdict> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        assert!(
            !dump_snap(base).iter().any(|l| l.starts_with("<urn:bad>")),
            "the gate reads the state the merge starts from"
        );
        let bad = dump_snap(candidate)
            .iter()
            .any(|l| l.starts_with("<urn:bad>"));
        if self.cancel {
            _opts
                .cancel
                .as_ref()
                .unwrap()
                .store(true, Ordering::Relaxed);
        }
        if self.error {
            return Err(Error::Timeout);
        }
        let suites: Vec<SuiteVerdict> = required
            .iter()
            .map(|r| SuiteVerdict {
                suite_iri: r.iri.clone(),
                revision: r.revision.clone(),
                passed: !bad,
                blocked: if bad { vec![CHECK.into()] } else { Vec::new() },
                error: None,
                report_json: serde_json::json!({}),
            })
            .collect();
        Ok(GateVerdict {
            passed: !bad,
            suites,
            overridden: None,
            source: None,
            target: None,
        })
    }

    fn record(&self, verdict: &GateVerdict, ctx: &GateRecordContext) -> Result<Vec<Quad>> {
        let run = NamedNode::new_unchecked(format!("urn:run:{}", ctx.target.seq));
        let mut out = vec![Quad::new(
            run.clone(),
            NamedNode::new_unchecked("urn:passed"),
            Literal::new_simple_literal(verdict.passed.to_string()),
            GraphName::NamedNode(NamedNode::new_unchecked(RUNS_GRAPH)),
        )];
        if let Some(o) = &verdict.overridden {
            out.push(Quad::new(
                run,
                NamedNode::new_unchecked("urn:by"),
                Literal::new_simple_literal(&o.principal),
                GraphName::NamedNode(NamedNode::new_unchecked(RUNS_GRAPH)),
            ));
        }
        Ok(out)
    }
}

/// A dataset whose protected main requires the suite, with branch `dev`.
fn gated() -> (tempfile::TempDir, Store) {
    let (dir, s) = setup();
    s.set_branch_protected(MAIN, true).unwrap();
    s.set_required_suites(
        MAIN,
        &[RequiredSuite {
            iri: SUITE.into(),
            revision: revision(),
            inputs: Default::default(),
        }],
    )
    .unwrap();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    (dir, s)
}

fn heads(s: &Store) -> MergeOptions {
    MergeOptions {
        expect_source: Some(s.branch("dev").unwrap().head_commit().seq),
        expect_target: Some(s.head_commit().seq),
        expect_source_id: Some(s.branch("dev").unwrap().dataset_id()),
        expect_target_id: Some(s.dataset_id()),
        ..Default::default()
    }
}

#[test]
fn a_gated_merge_without_a_gate_refuses() {
    let (_dir, s) = gated();
    apply(&s.branch("dev").unwrap(), "+<urn:c> <urn:p> <urn:x> .");
    let before = dump(&s);
    let e = s.merge("dev", MAIN, &Default::default()).unwrap_err();
    assert!(matches!(e, Error::GateMissing(_)), "{e}");
    assert_eq!(e.code(), "gate-missing");
    assert_eq!(dump(&s), before, "nothing was merged");
    // a store opened again knows the requirement from branches.json alone
    let root = s.root().unwrap().to_path_buf();
    drop(s);
    let s = Store::open(&root, StoreOptions::default()).unwrap();
    assert!(matches!(
        s.merge("dev", MAIN, &Default::default()),
        Err(Error::GateMissing(_))
    ));
}

#[test]
fn a_gate_on_the_target_branch_store_counts() {
    // a gated branch other than main, with the gate on that branch's store only, as the
    // CLI installs it
    let (_dir, s) = setup();
    s.create_branch("rel", &BranchOptions::default()).unwrap();
    s.set_branch_protected("rel", true).unwrap();
    s.set_required_suites(
        "rel",
        &[RequiredSuite {
            iri: SUITE.into(),
            revision: revision(),
            inputs: Default::default(),
        }],
    )
    .unwrap();
    s.create_branch(
        "dev",
        &BranchOptions {
            from: "rel".into(),
            ..Default::default()
        },
    )
    .unwrap();
    apply(&s.branch("dev").unwrap(), "+<urn:c> <urn:p> <urn:x> .");
    assert!(matches!(
        s.merge("dev", "rel", &Default::default()),
        Err(Error::GateMissing(_))
    ));
    let gate = Arc::new(Fake::default());
    s.branch("rel").unwrap().set_merge_gate(Some(gate.clone()));
    assert!(matches!(
        s.merge("dev", "rel", &Default::default()).unwrap(),
        MergeOutcome::Merged(_)
    ));
    assert_eq!(gate.calls.load(Ordering::Relaxed), 1);
    // main requires nothing and merges without a gate
    apply(&s.branch("dev").unwrap(), "+<urn:d> <urn:p> <urn:x> .");
    assert!(s.merge("dev", MAIN, &Default::default()).is_ok());
}

#[test]
fn a_gated_branch_refuses_reverts_and_cherry_picks_as_protected() {
    let (_dir, s) = gated();
    s.set_merge_gate(Some(Arc::new(Fake::default())));
    apply(&s.branch("dev").unwrap(), "+<urn:c> <urn:p> <urn:x> .");
    s.merge("dev", MAIN, &Default::default()).unwrap();
    let head = s.head_commit().seq;
    assert_eq!(
        s.revert(MAIN, head, &Default::default())
            .unwrap_err()
            .code(),
        "branch-protected"
    );
    apply(&s.branch("dev").unwrap(), "+<urn:e> <urn:p> <urn:x> .");
    let dev_head = s.branch("dev").unwrap().head_commit().seq;
    assert_eq!(
        s.cherry_pick("dev", dev_head, MAIN, &Default::default())
            .unwrap_err()
            .code(),
        "branch-protected"
    );
}

#[test]
fn a_branch_table_of_a_newer_format_is_refused() {
    let (dir, s) = gated();
    let file = s.root().unwrap().join(BRANCHES_FILE);
    drop(s);
    let mut j: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(j["format"], 4);
    j["format"] = 10.into();
    std::fs::write(&file, serde_json::to_vec(&j).unwrap()).unwrap();
    assert!(Store::open(&dir.path().join("ds"), StoreOptions::default()).is_err());
}

#[test]
fn a_failing_candidate_is_refused_with_its_verdict_and_a_passing_one_records_its_run() {
    let (_dir, s) = gated();
    let gate = Arc::new(Fake::default());
    s.set_merge_gate(Some(gate.clone()));
    let dev = s.branch("dev").unwrap();
    apply(&dev, "+<urn:bad> <urn:p> <urn:x> .");
    let before = dump(&s);
    match s.merge("dev", MAIN, &Default::default()) {
        Err(Error::GateFailed(v)) => {
            assert!(!v.passed);
            assert_eq!(v.suites[0].blocked, vec![CHECK.to_string()]);
        }
        r => panic!("not refused by the gate: {r:?}"),
    }
    assert_eq!(dump(&s), before, "nothing was merged");
    apply(&dev, "-<urn:bad> <urn:p> <urn:x> .");
    apply(&dev, "+<urn:good> <urn:p> <urn:x> .");
    let r = match s.merge("dev", MAIN, &Default::default()).unwrap() {
        MergeOutcome::Merged(r) => r,
        o => panic!("{o:?}"),
    };
    assert!(r.gate.as_ref().is_some_and(|g| g.passed));
    assert!(has(&s, "urn:good"));
    assert!(
        dump(&s)
            .iter()
            .any(|l| l.contains("<urn:passed> \"true\"") && l.contains(RUNS_GRAPH)),
        "the run record is in the merge commit"
    );
    assert_eq!(gate.calls.load(Ordering::Relaxed), 2);
}

#[test]
fn an_override_needs_bound_heads_and_must_name_every_blocking_check() {
    let (_dir, s) = gated();
    s.set_merge_gate(Some(Arc::new(Fake::default())));
    apply(&s.branch("dev").unwrap(), "+<urn:bad> <urn:p> <urn:x> .");
    let ov = |checks: Vec<String>| GateOverride {
        principal: "user:admin".into(),
        reason: "hotfix".into(),
        checks,
    };
    // unbound: refused before anything runs
    let unbound = MergeOptions {
        gate_override: Some(ov(vec![CHECK.into()])),
        ..Default::default()
    };
    let e = s.merge("dev", MAIN, &unbound).unwrap_err();
    assert_eq!(e.code(), "invalid-merge");
    // a check it does not name
    let partial = MergeOptions {
        gate_override: Some(ov(vec!["urn:example:other".into()])),
        ..heads(&s)
    };
    assert!(matches!(
        s.merge("dev", MAIN, &partial),
        Err(Error::GateFailed(_))
    ));
    // heads without the branch identities: refused before anything runs
    let no_ids = MergeOptions {
        gate_override: Some(ov(vec![CHECK.into()])),
        expect_source_id: None,
        ..heads(&s)
    };
    assert_eq!(
        s.merge("dev", MAIN, &no_ids).unwrap_err().code(),
        "invalid-merge"
    );
    // another incarnation of the source: a branch of the same name made again
    let other = MergeOptions {
        gate_override: Some(ov(vec![CHECK.into()])),
        expect_source_id: Some(uuid::Uuid::new_v4()),
        ..heads(&s)
    };
    assert!(matches!(
        s.merge("dev", MAIN, &other),
        Err(Error::PreconditionFailed(_))
    ));
    // stale heads
    let mut stale = MergeOptions {
        gate_override: Some(ov(vec![CHECK.into()])),
        ..heads(&s)
    };
    stale.expect_target = Some(stale.expect_target.unwrap() - 1);
    assert_eq!(
        s.merge("dev", MAIN, &stale).unwrap_err().code(),
        "head-moved"
    );
    // bound and complete: merged, with the override recorded
    let full = MergeOptions {
        gate_override: Some(ov(vec![CHECK.into()])),
        ..heads(&s)
    };
    let r = match s.merge("dev", MAIN, &full).unwrap() {
        MergeOutcome::Merged(r) => r,
        o => panic!("{o:?}"),
    };
    let g = r.gate.unwrap();
    assert!(!g.passed);
    assert_eq!(g.overridden.unwrap().principal, "user:admin");
    assert!(dump(&s).iter().any(|l| l.contains("\"user:admin\"")));
}

#[test]
fn an_unjudged_suite_is_never_overridden() {
    struct Missing;
    impl MergeGate for Missing {
        fn check(
            &self,
            _: &Arc<Snapshot>,
            _: &Arc<Snapshot>,
            required: &[RequiredSuite],
            _: &GateOptions,
        ) -> Result<GateVerdict> {
            Ok(GateVerdict {
                passed: false,
                suites: vec![SuiteVerdict {
                    suite_iri: required[0].iri.clone(),
                    revision: required[0].revision.clone(),
                    passed: false,
                    blocked: Vec::new(),
                    error: Some("suite-missing".into()),
                    report_json: serde_json::json!({}),
                }],
                overridden: None,
                source: None,
                target: None,
            })
        }
        fn record(&self, _: &GateVerdict, _: &GateRecordContext) -> Result<Vec<Quad>> {
            Ok(Vec::new())
        }
    }
    let (_dir, s) = gated();
    s.set_merge_gate(Some(Arc::new(Missing)));
    apply(&s.branch("dev").unwrap(), "+<urn:c> <urn:p> <urn:x> .");
    let o = MergeOptions {
        gate_override: Some(GateOverride {
            principal: "user:admin".into(),
            reason: "anything".into(),
            checks: vec![SUITE.into(), CHECK.into()],
        }),
        ..heads(&s)
    };
    assert!(matches!(
        s.merge("dev", MAIN, &o),
        Err(Error::GateFailed(_))
    ));
}

#[test]
fn a_gated_target_refuses_replay_and_stays_protected() {
    let (_dir, s) = gated();
    s.set_merge_gate(Some(Arc::new(Fake::default())));
    apply(&s.branch("dev").unwrap(), "+<urn:c> <urn:p> <urn:x> .");
    let replay = MergeOptions {
        replay: true,
        ..Default::default()
    };
    assert_eq!(
        s.merge("dev", MAIN, &replay).unwrap_err().code(),
        "cannot-replay"
    );
    assert_eq!(
        s.set_branch_protected(MAIN, false).unwrap_err().code(),
        "gate-suites-required"
    );
    // requiring suites needs a protected branch
    assert_eq!(
        s.set_required_suites(
            "dev",
            &[RequiredSuite {
                iri: SUITE.into(),
                revision: revision(),
                inputs: Default::default(),
            }]
        )
        .unwrap_err()
        .code(),
        "branch-not-protected"
    );
    s.set_required_suites(MAIN, &[]).unwrap();
    s.set_branch_protected(MAIN, false).unwrap();
}

#[test]
fn branches_json_is_stamped_format_4_only_while_suites_are_required() {
    let (_dir, s) = setup();
    let file = s.root().unwrap().join(BRANCHES_FILE);
    let format = || -> u64 {
        let j: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        j["format"].as_u64().unwrap()
    };
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    assert!(format() < 4);
    s.set_branch_protected(MAIN, true).unwrap();
    s.set_required_suites(
        MAIN,
        &[RequiredSuite {
            iri: SUITE.into(),
            revision: revision(),
            inputs: Default::default(),
        }],
    )
    .unwrap();
    assert_eq!(format(), 4);
    assert_eq!(s.required_suites(MAIN).unwrap()[0].iri, SUITE);
    s.set_required_suites(MAIN, &[]).unwrap();
    assert!(format() < 4);
}

#[test]
fn run_records_never_merge_into_another_branch() {
    let (_dir, s) = gated();
    s.set_merge_gate(Some(Arc::new(Fake::default())));
    apply(&s.branch("dev").unwrap(), "+<urn:c> <urn:p> <urn:x> .");
    let dev = s.branch("dev").unwrap();
    let mut txn = dev.write();
    let q = Quad::new(
        NamedNode::new_unchecked("urn:forged"),
        NamedNode::new_unchecked("urn:passed"),
        Literal::from(true),
        NamedNode::new_unchecked(RUNS_GRAPH),
    );
    let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
    txn.insert(ids).unwrap();
    assert_eq!(txn.commit().unwrap_err().code(), "profile-managed-graph");
    s.merge("dev", MAIN, &Default::default()).unwrap();
    assert!(has(&s, "urn:c"));
    assert!(
        !has(&s, "urn:forged"),
        "the source's runs graph is not merged"
    );
    assert!(has(&s, "urn:run:"), "main has its own record");
}

#[test]
fn invalid_requirements_are_refused() {
    let (_dir, s) = setup();
    s.set_branch_protected(MAIN, true).unwrap();
    let bad = |iri: &str, revision: &str| {
        s.set_required_suites(
            MAIN,
            &[RequiredSuite {
                iri: iri.into(),
                revision: revision.into(),
                inputs: Default::default(),
            }],
        )
        .unwrap_err()
        .code()
        .to_string()
    };
    assert_eq!(bad("not an iri", &revision()), "invalid-branch");
    assert_eq!(bad(SUITE, "sha256:short"), "invalid-branch");
    let twice = RequiredSuite {
        iri: SUITE.into(),
        revision: revision(),
        inputs: Default::default(),
    };
    assert_eq!(
        s.set_required_suites(MAIN, &[twice.clone(), twice])
            .unwrap_err()
            .code(),
        "invalid-branch"
    );
}

/// A change of the requirement waits for a merge that holds the target's writer, so a
/// merge that read the old requirement publishes before the new one is saved (C31).
#[test]
fn requiring_gate_suites_waits_for_an_open_target_writer() {
    let (_dir, s) = setup();
    s.set_branch_protected(MAIN, true).unwrap();
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        let s = &s;
        scope.spawn(move || {
            let txn = s.write();
            held_tx.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(600));
            drop(txn);
        });
        held_rx.recv().unwrap();
        let t0 = std::time::Instant::now();
        scope.spawn(move || {
            s.set_required_suites(
                MAIN,
                &[RequiredSuite {
                    iri: SUITE.into(),
                    revision: revision(),
                    inputs: Default::default(),
                }],
            )
            .unwrap();
            done_tx.send(()).unwrap();
        });
        done_rx.recv().unwrap();
        assert!(
            t0.elapsed() >= std::time::Duration::from_millis(400),
            "the requirement was saved while a transaction held the target's writer"
        );
    });
}

/// A replay never carries the runs graph to its target, which takes run records only
/// from its own gated merges (C31).
#[test]
fn a_replay_never_carries_run_records() {
    let (_dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    s.create_branch(
        "work",
        &BranchOptions {
            from: "dev".into(),
            ..Default::default()
        },
    )
    .unwrap();
    apply(&s.branch("work").unwrap(), "+<urn:work> <urn:p> <urn:x> .");
    s.set_merge_gate(Some(Arc::new(Fake::default())));
    s.set_branch_protected("dev", true).unwrap();
    s.set_required_suites(
        "dev",
        &[RequiredSuite {
            iri: SUITE.into(),
            revision: revision(),
            inputs: Default::default(),
        }],
    )
    .unwrap();
    s.merge("work", "dev", &Default::default()).unwrap();
    s.set_required_suites("dev", &[]).unwrap();
    s.set_branch_protected("dev", false).unwrap();
    apply(&dev, "+<urn:c> <urn:p> <urn:x> .");
    let o = MergeOptions {
        replay: true,
        ..Default::default()
    };
    assert!(matches!(
        s.merge("dev", MAIN, &o).unwrap(),
        MergeOutcome::Merged(_)
    ));
    let main = dump(&s);
    assert!(main.iter().any(|l| l.starts_with("<urn:c>")), "{main:?}");
    assert!(
        !main.iter().any(|l| l.contains(RUNS_GRAPH)),
        "the replay carried run records: {main:?}"
    );
}

/// Gate suites required while a replay runs stop it at its next commit, under the
/// target's writer lock (C31).
#[test]
fn a_replay_stops_when_suites_are_required_between_commits() {
    let (_dir, s) = setup();
    s.set_branch_protected(MAIN, true).unwrap();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(&dev, "+<urn:c1> <urn:p> <urn:x> .");
    apply(&dev, "+<urn:c2> <urn:p> <urn:x> .");
    drop(dev);
    let acquisitions = Arc::new(AtomicUsize::new(0));
    let seen = acquisitions.clone();
    s.set_failpoint(
        "writer-acquiring",
        Some(Arc::new(move |st: &Store| {
            // the second replayed commit, once: the setter's own acquisition passes
            if seen.fetch_add(1, Ordering::SeqCst) == 1 {
                st.set_required_suites(
                    MAIN,
                    &[RequiredSuite {
                        iri: SUITE.into(),
                        revision: revision(),
                        inputs: Default::default(),
                    }],
                )
                .unwrap();
            }
        })),
    );
    let o = MergeOptions {
        replay: true,
        ..Default::default()
    };
    let e = s.merge("dev", MAIN, &o).unwrap_err();
    s.set_failpoint("writer-acquiring", None);
    assert_eq!(e.code(), "cannot-replay", "{e}");
    let main = dump(&s);
    assert!(main.iter().any(|l| l.starts_with("<urn:c1>")), "{main:?}");
    assert!(
        !main.iter().any(|l| l.starts_with("<urn:c2>")),
        "a commit landed after the requirement: {main:?}"
    );
}

/// The heads of a merge wait for each branch's writer only as long as the merge's own
/// deadline allows.
#[test]
fn a_merge_waiting_for_a_held_writer_ends_at_its_deadline() {
    let (_dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    apply(&s.branch("dev").unwrap(), "+<urn:c> <urn:p> <urn:x> .");
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let s = &s;
        scope.spawn(move || {
            let dev = s.branch("dev").unwrap();
            let txn = dev.write();
            held_tx.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_secs(3));
            drop(txn);
        });
        held_rx.recv().unwrap();
        let t0 = std::time::Instant::now();
        let o = MergeOptions {
            deadline: Some(t0 + std::time::Duration::from_millis(200)),
            ..Default::default()
        };
        let r = s.merge("dev", MAIN, &o);
        assert!(
            t0.elapsed() < std::time::Duration::from_secs(2),
            "the merge waited past its deadline"
        );
        assert!(matches!(r, Err(Error::Timeout)), "{:?}", r.err());
    });
}

/// A merge's dry run returns the verdict it would merge under, and writes nothing (C31).
#[test]
fn a_dry_run_returns_the_gate_verdict() {
    let (_dir, s) = gated();
    s.set_merge_gate(Some(Arc::new(Fake::default())));
    apply(&s.branch("dev").unwrap(), "+<urn:c> <urn:p> <urn:x> .");
    let before = dump(&s);
    let mut o = heads(&s);
    o.write.dry_run = Some(crate::preview::DryRun::default());
    let p = match s.merge("dev", MAIN, &o) {
        Err(Error::DryRun(p)) => p,
        r => panic!("{:?}", r.map(|_| ()).err()),
    };
    let g = p.gate.expect("the dry run's verdict");
    assert!(g.passed);
    assert_eq!(g.target.as_ref().map(|t| t.branch_id), Some(s.dataset_id()));
    assert_eq!(dump(&s), before, "nothing was merged");
}

/// A merge for a caller limited to some graphs reads the requirement under the target's
/// writer, so a suite required after the merge started still refuses it with
/// `forbidden`, before the candidate is built or the gate runs (C31).
#[test]
fn a_merge_that_needs_whole_access_refuses_once_suites_are_required() {
    let (_dir, s) = setup();
    s.set_branch_protected(MAIN, true).unwrap();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    apply(&s.branch("dev").unwrap(), "+<urn:c> <urn:p> <urn:x> .");
    let gate = Arc::new(Fake::default());
    s.set_merge_gate(Some(gate.clone()));
    let before = dump(&s);
    let acquisitions = Arc::new(AtomicUsize::new(0));
    let seen = acquisitions.clone();
    s.set_failpoint(
        "writer-acquiring",
        Some(Arc::new(move |st: &Store| {
            // the merge's own acquisition, once: the setter's acquisition passes
            if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                st.set_required_suites(
                    MAIN,
                    &[RequiredSuite {
                        iri: SUITE.into(),
                        revision: revision(),
                        inputs: Default::default(),
                    }],
                )
                .unwrap();
            }
        })),
    );
    let o = MergeOptions {
        whole_access_required: true,
        ..Default::default()
    };
    let r = s.merge("dev", MAIN, &o);
    s.set_failpoint("writer-acquiring", None);
    let e = r.map(|_| ()).unwrap_err();
    assert_eq!(e.code(), "forbidden", "{e}");
    assert_eq!(gate.calls.load(Ordering::Relaxed), 0, "the gate never ran");
    assert_eq!(dump(&s), before, "nothing was merged");
}

/// Setting a branch's gate suites changes the incarnation whose writer it holds: a
/// branch deleted and listed again under the name meanwhile keeps its own requirement,
/// whether the setter pins suites or clears them (C31).
#[test]
fn a_gate_setting_never_reaches_a_replacement_branch() {
    const OTHER: &str = "urn:example:other";
    for clear in [false, true] {
        let (_dir, s) = setup();
        s.create_branch("rel", &BranchOptions::default()).unwrap();
        s.set_branch_protected("rel", true).unwrap();
        let replacement = vec![RequiredSuite {
            iri: OTHER.into(),
            revision: revision(),
            inputs: Default::default(),
        }];
        // The replacement runs on a thread outside the setter, which signals it under
        // the old incarnation's writer. A replacement that waited for that writer times
        // the callback out, which then lets the writer go, so the test cannot hang.
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let mut timed_out = false;
        let r = std::thread::scope(|scope| {
            let (s2, replacement) = (&s, &replacement);
            scope.spawn(move || {
                if go_rx.recv().is_err() {
                    return;
                }
                let force = crate::branch::DeleteOptions {
                    force: true,
                    ..Default::default()
                };
                s2.delete_branch_with("rel", &force).unwrap();
                s2.create_branch("rel", &BranchOptions::default()).unwrap();
                s2.set_branch_protected("rel", true).unwrap();
                s2.set_required_suites("rel", replacement).unwrap();
                let _ = done_tx.send(());
            });
            let r = s.set_required_suites_with("rel", &Default::default(), |_| {
                go_tx.send(()).unwrap();
                if done_rx
                    .recv_timeout(std::time::Duration::from_secs(30))
                    .is_err()
                {
                    timed_out = true;
                    return Err(Error::Timeout);
                }
                Ok(if clear {
                    Vec::new()
                } else {
                    vec![RequiredSuite {
                        iri: SUITE.into(),
                        revision: revision(),
                        inputs: Default::default(),
                    }]
                })
            });
            // a setter that failed before its callback never signals, so the replacement
            // thread sees the channel close and the scope can join it
            drop(go_tx);
            r
        });
        assert!(
            !timed_out,
            "clear {clear}: the replacement waited for the old writer"
        );
        let e = r.unwrap_err();
        assert!(matches!(e, Error::PreconditionFailed(_)), "{clear}: {e}");
        assert_eq!(
            s.required_suites("rel").unwrap(),
            replacement,
            "clear {clear}: the replacement keeps its requirement"
        );
    }
}

/// A cherry-pick and a revert check the source identity a caller pinned, so a queued
/// pick never applies a commit of a branch listed again under the name (C31).
#[test]
fn a_pick_checks_its_pinned_source_identity() {
    let (_dir, s) = setup();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    let dev = s.branch("dev").unwrap();
    apply(&dev, "+<urn:c> <urn:p> <urn:x> .");
    let seq = dev.head_commit().seq;
    let id = dev.dataset_id();
    drop(dev);
    let before = dump(&s);
    let other = MergeOptions {
        expect_source_id: Some(uuid::Uuid::new_v4()),
        ..Default::default()
    };
    let e = s
        .cherry_pick("dev", seq, MAIN, &other)
        .map(|_| ())
        .unwrap_err();
    assert!(matches!(e, Error::PreconditionFailed(_)), "{e}");
    let e = s.revert("dev", seq, &other).map(|_| ()).unwrap_err();
    assert!(matches!(e, Error::PreconditionFailed(_)), "{e}");
    assert_eq!(dump(&s), before, "nothing was picked");
    let same = MergeOptions {
        expect_source_id: Some(id),
        ..Default::default()
    };
    s.cherry_pick("dev", seq, MAIN, &same).unwrap();
}

#[test]
fn gated_previews_discard_candidate_terms_on_every_exit() {
    let (_dir, s) = gated();
    let dev = s.branch("dev").unwrap();
    let len = || s.snapshot().generation.dvocab.len();
    let before = len();
    apply(&dev, "+<urn:fresh> <urn:new> <urn:uncommitted> .");
    s.set_merge_gate(Some(Arc::new(Fake::default())));
    assert!(
        s.preview_merge("dev", MAIN, &heads(&s))
            .unwrap()
            .gate
            .unwrap()
            .passed
    );
    assert_eq!(len(), before);
    apply(&dev, "+<urn:bad> <urn:new> <urn:more> .");
    assert!(
        !s.preview_merge("dev", MAIN, &heads(&s))
            .unwrap()
            .gate
            .unwrap()
            .passed
    );
    assert_eq!(len(), before);
    s.set_merge_gate(Some(Arc::new(Fake {
        cancel: true,
        ..Default::default()
    })));
    let mut opts = heads(&s);
    opts.cancel = Some(Default::default());
    assert!(matches!(
        s.preview_merge("dev", MAIN, &opts),
        Err(Error::Cancelled)
    ));
    assert_eq!(len(), before);
    s.set_merge_gate(Some(Arc::new(Fake {
        error: true,
        ..Default::default()
    })));
    assert!(matches!(
        s.preview_merge("dev", MAIN, &heads(&s)),
        Err(Error::Timeout)
    ));
    assert_eq!(len(), before);
}

#[test]
fn set_required_suites_with_checks_cancellation_under_table_lock() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (_dir, s) = setup();
    s.create_branch("rel", &BranchOptions::default()).unwrap();
    s.set_branch_protected("rel", true).unwrap();
    let suite = vec![RequiredSuite {
        iri: SUITE.into(),
        revision: revision(),
        inputs: Default::default(),
    }];
    for use_additional in [false, true] {
        let flag = Arc::new(AtomicBool::new(false));
        let mut opts = crate::guard::WriteOptions::default();
        if use_additional {
            opts.cancellation = Some(crate::task::Cancellation::from_flags([flag.clone()]));
        } else {
            opts.cancel = Some(flag.clone());
        }
        let err = s
            .set_required_suites_with("rel", &opts, |_| {
                flag.store(true, Ordering::Relaxed);
                Ok(suite.clone())
            })
            .unwrap_err();
        assert!(
            matches!(err, Error::Cancelled),
            "use_additional={use_additional}: {err:?}"
        );
        assert!(
            s.required_suites("rel").unwrap().is_empty(),
            "use_additional={use_additional}: cancelled write published suites"
        );
    }
}
