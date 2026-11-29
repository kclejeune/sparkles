//! Branches that take merges only through approved change requests (spec U12, roadmap
//! item 627) at the library level: the requirement lives in `branches.json`, needs a
//! protected branch, refuses every merge without an approval on every surface, and binds
//! an approval to the reviewed source head and both branch incarnations.

use super::branch_tests::{apply, dump, has, setup};
use super::*;
use crate::branch::{BranchOptions, MAIN, MergeApproval, MergeOptions, MergeOutcome, Take};
use std::sync::atomic::AtomicUsize;

fn governed() -> (tempfile::TempDir, Store) {
    let (dir, s) = setup();
    s.set_branch_protected(MAIN, true).unwrap();
    s.set_change_requests(MAIN, true, None, &Default::default())
        .unwrap();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    (dir, s)
}

fn approved(s: &Store) -> MergeOptions {
    let dev = s.branch("dev").unwrap();
    MergeOptions {
        expect_source: Some(dev.head_commit().seq),
        expect_source_id: Some(dev.dataset_id),
        expect_target_id: Some(s.dataset_id),
        approval: Some(MergeApproval {
            request: "cr-1".into(),
        }),
        ..Default::default()
    }
}

#[test]
fn the_requirement_needs_protection_and_keeps_it() {
    let (_dir, s) = setup();
    let e = s
        .set_change_requests(MAIN, true, None, &Default::default())
        .unwrap_err();
    assert_eq!(e.code(), "branch-not-protected");
    s.set_branch_protected(MAIN, true).unwrap();
    s.set_change_requests(MAIN, true, None, &Default::default())
        .unwrap();
    assert!(s.change_requests(MAIN).unwrap());
    assert!(s.branch_info(MAIN).unwrap().change_requests);
    let e = s.set_branch_protected(MAIN, false).unwrap_err();
    assert_eq!(e.code(), "change-requests-required");
    s.set_change_requests(MAIN, false, None, &Default::default())
        .unwrap();
    s.set_branch_protected(MAIN, false).unwrap();
}

#[test]
fn a_branch_other_than_main_can_require_change_requests() {
    let (_dir, s) = setup();
    s.create_branch(
        "release",
        &BranchOptions {
            protected: true,
            ..Default::default()
        },
    )
    .unwrap();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    s.set_change_requests("release", true, None, &Default::default())
        .unwrap();
    assert!(s.branch_info("release").unwrap().change_requests);
    apply(&s.branch("dev").unwrap(), "+<urn:c> <urn:p> <urn:x> .");
    let e = s.merge("dev", "release", &Default::default()).unwrap_err();
    assert_eq!(e.code(), "change-request-required", "{e}");
    // another branch is not governed
    s.create_branch("other", &BranchOptions::default()).unwrap();
    assert!(matches!(
        s.merge("dev", "other", &Default::default()).unwrap(),
        MergeOutcome::Merged(_)
    ));
}

#[test]
fn a_merge_without_an_approval_is_refused_and_the_requirement_survives_a_reopen() {
    let (_dir, s) = governed();
    apply(&s.branch("dev").unwrap(), "+<urn:c> <urn:p> <urn:x> .");
    let before = dump(&s);
    let e = s.merge("dev", MAIN, &Default::default()).unwrap_err();
    assert_eq!(e.code(), "change-request-required", "{e}");
    assert_eq!(dump(&s), before, "nothing was merged");
    // a fast-forward-only merge and a dry run are refused alike
    let ff = MergeOptions {
        ff_only: true,
        ..Default::default()
    };
    assert_eq!(
        s.merge("dev", MAIN, &ff).unwrap_err().code(),
        "change-request-required"
    );
    let root = s.root().unwrap().to_path_buf();
    drop(s);
    let s = Store::open(&root, StoreOptions::default()).unwrap();
    assert!(s.change_requests(MAIN).unwrap());
    assert_eq!(
        s.merge("dev", MAIN, &Default::default())
            .unwrap_err()
            .code(),
        "change-request-required"
    );
}

