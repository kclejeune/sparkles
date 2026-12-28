mod common;
use common::{Reports, closed_source, make_db, memory_repo};
use object_store::ObjectStoreExt;
use sparkles_backup::{
    CopyOptions, CreateOptions, GcOptions, RestoreOptions, Source, VerifyLevel, VerifyOptions,
    VerifyStatus, layout,
};
use sparkles_core::store::Store;
use std::fs;

fn member(dir: &std::path::Path, name: &str) -> (Source, CreateOptions) {
    let db = dir.join(name);
    make_db(&db);
    (
        closed_source(&db),
        CreateOptions {
            dataset_name: name.into(),
            ..Default::default()
        },
    )
}

#[tokio::test]
async fn runs_round_trip_through_copy_gc_and_verification() {
    for server in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (repo, _) = memory_repo().await;
        fs::write(root.join("models.json"), br#"{"format":1,"providers":{}}"#).unwrap();
        fs::create_dir(root.join("auth")).unwrap();
        fs::write(root.join("auth/tokens.json"), b"{}").unwrap();
        fs::write(root.join("auth/sessions.json"), b"excluded").unwrap();
        fs::write(root.join("secrets.key"), b"excluded").unwrap();
        fs::create_dir(root.join("secrets")).unwrap();
        fs::write(root.join("secrets/plain"), b"excluded").unwrap();
        let sealer = sparkles_backup::SecretSealer::from_key(
            sparkles_backup::SecretSealer::generate_key().unwrap(),
        );
        fs::write(
            root.join("secrets/sealed"),
            sealer.seal("sealed", b"value").unwrap(),
        )
        .unwrap();
        let input = vec![member(root, "one"), member(root, "two")];
        let opts = CreateOptions {
            name: "nightly".into(),
            ..Default::default()
        };
        repo.create_run(input, server.then_some(root), &opts)
            .await
            .unwrap();
        let m = repo.manifest("nightly").await.unwrap();
        assert_eq!(m.members.len(), 2);
        let (copy, _) = memory_repo().await;
        // Retire the first copy so both the server envelope and the members
        // must describe the destination's new physical addresses.
        repo.copy_to(&copy, &CopyOptions::default()).await.unwrap();
        assert!(copy.delete("nightly").await.unwrap());
        copy.gc(&GcOptions {
            grace: std::time::Duration::ZERO,
            ..Default::default()
        })
        .await
        .unwrap();
        for _ in 0..2 {
            repo.copy_to(&copy, &CopyOptions::default()).await.unwrap();
        }
        let gc = copy
            .gc(&GcOptions {
                grace: std::time::Duration::ZERO,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(gc.deleted, 0);
        let report = copy
            .verify(
                &[],
                &VerifyOptions {
                    level: VerifyLevel::Restore,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(report.status, VerifyStatus::Ok, "{report:?}");
        let out = root.join("out");
        copy.restore_run("nightly", &out, &RestoreOptions::default())
            .await
            .unwrap();
        if server {
            let sealed = fs::read(out.join("secrets/sealed")).unwrap();
            assert_eq!(sealer.open("sealed", &sealed).unwrap().as_slice(), b"value");
        }
        assert!(!out.join("models.json").exists());
        assert_eq!(out.join("restore-paused/models.json").exists(), server);
        assert_eq!(out.join("auth/tokens.json").exists(), server);
        for path in ["secrets.key", "auth/sessions.json", "secrets/plain"] {
            assert!(!out.join(path).exists());
        }
        for ds in &m.members {
            let db = Store::open(
                &out.join("databases").join(&ds.dataset.name),
                Default::default(),
            )
            .unwrap();
            assert_eq!(db.dataset_id(), ds.dataset.id);
            assert_eq!(db.head_commit().seq, ds.commit.seq);
        }
        assert!(
            copy.restore_run("nightly", &out, &RestoreOptions::default())
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn failed_runs_never_publish_partial_results() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let (repo, store) = memory_repo().await;
    let opts = CreateOptions {
        name: "run".into(),
        ..Default::default()
    };
    let mut invalid = vec![member(root, "a"), member(root, "b")];
    invalid[1].1.dataset_name = "a".into();
    assert!(repo.create_run(invalid, None, &opts).await.is_err());
    assert!(repo.list(&Default::default()).await.unwrap().is_empty());
    // Force a short read after the first member has uploaded its blobs.
    let mut short = vec![member(root, "first"), member(root, "second")];
    short[1].0.files[0].len += 1;
    assert!(repo.create_run(short, None, &opts).await.is_err());
    assert!(repo.list(&Default::default()).await.unwrap().is_empty());
    assert!(repo.locks().await.unwrap().is_empty());
    let gc = repo
        .gc(&GcOptions {
            grace: std::time::Duration::ZERO,
            dry_run: false,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(gc.deleted > 0);
    let input = vec![member(root, "one"), member(root, "two")];
    repo.create_run(input, None, &opts).await.unwrap();
    let original = repo.manifest("run").await.unwrap();
    for case in 0..5 {
        let mut m = original.clone();
        match case {
            0 => m.format = 45,
            1 => m.members[1].format = 45,
            2 => m.members[1].dataset.name = "../escape".into(),
            3 => m.members[1].requires.push("unknown/3".into()),
            _ => m.members[1].files[0].sha256 = "0".repeat(64),
        }
        store
            .put(
                &layout::manifest_key("run"),
                serde_json::to_vec(&m).unwrap().into(),
            )
            .await
            .unwrap();
        let out = root.join("out");
        assert!(
            repo.restore_run("run", &out, &RestoreOptions::default())
                .await
                .is_err()
        );
        assert!(!out.exists());
        assert!(!root.join("escape").exists());
        assert!(fs::read_dir(root).unwrap().all(|p| {
            !p.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".restore-")
        }));
        assert!(repo.locks().await.unwrap().is_empty());
    }
}

#[cfg(feature = "encryption")]
#[tokio::test]
async fn encrypted_runs_keep_server_files_and_members_in_the_same_epoch() {
    use sparkles_backup::{
        OpenEnv, RepoConfig, Repository,
        crypto::{EncryptionOptions, LocalKey, LocalKeySource},
    };
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let dir = root.join("encrypted");
    let cfg = RepoConfig::from_url("archive", &format!("file://{}", dir.display())).unwrap();
    let keys = EncryptionOptions {
        keys: vec![LocalKey::new("online", LocalKeySource::File, [42; 32]).unwrap()],
        single_key_ok: true,
        ..Default::default()
    };
    let encrypted = Repository::open_encrypted(&cfg, &OpenEnv::default(), &keys)
        .await
        .unwrap();
    let options = CreateOptions {
        name: "server".into(),
        ..Default::default()
    };
    let settings = br#"{"format":1,"providers":{}}"#;
    fs::write(root.join("models.json"), settings).unwrap();
    encrypted
        .create_run(
            vec![member(root, "alpha"), member(root, "beta")],
            Some(root),
            &options,
        )
        .await
        .unwrap();
    let m = encrypted.manifest("server").await.unwrap();
    assert!(m.encryption.is_some());
    assert!(
        m.members
            .iter()
            .all(|member| member.encryption == m.encryption)
    );
    let (plain, _) = memory_repo().await;
    assert!(
        encrypted
            .copy_to(&plain, &CopyOptions::default())
            .await
            .is_err()
    );
    assert!(plain.list(&Default::default()).await.unwrap().is_empty());
    encrypted
        .copy_to(
            &plain,
            &CopyOptions {
                allow_plaintext_destination: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    for (repo, dest) in [(&encrypted, "recovered"), (&plain, "exported")] {
        let out = root.join(dest);
        repo.restore_run("server", &out, &RestoreOptions::default())
            .await
            .unwrap();
        assert!(!out.join("models.json").exists());
        assert_eq!(
            fs::read(out.join("restore-paused/models.json")).unwrap(),
            settings
        );
        assert_eq!(fs::read_dir(out.join("databases")).unwrap().count(), 2);
    }
}

#[tokio::test]
async fn server_restore_pauses_external_work_and_preserves_configuration() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let (repo, _) = memory_repo().await;
    fs::create_dir(root.join("backup")).unwrap();
    let configs = [
        (
            "backup/policies.json",
            r#"{"format":1,"policies":[{"name":"daily","enabled":true,"repository":"live"}]}"#,
        ),
        (
            "backup/repositories.json",
            r#"{"format":1,"repositories":[{"name":"live","type":"fs","path":"/live"}]}"#,
        ),
        (
            "backup/repositories.json.live.storage.json",
            r#"{"format":1,"options":{"contentDefinedChunking":true}}"#,
        ),
        (
            "notifications.json",
            r#"{"format":1,"enabled":true,"channels":{},"routes":[]}"#,
        ),
        (
            "watches.json",
            r#"{"format":1,"watches":[{"name":"outbound"}],"cursors":{}}"#,
        ),
        (
            "connections.json",
            r#"{"format":1,"connections":{"remote":{}}}"#,
        ),
    ];
    for (path, body) in configs {
        fs::write(root.join(path), body).unwrap();
    }
    repo.create_run(
        vec![member(root, "wiki")],
        Some(root),
        &CreateOptions {
            name: "server".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let out = root.join("out");
    repo.restore_run("server", &out, &RestoreOptions::default())
        .await
        .unwrap();
    for (path, body) in configs {
        assert!(!out.join(path).exists(), "{path} is active");
        assert_eq!(
            fs::read_to_string(out.join("restore-paused").join(path)).unwrap(),
            body
        );
    }
}

/// Each member of a run, and each backup that a verification restores, takes its own part
/// of the progress.
#[tokio::test]
async fn progress_rises_through_the_members_of_a_run() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let (repo, _) = memory_repo().await;
    fs::write(root.join("models.json"), br#"{"format":1,"providers":{}}"#).unwrap();
    let input = vec![member(root, "one"), member(root, "two")];
    let reports = Reports::default();
    let opts = CreateOptions {
        name: "nightly".into(),
        ctl: reports.ctl(),
        ..Default::default()
    };
    repo.create_run(input, Some(root), &opts).await.unwrap();
    let messages = reports.rising();
    let own = "uploading server files · ";
    assert!(messages.iter().any(|m| m.starts_with(own)), "{messages:?}");

    let restore = RestoreOptions {
        ctl: reports.ctl(),
        ..Default::default()
    };
    repo.restore_run("nightly", &root.join("out"), &restore)
        .await
        .unwrap();
    assert_eq!(reports.rising().last().unwrap(), "restored");

    let verify = VerifyOptions {
        level: VerifyLevel::Restore,
        ctl: reports.ctl(),
        ..Default::default()
    };
    let report = repo.verify(&[], &verify).await.unwrap();
    assert_eq!(report.status, VerifyStatus::Ok, "{report:?}");
    let messages = reports.rising();
    assert!(messages.iter().any(|m| m == "restoring nightly"));
    assert_eq!(messages.last().unwrap(), "verified");
}
