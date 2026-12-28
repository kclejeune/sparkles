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

const NEW_CONFIGS: [&str; 14] = [
    "rdfs.json",
    "rdfs-schema.nt",
    "query-reasoning.json",
    "assistant.json",
    "temporal.json",
    "paths.json",
    "forms.json",
    "ontology-imports.json",
    "ingest.json",
    "backup.json",
    "git-sync.json",
    "graphrag.json",
    "memory.json",
    "ontology-classify.json",
];

#[tokio::test]
async fn dataset_config_is_member_scoped_and_restored_before_publication() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = root.join("db");
    make_db(&source);
    assert_eq!(
        sparkles_core::replication::registry::dataset_configs().count(),
        NEW_CONFIGS.len()
    );
    for name in NEW_CONFIGS {
        let value = match name {
            "rdfs.json" => r#"{"rdfsFormat":1}"#,
            "rdfs-schema.nt" => {
                "<urn:A> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:B> .\n"
            }
            "query-reasoning.json" => r#"{"queryReasoningFormat":2,"default":"auto"}"#,
            "ingest.json" => r#"{"format":1,"keepText":false}"#,
            "git-sync.json" => r#"{"formatVersion":1}"#, // Omitted remotes default to an empty map.
            _ => r#"{"format":1}"#,
        };
        fs::write(source.join(name), value).unwrap();
    }
    {
        let db = Store::open(&source, Default::default()).unwrap();
        let seed = db.replication_capture("seed").unwrap();
        assert!(NEW_CONFIGS.iter().all(|name| seed.file(name).is_none()));
    }
    let (repo, store) = memory_repo().await;
    let opts = CreateOptions {
        name: "single".into(),
        dataset_name: "db".into(),
        ..Default::default()
    };
    repo.create(closed_source(&source), &opts).await.unwrap();
    let run = CreateOptions {
        name: "server".into(),
        ..Default::default()
    };
    repo.create_run(
        vec![
            (closed_source(&source), opts.clone()),
            member(root, "plain"),
        ],
        Some(root),
        &run,
    )
    .await
    .unwrap();
    let manifest = repo.manifest("server").await.unwrap();
    let gated = |m: &sparkles_backup::Manifest| m.requires.iter().any(|r| r == "dataset-config/1");
    assert!(!gated(&manifest));
    assert!(gated(&manifest.members[0]));
    assert!(!gated(&manifest.members[1]));
    let volume = root.join("volume");
    fs::create_dir_all(volume.join("lost+found")).unwrap();
    fs::write(volume.join("lost+found/untouched"), "ok").unwrap();
    let catalog = volume.join("catalog");
    let report = repo
        .restore_run_report("server", &catalog, &Default::default())
        .await
        .unwrap();
    assert_eq!(report.quarantined.len(), 4);
    let stage = volume.join(".stage");
    let single = repo
        .restore("single", &stage, &Default::default())
        .await
        .unwrap();
    assert_eq!(single.quarantined.len(), 4);
    let target = volume.join("dataset");
    sparkles_backup::restore::swap_dir(&target, &stage, false).unwrap();
    assert!(!stage.exists());
    assert_eq!(
        fs::read_to_string(volume.join("lost+found/untouched")).unwrap(),
        "ok"
    );
    for dir in [catalog.join("databases/db"), target] {
        let receipt: sparkles_backup::RestoreRecord =
            serde_json::from_slice(&fs::read(dir.join("restore.json")).unwrap()).unwrap();
        assert_eq!(receipt.quarantined, single.quarantined);
        for (i, name) in NEW_CONFIGS.iter().enumerate() {
            let paused = dir.join("restore-paused").join(name);
            assert_eq!(paused.exists(), i >= 10, "{name}");
            assert_eq!(dir.join(name).exists(), i < 10, "{name}");
            assert_eq!(
                fs::read(if i >= 10 { paused } else { dir.join(name) }).unwrap(),
                fs::read(source.join(name)).unwrap()
            );
        }
    }
    for case in 0..4 {
        let mut broken = manifest.clone();
        match case {
            0 => broken.members[0]
                .requires
                .retain(|r| r != "dataset-config/1"),
            1 => broken.members[1].requires.push("dataset-config/1".into()),
            2 => broken.members[0].requires.push("dataset-config/2".into()),
            _ => broken.members[0]
                .files
                .retain(|f| f.path != "rdfs-schema.nt"),
        }
        store
            .put(
                &layout::manifest_key("server"),
                serde_json::to_vec(&broken).unwrap().into(),
            )
            .await
            .unwrap();
        let out = volume.join("bad");
        let error = repo
            .restore_run("server", &out, &Default::default())
            .await
            .unwrap_err();
        if case == 2 {
            assert_eq!(error.code(), sparkles_backup::Code::IncompatibleFormat);
        }
        assert!(!out.exists());
        assert!(fs::read_dir(&volume).unwrap().all(|p| {
            !p.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".restore-")
        }));
    }
}

