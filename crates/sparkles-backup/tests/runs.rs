mod common;
use common::{closed_source, make_db, memory_repo};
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
        assert_eq!(out.join("models.json").exists(), server);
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
