#![cfg(feature = "s3")]

mod common;

use common::*;
use sparkles_backup::{
    Code, CopyOptions, Ctl, FileKind, GcOptions, ObjectLock, ObjectLockMode, RestoreOptions,
    StorageClass, layout,
};
use sparkles_core::outbound::{OutboundPolicy, Resolver};
use std::time::Duration;

include!("common/s3.rs");

#[tokio::test]
async fn protects_shared_blobs_and_reports_retained_denied_and_retried_deletes() {
    let (_temp, repo, state) = open(S3WritePolicy {
        storage_class: Some(StorageClass::StandardIa),
        object_lock: Some(ObjectLock {
            mode: ObjectLockMode::Compliance,
            retention_days: 2,
            legal_hold: false,
        }),
    })
    .await;
    let create = |second: bool| {
        let mut files = vec![
            ("CURRENT", FileKind::Meta, b"gen-0001\n".to_vec()),
            ("prefixes.json", FileKind::Meta, b"{}".to_vec()),
        ];
        if !second {
            for (path, byte) in [
                ("gen-0001/spo.dat", 1),
                ("gen-0001/sop.dat", 2),
                ("gen-0001/pos.dat", 3),
            ] {
                files.push((path, FileKind::Immutable, vec![byte]));
            }
        }
        synthetic(files)
    };
    state.lock().unwrap().clock_offset_hours = -2;
    repo.create(create(false), &opts("first", "ds"))
        .await
        .unwrap();
    let first = repo.manifest("first").await.unwrap();
    let key = |path: &str| {
        let id = &first
            .files
            .iter()
            .find(|file| file.path == path)
            .unwrap()
            .blobs[0]
            .id;
        format!("{ROOT}/{}", layout::blob_key(id))
    };
    let shared = key("CURRENT");
    let missing = key("prefixes.json");
    let denied = key("gen-0001/spo.dat");
    let held = key("gen-0001/sop.dat");
    let retried = key("gen-0001/pos.dat");
    {
        let mut store = state.lock().unwrap();
        let blob = store.objects.get_mut(&shared).unwrap();
        let until = chrono::DateTime::parse_from_rfc3339(
            &blob.headers["x-amz-object-lock-retain-until-date"],
        )
        .unwrap();
        assert!(until < Utc::now() + chrono::Duration::hours(47));
        blob.headers.insert(
            "x-amz-object-lock-retain-until-date".into(),
            "2026-01-01T00:00:00Z".into(),
        );
        store.objects.remove(&missing).unwrap();
    }
    let mut second = create(true);
    second.dataset_id = first.dataset.id;
    repo.create(second, &opts("second", "ds")).await.unwrap();
    {
        let store = state.lock().unwrap();
        assert!(store.extensions > 0);
        assert!(store.objects.contains_key(&missing));
    }
    assert_eq!(
        repo.delete("first").await.unwrap_err().code(),
        Code::ObjectRetained
    );
    {
        let mut store = state.lock().unwrap();
        assert_eq!(store.immutable_deletes, 0);
        store.expire_retention = true;
        store.legal_hold = Some(held.clone());
        store.retry_delete = Some(retried.clone());
        store.deny_delete = Some(denied.clone());
    }
    assert!(repo.delete("first").await.unwrap());
    let mut options = GcOptions {
        grace: Duration::ZERO,
        dry_run: true,
        ..Default::default()
    };
    let preview = repo.gc(&options).await.unwrap();
    assert_eq!(preview.candidates, 3);
    assert_eq!(preview.kept_locked, 1);
    assert_eq!(preview.deleted, 2);
    options.dry_run = false;
    let error = repo.gc(&options).await.unwrap_err();
    assert_eq!(error.code(), Code::RepositoryUnavailable);
    assert!(error.message().contains("AccessDenied"));
    assert!(!error.message().contains("private response"));
    let report = repo.last_gc().await.unwrap().unwrap().report;
    assert_eq!(report.deleted, 1);
    assert_eq!(report.kept_locked, 1);
    assert_eq!(report.delete_failures, 1);
    {
        let mut store = state.lock().unwrap();
        assert!(store.objects.contains_key(&shared));
        assert!(store.objects.contains_key(&held));
        assert!(store.objects.contains_key(&denied));
        assert!(!store.objects.contains_key(&retried));
        store.deny_delete = None;
        store.legal_hold = None;
    }
    let retry = repo.gc(&options).await.unwrap();
    assert_eq!(retry.deleted, 2);
    assert_eq!(retry.delete_failures, 0);
    assert!(state.lock().unwrap().objects.contains_key(&shared));
}