#[test]
fn an_approval_needs_bound_heads_and_no_unreviewed_choices() {
    let (_dir, s) = governed();
    apply(&s.branch("dev").unwrap(), "+<urn:c> <urn:p> <urn:x> .");
    let bad = |o: MergeOptions| s.merge("dev", MAIN, &o).unwrap_err().code().to_string();
    for unbound in [
        MergeOptions {
            expect_source: None,
            ..approved(&s)
        },
        MergeOptions {
            expect_source_id: None,
            ..approved(&s)
        },
        MergeOptions {
            expect_target_id: None,
            ..approved(&s)
        },
    ] {
        assert_eq!(bad(unbound), "invalid-merge");
    }
    assert_eq!(
        bad(MergeOptions {
            on_conflict: Some(Take::Theirs),
            ..approved(&s)
        }),
        "invalid-merge"
    );
    assert_eq!(
        bad(MergeOptions {
            squash: true,
            ..approved(&s)
        }),
        "invalid-merge"
    );
    assert_eq!(
        bad(MergeOptions {
            replay: true,
            ..approved(&s)
        }),
        "invalid-merge"
    );
    assert_eq!(
        bad(MergeOptions {
            approval: Some(MergeApproval::default()),
            ..approved(&s)
        }),
        "invalid-merge"
    );
    assert!(!has(&s, "urn:c"));
}

#[test]
fn an_approved_merge_lands_only_at_the_reviewed_head() {
    let (_dir, s) = governed();
    let dev = s.branch("dev").unwrap();
    apply(&dev, "+<urn:c> <urn:p> <urn:x> .");
    let o = approved(&s);
    // a commit after the review moves the source past the approved head
    apply(&dev, "+<urn:d> <urn:p> <urn:x> .");
    let e = s.merge("dev", MAIN, &o).unwrap_err();
    assert_eq!(e.code(), "head-moved", "{e}");
    assert!(!has(&s, "urn:c"));
    // an approval of the new head merges both commits
    let o = approved(&s);
    assert!(matches!(
        s.merge("dev", MAIN, &o).unwrap(),
        MergeOutcome::Merged(_)
    ));
    assert!(has(&s, "urn:c") && has(&s, "urn:d"));
}

#[test]
fn an_approval_for_another_incarnation_is_refused() {
    let (_dir, s) = governed();
    apply(&s.branch("dev").unwrap(), "+<urn:c> <urn:p> <urn:x> .");
    let o = approved(&s);
    s.delete_branch_with(
        "dev",
        &crate::branch::DeleteOptions {
            force: true,
            ..Default::default()
        },
    )
    .unwrap();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    apply(&s.branch("dev").unwrap(), "+<urn:c> <urn:p> <urn:x> .");
    let e = s
        .merge(
            "dev",
            MAIN,
            &MergeOptions {
                expect_source: Some(s.branch("dev").unwrap().head_commit().seq),
                ..o
            },
        )
        .unwrap_err();
    assert!(matches!(e, Error::PreconditionFailed(_)), "{e}");
    // and the requirement refuses an id the caller did not see
    let e = s
        .set_change_requests(MAIN, false, Some(uuid::Uuid::nil()), &Default::default())
        .unwrap_err();
    assert!(matches!(e, Error::PreconditionFailed(_)), "{e}");
    assert!(s.change_requests(MAIN).unwrap());
}

#[test]
fn a_governed_target_refuses_replay_and_a_requirement_set_mid_replay_stops_it() {
    let (_dir, s) = governed();
    apply(&s.branch("dev").unwrap(), "+<urn:c> <urn:p> <urn:x> .");
    let o = MergeOptions {
        replay: true,
        ..Default::default()
    };
    assert_eq!(
        s.merge("dev", MAIN, &o).unwrap_err().code(),
        "cannot-replay"
    );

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
                st.set_change_requests(MAIN, true, None, &Default::default())
                    .unwrap();
            }
        })),
    );
    let e = s.merge("dev", MAIN, &o).unwrap_err();
    s.set_failpoint("writer-acquiring", None);
    assert_eq!(e.code(), "change-request-required", "{e}");
    let main = dump(&s);
    assert!(main.iter().any(|l| l.starts_with("<urn:c1>")), "{main:?}");
    assert!(
        !main.iter().any(|l| l.starts_with("<urn:c2>")),
        "a commit landed after the requirement: {main:?}"
    );
}

