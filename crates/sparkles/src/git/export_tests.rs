//! Unit tests for `crate::git::export`.

use super::*;
use crate::git::verify_git_tree;
use oxrdf::{GraphName, Literal, NamedNode, Quad};

#[test]
fn author_resolution_handles_formats_and_sanitizes() {
    assert_eq!(
        resolve_author(Some("Alice Example <alice@example.org>"), "Spk", "s@l"),
        ("Alice Example".into(), "alice@example.org".into())
    );
    assert_eq!(
        resolve_author(Some("bob@example.org"), "Spk", "s@l"),
        ("bob@example.org".into(), "bob@example.org".into())
    );
    assert_eq!(
        resolve_author(Some("carol"), "Spk", "s@l"),
        ("carol".into(), "carol@sparkles.local".into())
    );
    assert_eq!(
        resolve_author(None, "Sparkles", "sparkles@localhost"),
        ("Sparkles".into(), "sparkles@localhost".into())
    );
    assert_eq!(
        resolve_author(Some("<<<>>>"), "<<<>>>", "..."),
        ("Sparkles".into(), "sparkles@localhost".into())
    );
    assert_eq!(
        resolve_author(Some("Alice <bad\n>"), "Spk", "s@l"),
        ("Alice".into(), "bad".into())
    );
}

#[test]
fn branch_name_validation_matches_check_ref_format() {
    for bad in [
        "",
        "@",
        "HEAD",
        "-flag",
        "/lead",
        "trail/",
        "trailing.",
        ".hidden",
        "a/.b",
        "a./b",
        "a.lock",
        "a.lock/b",
        "a..b",
        "a//b",
        "a@{b}",
        "a b",
        "a~1",
        "a^2",
        "a:b",
        "a?b",
        "a*b",
        "a[b",
        "a\\b",
    ] {
        assert!(
            validate_git_branch_name(bad).is_err(),
            "expected invalid branch name for {bad:?}"
        );
    }
    for good in ["main", "head", "feature/vocab-v1", "release/1.2.3", "a_b.c"] {
        assert!(
            validate_git_branch_name(good).is_ok(),
            "expected valid branch name for {good:?}"
        );
    }
}

#[test]
fn extra_trailers_reject_reserved_sparkles_prefix() {
    assert!(validate_extra_trailers(&[("Reviewed-By".into(), "Bot".into())]).is_ok());
    assert!(validate_extra_trailers(&[("Sparkles-Commit".into(), "99".into())]).is_err());
    assert!(validate_extra_trailers(&[("sparkles-branch".into(), "x".into())]).is_err());
    assert!(validate_extra_trailers(&[("-Bad".into(), "x".into())]).is_err());
}

#[test]
fn mapping_refuses_unknown_format_version_and_duplicate_keys() {
    for v in [0u32, 2, 42] {
        let json = format!(r#"{{"format_version": {v}}}"#);
        let err = parse_and_validate_mapping(json.as_bytes(), "mapping.json").unwrap_err();
        assert!(
            matches!(
                err,
                GitError::UnsupportedFormatVersion {
                    found,
                    supported: 1,
                    ..
                } if found == v
            ),
            "unexpected error for version {v}: {err:?}"
        );
    }
    let dup = r#"{"format_version": 2, "format_version": 1}"#;
    let err = parse_and_validate_mapping(dup.as_bytes(), "mapping.json").unwrap_err();
    assert!(
        matches!(err, GitError::InvalidMapping(ref m) if m.contains("duplicate JSON key")),
        "expected duplicate JSON key error, got {err:?}"
    );
}

#[test]
fn fault_injection_recovers_cleanly_on_both_sides_of_ref_publication() {
    let db_dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db_dir.path().join("db")).unwrap();
    let insert_n = |n: i64| {
        ds.transaction(|tx| {
            tx.insert(
                Quad::new(
                    NamedNode::new_unchecked(format!("http://example.org/s{n}")),
                    NamedNode::new_unchecked("http://example.org/p"),
                    Literal::from(n),
                    GraphName::DefaultGraph,
                )
                .as_ref(),
            )?;
            Ok(())
        })
        .unwrap();
    };
    insert_n(1);

    // 1. Failure BEFORE update-ref on first commit -> retry succeeds with 1 commit.
    let repo = tempfile::tempdir().unwrap();
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            fail_before_update_ref: true,
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(err.to_string().contains("before git update-ref"), "{err}");
    }
    let r1 = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();
    assert_eq!(r1.commits_exported, 1);
    assert_eq!(r1.mapping.entries.len(), 1);
    verify_git_tree(repo.path()).unwrap();

    // 2. Failure AFTER update-ref (during mapping write) on commit 2 -> retry recovers
    //    the already-published commit without duplicating it or requiring manual reset.
    insert_n(2);
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            fail_mapping_write: true,
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(err.to_string().contains("mapping checkpoint"), "{err}");
    }
    let r2 = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();
    assert_eq!(r2.commits_exported, 0);
    assert_eq!(r2.commits_skipped, 2);
    assert_eq!(r2.mapping.entries.len(), 2);
    let shas = run_git(repo.path(), &["rev-list", "refs/heads/main"], &[]).unwrap();
    assert_eq!(shas.lines().count(), 2, "must not duplicate commit 2");
    verify_git_tree(repo.path()).unwrap();

    // 3. Failure AFTER mapping write (during worktree sync) on commit 3 -> retry finishes
    //    worktree sync cleanly with exact 3 commits.
    insert_n(3);
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            fail_worktree_sync: true,
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(err.to_string().contains("worktree sync"), "{err}");
    }
    let r3 = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();
    assert_eq!(r3.commits_exported, 0);
    assert_eq!(r3.commits_skipped, 3);
    assert_eq!(r3.mapping.entries.len(), 3);
    let shas = run_git(repo.path(), &["rev-list", "refs/heads/main"], &[]).unwrap();
    assert_eq!(shas.lines().count(), 3);
    verify_git_tree(repo.path()).unwrap();

    // 4. Failure AFTER update-ref on Squash mode -> retry recovers cleanly with 1 commit.
    let repo_sq = tempfile::tempdir().unwrap();
    let sq_opts = GitExportOptions {
        mode: GitExportMode::Squash,
        ..GitExportOptions::default()
    };
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            fail_mapping_write: true,
            ..Default::default()
        });
        assert!(export_branch_to_git(&ds, repo_sq.path(), &sq_opts).is_err());
    }
    let rsq = export_branch_to_git(&ds, repo_sq.path(), &sq_opts).unwrap();
    assert_eq!(rsq.commits_exported, 0);
    assert_eq!(rsq.mapping.entries.len(), 1);
    let sq_shas = run_git(repo_sq.path(), &["rev-list", "refs/heads/main"], &[]).unwrap();
    assert_eq!(sq_shas.lines().count(), 1);
    verify_git_tree(repo_sq.path()).unwrap();
}

#[test]
fn recovery_retries_graph_directory_sync_before_retiring_journal() {
    let db = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db.path().join("db")).unwrap();
    ds.update("INSERT DATA { <urn:s> <urn:p> <urn:o> }")
        .unwrap();
    let repo = tempfile::tempdir().unwrap();
    let options = GitExportOptions {
        mode: GitExportMode::Squash,
        ..Default::default()
    };
    let export = || export_branch_to_git(&ds, repo.path(), &options);
    let graph = repo.path().join("graphs/default.ttl");
    let fail_graph_sync = || {
        let _fault = test_hooks::install(test_hooks::FaultState {
            fail_dir_sync_when_visible: Some((graph.parent().unwrap().into(), graph.clone())),
            ..Default::default()
        });
        let err = export().unwrap_err();
        assert!(
            err.to_string().contains("injected directory sync failure"),
            "{err}"
        );
    };

    fail_graph_sync();
    let journal = pending_publication_path(&repo.path().join(".git"), "main").unwrap();
    let pending = fs::read(&journal).unwrap();
    let bytes = fs::read(&graph).unwrap();
    fail_graph_sync();
    assert_eq!(fs::read(&journal).unwrap(), pending);
    assert_eq!(fs::read(&graph).unwrap(), bytes);

    // Interrupt after the index is installed, then take the completed-index recovery path.
    {
        let _fault = test_hooks::install(test_hooks::FaultState {
            fail_before_remove_pending: true,
            ..Default::default()
        });
        assert!(
            export()
                .unwrap_err()
                .to_string()
                .contains("removing pending journal")
        );
    }
    assert_eq!(
        read_index_entries(repo.path()).unwrap(),
        read_commit_tree_entries(repo.path(), Some("HEAD")).unwrap()
    );
    fail_graph_sync();
    assert_eq!(fs::read(&journal).unwrap(), pending);
    export().unwrap();
    assert!(!journal.exists());
    verify_git_tree(repo.path()).unwrap();
}

#[test]
fn publication_syncs_new_pending_ancestors_before_moving_ref() {
    let db = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db.path().join("db")).unwrap();
    ds.update("INSERT DATA { <urn:s> <urn:p> <urn:o> }")
        .unwrap();
    let repo = tempfile::tempdir().unwrap();
    let options = GitExportOptions {
        mode: GitExportMode::Squash,
        ..Default::default()
    };
    let export = || export_branch_to_git(&ds, repo.path(), &options);
    let git_dir = fs::canonicalize(repo.path()).unwrap().join(".git");
    let pending_dir = git_dir.join("sparkles/pending");
    // A fresh attempt and a retry with those directories already visible both
    // need a durable journal before crossing the ref boundary.
    for _ in 0..2 {
        let _fault = test_hooks::install(test_hooks::FaultState {
            fail_dir_sync_when_visible: Some((git_dir.clone(), pending_dir.clone())),
            ..Default::default()
        });
        let err = export().unwrap_err();
        assert!(
            err.to_string().contains("injected directory sync failure"),
            "{err}"
        );
        assert!(pending_dir.is_dir());
        assert!(
            git_rev_parse_opt(repo.path(), "refs/heads/main")
                .unwrap()
                .is_none()
        );
        assert!(!repo.path().join("graphs").exists());
    }
    assert_eq!(export().unwrap().mapping.entries.len(), 1);
    verify_git_tree(repo.path()).unwrap();
}

#[test]
fn publication_syncs_new_custom_mapping_ancestors_on_install_and_recovery() {
    let db = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db.path().join("db")).unwrap();
    ds.update("INSERT DATA { <urn:s> <urn:p> <urn:o> }")
        .unwrap();
    let repo = tempfile::tempdir().unwrap();
    let base = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(base.path()).unwrap();
    let mapping = base.join("new/nested/custom.json");
    let options = GitExportOptions {
        mode: GitExportMode::Squash,
        mapping_path: Some(mapping.clone()),
        ..Default::default()
    };
    let export = || export_branch_to_git(&ds, repo.path(), &options);
    let fail = |parent: &Path| {
        let _fault = test_hooks::install(test_hooks::FaultState {
            fail_dir_sync_when_visible: Some((parent.into(), mapping.clone())),
            ..Default::default()
        });
        let err = export().unwrap_err();
        assert!(
            err.to_string().contains("injected directory sync failure"),
            "{err}"
        );
    };
    {
        let _fault = test_hooks::install(test_hooks::FaultState {
            fail_before_update_ref: true,
            ..Default::default()
        });
        assert!(
            export()
                .unwrap_err()
                .to_string()
                .contains("before git update-ref")
        );
    }
    let journal = pending_publication_path(&repo.path().join(".git"), "main").unwrap();
    let unpublished = fs::read(&journal).unwrap();
    {
        let _fault = test_hooks::install(test_hooks::FaultState {
            fail_dir_sync_when_visible: Some((base.clone(), base.join("new"))),
            ..Default::default()
        });
        let err = export().unwrap_err();
        assert!(
            err.to_string().contains("injected directory sync failure"),
            "{err}"
        );
        assert_eq!(fs::read(&journal).unwrap(), unpublished);
        assert!(
            git_rev_parse_opt(repo.path(), "refs/heads/main")
                .unwrap()
                .is_none()
        );
    }
    // Recreate the power-loss state in which both unsynced directories disappear.
    fs::remove_dir(base.join("new/nested")).unwrap();
    fs::remove_dir(base.join("new")).unwrap();
    fail(&base.join("new"));
    let intent = fs::read(&journal).unwrap();
    let bytes = fs::read(&mapping).unwrap();
    fail(&base);
    assert_eq!(fs::read(&journal).unwrap(), intent);
    assert_eq!(fs::read(&mapping).unwrap(), bytes);
    assert_eq!(export().unwrap().commits_exported, 0);
    assert!(!journal.exists());
    verify_git_tree(repo.path()).unwrap();
}

