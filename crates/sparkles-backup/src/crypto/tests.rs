use super::*;
use crate::{
    Code, CreateOptions, Ctl, GcOptions, OpenEnv, RepoConfig, RepoType, Repository, RestoreOptions,
    Source, VerifyLevel, VerifyOptions, VerifyStatus, fixture, layout,
};
use futures::TryStreamExt;
use object_store::{ObjectStore, ObjectStoreExt, PutPayload, memory::InMemory};
use sparkles_core::store::{Store, StoreOptions};
use std::{sync::Arc, time::Duration};

pub(super) fn options(byte: u8) -> EncryptionOptions {
    EncryptionOptions {
        keys: vec![LocalKey::new("primary", LocalKeySource::File, [byte; 32]).unwrap()],
        single_key_ok: true,
        ..Default::default()
    }
}
pub(super) async fn open(
    store: Arc<InMemory>,
    cache: Option<std::path::PathBuf>,
    options: &EncryptionOptions,
) -> Repository {
    Repository::open_encrypted(
        &RepoConfig {
            name: "encrypted".into(),
            kind: RepoType::Memory,
            conditional_writes: true,
            ..Default::default()
        },
        &OpenEnv {
            store: Some(store),
            cache_dir: cache,
            ..Default::default()
        },
        options,
    )
    .await
    .unwrap()
}
pub(super) async fn backup(repo: &Repository, path: &std::path::Path, name: &str) {
    repo.create(
        Source::from_closed_dir(path).unwrap(),
        &CreateOptions {
            name: name.into(),
            dataset_name: "private-dataset-label".into(),
            note: Some("private-note-needle".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn identical_local_key_bytes_recover_every_epoch_across_provider_kinds() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("db");
    fixture::make_db(&db);
    let expected = Store::open(&db, StoreOptions::default())
        .unwrap()
        .snapshot()
        .len();
    let store = Arc::new(InMemory::new());
    let original = EncryptionOptions {
        keys: vec![LocalKey::new("primary", LocalKeySource::Env, [81; 32]).unwrap()],
        single_key_ok: true,
        ..Default::default()
    };
    let repo = open(store.clone(), None, &original).await;
    backup(&repo, &db, "historical").await;
    repo.key_rotate(&Ctl::default()).await.unwrap();
    backup(&repo, &db, "current").await;
    let ids = repo
        .key_list()
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect::<Vec<_>>();
    for (index, source) in [
        LocalKeySource::File,
        LocalKeySource::Credential,
        LocalKeySource::Command,
        LocalKeySource::Env,
    ]
    .into_iter()
    .enumerate()
    {
        let supplied = EncryptionOptions {
            keys: vec![LocalKey::new("primary", source, [81; 32]).unwrap()],
            single_key_ok: true,
            ..Default::default()
        };
        let recovered = open(store.clone(), None, &supplied).await;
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
        let completed = recovered
            .key_add(&supplied.keys[0], &Ctl::default())
            .await
            .unwrap();
        assert_eq!(completed.into_iter().map(|s| s.id).collect::<Vec<_>>(), ids);
        assert!(
            recovered
                .key_list()
                .await
                .unwrap()
                .iter()
                .all(|s| s.source == "env")
        );
        for name in ["historical", "current"] {
            let restored = tmp.path().join(format!("restore-{index}-{name}"));
            recovered
                .restore(name, &restored, &RestoreOptions::default())
                .await
                .unwrap();
            let restored = Store::open(&restored, StoreOptions::default()).unwrap();
            assert_eq!(restored.snapshot().len(), expected);
        }
        let wrong = EncryptionOptions {
            keys: vec![LocalKey::new("primary", source, [82; 32]).unwrap()],
            single_key_ok: true,
            ..Default::default()
        };
        assert!(
            Repository::open_encrypted(
                &RepoConfig {
                    name: "encrypted".into(),
                    kind: RepoType::Memory,
                    conditional_writes: true,
                    ..Default::default()
                },
                &OpenEnv {
                    store: Some(store.clone()),
                    ..Default::default()
                },
                &wrong
            )
            .await
            .is_err()
        );
    }
}

#[tokio::test]
async fn encrypted_repository_roundtrip_dedup_append_cache_verify_and_gc() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("db");
    let id = fixture::make_big_db(&path);
    let store = Arc::new(InMemory::new());
    let opts = options(13);
    let repo = open(store.clone(), Some(tmp.path().join("cache")), &opts).await;
    backup(&repo, &path, "first").await;
    backup(&repo, &path, "same").await;
    let first = repo.manifest("first").await.unwrap();
    let same = repo.manifest("same").await.unwrap();
    assert_eq!(first.files, same.files);
    assert_eq!(same.stats.new_blobs, 0);
    assert_eq!(first.encryption.as_ref().unwrap()["epoch"], 1);
    {
        let db = Store::open(&path, StoreOptions::default()).unwrap();
        fixture::upd(&db, "INSERT DATA { <urn:private-subject> <urn:p> 99 }");
    }
    backup(&repo, &path, "append").await;
    let append = repo.manifest("append").await.unwrap();
    let old = first
        .files
        .iter()
        .find(|f| f.path.ends_with("wal.log"))
        .unwrap();
    let new = append
        .files
        .iter()
        .find(|f| f.path.ends_with("wal.log"))
        .unwrap();
    assert!(new.blobs.starts_with(&old.blobs));
    assert!(new.blobs.len() > old.blobs.len());
    let restored = tmp.path().join("restore");
    repo.restore("append", &restored, &RestoreOptions::default())
        .await
        .unwrap();
    let db = Store::open(&restored, StoreOptions::default()).unwrap();
    assert_eq!(db.dataset_id(), id);
    assert_eq!(db.head_commit().seq, append.commit.seq);
    drop(db);
    for level in [VerifyLevel::Data, VerifyLevel::Restore] {
        let report = repo
            .verify(
                &["append".into()],
                &VerifyOptions {
                    level,
                    tmp_dir: Some(tmp.path().to_owned()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(report.status, VerifyStatus::Ok);
    }
    let mut listed = store.list(None);
    while let Some(meta) = listed.try_next().await.unwrap() {
        let bytes = store
            .get(&meta.location)
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        for secret in [
            b"private-dataset-label".as_slice(),
            b"private-note-needle",
            b"urn:private-subject",
        ] {
            assert!(
                !bytes.windows(secret.len()).any(|b| b == secret),
                "{}",
                meta.location
            );
        }
    }
    let cached = std::fs::read(
        tmp.path()
            .join("cache")
            .join(repo.id().to_string())
            .join("append.json"),
    )
    .unwrap();
    assert!(!String::from_utf8_lossy(&cached).contains("private-note-needle"));
    let fresh = open(store.clone(), Some(tmp.path().join("cache")), &opts).await;
    assert_eq!(fresh.list(&Default::default()).await.unwrap().len(), 3);
    // A tampered disk cache is discarded and refetched/authenticated.
    std::fs::write(
        tmp.path()
            .join("cache")
            .join(repo.id().to_string())
            .join("append.json"),
        b"{\"manifest\":\"plaintext\"}",
    )
    .unwrap();
    let fresh = open(store.clone(), Some(tmp.path().join("cache")), &opts).await;
    assert_eq!(fresh.list(&Default::default()).await.unwrap().len(), 3);
    repo.delete("first").await.unwrap();
    repo.delete("same").await.unwrap();
    repo.delete("append").await.unwrap();
    let gc = repo
        .gc(&GcOptions {
            grace: Duration::ZERO,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(gc.deleted > 0);
    backup(&fresh, &path, "recreated").await;
    let recreated = fresh.manifest("recreated").await.unwrap();
    assert!(recreated.requires.iter().any(|f| f == "blob-generation/1"));
    fresh
        .restore(
            "recreated",
            &tmp.path().join("recreated"),
            &RestoreOptions::default(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn missing_wrong_keys_and_authenticated_tampering_fail_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("db");
    fixture::make_db(&path);
    let store = Arc::new(InMemory::new());
    let opts = options(14);
    let repo = open(store.clone(), None, &opts).await;
    backup(&repo, &path, "first").await;
    let cfg = repo.config().clone();
    let env = OpenEnv {
        store: Some(store.clone()),
        ..Default::default()
    };
    assert_eq!(
        Repository::open(&cfg, &env).await.unwrap_err().code(),
        Code::RepositoryKeyRequired
    );
    let error = Repository::open_encrypted(&cfg, &env, &options(15))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::WrongRepositoryKey);
    assert!(!error.to_string().contains(&"0f".repeat(32)));
    let manifest = repo.manifest("first").await.unwrap();
    let blob = &manifest.files[0].blobs[0];
    let key = layout::blob_key(&blob.id);
    let original = store.get(&key).await.unwrap().bytes().await.unwrap();
    let mut bad = original.to_vec();
    bad[32] ^= 1;
    store.put(&key, PutPayload::from(bad)).await.unwrap();
    let restore = tmp.path().join("failed");
    assert!(
        repo.restore("first", &restore, &RestoreOptions::default())
            .await
            .is_err()
    );
    assert!(!restore.exists());
    let report = repo
        .verify(
            &["first".into()],
            &VerifyOptions {
                level: VerifyLevel::Data,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(report.status, VerifyStatus::Error);
    assert!(report.backups[0].corrupt.contains(&blob.id));
    store.put(&key, PutPayload::from(original)).await.unwrap();
    let bytes = store
        .get(&layout::manifest_key("first"))
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    store
        .put(
            &layout::manifest_key("renamed"),
            PutPayload::from(bytes.clone()),
        )
        .await
        .unwrap();
    assert!(repo.manifest("renamed").await.is_err());
    assert!(
        repo.gc(&GcOptions {
            grace: Duration::ZERO,
            ..Default::default()
        })
        .await
        .is_err()
    );
    assert!(store.head(&key).await.is_ok());
}

#[tokio::test]
async fn rotation_keeps_historical_backups_readable_disables_cross_epoch_reuse_and_retires_safely()
{
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("db");
    fixture::make_db(&path);
    let store = Arc::new(InMemory::new());
    let opts = options(19);
    let repo = open(store.clone(), None, &opts).await;
    backup(&repo, &path, "old").await;
    let stale = open(store.clone(), None, &opts).await;
    let old = repo.manifest("old").await.unwrap();
    let slots = repo.key_list().await.unwrap();
    assert_eq!(
        repo.key_remove(slots[0].id, &Ctl::default())
            .await
            .unwrap_err()
            .code(),
        Code::LastKeySlot
    );
    let recovery = LocalKey::new("recovery", LocalKeySource::File, [20; 32]).unwrap();
    let added = repo.key_add(&recovery, &Ctl::default()).await.unwrap();
    let second = EncryptionOptions {
        keys: vec![recovery],
        single_key_ok: true,
        ..Default::default()
    };
    assert!(
        Repository::open_encrypted(
            repo.config(),
            &OpenEnv {
                store: Some(store.clone()),
                ..Default::default()
            },
            &second
        )
        .await
        .is_ok()
    );
    assert!(repo.key_remove(added[0].id, &Ctl::default()).await.unwrap());
    assert_eq!(repo.key_rotate(&Ctl::default()).await.unwrap(), 2);
    backup(&stale, &path, "new").await;
    let new = repo.manifest("new").await.unwrap();
    assert_eq!(new.encryption.as_ref().unwrap()["epoch"], 2);
    assert!(new.parent.is_none());
    let old_ids: std::collections::HashSet<_> = old
        .files
        .iter()
        .flat_map(|f| f.blobs.iter().map(|b| &b.id))
        .collect();
    assert!(
        new.files
            .iter()
            .flat_map(|f| &f.blobs)
            .all(|b| !old_ids.contains(&b.id))
    );
    repo.restore(
        "old",
        &tmp.path().join("restored"),
        &RestoreOptions::default(),
    )
    .await
    .unwrap();
    assert!(repo.key_retire(1, &Ctl::default()).await.is_err());
    // The encrypted claim must pin both its payload and its manifest epoch
    // even when no public manifest remains.
    let claim = layout::publication_key("old");
    let body = store
        .get(&layout::manifest_key("old"))
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    store.put(&claim, body.into()).await.unwrap();
    repo.delete("old").await.unwrap();
    let error = repo.key_retire(1, &Ctl::default()).await.unwrap_err();
    assert!(error.message().contains("pending backup"));
    let report = repo
        .gc(&GcOptions {
            grace: Duration::ZERO,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(report.deleted, 0);
    store.delete(&claim).await.unwrap();
    assert!(repo.key_retire(1, &Ctl::default()).await.is_err());
    repo.gc(&GcOptions {
        grace: Duration::ZERO,
        ..Default::default()
    })
    .await
    .unwrap();
    repo.key_retire(1, &Ctl::default()).await.unwrap();
    let fresh = open(store.clone(), None, &opts).await;
    assert_eq!(fresh.manifest("new").await.unwrap(), new);
    assert!(fresh.key_list().await.unwrap().iter().all(|s| s.epoch == 2));
}

#[tokio::test]
#[cfg(feature = "fs")]
async fn passphrase_and_filesystem_repository_restore_and_readonly_cancellation() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("db");
    fixture::make_db(&db);
    let opts = EncryptionOptions {
        passphrases: vec![
            Passphrase::new(
                "recovery",
                b"test passphrase with private material".to_vec(),
            )
            .unwrap(),
        ],
        single_key_ok: true,
        ..Default::default()
    };
    let cfg = RepoConfig {
        name: "fs-encrypted".into(),
        kind: RepoType::Fs,
        path: Some(tmp.path().join("repository").display().to_string()),
        conditional_writes: true,
        ..Default::default()
    };
    let repo = Repository::open_encrypted(&cfg, &OpenEnv::default(), &opts)
        .await
        .unwrap();
    backup(&repo, &db, "first").await;
    let mut readonly = cfg.clone();
    readonly.readonly = true;
    let reader = Repository::open_encrypted(&readonly, &OpenEnv::default(), &opts)
        .await
        .unwrap();
    reader
        .restore(
            "first",
            &tmp.path().join("restore"),
            &RestoreOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        reader.key_rotate(&Ctl::default()).await.unwrap_err().code(),
        Code::RepositoryReadOnly
    );
    let ctl = Ctl::default();
    ctl.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(repo.key_rotate(&ctl).await.unwrap_err().is_cancelled());
    let mut wrong = opts.clone();
    wrong.passphrases = vec![Passphrase::new("recovery", b"wrong".to_vec()).unwrap()];
    assert_eq!(
        Repository::open_encrypted(&cfg, &OpenEnv::default(), &wrong)
            .await
            .unwrap_err()
            .code(),
        Code::WrongRepositoryKey
    );
}

#[tokio::test]
async fn concurrent_initializers_open_the_same_durable_winner() {
    let store = Arc::new(InMemory::new());
    let options = options(23);
    let cfg = RepoConfig {
        name: "race".into(),
        kind: RepoType::Memory,
        conditional_writes: true,
        ..Default::default()
    };
    let env = OpenEnv {
        store: Some(store),
        ..Default::default()
    };
    let (a, b) = tokio::join!(
        Repository::open_encrypted(&cfg, &env, &options),
        Repository::open_encrypted(&cfg, &env, &options)
    );
    let a = a.unwrap();
    let b = b.unwrap();
    assert_eq!(a.id(), b.id());
    assert_eq!(a.key_list().await.unwrap().len(), 1);
    assert_eq!(b.key_list().await.unwrap().len(), 1);
}

#[tokio::test]
async fn one_request_limit_does_not_deadlock_encrypted_operations() {
    let store = Arc::new(InMemory::new());
    let opts = options(24);
    let cfg = RepoConfig {
        name: "serial".into(),
        kind: RepoType::Memory,
        conditional_writes: true,
        max_concurrency: Some(1),
        ..Default::default()
    };
    let env = OpenEnv {
        store: Some(store),
        ..Default::default()
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        let repo = Repository::open_encrypted(&cfg, &env, &opts).await.unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("db");
        fixture::make_db(&db);
        backup(&repo, &db, "first").await;
        assert_eq!(
            repo.verify(
                &["first".into()],
                &VerifyOptions {
                    level: VerifyLevel::Data,
                    ..Default::default()
                }
            )
            .await
            .unwrap()
            .status,
            VerifyStatus::Ok
        );
        repo.key_rotate(&Ctl::default()).await.unwrap();
        repo.delete("first").await.unwrap();
        repo.gc(&GcOptions {
            grace: Duration::ZERO,
            ..Default::default()
        })
        .await
        .unwrap();
        repo.key_retire(1, &Ctl::default()).await.unwrap();
    })
    .await
    .expect("serial encrypted operations must release storage permits");
}

#[tokio::test]
async fn interrupted_key_add_retries_missing_epochs_without_duplicate_slots() {
    let store = Arc::new(InMemory::new());
    let opts = options(45);
    let repo = open(store, None, &opts).await;
    repo.key_rotate(&Ctl::default()).await.unwrap();
    let recovery = LocalKey::new("recovery", LocalKeySource::Env, [46; 32]).unwrap();
    let snapshot = repo.security().await.unwrap().sealed.unwrap();
    let partial =
        slots::Slot::local(snapshot.key(1).unwrap(), &recovery, slots::SLOT_FORMAT).unwrap();
    repository::put_slot(&repo.store, &partial).await.unwrap();
    let completed = repo.key_add(&recovery, &Ctl::default()).await.unwrap();
    assert_eq!(completed.len(), 2);
    assert!(completed.iter().any(|s| s.id == partial.id));
    let again = repo.key_add(&recovery, &Ctl::default()).await.unwrap();
    assert_eq!(
        completed.iter().map(|s| s.id).collect::<Vec<_>>(),
        again.iter().map(|s| s.id).collect::<Vec<_>>()
    );
    assert_eq!(repo.key_list().await.unwrap().len(), 4);
    let different = LocalKey::new("recovery", LocalKeySource::Env, [47; 32]).unwrap();
    assert!(repo.key_add(&different, &Ctl::default()).await.is_err());
    let mut invalid = different.clone();
    invalid.label = "\ninvalid".into();
    assert!(repo.key_add(&invalid, &Ctl::default()).await.is_err());
    assert_eq!(repo.key_list().await.unwrap().len(), 4);
}

#[tokio::test]
async fn independently_initialized_repositories_cannot_exchange_encrypted_objects() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("db");
    fixture::make_db(&db);
    let opts = options(48);
    let a = Arc::new(InMemory::new());
    let b = Arc::new(InMemory::new());
    let left = open(a.clone(), None, &opts).await;
    let right = open(b.clone(), None, &opts).await;
    backup(&left, &db, "first").await;
    backup(&right, &db, "first").await;
    let lm = left.manifest("first").await.unwrap();
    let rm = right.manifest("first").await.unwrap();
    assert_ne!(left.id(), right.id());
    assert_ne!(lm.files[0].blobs[0].id, rm.files[0].blobs[0].id);
    let sealed = a
        .get(&layout::manifest_key("first"))
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    b.put(&layout::manifest_key("first"), PutPayload::from(sealed))
        .await
        .unwrap();
    assert!(right.manifest("first").await.is_err());
    assert!(
        right
            .gc(&GcOptions {
                grace: Duration::ZERO,
                ..Default::default()
            })
            .await
            .is_err()
    );
    assert!(
        b.head(&layout::blob_key(&rm.files[0].blobs[0].id))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn rotation_waits_for_an_admitted_create_and_new_writers_capture_the_new_epoch() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("db");
    fixture::make_db(&db);
    let store = Arc::new(InMemory::new());
    let opts = options(50);
    let repo = Arc::new(open(store, None, &opts).await);
    let admitted = crate::lock::acquire(
        &repo,
        crate::LockKind::Shared,
        crate::LockOperation::Create,
        &Ctl::default(),
    )
    .await
    .unwrap();
    let other = repo.clone();
    let rotating = tokio::spawn(async move { other.key_rotate(&Ctl::default()).await });
    tokio::task::yield_now().await;
    assert!(!rotating.is_finished());
    backup(&repo, &db, "before").await;
    assert_eq!(
        repo.manifest("before").await.unwrap().encryption.unwrap()["epoch"],
        1
    );
    admitted.release().await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(10), rotating)
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        2
    );
    backup(&repo, &db, "after").await;
    assert_eq!(
        repo.manifest("after").await.unwrap().encryption.unwrap()["epoch"],
        2
    );
}

pub(super) async fn marker_value(store: &InMemory) -> serde_json::Value {
    let bytes = store
        .get(&layout::marker_key())
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}
pub(super) async fn put_marker(store: &InMemory, marker: &serde_json::Value) {
    store
        .put(
            &layout::marker_key(),
            PutPayload::from(serde_json::to_vec(marker).unwrap()),
        )
        .await
        .unwrap();
}
pub(super) async fn try_open(
    store: Arc<InMemory>,
    cache: Option<std::path::PathBuf>,
    options: &EncryptionOptions,
) -> crate::Result<Repository> {
    Repository::open_encrypted(
        &RepoConfig {
            name: "encrypted".into(),
            kind: RepoType::Memory,
            conditional_writes: true,
            ..Default::default()
        },
        &OpenEnv {
            store: Some(store),
            cache_dir: cache,
            ..Default::default()
        },
        options,
    )
    .await
}

#[tokio::test]
async fn descriptor_tampering_and_epoch_rollback_fail_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = Some(tmp.path().join("cache"));
    let store = Arc::new(InMemory::new());
    let opts = options(90);
    let repo = open(store.clone(), cache.clone(), &opts).await;
    let id = repo.id();
    let rotated = repo.key_rotate(&Ctl::default()).await.unwrap();
    assert_eq!(rotated, 2);
    let good = marker_value(&store).await;
    assert!(good["encryption"]["mac"].is_string());

    // An older epoch cannot become active while a newer one is listed, even with
    // the tag removed.
    let mut flipped = good.clone();
    flipped["encryption"]["epochs"][0]["state"] = "active".into();
    flipped["encryption"]["epochs"][1]["state"] = "retired".into();
    put_marker(&store, &flipped).await;
    assert!(repo.security().await.is_err());
    flipped["encryption"].as_object_mut().unwrap().remove("mac");
    put_marker(&store, &flipped).await;
    assert!(repo.security().await.is_err());
    assert!(try_open(store.clone(), None, &opts).await.is_err());

    // Without the descriptor the repository would look like a plaintext one.
    for stripped in [serde_json::Value::Null, serde_json::json!({})] {
        let mut marker = good.clone();
        if stripped.is_null() {
            marker["encryption"] = stripped;
        } else {
            marker.as_object_mut().unwrap().remove("encryption");
        }
        put_marker(&store, &marker).await;
        assert!(repo.security().await.is_err());
        assert!(try_open(store.clone(), None, &opts).await.is_err());
    }
    put_marker(&store, &good).await;
    assert_eq!(repo.security().await.unwrap().epoch(), Some(2));

    // The epoch-1 master key leaks; the operator has rotated and now retires it.
    let leaked = {
        let snapshot = repo.security().await.unwrap().sealed.unwrap();
        let mut key = zeroize::Zeroizing::new([0; 32]);
        key.copy_from_slice(snapshot.key(1).unwrap().master.as_ref());
        key
    };
    let all_slots = repository::read_slots(&repo.store).await.unwrap();
    let old_slots: Vec<_> = all_slots.iter().filter(|s| s.epoch == 1).cloned().collect();
    let new_slots: Vec<_> = all_slots.iter().filter(|s| s.epoch == 2).cloned().collect();
    repo.key_retire(1, &Ctl::default()).await.unwrap();
    let retired = marker_value(&store).await;
    for slot in &old_slots {
        repository::put_slot(&repo.store, slot).await.unwrap();
    }

    // Re-adding the retired epoch next to the active one breaks the tag, and
    // removing the tag is refused once this host has seen an authenticated one.
    let mut readded = retired.clone();
    readded["encryption"]["epochs"]
        .as_array_mut()
        .unwrap()
        .insert(0, good["encryption"]["epochs"][0].clone());
    put_marker(&store, &readded).await;
    assert!(repo.security().await.is_err());
    readded["encryption"].as_object_mut().unwrap().remove("mac");
    put_marker(&store, &readded).await;
    assert!(repo.security().await.is_err());
    floor::forget(id);
    assert!(try_open(store.clone(), cache.clone(), &opts).await.is_err());

    // The attacker signs a descriptor that lists only the leaked epoch with the
    // leaked key, and removes the newer epoch's slots. The tag verifies, so only
    // the epoch floor stops later backups from being sealed under the leaked key.
    let mut rollback = slots::Descriptor::parse(&good["encryption"]).unwrap();
    rollback.epochs.truncate(1);
    rollback.epochs[0].state = "active".into();
    rollback
        .sign(&objects::EpochKeys::new(id, 1, leaked).unwrap())
        .unwrap();
    let mut forged = good.clone();
    forged["encryption"] = serde_json::to_value(&rollback).unwrap();
    for slot in &new_slots {
        store.delete(&repository::slot_key(slot.id)).await.unwrap();
    }
    put_marker(&store, &forged).await;
    let error = repo.security().await.err().unwrap();
    assert!(error.to_string().contains("older than"), "{error}");
    let error = try_open(store.clone(), None, &opts).await.err().unwrap();
    assert!(error.to_string().contains("older than"), "{error}");
    // After a restart the record in the cache directory still refuses it.
    floor::forget(id);
    assert!(try_open(store.clone(), cache.clone(), &opts).await.is_err());
}

#[tokio::test]
async fn unlocked_master_keys_are_cached_until_the_descriptor_changes() {
    let store = Arc::new(InMemory::new());
    let opts = options(91);
    let repo = open(store.clone(), None, &opts).await;
    let first = repo.security().await.unwrap().sealed.unwrap();
    let again = repo.security().await.unwrap().sealed.unwrap();
    assert!(Arc::ptr_eq(&first, &again));
    let other = open(store.clone(), None, &opts).await;
    assert_eq!(other.key_rotate(&Ctl::default()).await.unwrap(), 2);
    let rotated = repo.security().await.unwrap().sealed.unwrap();
    assert!(!Arc::ptr_eq(&first, &rotated));
    assert_eq!(rotated.descriptor.active(), 2);
    // The epoch-1 keys survive the refresh instead of being unwrapped again.
    assert!(Arc::ptr_eq(&first.keys[&1], &rotated.keys[&1]));
}

#[tokio::test]
async fn cached_handle_must_reject_host_epoch_rollback() {
    let store = Arc::new(InMemory::new());
    let opts = options(93);
    let stale = open(store.clone(), None, &opts).await;
    let old_marker = marker_value(&store).await;
    let old = stale.security().await.unwrap().sealed.unwrap();
    assert_eq!(old.descriptor.active(), 1);
    let other = open(store.clone(), None, &opts).await;
    assert_eq!(other.key_rotate(&Ctl::default()).await.unwrap(), 2);
    assert_eq!(other.security().await.unwrap().epoch(), Some(2));
    assert!(floor::record(stale.id(), None, &old.descriptor).is_err());
    put_marker(&store, &old_marker).await;
    assert!(
        stale.security().await.is_err(),
        "cached epoch 1 bypassed the host's epoch 2 floor"
    );
}

#[tokio::test]
async fn successful_rotation_must_advance_epoch_floor() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = Some(tmp.path().join("cache"));
    let store = Arc::new(InMemory::new());
    let opts = options(94);
    let repo = open(store.clone(), cache.clone(), &opts).await;
    let old_marker = marker_value(&store).await;
    assert_eq!(repo.key_rotate(&Ctl::default()).await.unwrap(), 2);
    put_marker(&store, &old_marker).await;
    for slot in repository::read_slots(&repo.store).await.unwrap() {
        if slot.epoch == 2 {
            store.delete(&repository::slot_key(slot.id)).await.unwrap();
        }
    }
    assert!(
        try_open(store.clone(), None, &opts).await.is_err(),
        "successful rotation did not advance the epoch floor"
    );
    floor::forget(repo.id());
    assert!(
        try_open(store, cache, &opts).await.is_err(),
        "successful rotation did not persist the epoch floor"
    );
}

#[tokio::test]
async fn planted_passphrase_slots_are_refused_before_key_derivation() {
    let store = Arc::new(InMemory::new());
    let phrase = Passphrase::new("phrase", b"correct horse".to_vec()).unwrap();
    let opts = EncryptionOptions {
        passphrases: vec![phrase],
        single_key_ok: true,
        ..Default::default()
    };
    let repo = open(store.clone(), None, &opts).await;
    let mut planted = repository::read_slots(&repo.store).await.unwrap()[0].clone();
    assert_eq!(planted.format, slots::SLOT_FORMAT);
    planted.id = uuid::Uuid::new_v4();
    repository::put_slot(&repo.store, &planted).await.unwrap();
    let error = try_open(store, None, &opts).await.err().unwrap();
    assert!(error.to_string().contains("share one label"), "{error}");
}

#[tokio::test]
async fn repository_copy_rekeys_blobs_and_restores_after_destination_rotation() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("db");
    fixture::make_db(&db);
    let source = open(Arc::new(InMemory::new()), None, &options(23)).await;
    let destination = open(Arc::new(InMemory::new()), None, &options(24)).await;
    backup(&source, &db, "encrypted").await;
    backup(&source, &db, "second").await;
    let before = source.manifest("encrypted").await.unwrap();
    let selection = crate::CopyOptions::default();
    let plaintext = fixture::memory_repo().await;
    assert_eq!(
        source
            .copy_to(&plaintext, &selection)
            .await
            .unwrap_err()
            .code(),
        Code::InvalidRequest
    );
    source
        .copy_to(
            &plaintext,
            &crate::CopyOptions {
                allow_plaintext_destination: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(
        plaintext
            .manifest("encrypted")
            .await
            .unwrap()
            .encryption
            .is_none()
    );

    let copied = source.copy_to(&destination, &selection).await.unwrap();
    assert_eq!(copied.copied.len(), 2);
    let after = destination.manifest("encrypted").await.unwrap();
    for (a, b) in before.files.iter().zip(&after.files) {
        assert_eq!(a.sha256, b.sha256);
        for (plain, rekeyed) in a.blobs.iter().zip(&b.blobs) {
            assert_ne!(plain.id, rekeyed.id);
        }
    }
    assert_eq!(after.id, before.id);
    assert!(copied.uploaded_blobs <= after.stats.blobs);
    destination.key_rotate(&Ctl::default()).await.unwrap();
    let report = source.copy_to(&destination, &selection).await.unwrap();
    assert_eq!(report.already_present, copied.copied);
    assert_eq!(report.uploaded_blobs, 0);
    let restored = temp.path().join("restored");
    destination
        .restore("encrypted", &restored, &RestoreOptions::default())
        .await
        .unwrap();
    assert!(restored.join("CURRENT").exists());
}

#[tokio::test]
async fn encrypted_fastcdc_uses_epoch_keys_for_capture_copy_and_restore() {
    use crate::{CopyOptions, RepositoryOptions, chunking};

    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("db");
    fixture::make_db(&db);
    {
        let store = Store::open(&db, fixture::flat_options()).unwrap();
        let mut seed = 541_987_u64;
        for index in 0..26 {
            let literal: String = (0..1 << 20)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    char::from(b'a' + (seed % 26) as u8)
                })
                .collect();
            fixture::upd(
                &store,
                &format!("INSERT DATA {{ <urn:s{index}> <urn:p> \"{literal}\" }}"),
            );
        }
        store.compact().unwrap();
    }
    let generation = std::fs::read_to_string(db.join("CURRENT")).unwrap();
    let path = format!("{}/vocab.dat", generation.trim());
    let vocabulary = std::fs::read(db.join(&path)).unwrap();
    assert!(vocabulary.len() >= 24 << 20);
    let cfg = RepoConfig {
        name: "encrypted-cdc".into(),
        kind: RepoType::Memory,
        conditional_writes: true,
        ..Default::default()
    };
    let env = OpenEnv {
        store: Some(Arc::new(InMemory::new())),
        ..Default::default()
    };
    let open_options = RepositoryOptions {
        content_defined_chunking: true,
        ..Default::default()
    };
    let source_keys = options(71);
    let first = Repository::open_encrypted_with_options(&cfg, &env, &source_keys, &open_options)
        .await
        .unwrap();
    assert_eq!(first.marker().format, 2);
    assert_eq!(first.marker().chunking, Some(chunking::V1));
    assert!(first.marker().encryption.is_some());
    let source = Repository::open_encrypted(&cfg, &env, &source_keys)
        .await
        .unwrap();
    assert_eq!(source.marker().format, 2);
    assert_eq!(source.id(), first.id());
    drop(first);

    let target = Repository::open_encrypted_with_options(
        &cfg,
        &OpenEnv::default(),
        &options(90),
        &open_options,
    )
    .await
    .unwrap();
    let target_security = target.security().await.unwrap();
    let before_security = source.security().await.unwrap();
    let cut_points = |security: &crate::security::Security| {
        // Hold the HKDF salt fixed to isolate the contribution of the epoch key.
        let gear = chunking::gear(source.id(), security).unwrap();
        let mut boundaries = chunking::Boundaries::default();
        let mut remaining = vocabulary.as_slice();
        let mut lengths = Vec::new();
        while !remaining.is_empty() {
            let (length, _) = boundaries.take(remaining, &gear);
            lengths.push(length as u64);
            remaining = &remaining[length..];
        }
        lengths
    };
    let sizes = |manifest: &crate::Manifest| {
        assert!(
            manifest
                .requires
                .iter()
                .any(|feature| feature == chunking::FEATURE)
        );
        let file = manifest
            .files
            .iter()
            .find(|file| file.path == path)
            .unwrap();
        assert_eq!(file.chunker, Some(chunking::Chunker::FastCdc2016));
        assert!(file.blobs.len() > 1);
        file.blobs.iter().map(|blob| blob.size).collect::<Vec<_>>()
    };

    backup(&source, &db, "before").await;
    let before = source.manifest("before").await.unwrap();
    assert_eq!(before.encryption.as_ref().unwrap()["epoch"], 1);
    assert_eq!(sizes(&before), cut_points(&before_security));
    assert_ne!(sizes(&before), cut_points(&target_security));
    assert_ne!(
        sizes(&before),
        cut_points(&crate::security::Security::default())
    );

    source.key_rotate(&Ctl::default()).await.unwrap();
    backup(&source, &db, "after").await;
    let after = source.manifest("after").await.unwrap();
    assert_eq!(after.encryption.as_ref().unwrap()["epoch"], 2);
    assert_eq!(sizes(&after), cut_points(&source.security().await.unwrap()));
    assert_ne!(sizes(&before), sizes(&after));

    backup(&target, &db, "native").await;
    let native_sizes = sizes(&target.manifest("native").await.unwrap());
    let report = source
        .copy_to(&target, &CopyOptions::default())
        .await
        .unwrap();
    assert_eq!(report.copied, ["after", "before"]);
    for name in ["before", "after"] {
        let copied = target.manifest(name).await.unwrap();
        assert_eq!(sizes(&copied), native_sizes);
        assert_eq!(copied.encryption.as_ref().unwrap()["epoch"], 1);
        for (prefix, repo) in [("source", &source), ("target", &target)] {
            let restored = temp.path().join(format!("{prefix}-{name}"));
            repo.restore(name, &restored, &RestoreOptions::default())
                .await
                .unwrap();
            assert_eq!(std::fs::read(restored.join(&path)).unwrap(), vocabulary);
        }
    }
}

#[tokio::test]
async fn encrypted_paged_manifest_roundtrip_and_tampering() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("db");
    fixture::make_big_db(&path);
    let store = Arc::new(InMemory::new());
    let repo = open(store.clone(), None, &options(13)).await;
    backup(&repo, &path, "large").await;
    let mut m = repo.manifest("large").await.unwrap();
    m.note = Some("private-needle".repeat(1_250_000));
    let security = repo.security().await.unwrap();
    let (payload, cache) = crate::manifest::encode(&m, &security, &Ctl::default()).unwrap();
    assert!(cache.is_none());
    let key = layout::manifest_key("large");
    store.put(&key, payload).await.unwrap();
    let (roundtrip, mut bytes) =
        crate::manifest::read_manifest(store.get(&key).await.unwrap(), "large", &security)
            .await
            .unwrap();
    assert_eq!(roundtrip.note, m.note);
    assert!(!bytes.windows(14).any(|w| w == b"private-needle"));
    *bytes.last_mut().unwrap() ^= 1;
    store.put(&key, bytes.into()).await.unwrap();
    assert!(
        crate::manifest::read_manifest(store.get(&key).await.unwrap(), "large", &security)
            .await
            .is_err()
    );
}

pub(super) fn recovery_pair(suite: RecipientSuite, label: &str) -> (Recipient, EncryptionOptions) {
    let made = generate_identity(suite).unwrap();
    let recipient = Recipient::parse(label, made.recipient.as_bytes()).unwrap();
    let identity = RecoveryIdentity::parse(label, &made.identity).unwrap();
    let recovery = EncryptionOptions {
        identities: vec![identity],
        ..Default::default()
    };
    (recipient, recovery)
}

#[tokio::test]
async fn recovery_identities_restore_every_epoch_read_only() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("db");
    fixture::make_db(&db);
    for (n, suite) in RecipientSuite::ALL.into_iter().enumerate() {
        let store = Arc::new(InMemory::new());
        let (configured, recovery) = recovery_pair(suite, "configured");
        let (added, added_recovery) = recovery_pair(suite, "added");
        let mut opts = options(60);
        opts.recipients.push(configured);
        let repo = open(store.clone(), None, &opts).await;
        backup(&repo, &db, "first").await;
        let slots = repo
            .key_add_recipient(&added, &Ctl::default())
            .await
            .unwrap();
        let again = repo
            .key_add_recipient(&added, &Ctl::default())
            .await
            .unwrap();
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0].id, again[0].id);
        assert_eq!(slots[0].source, "recipient");
        let (mut other, _) = recovery_pair(suite, "added");
        assert!(
            repo.key_add_recipient(&other, &Ctl::default())
                .await
                .is_err()
        );
        other.label = "\n".into();
        assert!(
            repo.key_add_recipient(&other, &Ctl::default())
                .await
                .is_err()
        );
        // Rotation wraps the new epoch to the configured recipient only.
        repo.key_rotate(&Ctl::default()).await.unwrap();
        backup(&repo, &db, "second").await;
        let error = try_open(store.clone(), None, &added_recovery)
            .await
            .err()
            .unwrap();
        assert_eq!(error.code(), Code::WrongRepositoryKey);

        let recovered = open(store.clone(), None, &recovery).await;
        assert!(recovered.readonly());
        for name in ["first", "second"] {
            let target = tmp.path().join(format!("restored-{n}-{name}"));
            recovered
                .restore(name, &target, &RestoreOptions::default())
                .await
                .unwrap();
            assert!(target.join("CURRENT").exists());
        }
        let copied = open(Arc::new(InMemory::new()), None, &options(61)).await;
        let report = recovered
            .copy_to(&copied, &crate::CopyOptions::default())
            .await
            .unwrap();
        assert_eq!(report.copied.len(), 2);

        let source = Source::from_closed_dir(&db).unwrap();
        let create = CreateOptions {
            name: "refused".into(),
            dataset_name: "private".into(),
            ..Default::default()
        };
        assert!(recovered.create(source, &create).await.is_err());
        assert!(recovered.key_rotate(&Ctl::default()).await.is_err());
        let key = LocalKey::new("mine", LocalKeySource::File, [62; 32]).unwrap();
        assert!(recovered.key_add(&key, &Ctl::default()).await.is_err());
    }
    // An identity never initializes a repository.
    let store = Arc::new(InMemory::new());
    let (_, recovery) = recovery_pair(RecipientSuite::MlKem1024, "alone");
    assert!(try_open(store.clone(), None, &recovery).await.is_err());
    assert!(store.list(None).try_next().await.unwrap().is_none());
}

#[tokio::test]
async fn planted_recipient_slots_are_refused_and_never_raise_the_epoch_floor() {
    let store = Arc::new(InMemory::new());
    let (recipient, recovery) = recovery_pair(RecipientSuite::MlKem1024, "offline");
    let mut opts = options(63);
    opts.recipients.push(recipient.clone());
    let repo = open(store.clone(), None, &opts).await;
    let id = repo.id();
    let good = marker_value(&store).await;

    // Anyone can wrap a master key of their own to the public key. Next to the real
    // slot it fails for the operator and for the identity.
    let planted = zeroize::Zeroizing::new([64; 32]);
    let forged = objects::EpochKeys::new(id, 1, planted).unwrap();
    let slot = slots::Slot::recipient(&forged, &recipient, slots::SLOT_FORMAT).unwrap();
    repository::put_slot(&repo.store, &slot).await.unwrap();
    assert!(try_open(store.clone(), None, &opts).await.is_err());
    assert!(try_open(store.clone(), None, &recovery).await.is_err());
    store.delete(&repository::slot_key(slot.id)).await.unwrap();
    open(store.clone(), None, &opts).await;

    // A bucket writer can replace the whole repository with one of their own at a later
    // epoch. The identity cannot tell, but the handle is read-only and the genuine
    // repository still opens on this host afterwards.
    let original = repository::read_slots(&repo.store).await.unwrap();
    let planted = zeroize::Zeroizing::new([65; 32]);
    let forged = objects::EpochKeys::new(id, 9, planted).unwrap();
    let mut descriptor = slots::Descriptor::new();
    descriptor.epochs[0].epoch = 9;
    descriptor.sign(&forged).unwrap();
    let mut marker = good.clone();
    marker["encryption"] = serde_json::to_value(&descriptor).unwrap();
    for slot in &original {
        store.delete(&repository::slot_key(slot.id)).await.unwrap();
    }
    let slot = slots::Slot::recipient(&forged, &recipient, slots::SLOT_FORMAT).unwrap();
    repository::put_slot(&repo.store, &slot).await.unwrap();
    put_marker(&store, &marker).await;
    assert!(open(store.clone(), None, &recovery).await.readonly());
    assert!(try_open(store.clone(), None, &opts).await.is_err());
    store.delete(&repository::slot_key(slot.id)).await.unwrap();
    for slot in &original {
        repository::put_slot(&repo.store, slot).await.unwrap();
    }
    put_marker(&store, &good).await;
    open(store, None, &opts).await;
}

/// A repository as a release before scheme 2 left it: a scheme 1 marker and one format 2
/// slot, both from the independent vectors.
#[tokio::test]
async fn scheme_1_repositories_keep_working_and_copy_into_scheme_2() {
    let vectors: serde_json::Value =
        serde_json::from_str(include_str!("testdata/recipient-vectors.json")).unwrap();
    let store = Arc::new(InMemory::new());
    let id = uuid::Uuid::parse_str(vectors["repository"].as_str().unwrap()).unwrap();
    let mut marker = layout::Marker::new(id, crate::now_rfc3339());
    marker.hash = "hmac-sha256".into();
    marker.encryption = Some(vectors["repositories"][0]["descriptor"].clone());
    store
        .put(&layout::marker_key(), PutPayload::from(marker.to_bytes()))
        .await
        .unwrap();
    let slot = &vectors["slots"][0];
    let slot_id = uuid::Uuid::parse_str(slot["id"].as_str().unwrap()).unwrap();
    store
        .put(
            &repository::slot_key(slot_id),
            PutPayload::from(serde_json::to_vec(slot).unwrap()),
        )
        .await
        .unwrap();

    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("db");
    fixture::make_db(&db);
    let opts = options(0x24);
    let repo = open(store.clone(), None, &opts).await;
    backup(&repo, &db, "first").await;
    let (recipient, recovery) = recovery_pair(RecipientSuite::MlKem1024, "offline");
    repo.key_add_recipient(&recipient, &Ctl::default())
        .await
        .unwrap();
    open(store.clone(), None, &recovery).await;
    repo.key_rotate(&Ctl::default()).await.unwrap();
    backup(&repo, &db, "second").await;
    let after = marker_value(&store).await;
    assert_eq!(after["encryption"]["scheme"], "sparkles-repo-v1");
    assert_eq!(after["hash"], "hmac-sha256");
    for name in ["first", "second"] {
        let encryption = repo.manifest(name).await.unwrap().encryption.unwrap();
        assert_eq!(encryption["scheme"], "sparkles-repo-v1");
        let target = tmp.path().join(name);
        repo.restore(name, &target, &RestoreOptions::default())
            .await
            .unwrap();
    }

    let mut strict = opts.clone();
    strict.policy = KeyPolicy::Cnsa2;
    let error = try_open(store, None, &strict).await.err().unwrap();
    assert!(error.to_string().contains("cnsa-2.0"), "{error}");
    let target = Arc::new(InMemory::new());
    let copied = open(target.clone(), None, &strict).await;
    repo.copy_to(&copied, &crate::CopyOptions::default())
        .await
        .unwrap();
    let marker = marker_value(&target).await;
    assert_eq!(marker["encryption"]["scheme"], "sparkles-repo-v2");
    assert_eq!(marker["hash"], "hmac-sha384-256");
    let phrase = Passphrase::new("phrase", b"words".to_vec()).unwrap();
    assert!(
        copied
            .key_add_passphrase(&phrase, &Ctl::default())
            .await
            .is_err()
    );
    let (hybrid, _) = recovery_pair(RecipientSuite::P384MlKem1024, "hybrid");
    assert!(
        copied
            .key_add_recipient(&hybrid, &Ctl::default())
            .await
            .is_err()
    );
    let (allowed, _) = recovery_pair(RecipientSuite::MlKem1024, "offline");
    copied
        .key_add_recipient(&allowed, &Ctl::default())
        .await
        .unwrap();
}