#[test]
fn a_requirement_set_while_a_merge_waits_for_the_writer_refuses_it() {
    let (_dir, s) = setup();
    s.set_branch_protected(MAIN, true).unwrap();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    apply(&s.branch("dev").unwrap(), "+<urn:c> <urn:p> <urn:x> .");
    let acquisitions = Arc::new(AtomicUsize::new(0));
    let seen = acquisitions.clone();
    s.set_failpoint(
        "writer-acquiring",
        Some(Arc::new(move |st: &Store| {
            if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                st.set_change_requests(MAIN, true, None, &Default::default())
                    .unwrap();
            }
        })),
    );
    let e = s.merge("dev", MAIN, &Default::default()).unwrap_err();
    s.set_failpoint("writer-acquiring", None);
    assert_eq!(e.code(), "change-request-required", "{e}");
    assert!(!has(&s, "urn:c"));
}

#[test]
fn branches_json_is_stamped_format_5_only_while_change_requests_are_required() {
    let (_dir, s) = setup();
    let file = s.root().unwrap().join(BRANCHES_FILE);
    let format = || -> u64 {
        let j: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        j["format"].as_u64().unwrap()
    };
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    assert!(format() < 4);
    s.set_branch_protected(MAIN, true).unwrap();
    s.set_change_requests(MAIN, true, None, &Default::default())
        .unwrap();
    assert_eq!(format(), 5);
    let j: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(j["main"]["changeRequests"], true);
    s.set_change_requests(MAIN, false, None, &Default::default())
        .unwrap();
    assert!(format() < 4);
}

#[test]
fn a_branch_table_of_a_newer_format_than_5_is_refused() {
    let (dir, s) = governed();
    let file = s.root().unwrap().join(BRANCHES_FILE);
    drop(s);
    let mut j: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(j["format"], 5);
    j["format"] = 6.into();
    std::fs::write(&file, serde_json::to_vec(&j).unwrap()).unwrap();
    assert!(Store::open(&dir.path().join("ds"), StoreOptions::default()).is_err());
}

#[test]
fn descends_from_tracks_merged_commits_after_source_moves_or_goes() {
    let (_dir, s) = governed();
    let dev = s.branch("dev").unwrap();
    let dev_id = dev.branch_id();
    let fork = dev.head_commit().seq;
    // at fork point, main already descends from (dev_id, fork) via normalization
    assert!(
        s.descends_from(
            s.branch_id(),
            s.head_commit().seq,
            crate::branch::CommitRef {
                branch_id: dev_id,
                seq: fork,
            },
        )
        .unwrap()
    );
    apply(&dev, "+<urn:c> <urn:p> <urn:x> .");
    let merged_head = dev.head_commit().seq;
    assert!(
        !s.descends_from(
            s.branch_id(),
            s.head_commit().seq,
            crate::branch::CommitRef {
                branch_id: dev_id,
                seq: merged_head,
            },
        )
        .unwrap()
    );
    s.merge("dev", MAIN, &approved(&s)).unwrap();
    let main_after = s.head_commit().seq;
    // advance source past the merged head
    apply(&dev, "+<urn:d> <urn:p> <urn:y> .");
    let later_head = dev.head_commit().seq;
    assert!(
        s.descends_from(
            s.branch_id(),
            main_after,
            crate::branch::CommitRef {
                branch_id: dev_id,
                seq: merged_head,
            },
        )
        .unwrap()
    );
    assert!(
        !s.descends_from(
            s.branch_id(),
            main_after,
            crate::branch::CommitRef {
                branch_id: dev_id,
                seq: later_head,
            },
        )
        .unwrap()
    );
    // delete source and verify ancestry still holds
    drop(dev);
    s.delete_branch("dev", true).unwrap();
    assert!(
        s.descends_from(
            s.branch_id(),
            s.head_commit().seq,
            crate::branch::CommitRef {
                branch_id: dev_id,
                seq: merged_head,
            },
        )
        .unwrap()
    );
    assert!(
        !s.descends_from(
            s.branch_id(),
            s.head_commit().seq,
            crate::branch::CommitRef {
                branch_id: dev_id,
                seq: later_head,
            },
        )
        .unwrap()
    );
}