#[test]
fn recovery_refuses_v4_custom_mapping_before_and_after_publication() {
    let db = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db.path().join("db")).unwrap();
    ds.update("INSERT DATA { <urn:s> <urn:p> <urn:o> }")
        .unwrap();

    for published in [false, true] {
        let repo = tempfile::tempdir().unwrap();
        let maps = tempfile::tempdir().unwrap();
        let mapping = maps.path().join("new/custom.json");
        let options = GitExportOptions {
            mode: GitExportMode::Squash,
            mapping_path: Some(mapping.clone()),
            ..Default::default()
        };
        let export = || export_branch_to_git(&ds, repo.path(), &options);
        {
            let _fault = test_hooks::install(test_hooks::FaultState {
                fail_before_update_ref: !published,
                fail_before_remove_pending: published,
                ..Default::default()
            });
            let err = export().unwrap_err();
            let expected = if published {
                "removing pending journal"
            } else {
                "before git update-ref"
            };
            assert!(err.to_string().contains(expected), "{err}");
        }
        let journal = pending_publication_path(&repo.path().join(".git"), "main").unwrap();
        let mut record: serde_json::Value =
            serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
        record["format_version"] = 4.into();
        record
            .as_object_mut()
            .unwrap()
            .remove("mapping_sync_base")
            .unwrap();
        let v4 = serde_json::to_vec(&record).unwrap();
        fs::write(&journal, &v4).unwrap();

        let branch_head = || git_rev_parse_opt(repo.path(), "refs/heads/main").unwrap();
        let head = branch_head();
        assert_eq!(head.is_some(), published);
        let mapping_bytes = published.then(|| fs::read(&mapping).unwrap());
        assert!(matches!(
            export(),
            Err(GitError::UnsupportedFormatVersion {
                found: 4,
                supported: 5,
                ..
            })
        ));
        assert_eq!(fs::read(&journal).unwrap(), v4);
        assert_eq!(branch_head(), head);
        if let Some(bytes) = mapping_bytes {
            assert_eq!(fs::read(&mapping).unwrap(), bytes);
        } else {
            assert!(!mapping.exists());
        }
    }
}

#[test]
fn same_tree_branch_switch_and_recovery_skip_unchanged_graph_directory_sync() {
    let db = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db.path().join("db")).unwrap();
    ds.update("INSERT DATA { <urn:s> <urn:p> <urn:o> }")
        .unwrap();
    let repo = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(repo.path()).unwrap();
    let export = |branch: &str| {
        export_branch_to_git(
            &ds,
            &root,
            &GitExportOptions {
                git_branch: Some(branch.into()),
                mode: GitExportMode::Squash,
                ..Default::default()
            },
        )
    };
    export("main").unwrap();
    export("mirror").unwrap();
    assert_eq!(
        read_commit_tree_entries(&root, Some("main")).unwrap(),
        read_commit_tree_entries(&root, Some("mirror")).unwrap()
    );
    let graphs = root.join("graphs");
    let graph = graphs.join("default.ttl");
    assert!(graph.is_file());
    let _fault = test_hooks::install(test_hooks::FaultState {
        fail_dir_sync_when_visible: Some((graphs, graph)),
        fail_before_remove_pending: true,
        ..Default::default()
    });

    // Interrupt the switch after the normal checkout has installed HEAD and the index.
    let err = export("main").unwrap_err();
    assert!(
        err.to_string().contains("removing pending journal"),
        "{err}"
    );
    assert_eq!(
        git_symbolic_ref_opt(&root).as_deref(),
        Some("refs/heads/main")
    );
    let journal = pending_publication_path(&root.join(".git"), "main").unwrap();
    assert!(journal.is_file());
    assert_eq!(export("main").unwrap().commits_exported, 0);
    assert!(!journal.exists());
    verify_git_tree(&root).unwrap();
}

#[test]
fn publication_syncs_new_graph_directory_before_index_install() {
    let db = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db.path().join("db")).unwrap();
    ds.update("INSERT DATA { <urn:s> <urn:p> <urn:o> }")
        .unwrap();
    let repo = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(repo.path()).unwrap();
    let export = || {
        export_branch_to_git(
            &ds,
            &root,
            &GitExportOptions {
                mode: GitExportMode::Squash,
                ..Default::default()
            },
        )
    };
    let graphs = root.join("graphs");
    {
        let _fault = test_hooks::install(test_hooks::FaultState {
            fail_dir_sync_when_visible: Some((root.clone(), graphs.clone())),
            ..Default::default()
        });
        let err = export().unwrap_err();
        assert!(
            err.to_string().contains("injected directory sync failure"),
            "{err}"
        );
    }
    let journal = pending_publication_path(&root.join(".git"), "main").unwrap();
    assert!(journal.is_file());
    assert!(graphs.is_dir());
    assert!(read_index_entries(&root).unwrap().is_empty());
    assert_eq!(export().unwrap().commits_exported, 0);
    assert!(!journal.exists());
    verify_git_tree(&root).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn publication_restages_graph_replacement_on_same_device_exdev() {
    use std::os::unix::fs::MetadataExt;

    let db = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db.path().join("db")).unwrap();
    ds.update("INSERT DATA { <urn:s> <urn:p> <urn:o> }")
        .unwrap();
    let repo = tempfile::tempdir().unwrap();
    let export = || export_branch_to_git(&ds, repo.path(), &GitExportOptions::default());
    export().unwrap();
    let graphs = repo.path().join("graphs");
    let staged = repo.path().join(".git/sparkles/staging");
    assert_eq!(
        fs::metadata(&graphs).unwrap().dev(),
        fs::metadata(&staged).unwrap().dev()
    );
    ds.update("INSERT DATA { <urn:replacement> <urn:p> <urn:o> }")
        .unwrap();
    let fault = test_hooks::install(test_hooks::FaultState {
        simulated_mount: Some(graphs.clone()),
        ..Default::default()
    });
    let report = export().unwrap();
    assert_eq!(report.commits_exported, 1);
    let graph = fs::read_to_string(graphs.join("default.ttl")).unwrap();
    assert!(graph.contains("urn:replacement"));
    assert_eq!(fs::read_dir(&graphs).unwrap().count(), 1);
    assert_eq!(fs::read_dir(&staged).unwrap().count(), 0);
    assert_eq!(
        read_index_entries(repo.path()).unwrap(),
        read_commit_tree_entries(repo.path(), Some("HEAD")).unwrap()
    );
    drop(fault);

    ds.update("INSERT DATA { <urn:retry> <urn:p> <urn:o> }")
        .unwrap();
    {
        let staging = staged.clone();
        let _fault = test_hooks::install(test_hooks::FaultState {
            simulated_mount: Some(graphs.clone()),
            after_move_out_action: Some((
                "default.ttl".into(),
                Box::new(move |_, _| {
                    let temp = fs::read_dir(staging)
                        .unwrap()
                        .map(Result::unwrap)
                        .find(|e| e.file_name().to_string_lossy().starts_with("worktree-"))
                        .unwrap();
                    fs::remove_file(temp.path()).unwrap();
                }),
            )),
            ..Default::default()
        });
        assert!(
            matches!(export(), Err(GitError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound)
        );
    }
    let journal = pending_publication_path(&repo.path().join(".git"), "main").unwrap();
    let pending: PendingPublication = serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
    let receipt = graphs.join(replacement_moveout_name(
        &pending.index_lock_token,
        "graphs/default.ttl",
    ));
    assert!(receipt.is_file());
    assert!(!graphs.join("default.ttl").exists());
    let _fault = test_hooks::install(test_hooks::FaultState {
        simulated_mount: Some(graphs.clone()),
        ..Default::default()
    });
    assert_eq!(export().unwrap().commits_exported, 0);
    assert!(!receipt.exists());
    assert!(
        fs::read_to_string(graphs.join("default.ttl"))
            .unwrap()
            .contains("urn:retry")
    );
    verify_git_tree(repo.path()).unwrap();
}

#[test]
fn recovery_retries_custom_mapping_directory_sync_before_retiring_journal() {
    let db = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db.path().join("db")).unwrap();
    ds.update("INSERT DATA { <urn:s> <urn:p> <urn:o> }")
        .unwrap();
    let repo = tempfile::tempdir().unwrap();
    let mappings = tempfile::tempdir().unwrap();
    let mapping = mappings.path().join("custom.json");
    let options = GitExportOptions {
        mode: GitExportMode::Squash,
        mapping_path: Some(mapping.clone()),
        ..Default::default()
    };
    let export = || export_branch_to_git(&ds, repo.path(), &options);
    let fail_mapping_sync = || {
        let _fault = test_hooks::install(test_hooks::FaultState {
            fail_dir_sync_when_visible: Some((mapping.parent().unwrap().into(), mapping.clone())),
            ..Default::default()
        });
        let err = export().unwrap_err();
        assert!(
            err.to_string().contains("injected directory sync failure"),
            "{err}"
        );
    };

    fail_mapping_sync();
    let journal = pending_publication_path(&repo.path().join(".git"), "main").unwrap();
    let pending = fs::read(&journal).unwrap();
    let bytes = fs::read(&mapping).unwrap();
    fail_mapping_sync();
    assert_eq!(fs::read(&journal).unwrap(), pending);
    assert_eq!(fs::read(&mapping).unwrap(), bytes);
    let report = export().unwrap();
    assert_eq!(report.commits_exported, 0);
    assert_eq!(report.mapping.entries.len(), 1);
    assert!(!journal.exists());
    verify_git_tree(repo.path()).unwrap();
}

#[test]
fn fault_injection_recovers_cleanly_across_mid_sync_post_sync_and_branch_switches() {
    let db_dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db_dir.path().join("db")).unwrap();
    let insert_g = |g: Option<&str>, n: i64| {
        ds.transaction(|tx| {
            let gn = match g {
                Some(iri) => GraphName::NamedNode(NamedNode::new_unchecked(iri)),
                None => GraphName::DefaultGraph,
            };
            tx.insert(
                Quad::new(
                    NamedNode::new_unchecked(format!("http://example.org/s{n}")),
                    NamedNode::new_unchecked("http://example.org/p"),
                    Literal::from(n),
                    gn,
                )
                .as_ref(),
            )?;
            Ok(())
        })
        .unwrap();
    };
    insert_g(None, 1);
    insert_g(Some("http://example.org/temp-graph"), 10);

    // 1. First (unborn) export fails mid-sync AFTER writing first blob -> retry succeeds.
    let repo = tempfile::tempdir().unwrap();
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            fail_after_first_blob_write: true,
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(
            err.to_string().contains("first worktree blob write"),
            "{err}"
        );
    }
    let r1 = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();
    assert_eq!(r1.commits_skipped, 1);
    assert_eq!(r1.commits_exported, 1);
    assert_eq!(r1.mapping.entries.len(), 2);
    verify_git_tree(repo.path()).unwrap();

    // 2. Post-sync crash (right before removing pending journal) on a commit that adds a
    //    brand-new graph file -> retry succeeds without misclassifying the new file.
    insert_g(Some("http://example.org/new-graph"), 20);
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            fail_before_remove_pending: true,
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(
            err.to_string().contains("removing pending journal"),
            "{err}"
        );
    }
    let r2 = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();
    assert_eq!(r2.commits_exported, 0);
    assert_eq!(r2.mapping.entries.len(), 3);
    verify_git_tree(repo.path()).unwrap();

    // 3. Commit that drops `temp-graph` fails mid-sync right AFTER removing the stale graph
    //    file -> retry succeeds cleanly.
    ds.update("DROP GRAPH <http://example.org/temp-graph>")
        .unwrap();
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            fail_after_first_removal: true,
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(err.to_string().contains("first worktree removal"), "{err}");
    }
    let r3 = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();
    assert_eq!(r3.commits_exported, 0);
    assert_eq!(r3.mapping.entries.len(), 4);
    verify_git_tree(repo.path()).unwrap();

    // 4. Branch switch from `main` to `feat` fails AFTER `symbolic-ref HEAD` and BEFORE
    //    swapping `.git/index` -> retry recovers prior checkout identity and finishes.
    ds.create_branch("feat", &crate::branch::BranchOptions::default())
        .unwrap();
    let feat = ds.branch("feat").unwrap();
    feat.transaction(|tx| {
        tx.insert(
            Quad::new(
                NamedNode::new_unchecked("http://example.org/feat-s"),
                NamedNode::new_unchecked("http://example.org/p"),
                Literal::from(99i64),
                GraphName::NamedNode(NamedNode::new_unchecked("http://example.org/feat-g")),
            )
            .as_ref(),
        )?;
        Ok(())
    })
    .unwrap();
    let feat_opts = GitExportOptions {
        branch: Some("feat".into()),
        ..GitExportOptions::default()
    };
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            fail_after_symbolic_ref: true,
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &feat_opts).unwrap_err();
        assert!(
            err.to_string().contains("symbolic-ref before index"),
            "{err}"
        );
    }
    let r_feat = export_branch_to_git(&ds, repo.path(), &feat_opts).unwrap();
    assert!(!r_feat.mapping.entries.is_empty());
    verify_git_tree(repo.path()).unwrap();
    assert_eq!(
        git_symbolic_ref_opt(repo.path()).as_deref(),
        Some("refs/heads/feat")
    );

    // 5. Journaled no-op branch switch back from `feat` to `main` (0 new commits) fails
    //    mid-sync after first blob write, then fails after symbolic-ref -> retry recovers
    //    cleanly and lands on `main`.
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            fail_after_first_blob_write: true,
            ..Default::default()
        });
        assert!(export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).is_err());
    }
    // Exporting `feat` while `main` has an unreconciled pending journal must refuse.
    assert!(export_branch_to_git(&ds, repo.path(), &feat_opts).is_err());
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            fail_after_symbolic_ref: true,
            ..Default::default()
        });
        assert!(export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).is_err());
    }
    let r_back = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();
    assert_eq!(r_back.commits_exported, 0);
    assert_eq!(
        git_symbolic_ref_opt(repo.path()).as_deref(),
        Some("refs/heads/main")
    );
    verify_git_tree(repo.path()).unwrap();
}