#[tokio::test]
async fn archived_blobs_refuse_restore_until_thawed() {
    let (temp, repo, state) = open(S3WritePolicy {
        storage_class: Some(StorageClass::DeepArchive),
        object_lock: None,
    })
    .await;
    let db = temp.path().join("db");
    make_db(&db);
    repo.create(closed_source(&db), &opts("archived", "ds"))
        .await
        .unwrap();
    {
        let store = state.lock().unwrap();
        assert!(
            store
                .objects
                .iter()
                .filter(|(key, _)| key.contains("/blobs/"))
                .all(|(_, blob)| blob
                    .headers
                    .get("x-amz-storage-class")
                    .is_some_and(|class| class == "DEEP_ARCHIVE"))
        );
        assert!(
            !store.objects[&format!("{ROOT}/backups/archived.json")]
                .headers
                .contains_key("x-amz-storage-class")
        );
    }
    let failed = temp.path().join("failed");
    let error = repo
        .restore("archived", &failed, &RestoreOptions::default())
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::ArchiveRestoreRequired);
    state.lock().unwrap().restored = true;
    let restored = temp.path().join("restored");
    let report = repo
        .restore("archived", &restored, &RestoreOptions::default())
        .await
        .unwrap();
    assert_eq!(report.backup.commit.seq, 3);
}