#[tokio::test]
async fn provenance_is_checked_redacted_and_never_installed() {
    use sparkles_backup::{ConfigSnapshot, RunConfig, SecretSealer};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let (repo, store) = memory_repo().await;
    let opts = CreateOptions {
        name: "dr".into(),
        ..Default::default()
    };
    fs::create_dir(root.join("secrets")).unwrap();
    fs::create_dir(root.join("auth")).unwrap();
    fs::write(root.join("auth/users.json"), "excluded").unwrap();
    fs::write(root.join("settings.json"), "excluded").unwrap();
    let uri = "https://username:rawpassword@example.org/api?token=private";
    fs::write(
        root.join("connections.json"),
        serde_json::json!({"format":1,"url":uri}).to_string(),
    )
    .unwrap();
    let keys = [
        SecretSealer::from_key(SecretSealer::generate_key().unwrap()),
        SecretSealer::from_key(SecretSealer::generate_key().unwrap()),
    ];
    for (i, key) in keys.iter().enumerate() {
        let name = format!("secretname{i}");
        fs::write(
            root.join("secrets").join(&name),
            key.seal(&name, uri.as_bytes()).unwrap(),
        )
        .unwrap();
    }
    let snapshot = ConfigSnapshot {
        generation: 42,
        read_only: true,
        auth_enabled: true,
        ..Default::default()
    };
    repo.create_run_with_config(vec![], Some(root), &opts, || RunConfig {
        effective: Some(snapshot.clone()),
        sealers: keys.to_vec(),
    })
    .await
    .unwrap();
    let m = repo.manifest("dr").await.unwrap();
    assert!(m.requires.iter().any(|f| f == "config-provenance/1"));
    assert!(
        !m.files
            .iter()
            .any(|f| matches!(f.path.as_str(), "settings.json" | "auth/users.json"))
    );
    let inspected = repo
        .config_provenance(&m, &Default::default())
        .await
        .unwrap()
        .unwrap();
    let projected = serde_json::to_string(&inspected).unwrap();
    for forbidden in [
        "secretname",
        "rawpassword",
        "username",
        "token",
        "private",
        "example.org",
    ] {
        assert!(!projected.contains(forbidden));
    }
    for key in keys {
        assert!(projected.contains(&key.fingerprint()));
    }
    assert!(
        !inspected
            .checklist(Some(&snapshot))
            .join(" ")
            .contains("differs")
    );
    let out = root.join("catalog");
    let report = repo
        .restore_run_report("dr", &out, &Default::default())
        .await
        .unwrap();
    let checklist = report
        .provenance
        .unwrap()
        .checklist(Some(&Default::default()))
        .join(" ");
    assert!(checklist.contains("Warning") && checklist.contains("differs"));
    assert!(!out.join("config-provenance.json").exists());
    assert!(!out.join("restore-paused/config-provenance.json").exists());
    assert!(out.join("config.json").exists());
    // An intact run from another platform remains restorable. Simulate its
    // writer by updating both file and blob checksums.
    let mut foreign = m.clone();
    let mut doc = serde_json::to_value(&inspected).unwrap();
    doc["environment"] = "0".repeat(64).into();
    let bytes = serde_json::to_vec(&doc).unwrap();
    let blob = sparkles_backup::blob::encode(&bytes, false);
    store
        .put(&layout::blob_key(&blob.id), blob.bytes.into())
        .await
        .unwrap();
    let f = foreign
        .files
        .iter_mut()
        .find(|f| f.path == "config-provenance.json")
        .unwrap();
    f.sha256.clone_from(&blob.id);
    f.size = bytes.len() as u64;
    f.blobs = vec![sparkles_backup::BlobRef {
        id: blob.id,
        size: f.size,
    }];
    store
        .put(
            &layout::manifest_key("dr"),
            serde_json::to_vec(&foreign).unwrap().into(),
        )
        .await
        .unwrap();
    let recovered = repo
        .restore_run_report("dr", &root.join("foreign"), &Default::default())
        .await
        .unwrap();
    assert!(
        recovered
            .provenance
            .unwrap()
            .checklist(None)
            .join(" ")
            .contains("differs")
    );

    for case in 0..5 {
        let mut edited = m.clone();
        match case {
            0 => edited.requires.clear(),
            1 => edited.requires.push("config-provenance/2".into()),
            2 => edited.files.retain(|f| f.path != "config-provenance.json"),
            3 => {
                edited
                    .files
                    .iter_mut()
                    .find(|f| f.path == "config-provenance.json")
                    .unwrap()
                    .sha256 = "0".repeat(64)
            }
            _ => {
                edited.requires.clear();
                edited.files.retain(|f| f.path != "config-provenance.json");
            }
        }
        store
            .put(
                &layout::manifest_key("dr"),
                serde_json::to_vec(&edited).unwrap().into(),
            )
            .await
            .unwrap();
        let target = root.join("legacy");
        let result = repo
            .restore_run_report("dr", &target, &Default::default())
            .await;
        if case == 4 {
            assert!(result.unwrap().provenance.is_none());
        } else {
            assert!(result.is_err());
            assert!(!target.exists());
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn links_in_config_and_restore_paths_are_refused() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let db = root.join("db");
    make_db(&db);
    let (repo, _) = memory_repo().await;
    let opts = CreateOptions {
        name: "dr".into(),
        ..Default::default()
    };
    fs::write(root.join("external"), "{}").unwrap();
    symlink(root.join("external"), db.join("memory.json")).unwrap();
    assert!(Source::from_closed_dir(&db).is_err());
    fs::remove_file(db.join("memory.json")).unwrap();
    fs::create_dir(root.join("external-dir")).unwrap();
    symlink(root.join("external-dir"), root.join("backup")).unwrap();
    assert!(repo.create_run(vec![], Some(root), &opts).await.is_err());
    fs::remove_file(root.join("backup")).unwrap();
    symlink(root.join("external"), root.join("models.json")).unwrap();
    assert!(repo.create_run(vec![], Some(root), &opts).await.is_err());
    fs::remove_file(root.join("models.json")).unwrap();
    repo.create_run(vec![], Some(root), &opts).await.unwrap();
    symlink(root.join("external-dir"), root.join("linked")).unwrap();
    assert!(
        repo.restore_run("dr", &root.join("linked/catalog"), &Default::default())
            .await
            .is_err()
    );
    repo.create(
        closed_source(&db),
        &CreateOptions {
            name: "single".into(),
            dataset_name: "db".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(
        repo.restore("single", &root.join("linked/db"), &Default::default())
            .await
            .is_err()
    );
    assert_eq!(fs::read_dir(root.join("external-dir")).unwrap().count(), 0);
}

#[tokio::test]
async fn live_capture_requires_stable_keys_and_complete_fingerprints() {
    use sparkles_backup::{Code, ConfigSnapshot, RunConfig, SecretSealer};
    use std::cell::Cell;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (repo, _) = memory_repo().await;
    let opts = CreateOptions {
        name: "keys".into(),
        ..Default::default()
    };
    let key = SecretSealer::from_key(SecretSealer::generate_key().unwrap());
    let other = SecretSealer::from_key(SecretSealer::generate_key().unwrap());
    fs::create_dir(root.join("secrets")).unwrap();
    fs::write(
        root.join("secrets/value"),
        key.seal("value", b"private").unwrap(),
    )
    .unwrap();
    let live = |sealers| RunConfig {
        effective: Some(ConfigSnapshot::default()),
        sealers,
    };
    for (first, second, changed) in [
        (vec![], vec![key.clone()], true),
        (vec![key.clone()], vec![other.clone()], true),
        (vec![key.clone(), other.clone()], vec![key.clone()], true),
        (vec![], vec![], false),
        (vec![other.clone()], vec![other.clone()], false),
    ] {
        let called = Cell::new(false);
        let err = repo
            .create_run_with_config(vec![], Some(root), &opts, || {
                live(if called.replace(true) {
                    second.clone()
                } else {
                    first.clone()
                })
            })
            .await
            .unwrap_err();
        assert_eq!(err.code(), Code::InvalidRequest);
        assert_eq!(err.message().contains("changed"), changed, "{err}");
        assert!(repo.manifest("keys").await.is_err());
    }
    // The ordering of an unchanged set does not change which keys decrypt this run.
    let called = Cell::new(false);
    repo.create_run_with_config(vec![], Some(root), &opts, || {
        let mut keys = vec![key.clone(), other.clone()];
        if called.replace(true) {
            keys.reverse();
        }
        live(keys)
    })
    .await
    .unwrap();
    let inspect = async |name: &str| {
        let m = repo.manifest(name).await.unwrap();
        let p = repo
            .config_provenance(&m, &Default::default())
            .await
            .unwrap()
            .unwrap();
        serde_json::to_value(p).unwrap()
    };
    assert_eq!(
        inspect("keys").await["requiredKeyFingerprints"],
        serde_json::json!([key.fingerprint()])
    );
    repo.create_run(
        vec![],
        Some(root),
        &CreateOptions {
            name: "offline".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(inspect("offline").await["requiredKeyFingerprints"].is_null());
}

#[tokio::test]
async fn git_sync_bounds_and_explicit_version_apply_to_capture_and_restore() {
    use sparkles_core::formats::GIT_SYNC_MAX_BYTES;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("source");
    make_db(&db);
    let path = db.join("git-sync.json");
    let (repo, store) = memory_repo().await;
    let opts = CreateOptions {
        name: "git".into(),
        dataset_name: "source".into(),
        ..Default::default()
    };
    let valid = br#"{"formatVersion":1,"remotes":{}}"#;
    let mut padded = valid.to_vec();
    padded.resize(GIT_SYNC_MAX_BYTES, b' ');
    fs::write(&path, &padded).unwrap();
    repo.create(closed_source(&db), &opts).await.unwrap();
    let out = dir.path().join("good");
    repo.restore("git", &out, &Default::default())
        .await
        .unwrap();
    assert_eq!(
        fs::read(out.join("restore-paused/git-sync.json")).unwrap(),
        padded
    );
    let manifest = repo.manifest("git").await.unwrap();
    padded.push(b' ');
    for bytes in [
        b"{}".to_vec(),
        br#"{"remotes":{}}"#.to_vec(),
        br#"{"formatVersion":null}"#.to_vec(),
        br#"{"formatVersion":"1"}"#.to_vec(),
        br#"{"formatVersion":1,"remotes":[]}"#.to_vec(),
        br#"{"formatVersion":2}"#.to_vec(),
        padded,
    ] {
        fs::write(&path, &bytes).unwrap();
        assert!(Source::from_closed_dir(&db).is_err());
        fs::remove_file(&path).unwrap();
        let bad = CreateOptions {
            name: "override".into(),
            extra: vec![("git-sync.json".into(), bytes.clone())],
            ..opts.clone()
        };
        assert!(repo.create(closed_source(&db), &bad).await.is_err());
        // A writer can supply a matching checksum for invalid settings.
        let mut edited = manifest.clone();
        let f = edited
            .files
            .iter_mut()
            .find(|f| f.path == "git-sync.json")
            .unwrap();
        let blob = sparkles_backup::blob::encode(&bytes, false);
        store
            .put(&layout::blob_key(&blob.id), blob.bytes.into())
            .await
            .unwrap();
        f.sha256.clone_from(&blob.id);
        f.size = bytes.len() as u64;
        f.blobs = vec![sparkles_backup::BlobRef {
            id: blob.id,
            size: f.size,
        }];
        store
            .put(
                &layout::manifest_key("git"),
                serde_json::to_vec(&edited).unwrap().into(),
            )
            .await
            .unwrap();
        let target = dir.path().join("bad");
        let err = repo
            .restore("git", &target, &Default::default())
            .await
            .unwrap_err();
        assert!(err.message().contains("git-sync.json"), "{err}");
        assert!(!target.exists());
    }
}