#[test]
fn concurrent_staging_and_tracked_edits_are_preserved_before_and_after_ref_update() {
    let db_dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db_dir.path().join("db")).unwrap();
    let insert_n = |n: i64| {
        ds.transaction(|tx| {
            tx.insert(
                Quad::new(
                    NamedNode::new_unchecked(format!("http://example.org/s{n}")),
                    NamedNode::new_unchecked("http://example.org/p"),
                    Literal::from(n),
                    GraphName::DefaultGraph,
                )
                .as_ref(),
            )?;
            Ok(())
        })
        .unwrap();
    };
    insert_n(1);

    // 1. Concurrent `git add SNEAKY.txt` after initial clean check on unborn branch:
    //    export aborts before moving ref AND `SNEAKY.txt` remains staged in `.git/index`.
    let repo = tempfile::tempdir().unwrap();
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            inject_concurrent_stage: Some(("SNEAKY.txt".into(), b"do not lose me\n".to_vec())),
            ..Default::default()
        });
        assert!(export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).is_err());
    }
    let staged_after = run_git(repo.path(), &["ls-files", "--cached"], &[]).unwrap();
    assert!(
        staged_after.contains("SNEAKY.txt"),
        "concurrently staged file must remain staged in .git/index: {staged_after:?}"
    );
    assert!(
        git_rev_parse_opt(repo.path(), "refs/heads/main")
            .unwrap()
            .is_none(),
        "ref must not advance when index changed before update-ref"
    );
    // Unstage SNEAKY.txt and complete initial export cleanly.
    run_git(repo.path(), &["rm", "--cached", "SNEAKY.txt"], &[]).unwrap();
    fs::remove_file(repo.path().join("SNEAKY.txt")).unwrap();
    export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();

    // 2. Concurrent `git add SNEAKY2.txt` AFTER update-ref (right before worktree sync):
    //    commit does NOT contain SNEAKY2.txt, sync refuses to wipe `.git/index`, and
    //    `SNEAKY2.txt` remains staged until the caller clears it.
    insert_n(2);
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            inject_stage_before_sync: Some((
                "SNEAKY2.txt".into(),
                b"staged after update-ref\n".to_vec(),
            )),
            ..Default::default()
        });
        assert!(export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).is_err());
    }
    let commit2_files = run_git(
        repo.path(),
        &["ls-tree", "-r", "--name-only", "refs/heads/main"],
        &[],
    )
    .unwrap();
    assert!(
        !commit2_files.contains("SNEAKY2.txt"),
        "concurrently staged file leaked into published commit: {commit2_files}"
    );
    let staged2 = run_git(repo.path(), &["ls-files", "--cached"], &[]).unwrap();
    assert!(
        staged2.contains("SNEAKY2.txt"),
        "SNEAKY2.txt must remain staged in .git/index after sync refusal: {staged2:?}"
    );
    run_git(repo.path(), &["rm", "--cached", "SNEAKY2.txt"], &[]).unwrap();
    fs::remove_file(repo.path().join("SNEAKY2.txt")).unwrap();
    export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();
    verify_git_tree(repo.path()).unwrap();

    // 3. Concurrent unstaged edit to previously tracked `graphs/default.ttl` AFTER
    //    update-ref (right before worktree sync): sync refuses and preserves local edit!
    insert_n(3);
    let original_ttl = fs::read(repo.path().join("graphs/default.ttl")).unwrap();
    let local_edit = b"# user local edit in progress\n";
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            inject_tracked_edit_before_sync: Some((
                "graphs/default.ttl".into(),
                local_edit.to_vec(),
            )),
            ..Default::default()
        });
        assert!(export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).is_err());
    }
    assert_eq!(
        fs::read(repo.path().join("graphs/default.ttl")).unwrap(),
        local_edit,
        "sync must NOT overwrite concurrent local edit to a tracked file"
    );
    // Restoring original tracked bytes lets pending recovery complete cleanly.
    fs::write(repo.path().join("graphs/default.ttl"), original_ttl).unwrap();
    let r3 = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();
    assert_eq!(r3.mapping.entries.len(), 3);
    verify_git_tree(repo.path()).unwrap();
}

#[test]
fn near_limit_mapping_recovers_cleanly_through_compact_pending_journal() {
    // Construct a valid CommitMapping with enough entries that pretty-printing it inside
    // PendingPublication (adding 2-space indentation per nested line) would exceed
    // `standalone_len + 64 KiB`, while compact serialization stays well below the ceiling.
    let ds_id = Uuid::new_v4();
    let br_id = Uuid::new_v4();
    let entries: Vec<CommitMappingEntry> = (1..=4500u64)
        .map(|seq| CommitMappingEntry {
            sparkles_branch_id: br_id,
            sparkles_branch: Some("main".to_string()),
            sparkles_seq: seq,
            git_sha: format!("{seq:040x}"),
            mode: GitExportMode::Commits,
            timestamp_ms: 1_700_000_000_000 + seq as i64,
            squashed_from: None,
        })
        .collect();
    let mapping = CommitMapping {
        format_version: MAPPING_FORMAT_VERSION,
        profile: MAPPING_PROFILE_NAME.to_string(),
        dataset_id: ds_id,
        branch: "main".to_string(),
        branch_id: br_id,
        git_branch: "main".to_string(),
        syntax: CanonicalSyntax::Turtle,
        entries,
    };
    let standalone = mapping.serialize_bounded(u64::MAX).unwrap();
    let exact_limit = standalone.len() as u64;
    assert!(mapping.serialize_bounded(exact_limit).is_ok());

    let pending = PendingPublication {
        format_version: PENDING_PUBLICATION_FORMAT_VERSION,
        index_lock_token: Uuid::new_v4().to_string(),
        mapping_path: PathBuf::from("/tmp/mapping.json"),
        mapping_sync_base: PathBuf::from("/tmp"),
        ref_name: "refs/heads/main".to_string(),
        old_ref_sha: Some(format!("{:040x}", 4499u64)),
        prev_checkout_sha: Some(format!("{:040x}", 4499u64)),
        prev_head_ref: Some("refs/heads/main".to_string()),
        new_commit_sha: format!("{:040x}", 4500u64),
        mapping: Some(mapping),
    };
    let pretty_nested = serde_json::to_vec_pretty(&pending).unwrap();
    assert!(
        pretty_nested.len() as u64 > max_pending_journal_bytes(exact_limit),
        "test setup must exceed old pretty-printed journal ceiling"
    );
    let compact = serialize_pending_bounded(&pending, exact_limit).unwrap();
    assert!(
        compact.len() as u64 <= max_pending_journal_bytes(exact_limit),
        "compact pending journal ({}) must fit within reader ceiling ({})",
        compact.len(),
        max_pending_journal_bytes(exact_limit)
    );
    let parsed: PendingPublication = serde_json::from_slice(&compact).unwrap();
    assert_eq!(parsed.mapping.unwrap().entries.len(), 4500);
}

#[test]
fn abrupt_child_exit_holding_index_lock_recovers_while_foreign_lock_is_refused() {
    const CHILD_DB_ENV: &str = "SPARKLES_TEST_EXPORT_CRASH_DB";
    const CHILD_REPO_ENV: &str = "SPARKLES_TEST_EXPORT_CRASH_REPO";

    if let (Ok(db_p), Ok(repo_p)) = (std::env::var(CHILD_DB_ENV), std::env::var(CHILD_REPO_ENV)) {
        let ds = Dataset::open(&db_p).unwrap();
        let _g = test_hooks::install(test_hooks::FaultState {
            exit_after_first_blob_write: Some(99),
            ..Default::default()
        });
        let _ = export_branch_to_git(&ds, Path::new(&repo_p), &GitExportOptions::default());
        std::process::exit(1);
    }

    let db_dir = tempfile::tempdir().unwrap();
    let db_path = db_dir.path().join("db");
    {
        let ds = Dataset::open(&db_path).unwrap();
        ds.transaction(|tx| {
            tx.insert(
                Quad::new(
                    NamedNode::new_unchecked("http://example.org/s1"),
                    NamedNode::new_unchecked("http://example.org/p"),
                    Literal::from(1i64),
                    GraphName::DefaultGraph,
                )
                .as_ref(),
            )?;
            tx.insert(
                Quad::new(
                    NamedNode::new_unchecked("http://example.org/s2"),
                    NamedNode::new_unchecked("http://example.org/p"),
                    Literal::from(2i64),
                    GraphName::NamedNode(NamedNode::new_unchecked("http://example.org/g2")),
                )
                .as_ref(),
            )?;
            Ok(())
        })
        .unwrap();
    }
    let repo = tempfile::tempdir().unwrap();

    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "git::export::tests::abrupt_child_exit_holding_index_lock_recovers_while_foreign_lock_is_refused",
            "--nocapture",
        ])
        .env(CHILD_DB_ENV, &db_path)
        .env(CHILD_REPO_ENV, repo.path())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(99), "child must exit abruptly with 99");

    let index_lock_path = repo.path().join(".git/index.lock");
    assert!(
        index_lock_path.is_file(),
        "abrupt exit must leave .git/index.lock on disk"
    );
    let own_lock_bytes = fs::read(&index_lock_path).unwrap();
    assert!(
        own_lock_bytes.starts_with(INDEX_LOCK_PREFIX.as_bytes()),
        "index.lock must carry Sparkles ownership prefix"
    );

    let ds = Dataset::open(&db_path).unwrap();

    // 1. Foreign `.git/index.lock` (wrong bytes) must be refused and preserved.
    fs::write(&index_lock_path, b"DIRC-foreign-git-lock").unwrap();
    let err_foreign =
        export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
    assert!(
        err_foreign.to_string().contains("index.lock"),
        "expected foreign lock refusal, got {err_foreign}"
    );
    assert_eq!(
        fs::read(&index_lock_path).unwrap(),
        b"DIRC-foreign-git-lock"
    );

    // 2. Empty `.git/index.lock` (e.g. brand-new foreign git process) must be refused.
    fs::write(&index_lock_path, b"").unwrap();
    assert!(export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).is_err());
    assert!(index_lock_path.is_file());

    // 3. Restore our exact ownership token; while an active OS lock is held on it,
    //    recovery must still refuse.
    fs::write(&index_lock_path, &own_lock_bytes).unwrap();
    {
        let active = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&index_lock_path)
            .unwrap();
        active.lock().unwrap();
        let err_active =
            export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(
            err_active.to_string().contains("index.lock"),
            "expected active lock refusal, got {err_active}"
        );
    }

    // 4. Once no process holds the OS lock, recovery reclaims our stale lock and succeeds.
    let report = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();
    assert_eq!(report.mapping.entries.len(), 1);
    assert!(
        !index_lock_path.exists(),
        "stale index.lock must be removed"
    );
    verify_git_tree(repo.path()).unwrap();
}

