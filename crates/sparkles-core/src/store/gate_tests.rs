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
    j["format"] = 5.into();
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
    // a forged record on the source branch
    apply(
        &s.branch("dev").unwrap(),
        &format!("+<urn:forged> <urn:passed> \"true\" <{RUNS_GRAPH}> ."),
    );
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
    };
    assert_eq!(
        s.set_required_suites(MAIN, &[twice.clone(), twice])
            .unwrap_err()
            .code(),
        "invalid-branch"
    );
}
