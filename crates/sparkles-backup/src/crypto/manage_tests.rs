use super::*;
use object_store::memory::InMemory;
async fn sign_active(repo: &Repository, descriptor: &mut Descriptor) {
    let snapshot = repo.security().await.unwrap().sealed.unwrap();
    descriptor
        .sign(snapshot.key(descriptor.active()).unwrap())
        .unwrap();
}
#[cfg(all(
    feature = "fs",
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
async fn filesystem(path: &std::path::Path, options: &EncryptionOptions) -> Repository {
    Repository::open_encrypted(
        &crate::RepoConfig {
            name: "encrypted".into(),
            kind: crate::RepoType::Fs,
            path: Some(path.to_str().unwrap().into()),
            conditional_writes: true,
            ..Default::default()
        },
        &crate::OpenEnv {
            lock_wait: std::time::Duration::from_secs(3),
            ..Default::default()
        },
        options,
    )
    .await
    .unwrap()
}
#[cfg(all(
    feature = "fs",
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
#[tokio::test]
async fn filesystem_rotation_retirement_recovery_and_reopen() {
    for published in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let opts = super::super::tests::options(71);
        let repo = filesystem(tmp.path(), &opts).await;
        let guard = repo
            .key_guard(LockOperation::KeyRotate, &Ctl::default())
            .await
            .unwrap();
        let (previous, _) = marker(&repo.store).await.unwrap();
        let mut next = previous.clone();
        let mut descriptor = Descriptor::parse(previous.encryption.as_ref().unwrap()).unwrap();
        descriptor.epochs[0].state = "retired".into();
        descriptor.epochs.push(Epoch {
            epoch: 2,
            state: "active".into(),
            created: crate::now_rfc3339(),
        });
        let keys = EpochKeys::new(repo.id(), 2, primitive::random_key().unwrap()).unwrap();
        descriptor.sign(&keys).unwrap();
        next.encryption = Some(serde_json::to_value(descriptor).unwrap());
        let intent = Rotation {
            format: 1,
            kind: "sparkles-repo-rotation".into(),
            previous,
            next,
            slots: vec![Slot::local(&keys, &opts.keys[0], slots::SLOT_FORMAT).unwrap()],
        };
        repo.store
            .put(
                &Key::from(ROTATION),
                PutPayload::from(serde_json::to_vec(&intent).unwrap()),
            )
            .await
            .unwrap();
        repository::put_slot(&repo.store, &intent.slots[0])
            .await
            .unwrap();
        if published {
            publish(
                &repo,
                &guard,
                &intent.previous,
                &intent.next,
                &Ctl::default(),
            )
            .await
            .unwrap();
        }
        guard.release().await.unwrap();
        drop(repo);
        let repo = filesystem(tmp.path(), &opts).await;
        assert_eq!(repo.key_rotate(&Ctl::default()).await.unwrap(), 2);
        assert!(repo.store.head(&Key::from(ROTATION)).await.is_err());
        let guard = repo
            .key_guard(LockOperation::KeyRotate, &Ctl::default())
            .await
            .unwrap();
        let (previous, _) = marker(&repo.store).await.unwrap();
        let mut next = previous.clone();
        let mut descriptor = Descriptor::parse(previous.encryption.as_ref().unwrap()).unwrap();
        descriptor.epochs.retain(|e| e.epoch != 1);
        sign_active(&repo, &mut descriptor).await;
        next.encryption = Some(serde_json::to_value(descriptor).unwrap());
        let intent = Retirement {
            previous,
            next,
            epoch: 1,
            slots: repository::read_slots(&repo.store)
                .await
                .unwrap()
                .iter()
                .filter(|s| s.epoch == 1)
                .map(|s| s.id)
                .collect(),
        };
        repo.store
            .put(
                &Key::from(RETIREMENT),
                PutPayload::from(serde_json::to_vec(&intent).unwrap()),
            )
            .await
            .unwrap();
        if published {
            publish(
                &repo,
                &guard,
                &intent.previous,
                &intent.next,
                &Ctl::default(),
            )
            .await
            .unwrap();
        }
        guard.release().await.unwrap();
        drop(repo);
        let repo = filesystem(tmp.path(), &opts).await;
        if published {
            repo.key_add(
                &slots::LocalKey::new("recovery", slots::LocalKeySource::File, [72; 32]).unwrap(),
                &Ctl::default(),
            )
            .await
            .unwrap();
        } else {
            repo.key_retire(1, &Ctl::default()).await.unwrap();
        }
        assert!(repo.store.head(&Key::from(RETIREMENT)).await.is_err());
        drop(repo);
        let reopened = filesystem(tmp.path(), &opts).await;
        assert_eq!(reopened.security().await.unwrap().epoch(), Some(2));
        assert!(
            reopened
                .key_list()
                .await
                .unwrap()
                .iter()
                .all(|s| s.epoch == 2)
        );
        assert!(!std::fs::read_dir(tmp.path()).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".sparkles-marker-")
        }));
    }
}
#[cfg(all(
    feature = "fs",
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
#[tokio::test]
async fn filesystem_serializes_rotations_and_refuses_lost_lease() {
    let tmp = tempfile::tempdir().unwrap();
    let opts = super::super::tests::options(73);
    let a = filesystem(tmp.path(), &opts).await;
    let b = filesystem(tmp.path(), &opts).await;
    let ctl = Ctl::default();
    let (first, second) = tokio::join!(a.key_rotate(&ctl), b.key_rotate(&ctl));
    let mut epochs = [first.unwrap(), second.unwrap()];
    epochs.sort();
    assert_eq!(epochs, [2, 3]);
    let guard = a.key_guard(LockOperation::KeyRotate, &ctl).await.unwrap();
    let (previous, _) = marker(&a.store).await.unwrap();
    a.store
        .delete(&layout::lock_key(guard.lease.id().unwrap()))
        .await
        .unwrap();
    assert!(
        publish(&a, &guard, &previous, &previous, &ctl)
            .await
            .unwrap_err()
            .to_string()
            .contains("lease was lost")
    );
    assert_eq!(marker(&a.store).await.unwrap().0, previous);
    guard.release().await.unwrap();
    drop((a, b));
    assert_eq!(
        filesystem(tmp.path(), &opts)
            .await
            .security()
            .await
            .unwrap()
            .epoch(),
        Some(3)
    );
}
#[cfg(all(
    feature = "fs",
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
#[tokio::test]
async fn filesystem_retargeted_alias_never_publishes_into_another_repository() {
    let tmp = tempfile::tempdir().unwrap();
    let opts = super::super::tests::options(74);
    let first = tmp.path().join("first");
    let second = tmp.path().join("second");
    let a = filesystem(&first, &opts).await;
    let b = filesystem(&second, &opts).await;
    let alias = tmp.path().join("alias");
    std::os::unix::fs::symlink(&first, &alias).unwrap();
    let opened = filesystem(&alias, &opts).await;
    let before_a = marker(&a.store).await.unwrap().0;
    let before_b = marker(&b.store).await.unwrap().0;
    std::fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&second, &alias).unwrap();
    assert!(
        opened
            .key_rotate(&Ctl::default())
            .await
            .unwrap_err()
            .to_string()
            .contains("root changed")
    );
    assert_eq!(marker(&a.store).await.unwrap().0, before_a);
    assert_eq!(marker(&b.store).await.unwrap().0, before_b);
    assert!(!second.join("sparkles-key-management.lock").exists());
}
#[cfg(all(
    feature = "fs",
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
#[tokio::test]
async fn failed_key_management_releases_native_lease_before_return() {
    let tmp = tempfile::tempdir().unwrap();
    let opts = super::super::tests::options(75);
    let repo = filesystem(tmp.path(), &opts).await;
    let slot = repo.key_list().await.unwrap()[0].id;
    assert_eq!(
        repo.key_remove(slot, &Ctl::default())
            .await
            .unwrap_err()
            .code(),
        Code::LastKeySlot
    );
    assert!(
        lock::list_locks(repo.store.as_ref())
            .await
            .unwrap()
            .is_empty()
    );
    let different =
        slots::LocalKey::new(&opts.keys[0].label, slots::LocalKeySource::File, [76; 32]).unwrap();
    assert!(repo.key_add(&different, &Ctl::default()).await.is_err());
    assert!(
        lock::list_locks(repo.store.as_ref())
            .await
            .unwrap()
            .is_empty()
    );
    repo.store
        .put(&Key::from(ROTATION), PutPayload::from_static(b"{malformed"))
        .await
        .unwrap();
    assert!(repo.key_rotate(&Ctl::default()).await.is_err());
    assert!(
        lock::list_locks(repo.store.as_ref())
            .await
            .unwrap()
            .is_empty()
    );
    repo.store.delete(&Key::from(ROTATION)).await.unwrap();
    assert_eq!(repo.key_rotate(&Ctl::default()).await.unwrap(), 2);
}
#[cfg(all(
    feature = "fs",
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
#[tokio::test]
async fn filesystem_lease_loss_or_expiry_during_preparation_refuses_publication() {
    for expired in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let opts = super::super::tests::options(78);
        let repo = Arc::new(filesystem(tmp.path(), &opts).await);
        let previous = marker(&repo.store).await.unwrap().0;
        let (entered, release) = local::pause(tmp.path());
        let task_repo = repo.clone();
        let task = tokio::spawn(async move { task_repo.key_rotate(&Ctl::default()).await });
        tokio::time::timeout(std::time::Duration::from_secs(3), entered)
            .await
            .unwrap()
            .unwrap();
        let leases = std::fs::read_dir(tmp.path().join("locks"))
            .unwrap()
            .collect::<std::io::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(leases.len(), 1);
        if expired {
            std::fs::File::open(leases[0].path())
                .unwrap()
                .set_times(std::fs::FileTimes::new().set_modified(
                    std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1),
                ))
                .unwrap();
        } else {
            std::fs::remove_file(leases[0].path()).unwrap();
        }
        release.send(()).unwrap();
        let error = tokio::time::timeout(std::time::Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(
            error.to_string().contains(if expired {
                "lease expired"
            } else {
                "lease was lost"
            }),
            "{error}"
        );
        assert_eq!(marker(&repo.store).await.unwrap().0, previous);
        assert!(repo.store.head(&Key::from(ROTATION)).await.is_ok());
        assert_eq!(
            std::fs::read_dir(tmp.path().join("locks")).unwrap().count(),
            0
        );
        assert_eq!(repo.key_rotate(&Ctl::default()).await.unwrap(), 2);
    }
}
#[cfg(all(
    feature = "fs",
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
#[tokio::test]
async fn dropped_filesystem_preparation_only_cleans_staging_and_retains_lock_until_done() {
    let tmp = tempfile::tempdir().unwrap();
    let opts = super::super::tests::options(79);
    let repo = Arc::new(filesystem(tmp.path(), &opts).await);
    let previous = marker(&repo.store).await.unwrap().0;
    let (entered, release) = local::pause(tmp.path());
    let task_repo = repo.clone();
    let task = tokio::spawn(async move { task_repo.key_rotate(&Ctl::default()).await });
    tokio::time::timeout(std::time::Duration::from_secs(3), entered)
        .await
        .unwrap()
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(tmp.path().join("sparkles-key-management.lock"))
        .unwrap();
    assert!(matches!(
        file.try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    release.send(()).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let staging = std::fs::read_dir(tmp.path()).unwrap().any(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".sparkles-marker-")
            });
            if !staging && file.try_lock().is_ok() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    drop(file);
    assert_eq!(marker(&repo.store).await.unwrap().0, previous);
    assert_eq!(repo.key_rotate(&Ctl::default()).await.unwrap(), 2);
}
#[cfg(all(
    feature = "fs",
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
#[tokio::test]
async fn canceled_or_dropped_directory_sync_retains_actual_lease_until_durability() {
    for aborted in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let opts = super::super::tests::options(80);
        let mut opened = filesystem(tmp.path(), &opts).await;
        opened.env.lock_wait = std::time::Duration::from_millis(25);
        let repo = Arc::new(opened);
        let (entered, release) = local::pause_sync(tmp.path());
        let ctl = Ctl::default();
        let cancel = ctl.cancel.clone();
        let task_repo = repo.clone();
        let mut task = Some(tokio::spawn(
            async move { task_repo.key_rotate(&ctl).await },
        ));
        tokio::time::timeout(std::time::Duration::from_secs(3), entered)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(repo.security().await.unwrap().epoch(), Some(2));
        if aborted {
            let running = task.take().unwrap();
            running.abort();
            assert!(running.await.unwrap_err().is_cancelled());
        } else {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(75), task.as_mut().unwrap())
                    .await
                    .is_err()
            );
        }
        assert!(repo.store.head(&Key::from(ROTATION)).await.is_ok());
        // Ordinary repository operations use the actual object lease, not the
        // private key-management advisory lock. Both remain held during sync.
        for kind in [LockKind::Shared, LockKind::Exclusive] {
            assert_eq!(
                lock::acquire(&repo, kind, LockOperation::Verify, &Ctl::default())
                    .await
                    .unwrap_err()
                    .code(),
                Code::RepositoryLocked
            );
        }
        assert_eq!(
            std::fs::read_dir(tmp.path().join("locks")).unwrap().count(),
            1
        );
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(tmp.path().join("sparkles-key-management.lock"))
            .unwrap();
        assert!(matches!(
            file.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        release.send(()).unwrap();
        if let Some(task) = task {
            assert!(
                tokio::time::timeout(std::time::Duration::from_secs(3), task)
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap_err()
                    .is_cancelled()
            );
        }
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                if std::fs::read_dir(tmp.path().join("locks")).unwrap().count() == 0
                    && file.try_lock().is_ok()
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        drop(file);
        assert!(repo.store.head(&Key::from(ROTATION)).await.is_ok());
        assert_eq!(repo.key_rotate(&Ctl::default()).await.unwrap(), 2);
        assert!(repo.store.head(&Key::from(ROTATION)).await.is_err());
    }
}
#[cfg(all(
    feature = "fs",
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
#[tokio::test]
async fn filesystem_recovery_retries_failed_directory_sync_before_removing_intent() {
    for retiring in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let opts = super::super::tests::options(83);
        let repo = Arc::new(filesystem(tmp.path(), &opts).await);
        if retiring {
            repo.key_rotate(&Ctl::default()).await.unwrap();
        }
        let old_slots = repository::read_slots(&repo.store)
            .await
            .unwrap()
            .into_iter()
            .filter(|s| s.epoch == 1)
            .map(|s| s.id)
            .collect::<Vec<_>>();
        let intent = Key::from(if retiring { RETIREMENT } else { ROTATION });
        let (entered, release) = local::pause_sync_failure(tmp.path());
        let task_repo = repo.clone();
        let task = tokio::spawn(async move {
            if retiring {
                task_repo.key_retire(1, &Ctl::default()).await.map(|()| 2)
            } else {
                task_repo.key_rotate(&Ctl::default()).await
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(3), entered)
            .await
            .unwrap()
            .unwrap();
        release.send(()).unwrap();
        assert!(
            task.await
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("directory sync test failure")
        );
        assert_eq!(repo.security().await.unwrap().epoch(), Some(2));
        assert!(repo.store.head(&intent).await.is_ok());
        let (entered, release) = local::pause_sync(tmp.path());
        let task_repo = repo.clone();
        let retry = tokio::spawn(async move {
            if retiring {
                task_repo
                    .key_add(
                        &slots::LocalKey::new(
                            "after retirement",
                            slots::LocalKeySource::File,
                            [84; 32],
                        )
                        .unwrap(),
                        &Ctl::default(),
                    )
                    .await
                    .map(|_| 2)
            } else {
                task_repo.key_rotate(&Ctl::default()).await
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(3), entered)
            .await
            .unwrap()
            .unwrap();
        assert!(repo.store.head(&intent).await.is_ok());
        for id in old_slots {
            assert!(repo.store.head(&repository::slot_key(id)).await.is_ok());
        }
        release.send(()).unwrap();
        assert_eq!(retry.await.unwrap().unwrap(), 2);
        assert!(repo.store.head(&intent).await.is_err());
        if retiring {
            assert!(
                repository::read_slots(&repo.store)
                    .await
                    .unwrap()
                    .iter()
                    .all(|s| s.epoch == 2)
            );
        }
    }
}
/// The branch that Windows takes, whose root has no directory handle to check or sync.
#[cfg(all(
    feature = "fs",
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
#[tokio::test]
async fn a_root_without_a_directory_handle_initializes_rotates_and_reopens() {
    let tmp = tempfile::tempdir().unwrap();
    let opts = super::super::tests::options(85);
    let mut repo = filesystem(tmp.path(), &opts).await;
    let canonical = std::fs::canonicalize(tmp.path()).unwrap();
    repo.native_root = Some(super::super::NativeRoot::without_handle(canonical).unwrap());
    let init = Key::from(repository::INIT);
    repo.store.put(&init, "{}".into()).await.unwrap();
    repository::finalize_initialization(
        &repo.store,
        &init,
        &repo.config,
        repo.native_root.as_ref(),
    )
    .await
    .unwrap();
    assert!(repo.store.head(&init).await.is_err());
    assert_eq!(repo.key_rotate(&Ctl::default()).await.unwrap(), 2);
    repo.key_retire(1, &Ctl::default()).await.unwrap();
    let reopened = filesystem(tmp.path(), &opts).await;
    assert_eq!(reopened.security().await.unwrap().epoch(), Some(2));
}
#[cfg(feature = "fs")]
#[tokio::test]
async fn a_repository_path_that_is_not_a_directory_is_unavailable() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("file");
    std::fs::write(&file, b"not a repository").unwrap();
    for readonly in [false, true] {
        let error = Repository::open(
            &crate::RepoConfig {
                name: "file".into(),
                kind: crate::RepoType::Fs,
                path: Some(file.to_str().unwrap().into()),
                readonly,
                ..Default::default()
            },
            &crate::OpenEnv::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code(), Code::RepositoryUnavailable, "{error}");
    }
}
#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
#[tokio::test]
async fn injected_filesystem_config_keeps_object_store_cas_and_never_touches_path() {
    let tmp = tempfile::tempdir().unwrap();
    let absent = tmp.path().join("must-stay-absent");
    let store = Arc::new(InMemory::new());
    let opts = super::super::tests::options(77);
    let repo = Repository::open_encrypted(
        &crate::RepoConfig {
            name: "injected".into(),
            kind: crate::RepoType::Fs,
            path: Some(absent.to_str().unwrap().into()),
            conditional_writes: true,
            ..Default::default()
        },
        &crate::OpenEnv {
            store: Some(store),
            ..Default::default()
        },
        &opts,
    )
    .await
    .unwrap();
    assert!(repo.native_root.is_none());
    assert_eq!(repo.key_rotate(&Ctl::default()).await.unwrap(), 2);
    repo.key_retire(1, &Ctl::default()).await.unwrap();
    assert!(!absent.exists());
}
#[tokio::test]
async fn passphrase_add_resumes_partial_publication_and_recovery_opens_every_epoch() {
    let store = Arc::new(InMemory::new());
    let opts = super::super::tests::options(55);
    let repo = super::super::tests::open(store.clone(), None, &opts).await;
    repo.key_rotate(&Ctl::default()).await.unwrap();
    let phrase = Passphrase::new("offline phrase", b"exact recovery phrase\n".to_vec()).unwrap();
    let snapshot = repo.security().await.unwrap().sealed.unwrap();
    let partial = Slot::passphrase(snapshot.key(1).unwrap(), &phrase, slots::SLOT_FORMAT).unwrap();
    repository::put_slot(&repo.store, &partial).await.unwrap();
    let added = repo
        .key_add_passphrase(&phrase, &Ctl::default())
        .await
        .unwrap();
    assert_eq!(added.len(), 2);
    assert!(added.iter().any(|slot| slot.id == partial.id));
    assert_eq!(
        repo.key_add_passphrase(&phrase, &Ctl::default())
            .await
            .unwrap()
            .iter()
            .map(|s| s.id)
            .collect::<Vec<_>>(),
        added.iter().map(|s| s.id).collect::<Vec<_>>()
    );
    let wrong = Passphrase::new("offline phrase", b"wrong recovery phrase".to_vec()).unwrap();
    assert!(
        repo.key_add_passphrase(&wrong, &Ctl::default())
            .await
            .is_err()
    );
    assert_eq!(repo.key_list().await.unwrap().len(), 4);
    let recovered = super::super::tests::open(
        store,
        None,
        &EncryptionOptions {
            passphrases: vec![phrase],
            single_key_ok: true,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        recovered
            .security()
            .await
            .unwrap()
            .sealed
            .unwrap()
            .keys
            .len(),
        2
    );
}
#[tokio::test]
async fn retirement_preserves_offline_recovery_keys_until_their_epoch_is_removed() {
    let store = Arc::new(InMemory::new());
    let opts = super::super::tests::options(51);
    let repo = super::super::tests::open(store.clone(), None, &opts).await;
    let recovery = slots::LocalKey::new("offline", slots::LocalKeySource::File, [52; 32]).unwrap();
    repo.key_add(&recovery, &Ctl::default()).await.unwrap();
    // This repository handle has only the online input; the recovery input is absent.
    assert_eq!(repo.key_list().await.unwrap().len(), 2);
    repo.key_rotate(&Ctl::default()).await.unwrap();
    repo.key_retire(1, &Ctl::default()).await.unwrap();
    let remaining = repo.key_list().await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].epoch, 2);
}

#[tokio::test]
async fn malformed_published_retirement_validates_every_target_before_deleting_any() {
    let store = Arc::new(InMemory::new());
    let opts = super::super::tests::options(53);
    let repo = super::super::tests::open(store.clone(), None, &opts).await;
    repo.key_rotate(&Ctl::default()).await.unwrap();
    let guard = repo
        .key_guard(LockOperation::KeyRotate, &Ctl::default())
        .await
        .unwrap();
    let (previous, _) = marker(&repo.store).await.unwrap();
    let mut next = previous.clone();
    let mut descriptor = Descriptor::parse(previous.encryption.as_ref().unwrap()).unwrap();
    descriptor.epochs.retain(|e| e.epoch != 1);
    sign_active(&repo, &mut descriptor).await;
    next.encryption = Some(serde_json::to_value(descriptor).unwrap());
    let mut slots = repository::read_slots(&repo.store).await.unwrap();
    slots.sort_by_key(|slot| slot.epoch);
    let intent = Retirement {
        previous,
        next,
        epoch: 1,
        // A corrupt intent names the retired slot first, then an active one.
        slots: slots.iter().map(|slot| slot.id).collect(),
    };
    intent.check(repo.id()).unwrap();
    repo.store
        .put(
            &Key::from(RETIREMENT),
            PutPayload::from(serde_json::to_vec(&intent).unwrap()),
        )
        .await
        .unwrap();
    publish(
        &repo,
        &guard,
        &intent.previous,
        &intent.next,
        &Ctl::default(),
    )
    .await
    .unwrap();
    guard.release().await.unwrap();
    assert!(
        repo.key_add(
            &slots::LocalKey::new("added", slots::LocalKeySource::Env, [54; 32]).unwrap(),
            &Ctl::default(),
        )
        .await
        .is_err()
    );
    for slot in slots {
        assert!(store.head(&repository::slot_key(slot.id)).await.is_ok());
    }
    assert!(store.head(&Key::from(RETIREMENT)).await.is_ok());
}

#[tokio::test]
async fn interrupted_rotation_preserves_old_readers_and_resumes_before_or_after_marker() {
    for boundary in 0..=3 {
        let store = Arc::new(InMemory::new());
        let mut opts = super::super::tests::options(40);
        opts.keys
            .push(slots::LocalKey::new("recovery", slots::LocalKeySource::File, [41; 32]).unwrap());
        let repo = super::super::tests::open(store.clone(), None, &opts).await;
        let guard = repo
            .key_guard(LockOperation::KeyRotate, &Ctl::default())
            .await
            .unwrap();
        let (previous, _) = marker(&repo.store).await.unwrap();
        let mut next = previous.clone();
        let mut descriptor = Descriptor::parse(previous.encryption.as_ref().unwrap()).unwrap();
        descriptor.epochs[0].state = "retired".into();
        descriptor.epochs.push(Epoch {
            epoch: 2,
            state: "active".into(),
            created: crate::now_rfc3339(),
        });
        let keys = EpochKeys::new(repo.id(), 2, primitive::random_key().unwrap()).unwrap();
        descriptor.sign(&keys).unwrap();
        next.encryption = Some(serde_json::to_value(descriptor).unwrap());
        let slots = opts
            .keys
            .iter()
            .map(|key| Slot::local(&keys, key, slots::SLOT_FORMAT).unwrap())
            .collect::<Vec<_>>();
        let intent = Rotation {
            format: 1,
            kind: "sparkles-repo-rotation".into(),
            previous,
            next: next.clone(),
            slots,
        };
        repo.store
            .put(
                &Key::from(ROTATION),
                PutPayload::from(serde_json::to_vec(&intent).unwrap()),
            )
            .await
            .unwrap();
        for slot in intent.slots.iter().take(boundary.min(2)) {
            repository::put_slot(&repo.store, slot).await.unwrap();
        }
        if boundary == 3 {
            publish(
                &repo,
                &guard,
                &intent.previous,
                &intent.next,
                &Ctl::default(),
            )
            .await
            .unwrap();
        }
        guard.release().await.unwrap();
        let reopened = super::super::tests::open(store.clone(), None, &opts).await;
        assert_eq!(
            reopened.security().await.unwrap().epoch(),
            Some(if boundary == 3 { 2 } else { 1 })
        );
        let canceled = Ctl::default();
        canceled
            .cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(
            reopened
                .key_rotate(&canceled)
                .await
                .unwrap_err()
                .is_cancelled()
        );
        assert_eq!(
            reopened.security().await.unwrap().epoch(),
            Some(if boundary == 3 { 2 } else { 1 })
        );
        assert_eq!(reopened.key_rotate(&Ctl::default()).await.unwrap(), 2);
        assert_eq!(reopened.security().await.unwrap().epoch(), Some(2));
        assert!(store.head(&Key::from(ROTATION)).await.is_err());
        assert_eq!(reopened.key_list().await.unwrap().len(), 4);
    }
}
#[tokio::test]
async fn interrupted_retirement_before_and_after_marker_keeps_repository_readable() {
    for published in [false, true] {
        let store = Arc::new(InMemory::new());
        let opts = super::super::tests::options(43);
        let repo = super::super::tests::open(store.clone(), None, &opts).await;
        repo.key_rotate(&Ctl::default()).await.unwrap();
        let guard = repo
            .key_guard(LockOperation::KeyRotate, &Ctl::default())
            .await
            .unwrap();
        let (previous, _) = marker(&repo.store).await.unwrap();
        let mut next = previous.clone();
        let mut descriptor = Descriptor::parse(previous.encryption.as_ref().unwrap()).unwrap();
        descriptor.epochs.retain(|e| e.epoch != 1);
        sign_active(&repo, &mut descriptor).await;
        next.encryption = Some(serde_json::to_value(descriptor).unwrap());
        let slots = repository::read_slots(&repo.store)
            .await
            .unwrap()
            .into_iter()
            .filter(|s| s.epoch == 1)
            .map(|s| s.id)
            .collect();
        let intent = Retirement {
            previous,
            next,
            epoch: 1,
            slots,
        };
        repo.store
            .put(
                &Key::from(RETIREMENT),
                PutPayload::from(serde_json::to_vec(&intent).unwrap()),
            )
            .await
            .unwrap();
        if published {
            publish(
                &repo,
                &guard,
                &intent.previous,
                &intent.next,
                &Ctl::default(),
            )
            .await
            .unwrap();
        }
        guard.release().await.unwrap();
        let reopened = super::super::tests::open(store.clone(), None, &opts).await;
        assert_eq!(reopened.security().await.unwrap().epoch(), Some(2));
        if !published {
            reopened.key_retire(1, &Ctl::default()).await.unwrap();
        } else {
            reopened
                .key_add(
                    &slots::LocalKey::new("added", slots::LocalKeySource::Env, [44; 32]).unwrap(),
                    &Ctl::default(),
                )
                .await
                .unwrap();
        }
        assert!(
            reopened
                .key_list()
                .await
                .unwrap()
                .iter()
                .all(|s| s.epoch == 2)
        );
        assert!(store.head(&Key::from(RETIREMENT)).await.is_err());
    }
}

/// A handle that is already open must notice a slot that its policy refuses, although
/// adding a slot does not change the marker.
#[tokio::test]
async fn an_open_handle_applies_its_policy_to_slots_added_by_another_handle() {
    use super::super::tests::{backup, open, options, recovery_pair};
    use super::super::{KeyPolicy, RecipientSuite};
    let ctl = Ctl::default();
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("db");
    crate::fixture::make_db(&db);
    for policy in [KeyPolicy::PostQuantum, KeyPolicy::Cnsa2] {
        let store = Arc::new(InMemory::new());
        let mut strict_options = options(66);
        strict_options.policy = policy;
        let strict = open(store.clone(), None, &strict_options).await;
        assert_eq!(strict.key_rotate(&ctl).await.unwrap(), 2);
        let standard = open(store.clone(), None, &options(66)).await;
        let before = marker(&strict.store).await.unwrap().0;

        let (allowed, _) = recovery_pair(RecipientSuite::MlKem1024, "allowed");
        standard.key_add_recipient(&allowed, &ctl).await.unwrap();
        strict.security().await.unwrap();

        let (classical, _) = recovery_pair(RecipientSuite::P384, "classical");
        let added = standard.key_add_recipient(&classical, &ctl).await.unwrap();
        assert_eq!(marker(&strict.store).await.unwrap().0, before);
        let key = LocalKey::new("new", slots::LocalKeySource::File, [67; 32]).unwrap();
        for error in [
            strict.security().await.err().unwrap(),
            strict.key_list().await.unwrap_err(),
            strict.key_add(&key, &ctl).await.unwrap_err(),
            strict.key_retire(1, &ctl).await.unwrap_err(),
            strict.key_rotate(&ctl).await.unwrap_err(),
        ] {
            assert!(error.to_string().contains(policy.as_str()), "{error}");
        }
        for intent in [ROTATION, RETIREMENT] {
            assert!(strict.store.head(&Key::from(intent)).await.is_err());
        }
        assert_eq!(marker(&strict.store).await.unwrap().0, before);
        assert_eq!(
            repository::read_slots(&strict.store).await.unwrap().len(),
            2 + 2 + added.len()
        );

        // Neither garbage collection without manifests nor a deletion needs a key, and
        // both must still be refused.
        let orphan = put_orphan(&standard).await;
        for dry_run in [true, false] {
            let error = strict.gc(&gc_now(dry_run)).await.unwrap_err();
            assert!(error.to_string().contains(policy.as_str()), "{error}");
        }
        assert!(strict.store.head(&orphan).await.is_ok());
        assert!(strict.last_gc().await.unwrap().is_none());
        backup(&standard, &db, "kept").await;
        let error = strict.delete("kept").await.unwrap_err();
        assert!(error.to_string().contains(policy.as_str()), "{error}");
        assert!(standard.manifest("kept").await.is_ok());
        assert!(strict.locks().await.unwrap().is_empty());

        // Neither handle is blocked once the slots are gone.
        for slot in &added {
            assert!(standard.key_remove(slot.id, &ctl).await.unwrap());
        }
        assert!(strict.delete("kept").await.unwrap());
        assert_eq!(strict.gc(&gc_now(false)).await.unwrap().manifests, 0);
        assert!(strict.store.head(&orphan).await.is_err());
        assert_eq!(strict.key_rotate(&ctl).await.unwrap(), 3);
        assert_eq!(standard.security().await.unwrap().epoch(), Some(3));
    }
}

fn gc_now(dry_run: bool) -> crate::GcOptions {
    crate::GcOptions {
        dry_run,
        grace: std::time::Duration::ZERO,
        ..Default::default()
    }
}

/// Store a blob that no manifest references.
async fn put_orphan(repo: &Repository) -> Key {
    let key = layout::blob_key(&"ab".repeat(32));
    repo.store
        .put(&key, object_store::PutPayload::from_static(b"orphan"))
        .await
        .unwrap();
    key
}

/// Garbage collection reads the slots once under each of its two locks, whatever the
/// number of manifests, and the second check refuses a slot added between the phases.
#[tokio::test]
async fn garbage_collection_checks_slots_once_under_each_lock() {
    use super::super::tests::{backup, open, options, recovery_pair};
    use super::super::{KeyPolicy, RecipientSuite};
    use crate::gc::{BETWEEN_MARK_AND_SWEEP, Hook};
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("db");
    crate::fixture::make_db(&db);
    let store = Arc::new(InMemory::new());
    let mut strict_options = options(69);
    strict_options.policy = KeyPolicy::PostQuantum;
    let strict = open(store.clone(), None, &strict_options).await;
    let standard = Arc::new(open(store, None, &options(69)).await);

    let mut costs = Vec::new();
    for name in ["one", "two"] {
        backup(&standard, &db, name).await;
        let before = strict.requests();
        let report = strict.gc(&gc_now(true)).await.unwrap();
        let after = strict.requests();
        costs.push((
            after.list.ok - before.list.ok,
            after.get.ok - before.get.ok - report.requests.get,
        ));
    }
    assert_eq!(costs[0], costs[1], "slots are not read per manifest");

    let orphan = put_orphan(&standard).await;
    let (classical, _) = recovery_pair(RecipientSuite::P384, "classical");
    let other = standard.clone();
    let hook: Hook = Box::new(move || {
        Box::pin(async move {
            other
                .key_add_recipient(&classical, &Ctl::default())
                .await
                .unwrap();
        })
    });
    BETWEEN_MARK_AND_SWEEP
        .lock()
        .unwrap()
        .get_or_insert_with(Default::default)
        .insert(strict.id(), hook);
    let error = strict.gc(&gc_now(false)).await.unwrap_err();
    assert!(error.to_string().contains("post-quantum"), "{error}");
    assert!(strict.store.head(&orphan).await.is_ok());
    assert!(strict.last_gc().await.unwrap().is_none());
    assert!(strict.locks().await.unwrap().is_empty());
}

/// The standard policy does not read slots again for a cached handle, so rotation itself
/// must refuse a slot that fails authentication before it stores an intent.
#[tokio::test]
async fn a_rotation_refused_for_a_planted_slot_leaves_no_intent() {
    use super::super::tests::{open, options, recovery_pair};
    let ctl = Ctl::default();
    let repo = open(Arc::new(InMemory::new()), None, &options(68)).await;
    let (recipient, _) = recovery_pair(super::super::RecipientSuite::MlKem1024, "offline");
    let forger = EpochKeys::new(repo.id(), 1, primitive::random_key().unwrap()).unwrap();
    let planted = Slot::recipient(&forger, &recipient, slots::SLOT_FORMAT).unwrap();
    repository::put_slot(&repo.store, &planted).await.unwrap();
    let before = marker(&repo.store).await.unwrap().0;

    let error = repo.key_rotate(&ctl).await.unwrap_err();
    assert!(error.to_string().contains("authentication"), "{error}");
    assert!(repo.store.head(&Key::from(ROTATION)).await.is_err());
    assert_eq!(marker(&repo.store).await.unwrap().0, before);
    let slots = repository::read_slots(&repo.store).await.unwrap();
    assert_eq!(slots.len(), 2, "no slot of the refused epoch was stored");

    let planted = repository::slot_key(planted.id);
    repo.store.delete(&planted).await.unwrap();
    assert_eq!(repo.key_rotate(&ctl).await.unwrap(), 2);
}