#[test]
fn edits_and_new_files_after_checkout_preflight_are_preserved() {
    let db_dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db_dir.path().join("db")).unwrap();
    let insert_quad = |s: &str, g: Option<&str>| {
        ds.transaction(|tx| {
            tx.insert(
                Quad::new(
                    NamedNode::new_unchecked(s),
                    NamedNode::new_unchecked("http://example.org/p"),
                    Literal::from(s),
                    match g {
                        Some(iri) => GraphName::NamedNode(NamedNode::new_unchecked(iri)),
                        None => GraphName::DefaultGraph,
                    },
                )
                .as_ref(),
            )?;
            Ok(())
        })
        .unwrap();
    };

    insert_quad("http://example.org/s1", None);
    insert_quad(
        "http://example.org/drop1",
        Some("http://example.org/drop-me"),
    );
    let repo = tempfile::tempdir().unwrap();
    export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();

    // Find the dropped graph path on disk.
    let drop_rel = fs::read_dir(repo.path().join(GRAPHS_DIR))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .find(|n| n.contains("drop-me"))
        .map(|n| format!("{GRAPHS_DIR}/{n}"))
        .unwrap();

    // Commit 2 modifies `graphs/default.ttl`.
    insert_quad("http://example.org/s2", None);

    // A. Edit an existing tracked file (`graphs/default.ttl`) AFTER eligibility preflight
    //    and BEFORE mutation -> must refuse and preserve the user's edit.
    let orig_default = fs::read(repo.path().join("graphs/default.ttl")).unwrap();
    let user_edit = b"# edited after preflight\n";
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            inject_edit_after_preflight: Some(("graphs/default.ttl".into(), user_edit.to_vec())),
            ..Default::default()
        });
        assert!(export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).is_err());
    }
    assert_eq!(
        fs::read(repo.path().join("graphs/default.ttl")).unwrap(),
        user_edit,
        "intervening edit to existing tracked file must be preserved"
    );
    fs::write(repo.path().join("graphs/default.ttl"), &orig_default).unwrap();
    export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();

    // Commit 3 adds a brand-new named graph (`brand-new`) that is absent from the worktree.
    insert_quad(
        "http://example.org/ng",
        Some("http://example.org/brand-new"),
    );
    // Stop right before worktree sync so `refs/heads/main` names the exact new graph path
    // while the worktree has NOT yet written it.
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            fail_worktree_sync: true,
            ..Default::default()
        });
        assert!(export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).is_err());
    }
    let tip_files = run_git(
        repo.path(),
        &["ls-tree", "-r", "--name-only", "refs/heads/main"],
        &[],
    )
    .unwrap();
    let new_graph_rel = tip_files
        .lines()
        .find(|l| l.contains("brand-new"))
        .unwrap()
        .to_string();
    assert!(!repo.path().join(&new_graph_rel).exists());

    // B. Create a brand-new regular file at previously absent `new_graph_rel` AFTER
    //    eligibility preflight -> no-clobber install must refuse and preserve its bytes!
    let concurrent_new = b"# user created file concurrently\n";
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            inject_edit_after_preflight: Some((new_graph_rel.clone(), concurrent_new.to_vec())),
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(
            matches!(err, GitError::UnsafePath { .. }),
            "expected UnsafePath on no-clobber collision, got {err:?}"
        );
    }
    assert_eq!(
        fs::read(repo.path().join(&new_graph_rel)).unwrap(),
        concurrent_new,
        "concurrently created file at absent target must not be clobbered"
    );
    fs::remove_file(repo.path().join(&new_graph_rel)).unwrap();
    export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();

    // Commit 4 drops `drop-me`.
    let orig_drop = fs::read(repo.path().join(&drop_rel)).unwrap();
    ds.update("DROP GRAPH <http://example.org/drop-me>")
        .unwrap();

    // C. Edit stale tracked file in `to_remove` AFTER eligibility preflight and BEFORE
    //    removal -> must refuse and preserve the edited file on disk!
    let edit_drop = b"# user saved notes in file being removed\n";
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            inject_edit_after_preflight: Some((drop_rel.clone(), edit_drop.to_vec())),
            ..Default::default()
        });
        assert!(export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).is_err());
    }
    assert_eq!(
        fs::read(repo.path().join(&drop_rel)).unwrap(),
        edit_drop,
        "intervening edit to file being removed must be preserved"
    );
    fs::write(repo.path().join(&drop_rel), orig_drop).unwrap();
    export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();
    assert!(!repo.path().join(&drop_rel).exists());
    verify_git_tree(repo.path()).unwrap();
}

#[test]
fn large_git_blob_batch_exceeding_pipe_buffers_does_not_deadlock() {
    let repo = tempfile::tempdir().unwrap();
    run_git(repo.path(), &["init", "-q", "-b", "seed"], &[]).unwrap();
    run_git(repo.path(), &["config", "user.name", "Test"], &[]).unwrap();
    run_git(repo.path(), &["config", "user.email", "t@example.org"], &[]).unwrap();

    // Write 2,200 files (> 90 KiB of OID lines on stdin, exceeding 64 KiB Linux pipe
    // buffer), with the first file > 256 KiB (exceeding 64 KiB stdout pipe buffer).
    let big_body = vec![b'A'; 256 * 1024];
    let dir_files = repo.path().join("bulk");
    fs::create_dir_all(&dir_files).unwrap();
    fs::write(dir_files.join("0000.txt"), &big_body).unwrap();
    for i in 1..2200usize {
        fs::write(
            dir_files.join(format!("{i:04}.txt")),
            format!("entry-{i}\n"),
        )
        .unwrap();
    }
    run_git(repo.path(), &["add", "."], &[]).unwrap();
    run_git(repo.path(), &["commit", "-q", "-m", "seed 2200 files"], &[]).unwrap();

    let git_dir = resolve_exact_git_dir(repo.path()).unwrap();
    ensure_clean_git_state(repo.path(), &git_dir).unwrap();

    // Also export a Sparkles dataset onto a separate branch, exercising both clean check
    // and streaming checkout removal across all 2,200 old tracked blobs.
    let db_dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db_dir.path().join("db")).unwrap();
    ds.transaction(|tx| {
        tx.insert(
            Quad::new(
                NamedNode::new_unchecked("http://example.org/s"),
                NamedNode::new_unchecked("http://example.org/p"),
                Literal::from(1i64),
                GraphName::DefaultGraph,
            )
            .as_ref(),
        )?;
        Ok(())
    })
    .unwrap();
    export_branch_to_git(
        &ds,
        repo.path(),
        &GitExportOptions {
            git_branch: Some("sparkles".into()),
            ..GitExportOptions::default()
        },
    )
    .unwrap();
    verify_git_tree(repo.path()).unwrap();
}

#[test]
fn pending_publication_rejects_legacy_v1_and_unknown_versions_before_replay() {
    let db_dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db_dir.path().join("db")).unwrap();
    ds.transaction(|tx| {
        tx.insert(
            Quad::new(
                NamedNode::new_unchecked("http://example.org/s1"),
                NamedNode::new_unchecked("http://example.org/p"),
                Literal::from(1i64),
                GraphName::DefaultGraph,
            )
            .as_ref(),
        )?;
        Ok(())
    })
    .unwrap();

    let repo = tempfile::tempdir().unwrap();
    let r1 = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();
    let git_dir = resolve_exact_git_dir(repo.path()).unwrap();
    let pending_path = pending_publication_path(&git_dir, "main").unwrap();

    // Legacy v1 journal lacking `prev_checkout_sha` / `index_lock_token`.
    let legacy_v1 = serde_json::json!({
        "format_version": 1,
        "mapping_path": r1.mapping_path,
        "ref_name": "refs/heads/main",
        "old_ref_sha": r1.head_git_sha,
        "new_commit_sha": r1.head_git_sha,
        "mapping": r1.mapping,
    });
    fs::write(&pending_path, serde_json::to_vec(&legacy_v1).unwrap()).unwrap();
    let err_v1 = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
    assert!(
        matches!(
            err_v1,
            GitError::UnsupportedFormatVersion {
                found: 1,
                supported: PENDING_PUBLICATION_FORMAT_VERSION,
                ..
            }
        ),
        "expected UnsupportedFormatVersion for legacy v1 journal, got {err_v1:?}"
    );

    // Version two names displaced data without an independent ownership receipt.
    fs::write(&pending_path, br#"{"format_version":2}"#).unwrap();
    assert!(matches!(
        export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()),
        Err(GitError::UnsupportedFormatVersion { found: 2, .. })
    ));
    // Version three could leave exchanged data under an anonymous staging name.
    let old_exchange = br#"{"format_version":3}"#;
    fs::write(&pending_path, old_exchange).unwrap();
    assert!(matches!(
        export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()),
        Err(GitError::UnsupportedFormatVersion { found: 3, .. })
    ));
    assert_eq!(fs::read(&pending_path).unwrap(), old_exchange);
    // Future v99 journal.
    fs::write(&pending_path, br#"{"format_version":99}"#).unwrap();
    let err_v99 = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
    assert!(
        matches!(
            err_v99,
            GitError::UnsupportedFormatVersion {
                found: 99,
                supported: PENDING_PUBLICATION_FORMAT_VERSION,
                ..
            }
        ),
        "expected UnsupportedFormatVersion for future v99 journal, got {err_v99:?}"
    );
}

#[cfg(unix)]
#[test]
fn tracked_symlink_and_owner_execute_bit_checks_match_git_semantics() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let repo = tempfile::tempdir().unwrap();
    run_git(repo.path(), &["init", "-q", "-b", "seed"], &[]).unwrap();
    run_git(repo.path(), &["config", "user.name", "Test"], &[]).unwrap();
    run_git(repo.path(), &["config", "user.email", "t@example.org"], &[]).unwrap();
    run_git(repo.path(), &["config", "core.fileMode", "true"], &[]).unwrap();

    let readme = repo.path().join("README.md");
    fs::write(&readme, b"hello\n").unwrap();
    fs::set_permissions(&readme, fs::Permissions::from_mode(0o644)).unwrap();
    let link = repo.path().join("link.txt");
    symlink("README.md", &link).unwrap();
    run_git(repo.path(), &["add", "README.md", "link.txt"], &[]).unwrap();
    run_git(repo.path(), &["commit", "-q", "-m", "track symlink"], &[]).unwrap();

    let git_dir = resolve_exact_git_dir(repo.path()).unwrap();

    // 1. Clean tracked 120000 symlink passes clean check.
    ensure_clean_git_state(repo.path(), &git_dir).unwrap();

    // 2. Group/other execute bit (`0o641`) on a `100644` file is clean under Git's `0o100`
    //    rule, whereas setting owner execute (`0o744`) is detected as modified.
    fs::set_permissions(&readme, fs::Permissions::from_mode(0o641)).unwrap();
    ensure_clean_git_state(repo.path(), &git_dir).unwrap();
    fs::set_permissions(&readme, fs::Permissions::from_mode(0o744)).unwrap();
    assert!(ensure_clean_git_state(repo.path(), &git_dir).is_err());
    fs::set_permissions(&readme, fs::Permissions::from_mode(0o644)).unwrap();

    let db_dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db_dir.path().join("db")).unwrap();
    ds.transaction(|tx| {
        tx.insert(
            Quad::new(
                NamedNode::new_unchecked("http://example.org/s"),
                NamedNode::new_unchecked("http://example.org/p"),
                Literal::from(1i64),
                GraphName::DefaultGraph,
            )
            .as_ref(),
        )?;
        Ok(())
    })
    .unwrap();

    // 3. Modified tracked symlink target is detected and refused as a local modification.
    fs::remove_file(&link).unwrap();
    symlink("OTHER.md", &link).unwrap();
    assert!(
        export_branch_to_git(
            &ds,
            repo.path(),
            &GitExportOptions {
                git_branch: Some("sparkles".into()),
                ..GitExportOptions::default()
            },
        )
        .is_err()
    );
    assert_eq!(fs::read_link(&link).unwrap(), PathBuf::from("OTHER.md"));

    // 4. Restoring the tracked symlink allows clean export and unlinks the stale symlink.
    fs::remove_file(&link).unwrap();
    symlink("README.md", &link).unwrap();
    export_branch_to_git(
        &ds,
        repo.path(),
        &GitExportOptions {
            git_branch: Some("sparkles".into()),
            ..GitExportOptions::default()
        },
    )
    .unwrap();
    assert!(fs::symlink_metadata(&link).is_err());
    verify_git_tree(repo.path()).unwrap();
}