#[tokio::test]
async fn protected_archive_copies_reuse_cold_blobs_and_extend_retention_at_publish() {
    let dns = Arc::new(TestDns::default());
    let (temp, target, state) = open_with(
        S3WritePolicy {
            storage_class: Some(StorageClass::DeepArchive),
            object_lock: Some(ObjectLock {
                mode: ObjectLockMode::Governance,
                retention_days: 2,
                legal_hold: true,
            }),
        },
        Some(dns),
    )
    .await;
    let db = temp.path().join("db");
    make_db(&db);
    let (source, _) = memory_repo().await;
    source
        .create(closed_source(&db), &opts("first", "ds"))
        .await
        .unwrap();

    let state_for_progress = state.clone();
    let options = CopyOptions {
        ctl: Ctl {
            progress: Some(Arc::new(move |_, message| {
                // the first deadline is taken, and no blob is sent yet
                if message.starts_with("copying") {
                    state_for_progress.lock().unwrap().clock_offset_minutes = 10;
                }
            })),
            ..Default::default()
        },
        ..Default::default()
    };
    let first = source.copy_to(&target, &options).await.unwrap();
    assert_eq!(first.copied, ["first"]);
    assert_eq!(state.lock().unwrap().clock_offset_minutes, 10);
    assert!(first.uploaded_blobs > 0);
    let manifest = target.manifest("first").await.unwrap();
    let shared = format!(
        "{ROOT}/{}",
        layout::blob_key(&manifest.files[0].blobs[0].id)
    );
    let retention = "x-amz-object-lock-retain-until-date";
    let hold = "x-amz-object-lock-legal-hold";
    let mode = "x-amz-object-lock-mode";
    {
        let mut backend = state.lock().unwrap();
        let publish_until =
            backend.objects[&format!("{ROOT}/backups/first.json")].headers[retention].clone();
        let until = chrono::DateTime::parse_from_rfc3339(&publish_until).unwrap();
        assert!(until > Utc::now() + chrono::Duration::minutes(2 * 24 * 60 + 5));
        let blob = backend.objects.get_mut(&shared).unwrap();
        assert_eq!(blob.headers[hold], "ON");
        assert_eq!(blob.headers[mode], "GOVERNANCE");
        assert_eq!(blob.headers[retention], publish_until);
        blob.headers.remove(hold);
    }

    commit(&db, "INSERT DATA { <urn:c> <urn:p> 3 }");
    source
        .create(closed_source(&db), &opts("second", "ds"))
        .await
        .unwrap();
    let second = CopyOptions {
        names: vec!["second".into()],
        ..Default::default()
    };
    let error = source.copy_to(&target, &second).await.unwrap_err();
    assert!(error.message().contains("required legal hold"));
    assert_eq!(
        target.manifest("second").await.unwrap_err().code(),
        Code::NoSuchBackup
    );
    {
        let mut backend = state.lock().unwrap();
        let blob = backend.objects.get_mut(&shared).unwrap();
        blob.headers.insert(hold.into(), "ON".into());
        blob.headers
            .insert(retention.into(), "2026-01-01T00:00:00Z".into());
        backend.concurrent_retention = Some(shared.clone());
    }
    let second = source.copy_to(&target, &second).await.unwrap();
    assert_eq!(second.copied, ["second"]);
    let retry = source
        .copy_to(&target, &CopyOptions::default())
        .await
        .unwrap();
    assert_eq!(retry.already_present, ["second", "first"]);
    assert_eq!(retry.uploaded_blobs, 0);
    {
        let backend = state.lock().unwrap();
        assert_eq!(backend.blob_gets, 0);
        assert!(backend.concurrent_retention.is_none());
        assert!(backend.extensions > 0);
    }

    let (other, _) = memory_repo().await;
    let error = target
        .copy_to(&other, &CopyOptions::default())
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::ArchiveRestoreRequired);
    state.lock().unwrap().restored = true;
    target
        .copy_to(&other, &CopyOptions::default())
        .await
        .unwrap();
    target
        .restore(
            "second",
            &temp.path().join("restore"),
            &RestoreOptions::default(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn rejects_weaker_retention_and_enforces_outbound_dns_on_version_requests() {
    let dns = Arc::new(TestDns::default());
    let (_temp, target, state) = open_with(
        S3WritePolicy {
            storage_class: None,
            object_lock: Some(ObjectLock {
                mode: ObjectLockMode::Compliance,
                retention_days: 2,
                legal_hold: false,
            }),
        },
        Some(dns.clone()),
    )
    .await;
    let (source, _) = memory_repo().await;
    let create = || synthetic(vec![("CURRENT", FileKind::Meta, b"gen-0001\n".to_vec())]);
    source.create(create(), &opts("first", "ds")).await.unwrap();
    source
        .copy_to(&target, &CopyOptions::default())
        .await
        .unwrap();
    let manifest = target.manifest("first").await.unwrap();
    let key = format!(
        "{ROOT}/{}",
        layout::blob_key(&manifest.files[0].blobs[0].id)
    );
    let mode = "x-amz-object-lock-mode";
    let date = "x-amz-object-lock-retain-until-date";
    {
        let mut backend = state.lock().unwrap();
        backend
            .objects
            .get_mut(&key)
            .unwrap()
            .headers
            .insert(mode.into(), "GOVERNANCE".into());
    }
    source
        .create(create(), &opts("second", "ds"))
        .await
        .unwrap();
    let options = CopyOptions {
        names: vec!["second".into()],
        ..Default::default()
    };
    let error = source.copy_to(&target, &options).await.unwrap_err();
    assert!(error.message().contains("weaker Object Lock mode"));
    let before_put_errors = target.requests().put.error;
    let extensions = {
        let mut backend = state.lock().unwrap();
        let blob = backend.objects.get_mut(&key).unwrap();
        blob.headers.insert(mode.into(), "COMPLIANCE".into());
        blob.headers
            .insert(date.into(), "2026-01-01T00:00:00Z".into());
        // Copy checks this blob's size, then reads its body, then inspects retention.
        // Flip DNS only after the last HEAD has already returned to the client.
        backend.block_after_head = Some((key.clone(), 2, dns.clone()));
        backend.extensions
    };
    let error = source.copy_to(&target, &options).await.unwrap_err();
    assert_eq!(error.code(), Code::RepositoryUnavailable);
    assert!(dns.deny.load(Ordering::SeqCst));
    assert_eq!(target.requests().put.error - before_put_errors, 3);
    assert_eq!(state.lock().unwrap().extensions, extensions);
    dns.deny.store(false, Ordering::SeqCst);
    assert_eq!(
        target.manifest("second").await.unwrap_err().code(),
        Code::NoSuchBackup
    );
    assert_eq!(
        source.copy_to(&target, &options).await.unwrap().copied,
        ["second"]
    );
    assert!(state.lock().unwrap().extensions > extensions);
}

#[tokio::test]
async fn requires_valid_server_date_and_keeps_the_expiry_second() {
    let (_temp, repo, state) = open(S3WritePolicy {
        storage_class: None,
        object_lock: Some(ObjectLock {
            mode: ObjectLockMode::Compliance,
            retention_days: 1,
            legal_hold: false,
        }),
    })
    .await;
    repo.create(
        synthetic(vec![("CURRENT", FileKind::Meta, b"gen-0001\n".to_vec())]),
        &opts("first", "ds"),
    )
    .await
    .unwrap();
    {
        let mut backend = state.lock().unwrap();
        let until = &backend.objects[&format!("{ROOT}/backups/first.json")].headers["x-amz-object-lock-retain-until-date"];
        let until = chrono::DateTime::parse_from_rfc3339(until).unwrap();
        backend.override_date = Some(until.format("%a, %d %b %Y %T GMT").to_string());
    }
    assert_eq!(
        repo.delete("first").await.unwrap_err().code(),
        Code::ObjectRetained
    );
    for date in [Some("invalid".into()), None] {
        {
            let mut backend = state.lock().unwrap();
            backend.omit_date = date.is_none();
            backend.override_date = date;
        }
        let error = repo.delete("first").await.unwrap_err();
        assert_eq!(error.code(), Code::RepositoryUnavailable);
        assert!(error.message().contains("valid Date header"));
    }
    assert_eq!(state.lock().unwrap().immutable_deletes, 0);
}

#[tokio::test]
async fn versioned_gc_checks_the_lease_after_candidate_head() {
    let (_temp, repo, state) = open(S3WritePolicy {
        storage_class: None,
        object_lock: Some(ObjectLock {
            mode: ObjectLockMode::Governance,
            retention_days: 1,
            legal_hold: false,
        }),
    })
    .await;
    repo.create(
        synthetic(vec![("CURRENT", FileKind::Meta, b"gen-0001\n".to_vec())]),
        &opts("first", "ds"),
    )
    .await
    .unwrap();
    let manifest = repo.manifest("first").await.unwrap();
    let key = format!(
        "{ROOT}/{}",
        layout::blob_key(&manifest.files[0].blobs[0].id)
    );
    state.lock().unwrap().expire_retention = true;
    assert!(repo.delete("first").await.unwrap());
    state.lock().unwrap().break_lease_after_head = Some(key.clone());
    let error = repo
        .gc(&GcOptions {
            grace: Duration::ZERO,
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::RepositoryLocked);
    let backend = state.lock().unwrap();
    assert_eq!(backend.immutable_deletes, 1);
    assert!(backend.objects.contains_key(&key));
}

#[tokio::test]
async fn recover_shadowed_manifest_and_blob_without_removing_any_version() {
    let (tmp, repo, state) = open(S3WritePolicy {
        storage_class: None,
        object_lock: Some(ObjectLock {
            mode: ObjectLockMode::Compliance,
            retention_days: 5,
            legal_hold: true,
        }),
    })
    .await;
    let db = tmp.path().join("original");
    make_db(&db);
    let saved = repo
        .create(closed_source(&db), &opts("good", "ds"))
        .await
        .unwrap();
    let ctl = Ctl::default();
    let missing = repo.protected_versions("absent", &ctl).await.unwrap_err();
    assert_eq!(missing.code(), Code::NoSuchBackup);
    assert_eq!(missing.http_status(), 404);
    let versions = repo.protected_versions("good", &ctl).await.unwrap();
    let mut stale = versions.clone();
    stale.manifest = "unknown-version".into();
    let missing = stale.check_visibility(&repo, &ctl).await.unwrap_err();
    assert_eq!(missing.code(), Code::NoSuchBackup);
    assert!(
        repo.shadowed_objects(&versions, &ctl)
            .await
            .unwrap()
            .is_empty()
    );
    let mut wrong = versions.clone();
    wrong.blobs.clear();
    assert!(wrong.check_visibility(&repo, &ctl).await.is_err());
    wrong = versions.clone();
    *wrong.blobs.values_mut().next().unwrap() = "not-a-retained-version".into();
    assert!(wrong.check_visibility(&repo, &ctl).await.is_err());
    let id = versions.blobs.keys().next().unwrap();
    let duplicate = serde_json::to_string(&versions)
        .unwrap()
        .replace(r#""blobs":{"#, &format!(r#""blobs":{{"{id}":"shadow","#));
    assert!(
        serde_json::from_str::<sparkles_backup::ProtectedVersions>(&duplicate)
            .unwrap_err()
            .to_string()
            .contains("duplicate blob ID")
    );
    let manifest = layout::manifest_key("good");
    let blob = layout::blob_key(versions.blobs.keys().next().unwrap());
    {
        let mut backend = state.lock().unwrap();
        for key in [&manifest, &blob] {
            let path = format!("{ROOT}/{key}");
            let object = backend.objects.get_mut(&path).unwrap();
            let old = object.clone();
            // Even a second locked object must not count as the original.
            object.version = "new-version".into();
            object.data = b"untrusted".to_vec();
            backend.old.insert(path, old);
        }
    }
    assert_eq!(
        repo.shadowed_objects(&versions, &ctl).await.unwrap(),
        [manifest.clone(), blob.clone()]
    );
    assert_eq!(
        versions.check_visibility(&repo, &ctl).await.unwrap(),
        [manifest.to_string(), blob.to_string()]
    );
    let target = tmp.path().join("restore");
    let options = RestoreOptions::default();
    assert!(repo.restore("good", &target, &options).await.is_err());
    let restored = repo
        .restore_protected(&versions, &target, &options)
        .await
        .unwrap();
    assert_eq!(restored.dataset_id, saved.dataset.id);
    assert_eq!(restored.backup.commit, saved.commit);
    let failed = tmp.path().join("failed");
    let mut wrong = versions.clone();
    wrong.format += 1;
    assert_eq!(
        repo.restore_protected(&wrong, &failed, &options)
            .await
            .unwrap_err()
            .code(),
        Code::IncompatibleFormat
    );
    wrong = versions.clone();
    wrong.blobs.clear();
    assert!(
        repo.restore_protected(&wrong, &failed, &options)
            .await
            .is_err()
    );
    assert!(!failed.exists());
    state.lock().unwrap().ignore_version = true;
    assert_eq!(
        repo.restore_protected(&versions, &failed, &options)
            .await
            .unwrap_err()
            .code(),
        Code::RepositoryUnavailable
    );
    assert!(!failed.exists());
    {
        let mut backend = state.lock().unwrap();
        backend.ignore_version = false;
        backend.objects.remove(&format!("{ROOT}/{manifest}"));
        backend.old.get_mut(&format!("{ROOT}/{blob}")).unwrap().data[0] ^= 1;
        assert_eq!(backend.immutable_deletes, 0);
    }
    assert_eq!(
        repo.shadowed_objects(&versions, &ctl).await.unwrap(),
        [manifest, blob]
    );
    assert!(
        repo.restore_protected(&versions, &failed, &options)
            .await
            .is_err()
    );
    assert!(!failed.exists());
}

#[tokio::test]
async fn protected_restore_rejects_changed_manifest_under_the_trusted_version_id() {
    let (tmp, repo, state) = open(S3WritePolicy {
        storage_class: None,
        object_lock: Some(ObjectLock {
            mode: ObjectLockMode::Compliance,
            retention_days: 5,
            legal_hold: false,
        }),
    })
    .await;
    let db = tmp.path().join("original");
    make_db(&db);
    repo.create(closed_source(&db), &opts("good", "ds"))
        .await
        .unwrap();
    let versions = repo
        .protected_versions("good", &Ctl::default())
        .await
        .unwrap();
    let key = format!("{ROOT}/{}", layout::manifest_key("good"));
    {
        let mut backend = state.lock().unwrap();
        let object = backend.objects.get_mut(&key).unwrap();
        assert_eq!(object.version, versions.manifest);
        // Keep the version, backup identity and full blob inventory intact.
        let mut manifest: sparkles_backup::Manifest = serde_json::from_slice(&object.data).unwrap();
        assert_eq!(manifest.id, versions.backup_id);
        manifest.note = Some("changed after capture".into());
        object.data = serde_json::to_vec(&manifest).unwrap();
    }
    let target = tmp.path().join("failed");
    let err = repo
        .restore_protected(&versions, &target, &RestoreOptions::default())
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::InvalidBackup);
    assert!(err.message().contains("inventory"), "{err}");
    assert!(!target.exists());
}

#[tokio::test]
async fn s3_does_not_retry_an_ambiguous_manifest_put() {
    let (_temp, repo, state) = open(S3WritePolicy {
        storage_class: Some(StorageClass::StandardIa),
        object_lock: None,
    })
    .await;
    state.lock().unwrap().timeout_manifest = true;
    let source = synthetic(vec![("CURRENT", FileKind::Meta, b"one".to_vec())]);
    let result = repo.create(source, &opts("backup", "db")).await;
    let store = state.lock().unwrap();
    assert_eq!(store.manifest_puts, 1);
    assert_eq!(result.unwrap_err().code(), Code::RepositoryUnavailable);
    assert!(
        !store
            .objects
            .contains_key(&format!("{ROOT}/backups/backup.json"))
    );
    assert!(
        store
            .objects
            .keys()
            .any(|k| k.starts_with(&format!("{ROOT}/gc/publishing/")))
    );
}