#[test]
fn index_lock_refuses_without_creating_empty_lock_and_preserves_successor_on_post_unlink_sync_error()
 {
    let repo = tempfile::tempdir().unwrap();
    run_git(repo.path(), &["init", "-q", "-b", "main"], &[]).unwrap();
    let git_dir = resolve_exact_git_dir(repo.path()).unwrap();
    let lock_path = git_dir.join("index.lock");

    // 1. When neither hard links nor RENAME_NOREPLACE are available, acquire refuses
    //    WITHOUT creating `.git/index.lock`.
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            simulate_index_lock_hard_link_unsupported: true,
            simulate_index_lock_noreplace_unsupported: true,
            ..Default::default()
        });
        let err = match GitIndexLock::acquire(&git_dir, "tok-unavail", false) {
            Err(e) => e,
            Ok(_) => {
                panic!("expected refusal when atomic initialized lock publish is unavailable")
            }
        };
        assert!(
            err.to_string().contains("index lock"),
            "unexpected error: {err}"
        );
    }
    assert!(
        !lock_path.exists(),
        "refused acquire must never leave an empty .git/index.lock behind"
    );

    // 2. When `commit_index_from_path` unlinks `.git/index.lock` and a legitimate
    //    successor Git process immediately acquires `.git/index.lock` before a failing
    //    post-unlink `sync_dir`, dropping `GitIndexLock` must NOT unlink the successor lock.
    let staged_index = git_dir.join("staged-index.tmp");
    fs::write(&staged_index, b"DIRC-test-index").unwrap();
    let successor_bytes = b"DIRC-successor-git-lock";
    let lock = GitIndexLock::acquire(&git_dir, "tok-commit", false).unwrap();
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            after_index_lock_unlink_action: Some(Box::new(move |lp| {
                assert!(!lp.exists(), "lock should already be unlinked");
                fs::write(lp, successor_bytes)?;
                Err(io::Error::other("injected post-unlink sync_dir failure"))
            })),
            ..Default::default()
        });
        let err = lock
            .commit_index_from_path(&git_dir, &staged_index)
            .unwrap_err();
        assert!(
            err.to_string().contains("post-unlink sync_dir failure"),
            "unexpected error: {err}"
        );
    }
    assert_eq!(
        fs::read(&lock_path).unwrap(),
        successor_bytes,
        "GitIndexLock drop after unlink must never remove a successor lock"
    );
}

#[cfg(unix)]
#[test]
fn checkout_rollback_preserves_unreadable_entries_and_recreated_removal() {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;

    let db_dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db_dir.path().join("db")).unwrap();
    let insert_quad = |s: &str, g: Option<&str>| {
        ds.transaction(|tx| {
            tx.insert(
                Quad::new(
                    NamedNode::new_unchecked(s),
                    NamedNode::new_unchecked("http://example.org/p"),
                    Literal::from(s),
                    match g {
                        Some(iri) => GraphName::NamedNode(NamedNode::new_unchecked(iri)),
                        None => GraphName::DefaultGraph,
                    },
                )
                .as_ref(),
            )?;
            Ok(())
        })
        .unwrap();
    };

    insert_quad("http://example.org/s1", None);
    insert_quad(
        "http://example.org/drop1",
        Some("http://example.org/drop-me"),
    );
    let repo = tempfile::tempdir().unwrap();
    export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();

    let drop_rel = fs::read_dir(repo.path().join(GRAPHS_DIR))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .find(|n| n.contains("drop-me"))
        .map(|n| format!("{GRAPHS_DIR}/{n}"))
        .unwrap();

    // Commit 2 modifies `graphs/default.ttl`.
    insert_quad("http://example.org/s2", None);
    let orig_default = fs::read(repo.path().join("graphs/default.ttl")).unwrap();
    let same_len_secret: Vec<u8> = vec![b'X'; orig_default.len()];

    // 1. Unreadable same-length replacement right before mutation (mode 0o000):
    //    post-mutation verify returns PermissionDenied, which must restore and preserve
    //    the unreadable user file at `graphs/default.ttl` (never unlink it) during replacement.
    {
        let secret_clone = same_len_secret.clone();
        let _g = test_hooks::install(test_hooks::FaultState {
            before_existing_replace_action: Some((
                "default.ttl".into(),
                Box::new(move |parent, leaf| {
                    let target = parent.join(std::ffi::OsStr::from_bytes(leaf.to_bytes()));
                    let tmp = parent.join(".editor-atomic-save");
                    fs::write(&tmp, &secret_clone).unwrap();
                    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o000)).unwrap();
                    fs::rename(&tmp, &target).unwrap();
                }),
            )),
            ..Default::default()
        });
        assert!(export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).is_err());
    }
    let default_path = repo.path().join("graphs/default.ttl");
    assert!(
        default_path.is_file(),
        "unreadable replaced file must be restored at destination, not unlinked"
    );
    fs::set_permissions(&default_path, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(fs::read(&default_path).unwrap(), same_len_secret);
    fs::write(&default_path, &orig_default).unwrap();
    export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();

    // 2. Recreated removal destination: modified tracked file moved to trash, meanwhile a
    //    brand-new file appears at the removal destination -> new file must NOT be
    //    clobbered AND the displaced modified file must be preserved on disk.
    let orig_drop = fs::read(repo.path().join(&drop_rel)).unwrap();
    ds.update("DROP GRAPH <http://example.org/drop-me>")
        .unwrap();
    let drop_edit = b"# user edited drop file right before move\n".to_vec();
    let newly_created = b"# brand new file created at same path\n".to_vec();
    let preserved_removed: String;
    {
        let edit_clone = drop_edit.clone();
        let new_clone = newly_created.clone();
        let _g = test_hooks::install(test_hooks::FaultState {
            before_removal_move_action: Some((
                String::new(),
                Box::new(move |parent, leaf| {
                    let target = parent.join(std::ffi::OsStr::from_bytes(leaf.to_bytes()));
                    fs::write(&target, &edit_clone).unwrap();
                }),
            )),
            after_removal_move_action: Some((
                String::new(),
                Box::new(move |parent, leaf| {
                    let target = parent.join(std::ffi::OsStr::from_bytes(leaf.to_bytes()));
                    fs::write(&target, &new_clone).unwrap();
                }),
            )),
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("preserved at "),
            "recreated removal collision must report preserved path, got {msg}"
        );
        preserved_removed = msg.split("preserved at ").nth(1).unwrap().to_string();
    }
    assert_eq!(
        fs::read(repo.path().join(&drop_rel)).unwrap(),
        newly_created,
        "newly created file at removal destination must not be clobbered"
    );
    assert_eq!(
        fs::read(&preserved_removed).unwrap(),
        drop_edit,
        "displaced modified file must be preserved when destination was recreated"
    );
    fs::remove_file(&preserved_removed).unwrap();

    // 3. Unreadable (chmod 000) file moved during removal -> must restore cleanly without
    //    leaving it stranded in staging (Neon P3-1).
    fs::write(repo.path().join(&drop_rel), &orig_drop).unwrap();
    {
        let same_len_drop = vec![b'Y'; orig_drop.len()];
        let _g = test_hooks::install(test_hooks::FaultState {
            before_removal_move_action: Some((
                String::new(),
                Box::new(move |parent, leaf| {
                    let target = parent.join(std::ffi::OsStr::from_bytes(leaf.to_bytes()));
                    let tmp = parent.join(".editor-drop-save");
                    fs::write(&tmp, &same_len_drop).unwrap();
                    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o000)).unwrap();
                    fs::rename(&tmp, &target).unwrap();
                }),
            )),
            ..Default::default()
        });
        assert!(export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).is_err());
    }
    let drop_full = repo.path().join(&drop_rel);
    assert!(
        drop_full.is_file(),
        "unreadable moved file must be restored back to destination"
    );
    fs::set_permissions(&drop_full, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(fs::read(&drop_full).unwrap(), vec![b'Y'; orig_drop.len()]);
    fs::write(&drop_full, &orig_drop).unwrap();
    export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();
    assert!(!drop_full.exists());
    verify_git_tree(repo.path()).unwrap();
}

#[cfg(unix)]
#[test]
fn checkout_moveout_preserves_atomic_save() {
    use std::os::unix::ffi::OsStrExt;

    let db_dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db_dir.path().join("db")).unwrap();
    let insert_quad = |s: &str| {
        ds.transaction(|tx| {
            tx.insert(
                Quad::new(
                    NamedNode::new_unchecked(s),
                    NamedNode::new_unchecked("http://example.org/p"),
                    Literal::from(s),
                    GraphName::DefaultGraph,
                )
                .as_ref(),
            )?;
            Ok(())
        })
        .unwrap();
    };

    insert_quad("http://example.org/s1");
    let repo = tempfile::tempdir().unwrap();
    export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();

    insert_quad("http://example.org/s2");
    let orig_default = fs::read(repo.path().join("graphs/default.ttl")).unwrap();
    let default_path = repo.path().join("graphs/default.ttl");

    // 1. Atomic save replacing destination before move-out: checkout moves the
    //    editor's new inode into backup, detects mismatch, restores it without clobbering,
    //    and refuses.
    let atomic_before = b"# editor atomic save before move-out\n".to_vec();
    {
        let bytes = atomic_before.clone();
        let _g = test_hooks::install(test_hooks::FaultState {
            before_existing_replace_action: Some((
                "default.ttl".into(),
                Box::new(move |parent, leaf| {
                    let target = parent.join(std::ffi::OsStr::from_bytes(leaf.to_bytes()));
                    let tmp = parent.join(".editor-atomic-1");
                    fs::write(&tmp, &bytes).unwrap();
                    fs::rename(&tmp, &target).unwrap();
                }),
            )),
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(
            err.to_string().contains("default.ttl"),
            "expected refusal on default.ttl, got {err}"
        );
    }
    assert_eq!(
        fs::read(&default_path).unwrap(),
        atomic_before,
        "checkout must preserve atomic save racing before move-out"
    );
    fs::write(&default_path, &orig_default).unwrap();

    // 2. Atomic save replacing destination between move-out and no-clobber
    //    install: no-clobber install sees EEXIST, refuses, and preserves editor's file.
    let atomic_between = b"# editor atomic save between move-out and install\n".to_vec();
    {
        let bytes = atomic_between.clone();
        let _g = test_hooks::install(test_hooks::FaultState {
            fail_install_parent_sync: true,
            after_move_out_action: Some((
                "default.ttl".into(),
                Box::new(move |parent, leaf| {
                    let target = parent.join(std::ffi::OsStr::from_bytes(leaf.to_bytes()));
                    let tmp = parent.join(".editor-atomic-2");
                    fs::write(&tmp, &bytes).unwrap();
                    fs::rename(&tmp, &target).unwrap();
                }),
            )),
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(
            err.to_string().contains("post-install parent sync failure"),
            "expected collision barrier error, got {err}"
        );
    }
    assert_eq!(
        fs::read(&default_path).unwrap(),
        atomic_between,
        "checkout must preserve atomic save racing between move-out and install"
    );

    let staging = repo.path().join(".git/sparkles/staging");
    let receipt = fs::read_dir(&staging)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".sparkles-moveout-")
        })
        .unwrap();
    let bytes = fs::read(receipt).unwrap();
    let nonce = Uuid::from_slice(&bytes[..16]).unwrap();
    assert_eq!(
        fs::read(staging.join(format!(".sparkles-slot-{nonce}/entry"))).unwrap(),
        orig_default
    );

    // Restoring original file lets checkout complete cleanly.
    fs::write(&default_path, &orig_default).unwrap();
    export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();
    verify_git_tree(repo.path()).unwrap();
}

#[cfg(unix)]
#[test]
fn checkout_parent_swapped_to_symlink_after_staging_never_touches_outside_dir() {
    use std::os::unix::fs::symlink;

    let db_dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db_dir.path().join("db")).unwrap();
    ds.transaction(|tx| {
        tx.insert(
            Quad::new(
                NamedNode::new_unchecked("http://example.org/s1"),
                NamedNode::new_unchecked("http://example.org/p"),
                Literal::from(1i64),
                GraphName::DefaultGraph,
            )
            .as_ref(),
        )?;
        Ok(())
    })
    .unwrap();

    let repo = tempfile::tempdir().unwrap();
    let outside1 = tempfile::tempdir().unwrap();

    // 1. Replace parent directory `graphs` with a symlink to `outside1` right after blob
    //    staging starts (for an absent destination) -> must refuse with UnsafePath and
    //    leave `outside1` completely empty.
    {
        let out_path = outside1.path().to_path_buf();
        let _g = test_hooks::install(test_hooks::FaultState {
            after_blob_staged_action: Some((
                "graphs/".into(),
                Box::new(move |repo_dir, _rel| {
                    let graphs = repo_dir.join(GRAPHS_DIR);
                    if graphs.is_dir() {
                        fs::remove_dir_all(&graphs).unwrap();
                    }
                    symlink(&out_path, &graphs).unwrap();
                }),
            )),
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(
            matches!(err, GitError::UnsafePath { .. }),
            "expected UnsafePath when parent becomes symlink after staging, got {err:?}"
        );
    }
    assert_eq!(
        fs::read_dir(outside1.path()).unwrap().count(),
        0,
        "outside symlink target must remain completely untouched"
    );
    fs::remove_file(repo.path().join(GRAPHS_DIR)).unwrap();

    // 2. Replace parent directory `graphs` with a symlink to `outside2` AFTER the verified
    //    `parent_dir` handle has already been opened and right before install -> dirfd-
    //    relative mutation must NEVER follow the new symlink into `outside2`, AND post-
    //    mutation path verification must refuse BEFORE publishing HEAD/index or removing
    //    the pending journal (R6-2).
    let outside2 = tempfile::tempdir().unwrap();
    {
        let out_path = outside2.path().to_path_buf();
        let _g = test_hooks::install(test_hooks::FaultState {
            after_parent_open_action: Some((
                "graphs/".into(),
                Box::new(move |repo_dir, _rel| {
                    let graphs = repo_dir.join(GRAPHS_DIR);
                    let moved_path = repo_dir.join("orig-graphs-moved");
                    fs::rename(&graphs, &moved_path).unwrap();
                    symlink(&out_path, &graphs).unwrap();
                }),
            )),
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(
            matches!(err, GitError::UnsafePath { .. }),
            "swapping parent to symlink after open must refuse before publication, got {err:?}"
        );
    }
    assert_eq!(
        fs::read_dir(outside2.path()).unwrap().count(),
        0,
        "dirfd-relative install must never write into a concurrently swapped symlink target"
    );
    let pending_dir = repo
        .path()
        .join(".git")
        .join(DEFAULT_SPARKLES_GIT_SUBDIR)
        .join(DEFAULT_PENDING_SUBDIR);
    assert!(
        fs::read_dir(&pending_dir).unwrap().count() > 0,
        "pending journal must remain on disk when post-mutation path check fails"
    );
    fs::remove_file(repo.path().join(GRAPHS_DIR)).unwrap();
    fs::remove_dir_all(repo.path().join("orig-graphs-moved")).unwrap();

    // 3. Rename parent directory `graphs` and replace it with a brand-new empty regular
    //    directory after `parent_dir` opens -> must refuse before publishing HEAD/index
    //    because `graphs/default.ttl` is absent from the live worktree path (R6-2).
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            after_parent_open_action: Some((
                "graphs/".into(),
                Box::new(move |repo_dir, _rel| {
                    let graphs = repo_dir.join(GRAPHS_DIR);
                    let moved_path = repo_dir.join("orig-graphs-moved-2");
                    fs::rename(&graphs, &moved_path).unwrap();
                    fs::create_dir(&graphs).unwrap();
                }),
            )),
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(
            matches!(err, GitError::InvalidMapping(_)),
            "replacing parent with empty directory after open must refuse before publication, got {err:?}"
        );
    }
    assert!(
        !repo.path().join("graphs/default.ttl").exists(),
        "installed file landed in moved inode, not replacement directory"
    );
    assert!(
        fs::read_dir(&pending_dir).unwrap().count() > 0,
        "pending journal must remain on disk after parent replacement refusal"
    );
    fs::remove_dir_all(repo.path().join("orig-graphs-moved-2")).unwrap();

    // 4. Replace `<git-dir>/sparkles` with a symlink to an outside directory containing a
    //    real `staging/` subdir right before checkout staging opens -> anchored dirfd
    //    traversal must refuse with UnsafePath and leave outside `staging/` empty (R6-2).
    let outside_staging_root = tempfile::tempdir().unwrap();
    let outside_staging = outside_staging_root.path().join(DEFAULT_STAGING_SUBDIR);
    fs::create_dir(&outside_staging).unwrap();
    let saved_sparkles = repo.path().join(".git/sparkles-saved-for-test");
    {
        let ext_root = outside_staging_root.path().to_path_buf();
        let saved = saved_sparkles.clone();
        let _g = test_hooks::install(test_hooks::FaultState {
            before_open_checkout_staging_action: Some(Box::new(move |git_dir| {
                let sparkles = git_dir.join(DEFAULT_SPARKLES_GIT_SUBDIR);
                fs::rename(&sparkles, &saved).unwrap();
                symlink(&ext_root, &sparkles).unwrap();
            })),
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(
            matches!(err, GitError::UnsafePath { .. }),
            "symlinked <git-dir>/sparkles must refuse with UnsafePath, got {err:?}"
        );
    }
    assert_eq!(
        fs::read_dir(&outside_staging).unwrap().count(),
        0,
        "external staging directory behind symlinked <git-dir>/sparkles must stay empty"
    );
    fs::remove_file(repo.path().join(".git").join(DEFAULT_SPARKLES_GIT_SUBDIR)).unwrap();
    fs::rename(
        &saved_sparkles,
        repo.path().join(".git").join(DEFAULT_SPARKLES_GIT_SUBDIR),
    )
    .unwrap();

    // 5. R7-1: Swap `<git-dir>/sparkles` to a symlink AFTER the pre-build staging check
    //    and right BEFORE `git read-tree` runs. Because `git read-tree` is pinned to the
    //    verified `staging_dir` fd via `fchdir` + leaf `GIT_INDEX_FILE`, Git must NEVER
    //    create a temporary index inside `outside_staging_2`, the post-build identity check
    //    must refuse BEFORE updating `HEAD` or `.git/index`, `TempIndexGuard` must clean up
    //    `sync-index-*` in the original staging dir, and the pending journal must stay.
    let outside_staging_root_2 = tempfile::tempdir().unwrap();
    let outside_staging_2 = outside_staging_root_2.path().join(DEFAULT_STAGING_SUBDIR);
    fs::create_dir(&outside_staging_2).unwrap();
    let head_before_swap = git_symbolic_ref_opt(repo.path());
    let index_before_swap = read_index_entries(repo.path()).unwrap();
    {
        let ext_root = outside_staging_root_2.path().to_path_buf();
        let saved = saved_sparkles.clone();
        let _g = test_hooks::install(test_hooks::FaultState {
            after_index_staging_precheck_action: Some(Box::new(move |git_dir| {
                let sparkles = git_dir.join(DEFAULT_SPARKLES_GIT_SUBDIR);
                fs::rename(&sparkles, &saved).unwrap();
                symlink(&ext_root, &sparkles).unwrap();
            })),
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(
            matches!(err, GitError::UnsafePath { .. }),
            "staging swap after pre-build check must refuse with UnsafePath, got {err:?}"
        );
    }
    assert_eq!(
        fs::read_dir(&outside_staging_2).unwrap().count(),
        0,
        "git read-tree pinned via fchdir must never write a diverted index outside staging"
    );
    assert_eq!(
        git_symbolic_ref_opt(repo.path()),
        head_before_swap,
        "HEAD must not advance when post-build staging check detects a swap"
    );
    assert_eq!(
        read_index_entries(repo.path()).unwrap(),
        index_before_swap,
        ".git/index must not change when staging swap is detected"
    );
    let leftover_idx: Vec<_> = fs::read_dir(saved_sparkles.join(DEFAULT_STAGING_SUBDIR))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("sync-index-"))
        .collect();
    assert!(
        leftover_idx.is_empty(),
        "TempIndexGuard must clean up sync-index-* from the original staging dir, found \
         {leftover_idx:?}"
    );
    fs::remove_file(repo.path().join(".git").join(DEFAULT_SPARKLES_GIT_SUBDIR)).unwrap();
    fs::rename(
        &saved_sparkles,
        repo.path().join(".git").join(DEFAULT_SPARKLES_GIT_SUBDIR),
    )
    .unwrap();
    assert!(
        fs::read_dir(&pending_dir).unwrap().count() > 0,
        "pending journal must remain on disk after index staging swap refusal"
    );

    // A replacement .git has its own HEAD and lock. Neither path may be used
    // during publication or by the failed checkout's lock guard.
    let other = tempfile::tempdir().unwrap();
    run_git(other.path(), &["init", "-q", "-b", "other"], &[]).unwrap();
    let foreign = other.path().join(".git");
    fs::write(foreign.join("index.lock"), b"foreign lock").unwrap();
    let current = repo.path().join(".git");
    let saved_git = repo.path().join(".held-git");
    {
        let saved = saved_git.clone();
        let replacement = foreign.clone();
        let _g = test_hooks::install(test_hooks::FaultState {
            after_index_staging_precheck_action: Some(Box::new(move |git| {
                fs::rename(git, saved).unwrap();
                fs::rename(replacement, git).unwrap();
            })),
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(matches!(err, GitError::UnsafePath { .. }), "{err}");
    }
    assert_eq!(
        fs::read(current.join("HEAD")).unwrap(),
        b"ref: refs/heads/other\n"
    );
    assert_eq!(
        fs::read(current.join("index.lock")).unwrap(),
        b"foreign lock"
    );
    assert!(!current.join("index").exists());
    fs::rename(&current, foreign).unwrap();
    fs::rename(saved_git, &current).unwrap();
    assert_eq!(git_symbolic_ref_opt(repo.path()), head_before_swap);
    assert_eq!(read_index_entries(repo.path()).unwrap(), index_before_swap);
    assert!(fs::read_dir(&pending_dir).unwrap().count() > 0);

    // Atomic substitution of Git's build leaf after open cannot change the
    // file description from which the final index is prepared.
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            after_index_open_action: Some(Box::new(|path| {
                let foreign = path.with_extension("replacement");
                fs::write(&foreign, b"wrong index").unwrap();
                fs::rename(foreign, path).unwrap();
            })),
            ..Default::default()
        });
        export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();
    }
    assert_eq!(
        read_index_entries(repo.path()).unwrap(),
        read_commit_tree_entries(repo.path(), Some("HEAD")).unwrap()
    );
    verify_git_tree(repo.path()).unwrap();
}

#[cfg(unix)]
#[test]
fn recovery_restores_displaced_edit_after_interrupted_replacement() {
    use std::os::unix::ffi::OsStrExt;

    let db_dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db_dir.path().join("db")).unwrap();
    let insert_quad = |s: &str| {
        ds.transaction(|tx| {
            tx.insert(
                Quad::new(
                    NamedNode::new_unchecked(s),
                    NamedNode::new_unchecked("http://example.org/p"),
                    Literal::from(s),
                    GraphName::DefaultGraph,
                )
                .as_ref(),
            )?;
            Ok(())
        })
        .unwrap();
    };

    insert_quad("http://example.org/s1");
    let repo = tempfile::tempdir().unwrap();
    export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();

    // 1. Crash immediately after move-out of an unmodified tracked file:
    //    destination disappears on disk, then ordinary retry reconciles the owned move-out
    //    and completes the checkout cleanly.
    insert_quad("http://example.org/s2");
    let default_path = repo.path().join("graphs/default.ttl");
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            abort_after_move_out: Some("default.ttl".into()),
            ..Default::default()
        });
        assert!(export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).is_err());
    }
    assert!(
        !default_path.exists(),
        "abrupt exit right after move-out leaves destination temporarily missing"
    );
    export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();
    assert!(default_path.is_file());
    let staging_dir = repo
        .path()
        .join(".git")
        .join(DEFAULT_SPARKLES_GIT_SUBDIR)
        .join(DEFAULT_STAGING_SUBDIR);
    let leftover_moveouts: Vec<_> = fs::read_dir(&staging_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".sparkles-moveout-"))
        .collect();
    assert!(
        leftover_moveouts.is_empty(),
        "recovered move-out file must be cleaned up, found {leftover_moveouts:?}"
    );
    verify_git_tree(repo.path()).unwrap();

    // 2. Crash immediately after move-out of a concurrently edited tracked file:
    //    retry must restore the user's edited file to its tracked path and refuse rather
    //    than discarding changes or failing with "locally deleted".
    insert_quad("http://example.org/s3");
    let orig_before_s3 = fs::read(&default_path).unwrap();
    let user_edit = b"# user edit moved out right before crash\n".to_vec();
    {
        let edit_clone = user_edit.clone();
        let _g = test_hooks::install(test_hooks::FaultState {
            before_existing_replace_action: Some((
                "default.ttl".into(),
                Box::new(move |parent, leaf| {
                    let target = parent.join(std::ffi::OsStr::from_bytes(leaf.to_bytes()));
                    fs::write(&target, &edit_clone).unwrap();
                }),
            )),
            abort_after_move_out: Some("default.ttl".into()),
            ..Default::default()
        });
        assert!(export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).is_err());
    }
    assert!(!default_path.exists());
    let journal = pending_publication_path(&repo.path().join(".git"), "main").unwrap();
    let pending = fs::read(&journal).unwrap();

    // Model an installed target alongside the captured save. Every retry must still
    // find and report the save until the conflict is resolved.
    let target = run_git_bytes(
        repo.path(),
        &["show", "refs/heads/main:graphs/default.ttl"],
        &[],
    )
    .unwrap();
    fs::write(&default_path, &target).unwrap();
    for _ in 0..2 {
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default())
            .unwrap_err()
            .to_string();
        let (_, preserved) = err.split_once("preserved at ").unwrap();
        assert_eq!(fs::read(preserved).unwrap(), user_edit);
        assert_eq!(fs::read(&default_path).unwrap(), target);
        assert_eq!(fs::read(&journal).unwrap(), pending);
    }

    // A missing destination can be restored without clobbering either file.
    fs::remove_file(&default_path).unwrap();
    {
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(
            !err.to_string().contains("locally deleted"),
            "owned move-out must be restored rather than treated as a local deletion: {err}"
        );
    }
    assert_eq!(
        fs::read(&default_path).unwrap(),
        user_edit,
        "retry must restore the moved-out edited file to its original tracked path"
    );
    assert_eq!(fs::read(&journal).unwrap(), pending);
    fs::write(&default_path, &orig_before_s3).unwrap();
    export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();
    verify_git_tree(repo.path()).unwrap();

    // 3. Genuine local deletion during pending recovery (no move-out file exists) must
    //    still be refused as a local deletion.
    insert_quad("http://example.org/s4");
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            fail_worktree_sync: true,
            ..Default::default()
        });
        assert!(export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).is_err());
    }
    fs::remove_file(&default_path).unwrap();
    let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
    assert!(
        err.to_string().contains("locally deleted"),
        "genuine local deletion without an owned move-out must still refuse, got {err}"
    );
}

#[test]
fn checkout_final_check_verifies_preflight_skipped_targets_and_absences() {
    let db_dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db_dir.path().join("db")).unwrap();
    let insert_quad = |s: &str, g: Option<&str>| {
        ds.transaction(|tx| {
            tx.insert(
                Quad::new(
                    NamedNode::new_unchecked(s),
                    NamedNode::new_unchecked("http://example.org/p"),
                    Literal::from(s),
                    match g {
                        Some(iri) => GraphName::NamedNode(NamedNode::new_unchecked(iri)),
                        None => GraphName::DefaultGraph,
                    },
                )
                .as_ref(),
            )?;
            Ok(())
        })
        .unwrap();
    };

    insert_quad("http://example.org/s1", None);
    insert_quad("http://example.org/k1", Some("http://example.org/keep-me"));
    insert_quad("http://example.org/d1", Some("http://example.org/drop-me"));
    let repo = tempfile::tempdir().unwrap();
    export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();

    let find_graph_rel = |needle: &str| {
        fs::read_dir(repo.path().join(GRAPHS_DIR))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .find(|n| n.contains(needle))
            .map(|n| format!("{GRAPHS_DIR}/{n}"))
            .unwrap()
    };
    let keep_rel = find_graph_rel("keep-me");
    let drop_rel = find_graph_rel("drop-me");
    let orig_keep = fs::read(repo.path().join(&keep_rel)).unwrap();
    let pending_dir = repo
        .path()
        .join(".git")
        .join(DEFAULT_SPARKLES_GIT_SUBDIR)
        .join(DEFAULT_PENDING_SUBDIR);

    // 1. R7-2 (Normal mode): `keep_rel` is unchanged (matches target in preflight and is
    //    omitted from `to_write`). Removing `keep_rel` after preflight while `default.ttl`
    //    is updated must be caught by the final check BEFORE HEAD/index publication.
    insert_quad("http://example.org/s2", None);
    let head_sym_before = git_symbolic_ref_opt(repo.path());
    let index_before = read_index_entries(repo.path()).unwrap();
    let feature_opts = GitExportOptions {
        git_branch: Some("feature".into()),
        mode: GitExportMode::Squash,
        ..Default::default()
    };
    {
        let kr = keep_rel.clone();
        let _g = test_hooks::install(test_hooks::FaultState {
            before_worktree_mutations_action: Some(Box::new(move |repo_dir| {
                fs::remove_file(repo_dir.join(&kr)).unwrap();
            })),
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &feature_opts).unwrap_err();
        assert!(
            err.to_string().contains("refusing index publication"),
            "expected final verification refusal for deleted unchanged target, got {err}"
        );
    }
    assert_eq!(git_symbolic_ref_opt(repo.path()), head_sym_before);
    assert_eq!(read_index_entries(repo.path()).unwrap(), index_before);
    assert!(fs::read_dir(&pending_dir).unwrap().count() > 0);
    // Restore `keep_rel` so pending recovery can now test Case 2.
    fs::write(repo.path().join(&keep_rel), &orig_keep).unwrap();

    // 2. R7-2 (Recovery mode skipped target): `default.ttl` was already written in the
    //    interrupted run above so Recovery preflight skips `default.ttl` as already
    //    matching target, while `keep_rel` also matches target. Deleting `keep_rel` after
    //    Recovery preflight must block HEAD/index publication and keep the pending record.
    {
        let kr = keep_rel.clone();
        let _g = test_hooks::install(test_hooks::FaultState {
            before_worktree_mutations_action: Some(Box::new(move |repo_dir| {
                fs::remove_file(repo_dir.join(&kr)).unwrap();
            })),
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &feature_opts).unwrap_err();
        assert!(
            err.to_string().contains("refusing index publication"),
            "expected final verification refusal for skipped recovery target, got {err}"
        );
    }
    assert_eq!(git_symbolic_ref_opt(repo.path()), head_sym_before);
    assert_eq!(read_index_entries(repo.path()).unwrap(), index_before);
    assert!(fs::read_dir(&pending_dir).unwrap().count() > 0);
    fs::write(repo.path().join(&keep_rel), &orig_keep).unwrap();
    export_branch_to_git(&ds, repo.path(), &feature_opts).unwrap();
    verify_git_tree(repo.path()).unwrap();

    // 3. R7-2 (Recovery mode skipped stale absence): Drop `drop-me` and update `default.ttl`,
    //    abort after first removal so `drop_rel` is already absent when Recovery preflight
    //    runs (and thus omitted from `to_remove`). Recreating `drop_rel` after preflight
    //    must block HEAD/index publication and preserve the pending record.
    ds.update("DROP GRAPH <http://example.org/drop-me>")
        .unwrap();
    insert_quad("http://example.org/s3", None);
    let head_sym_before_rec = git_symbolic_ref_opt(repo.path());
    let drop_opts = GitExportOptions {
        git_branch: Some("feature-drop".into()),
        mode: GitExportMode::Squash,
        ..Default::default()
    };
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            fail_after_first_removal: true,
            ..Default::default()
        });
        assert!(export_branch_to_git(&ds, repo.path(), &drop_opts).is_err());
    }
    assert!(!repo.path().join(&drop_rel).exists());
    let index_before_rec = read_index_entries(repo.path()).unwrap();
    {
        let dr = drop_rel.clone();
        let _g = test_hooks::install(test_hooks::FaultState {
            before_worktree_mutations_action: Some(Box::new(move |repo_dir| {
                fs::write(repo_dir.join(&dr), b"# recreated stale file\n").unwrap();
            })),
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &drop_opts).unwrap_err();
        assert!(
            err.to_string().contains("refusing index publication"),
            "expected final verification refusal for recreated stale path, got {err}"
        );
    }
    assert_eq!(git_symbolic_ref_opt(repo.path()), head_sym_before_rec);
    assert_eq!(read_index_entries(repo.path()).unwrap(), index_before_rec);
    assert!(fs::read_dir(&pending_dir).unwrap().count() > 0);
    fs::remove_file(repo.path().join(&drop_rel)).unwrap();
    #[cfg(unix)]
    {
        let target = repo.path().join(&keep_rel);
        let _g = test_hooks::install(test_hooks::FaultState {
            after_index_open_action: Some(Box::new(move |_| fs::remove_file(target).unwrap())),
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &drop_opts).unwrap_err();
        assert!(
            err.to_string().contains("refusing index publication"),
            "{err}"
        );
        assert_eq!(git_symbolic_ref_opt(repo.path()), head_sym_before_rec);
        assert_eq!(read_index_entries(repo.path()).unwrap(), index_before_rec);
        fs::write(repo.path().join(&keep_rel), &orig_keep).unwrap();
    }
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            fail_before_remove_pending: true,
            ..Default::default()
        });
        assert!(export_branch_to_git(&ds, repo.path(), &drop_opts).is_err());
    }
    assert_eq!(
        git_symbolic_ref_opt(repo.path()).as_deref(),
        Some("refs/heads/feature-drop")
    );
    fs::write(
        repo.path().join(&drop_rel),
        b"recreated after index publication",
    )
    .unwrap();
    let err = export_branch_to_git(&ds, repo.path(), &drop_opts).unwrap_err();
    assert!(err.to_string().contains("removed tracked file"), "{err}");
    assert!(fs::read_dir(&pending_dir).unwrap().count() > 0);
    fs::remove_file(repo.path().join(&drop_rel)).unwrap();
    export_branch_to_git(&ds, repo.path(), &drop_opts).unwrap();
    verify_git_tree(repo.path()).unwrap();
}

#[cfg(unix)]
#[test]
fn checkout_moveout_refuses_collision_without_clobbering_either_file() {
    let db_dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db_dir.path().join("db")).unwrap();
    let insert_quad = |s: &str, g: Option<&str>| {
        ds.transaction(|tx| {
            tx.insert(
                Quad::new(
                    NamedNode::new_unchecked(s),
                    NamedNode::new_unchecked("http://example.org/p"),
                    Literal::from(s),
                    match g {
                        Some(iri) => GraphName::NamedNode(NamedNode::new_unchecked(iri)),
                        None => GraphName::DefaultGraph,
                    },
                )
                .as_ref(),
            )?;
            Ok(())
        })
        .unwrap();
    };

    insert_quad("http://example.org/s1", None);
    insert_quad(
        "http://example.org/drop1",
        Some("http://example.org/drop-me"),
    );
    let repo = tempfile::tempdir().unwrap();
    export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();

    let drop_rel = fs::read_dir(repo.path().join(GRAPHS_DIR))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .find(|n| n.contains("drop-me"))
        .map(|n| format!("{GRAPHS_DIR}/{n}"))
        .unwrap();
    let staging_dir = repo
        .path()
        .join(".git")
        .join(DEFAULT_SPARKLES_GIT_SUBDIR)
        .join(DEFAULT_STAGING_SUBDIR);
    let pending_dir = repo
        .path()
        .join(".git")
        .join(DEFAULT_SPARKLES_GIT_SUBDIR)
        .join(DEFAULT_PENDING_SUBDIR);
    let read_pending_token = |pdir: &Path| -> String {
        let entry = fs::read_dir(pdir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|e| e == "json"))
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&fs::read(entry).unwrap()).unwrap();
        v["index_lock_token"].as_str().unwrap().to_string()
    };

    // 1. R7-4 (Fallback replacement move-out collision after preflight): occupant appears
    //    at deterministic `.sparkles-moveout-*` right before move-out. Both the tracked
    //    file and the occupant must survive completely intact.
    insert_quad("http://example.org/s2", None);
    let default_path = repo.path().join("graphs/default.ttl");
    let orig_default = fs::read(&default_path).unwrap();
    let occupant_bytes = b"# pre-existing occupant at moveout name\n".to_vec();
    let moveout_path_cell = std::sync::Arc::new(std::sync::Mutex::new(PathBuf::new()));
    {
        let pdir = pending_dir.clone();
        let sdir = staging_dir.clone();
        let occ = occupant_bytes.clone();
        let cell = moveout_path_cell.clone();
        let _g = test_hooks::install(test_hooks::FaultState {
            before_existing_replace_action: Some((
                "default.ttl".into(),
                Box::new(move |_parent, _leaf| {
                    let token = read_pending_token(&pdir);
                    let name = replacement_moveout_name(&token, "graphs/default.ttl");
                    let occ_path = sdir.join(name);
                    fs::write(&occ_path, &occ).unwrap();
                    *cell.lock().unwrap() = occ_path;
                }),
            )),
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(
            err.to_string().contains("already exists"),
            "replacement move-out collision must refuse with already exists, got {err}"
        );
    }
    let occ_path = moveout_path_cell.lock().unwrap().clone();
    assert_eq!(
        fs::read(&default_path).unwrap(),
        orig_default,
        "original tracked file must survive move-out collision untouched"
    );
    assert_eq!(
        fs::read(&occ_path).unwrap(),
        occupant_bytes,
        "pre-existing occupant at move-out name must survive untouched"
    );
    // An unrelated occupant remains in place even if the tracked name disappears.
    fs::remove_file(&default_path).unwrap();
    assert!(export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).is_err());
    assert!(!default_path.exists());
    assert_eq!(fs::read(&occ_path).unwrap(), occupant_bytes);
    fs::write(&default_path, &orig_default).unwrap();
    fs::remove_file(&occ_path).unwrap();
    export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();

    // 2. R7-4 / Neon P3-1 (Removal move-out collision after preflight): occupant appears
    //    at deterministic `.sparkles-remove-*` right before removal move-out. Both files
    //    must survive completely intact.
    ds.update("DROP GRAPH <http://example.org/drop-me>")
        .unwrap();
    let drop_full = repo.path().join(&drop_rel);
    let orig_drop = fs::read(&drop_full).unwrap();
    let remove_occ_bytes = orig_drop.clone();
    let remove_path_cell = std::sync::Arc::new(std::sync::Mutex::new(PathBuf::new()));
    {
        let pdir = pending_dir.clone();
        let sdir = staging_dir.clone();
        let dr = drop_rel.clone();
        let occ = remove_occ_bytes.clone();
        let cell = remove_path_cell.clone();
        let _g = test_hooks::install(test_hooks::FaultState {
            before_removal_move_action: Some((
                String::new(),
                Box::new(move |_parent, _leaf| {
                    let token = read_pending_token(&pdir);
                    let name = removal_moveout_name(&token, &dr);
                    let occ_path = sdir.join(name);
                    fs::write(&occ_path, &occ).unwrap();
                    *cell.lock().unwrap() = occ_path;
                }),
            )),
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(
            err.to_string().contains("already exists"),
            "removal move-out collision must refuse with already exists, got {err}"
        );
    }
    let rem_occ_path = remove_path_cell.lock().unwrap().clone();
    assert_eq!(
        fs::read(&drop_full).unwrap(),
        orig_drop,
        "original tracked file slated for removal must survive collision untouched"
    );
    assert_eq!(
        fs::read(&rem_occ_path).unwrap(),
        remove_occ_bytes,
        "pre-existing occupant at removal move-out name must survive untouched"
    );
    // Matching bytes establish content, never ownership.
    assert!(export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).is_err());
    assert_eq!(fs::read(&drop_full).unwrap(), orig_drop);
    assert_eq!(fs::read(&rem_occ_path).unwrap(), remove_occ_bytes);
    fs::remove_file(&rem_occ_path).unwrap();
    export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();
    // Even a collision inside a freshly issued slot revokes that attempt's claim.
    // Recovery completes with the unexpected occupant still at its original name.
    insert_quad("http://example.org/s3", None);
    let foreign = std::sync::Arc::new(std::sync::Mutex::new(PathBuf::new()));
    {
        let observed = foreign.clone();
        let _g = test_hooks::install(test_hooks::FaultState {
            before_slot_capture_action: Some(Box::new(move |path| {
                fs::write(path, b"foreign slot occupant").unwrap();
                *observed.lock().unwrap() = path.to_owned();
            })),
            ..Default::default()
        });
        assert!(export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).is_err());
    }
    export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();
    assert_eq!(
        fs::read(foreign.lock().unwrap().as_path()).unwrap(),
        b"foreign slot occupant"
    );
    verify_git_tree(repo.path()).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn displaced_edits_during_directory_sync_survive_replacement_and_removal() {
    let root = tempfile::tempdir().unwrap();
    let staging_path = root.path().join("stage");
    fs::create_dir(&staging_path).unwrap();
    let parent = dirfd::VerifiedDir::open_root(root.path()).unwrap();
    let staging = dirfd::VerifiedDir::open_root(&staging_path).unwrap();
    let expected = ExpectedFileContent {
        mode: "100644".into(),
        len: 3,
        sha256: sha256_hex(b"old"),
    };
    for remove in [false, true] {
        fs::write(root.path().join("leaf"), b"old").unwrap();
        let _g = test_hooks::install(test_hooks::FaultState {
            after_displaced_parent_sync_action: Some(Box::new(|displaced| {
                fs::write(displaced, b"edited").unwrap()
            })),
            ..Default::default()
        });
        let result = if remove {
            unix_worktree::remove_verified_preserving_concurrent_edits_at(
                unix_worktree::RemoveEntryAt {
                    parent: &parent,
                    leaf: c"leaf",
                    staging_dir: &staging,
                    rel: "leaf",
                    expected: &expected,
                    lock_token: "token",
                    mode: SyncMode::Normal,
                    check_filemode: true,
                },
            )
            .map(|_| ())
        } else {
            let staged = staging
                .create_staged_file("test-", "100644", &mut b"new".as_slice())
                .unwrap();
            unix_worktree::replace_existing_preserving_concurrent_edits_at(
                staged,
                unix_worktree::ReplaceEntryAt {
                    parent: &parent,
                    leaf: c"leaf",
                    staging_dir: &staging,
                    rel: "leaf",
                    target_mode: "100644",
                    old: &expected,
                    recovery_target: None,
                    lock_token: "token",
                    check_filemode: true,
                },
            )
        };
        let err = result.unwrap_err().to_string();
        if remove {
            assert_eq!(fs::read(root.path().join("leaf")).unwrap(), b"edited");
        } else {
            let (_, preserved) = err.split_once("preserved at ").unwrap();
            assert_eq!(fs::read(preserved).unwrap(), b"edited");
            assert_eq!(fs::read(root.path().join("leaf")).unwrap(), b"new");
            let receipt =
                std::ffi::CString::new(replacement_moveout_name("token", "leaf")).unwrap();
            let slot = moveout::Slot::recover(&staging, &receipt).unwrap().unwrap();
            assert_eq!(slot.dir.child_display(moveout::ENTRY), Path::new(preserved));
        }
    }
}

#[cfg(unix)]
#[test]
fn a_byte_identical_copy_of_a_moveout_receipt_cannot_claim_its_directory() {
    let root = tempfile::tempdir().unwrap();
    let base = dirfd::VerifiedDir::open_root(root.path()).unwrap();
    let slot = moveout::Slot::create(&base, c"claim").unwrap();
    let displaced = slot.dir.child_display(moveout::ENTRY);
    fs::write(&displaced, b"original").unwrap();
    let receipt = root.path().join("claim");
    fs::rename(&receipt, root.path().join("original-receipt")).unwrap();
    fs::copy(root.path().join("original-receipt"), &receipt).unwrap();
    assert!(moveout::Slot::recover(&base, c"claim").is_err());
    assert_eq!(fs::read(&displaced).unwrap(), b"original");
    assert!(receipt.is_file());
}

#[cfg(unix)]
#[test]
fn checkout_moveout_checks_sync_errors_and_syncs_parent_before_backup_unlink() {
    let db_dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(db_dir.path().join("db")).unwrap();
    let insert_quad = |s: &str| {
        ds.transaction(|tx| {
            tx.insert(
                Quad::new(
                    NamedNode::new_unchecked(s),
                    NamedNode::new_unchecked("http://example.org/p"),
                    Literal::from(s),
                    GraphName::DefaultGraph,
                )
                .as_ref(),
            )?;
            Ok(())
        })
        .unwrap();
    };

    insert_quad("http://example.org/s1");
    let repo = tempfile::tempdir().unwrap();
    export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();

    let manifest_path = repo.path().join(".sparkles-git/manifest.json");
    let orig_manifest = fs::read(&manifest_path).unwrap();
    let default_path = repo.path().join("graphs/default.ttl");
    let orig_default = fs::read(&default_path).unwrap();
    let staging_dir = repo
        .path()
        .join(".git")
        .join(DEFAULT_SPARKLES_GIT_SUBDIR)
        .join(DEFAULT_STAGING_SUBDIR);

    // 1. R7-5: Move-out directory sync error must NOT be ignored; export must fail and
    //    restore the tracked file intact.
    insert_quad("http://example.org/s2");
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            disable_moveout_rename: true,
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(
            matches!(err, GitError::Io { source, .. } if source.kind() == io::ErrorKind::Unsupported)
        );
        assert_eq!(fs::read(&manifest_path).unwrap(), orig_manifest);
        assert_eq!(fs::read(&default_path).unwrap(), orig_default);
    }
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            fail_moveout_sync: true,
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(
            err.to_string().contains("move-out directory sync failure"),
            "move-out sync failure must propagate, got {err}"
        );
    }
    assert_eq!(
        fs::read(&manifest_path).unwrap(),
        orig_manifest,
        "failed move-out sync must restore manifest.json intact"
    );
    assert_eq!(
        fs::read(&default_path).unwrap(),
        orig_default,
        "failed move-out sync must leave default.ttl intact"
    );

    // 2. R7-5: Post-install `parent.sync()` failure must abort BEFORE backup unlink, so
    //    the private backup (for `.sparkles-git/manifest.json`, the first replaced
    //    entry in sorted `to_write` order) remains on disk and retry reconciles cleanly.
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            fail_install_parent_sync: true,
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(
            err.to_string().contains("post-install parent sync failure"),
            "post-install parent sync failure must propagate, got {err}"
        );
    }
    let backups: Vec<_> = fs::read_dir(&staging_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".sparkles-moveout-"))
        .collect();
    assert_eq!(
        backups.len(),
        1,
        "backup must NOT be unlinked before parent.sync() succeeds; found {backups:?}"
    );
    let receipt = staging_dir.join(&backups[0]);
    let bytes = fs::read(&receipt).unwrap();
    let nonce = Uuid::from_slice(&bytes[..16]).unwrap();
    let backup = staging_dir.join(format!(".sparkles-slot-{nonce}/entry"));
    assert_eq!(
        fs::read(&backup).unwrap(),
        orig_manifest,
        "retained backup must still hold the intact pre-replacement bytes"
    );

    let journal = pending_publication_path(&repo.path().join(".git"), "main").unwrap();
    let journal_bytes = fs::read(&journal).unwrap();
    {
        let _g = test_hooks::install(test_hooks::FaultState {
            fail_install_parent_sync: true,
            ..Default::default()
        });
        let err = export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap_err();
        assert!(err.to_string().contains("post-install parent sync failure"));
    }
    assert_eq!(fs::read(&backup).unwrap(), orig_manifest);
    assert_eq!(fs::read(&receipt).unwrap(), bytes);
    assert_eq!(fs::read(&journal).unwrap(), journal_bytes);

    // Clean retry reconciles the retained backup and completes checkout.
    export_branch_to_git(&ds, repo.path(), &GitExportOptions::default()).unwrap();
    let remaining_backups: Vec<_> = fs::read_dir(&staging_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".sparkles-moveout-"))
        .collect();
    assert!(
        remaining_backups.is_empty(),
        "recovery must clean up retained backup after verified install"
    );
    verify_git_tree(repo.path()).unwrap();
}
