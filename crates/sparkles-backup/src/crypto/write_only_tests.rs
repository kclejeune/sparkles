//! Write-only repositories (spec F11 §6.5, acceptance A13).
use super::super::{
    KeyPolicy, RecipientSuite, RecoveryIdentity,
    data::{DataKey, Header},
    generate_identity,
    tests::{backup, marker_value, open, options, put_marker, try_open},
};
use super::*;
use crate::{
    CopyOptions, CreateOptions, GcOptions, Manifest, RestoreOptions, Source, VerifyLevel,
    VerifyOptions, VerifyStatus, fixture,
};
use object_store::memory::InMemory;
use sparkles_core::store::{Store, StoreOptions};
use std::{collections::BTreeSet, path::Path};

/// Both halves of a key pair.
#[derive(Clone)]
struct Pair {
    recipient: Recipient,
    identity: RecoveryIdentity,
}
fn pair(label: &str, suite: RecipientSuite) -> Pair {
    let made = generate_identity(suite).unwrap();
    Pair {
        recipient: Recipient::parse(label, made.recipient.as_bytes()).unwrap(),
        identity: RecoveryIdentity::parse(label, &made.identity).unwrap(),
    }
}
fn mlkem(label: &str) -> Pair {
    pair(label, RecipientSuite::MlKem1024)
}
fn public(pairs: &[&Pair]) -> Vec<Recipient> {
    pairs.iter().map(|pair| pair.recipient.clone()).collect()
}
fn writer(byte: u8, readers: &[&Pair]) -> EncryptionOptions {
    EncryptionOptions {
        recipients: public(readers),
        write_only: true,
        ..options(byte)
    }
}
fn reader(pair: &Pair) -> EncryptionOptions {
    EncryptionOptions {
        identities: vec![pair.identity.clone()],
        ..Default::default()
    }
}
fn both(byte: u8, pair: &Pair) -> EncryptionOptions {
    EncryptionOptions {
        identities: vec![pair.identity.clone()],
        ..options(byte)
    }
}
fn level(level: VerifyLevel, tmp: &Path) -> VerifyOptions {
    VerifyOptions {
        level,
        tmp_dir: Some(tmp.to_owned()),
        ..Default::default()
    }
}
fn ids(m: &Manifest) -> BTreeSet<String> {
    let blobs = m.files.iter().flat_map(|f| &f.blobs);
    blobs.map(|b| b.id.clone()).collect()
}
async fn listed(repo: &Repository) -> Vec<String> {
    let snapshot = repo.security().await.unwrap().sealed.unwrap();
    assert_eq!(
        slots::recipient_list(snapshot.recipients().unwrap()),
        snapshot.descriptor.recipients
    );
    snapshot.descriptor.recipients.clone()
}
async fn refused_restore(repo: &Repository, name: &str, target: &Path) -> Code {
    let error = repo
        .restore(name, target, &RestoreOptions::default())
        .await
        .unwrap_err();
    assert!(!target.exists());
    error.code()
}
async fn restores(repo: &Repository, name: &str, db: &Path, tmp: &Path) {
    let target = tmp.join(format!("restored-{}", Uuid::new_v4()));
    repo.restore(name, &target, &RestoreOptions::default())
        .await
        .unwrap();
    let restored = Store::open(&target, StoreOptions::default()).unwrap();
    let original = Store::open(db, StoreOptions::default()).unwrap();
    assert_eq!(restored.dataset_id(), original.dataset_id());
    assert_eq!(restored.snapshot().len(), original.snapshot().len());
}
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}
async fn stored(store: &InMemory, id: &str) -> Vec<u8> {
    let got = store.get(&layout::blob_key(id)).await.unwrap();
    got.bytes().await.unwrap().to_vec()
}
/// The end of the wraps in a stored blob, where the header's tag starts.
fn wraps_end(blob: &[u8]) -> usize {
    32 + usize::from(u16::from_le_bytes([blob[12], blob[13]]))
}
async fn wraps(store: &InMemory, ids: &BTreeSet<String>) -> BTreeSet<Vec<u8>> {
    let mut out = BTreeSet::new();
    for id in ids {
        let blob = stored(store, id).await;
        out.insert(blob[32..wraps_end(&blob)].to_vec());
    }
    out
}

#[tokio::test]
async fn a_writer_backs_up_and_manages_what_only_an_identity_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("db");
    fixture::make_big_db(&db);
    let (ops, spare) = (mlkem("ops"), pair("spare", RecipientSuite::P384MlKem1024));
    let store = Arc::new(InMemory::new());
    let opts = writer(1, &[&ops, &spare]);
    let repo = open(store.clone(), Some(tmp.path().join("cache")), &opts).await;
    let marker = marker_value(&store).await;
    assert_eq!(marker["encryption"]["writeOnly"], true);
    assert_eq!(marker["encryption"]["scheme"], "sparkles-repo-v2");
    let recipients = marker["encryption"]["recipients"].as_array().unwrap();
    assert_eq!(recipients.len(), 2);
    backup(&repo, &db, "first").await;
    backup(&repo, &db, "same").await;
    let first = repo.manifest("first").await.unwrap();
    let same = repo.manifest("same").await.unwrap();
    assert_eq!(first.files, same.files);
    assert_eq!(same.stats.new_blobs, 0);
    {
        let live = Store::open(&db, StoreOptions::default()).unwrap();
        fixture::upd(&live, "INSERT DATA { <urn:added> <urn:p> 99 }");
    }
    backup(&repo, &db, "append").await;
    let append = repo.manifest("append").await.unwrap();
    assert!(append.stats.reused_blobs > 0 && append.stats.new_blobs > 0);
    // Each operation that stores blobs has its own data key.
    let first_wraps = wraps(&store, &ids(&first)).await;
    assert_eq!(first_wraps.len(), 1);
    let append_wraps = wraps(&store, &ids(&append)).await;
    assert_eq!(append_wraps.len(), 2);
    assert!(append_wraps.is_superset(&first_wraps));

    // The writer lists, checks presence, applies retention and collects garbage.
    assert_eq!(repo.scan_manifests().await.unwrap().0.len(), 3);
    let exists = repo
        .verify(&[], &level(VerifyLevel::Exists, tmp.path()))
        .await
        .unwrap();
    assert_eq!(exists.status, VerifyStatus::Ok);
    assert!(repo.delete("same").await.unwrap());
    let gc = GcOptions {
        grace: std::time::Duration::ZERO,
        ..Default::default()
    };
    repo.gc(&gc).await.unwrap();

    // It reads no content, with any operation, and leaves no target behind.
    let error = repo.check_read_capability().await.unwrap_err();
    assert_eq!(error.code(), Code::ReadCapabilityRequired);
    assert_eq!(error.code().http_status(), 403);
    let target = tmp.path().join("refused");
    assert_eq!(
        refused_restore(&repo, "append", &target).await,
        Code::ReadCapabilityRequired
    );
    for names in [vec![], vec!["append".to_string()]] {
        for verify in [VerifyLevel::Data, VerifyLevel::Restore] {
            let error = repo
                .verify(&names, &level(verify, tmp.path()))
                .await
                .unwrap_err();
            assert_eq!(error.code(), Code::ReadCapabilityRequired);
        }
    }
    // Neither the writer's master key nor a key derived from it opens a blob.
    let blob = &append.files[0].blobs[0];
    let snapshot = repo.security().await.unwrap().sealed.unwrap();
    let bytes = stored(&store, &blob.id).await;
    let error = snapshot.open_blob(&bytes, &blob.id, blob.size).unwrap_err();
    assert_eq!(error.code(), Code::ReadCapabilityRequired);
    let active = snapshot.active();
    assert!(active.open_blob(&bytes, &blob.id, blob.size).is_err());

    // Every recipient restores and verifies with its identity alone, but writes nothing.
    for pair in [&ops, &spare] {
        let recovery = open(store.clone(), None, &reader(pair)).await;
        recovery.check_read_capability().await.unwrap();
        assert!(recovery.key_rotate(&Ctl::default()).await.is_err());
        restores(&recovery, "append", &db, tmp.path()).await;
        for verify in [VerifyLevel::Data, VerifyLevel::Restore] {
            let report = recovery
                .verify(&[], &level(verify, tmp.path()))
                .await
                .unwrap();
            assert_eq!(report.status, VerifyStatus::Ok);
        }
    }
    // A foreign identity opens nothing, and adds no read capability to a writer. That is
    // not reported as corruption.
    let foreign = mlkem("foreign");
    let error = try_open(store.clone(), None, &reader(&foreign)).await;
    assert_eq!(error.err().unwrap().code(), Code::WrongRepositoryKey);
    let mixed = open(store.clone(), None, &both(1, &foreign)).await;
    assert_eq!(
        refused_restore(&mixed, "append", &target).await,
        Code::ReadCapabilityRequired
    );
    let error = mixed
        .verify(&[], &level(VerifyLevel::Data, tmp.path()))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::ReadCapabilityRequired);
    // The writer key with the right identity both reads and writes.
    let full = open(store.clone(), None, &both(1, &ops)).await;
    restores(&full, "append", &db, tmp.path()).await;
    backup(&full, &db, "full").await;
}

#[tokio::test]
async fn tampered_blobs_and_unknown_versions_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("db");
    fixture::make_db(&db);
    let ops = pair("ops", RecipientSuite::P384);
    let store = Arc::new(InMemory::new());
    let repo = open(store.clone(), None, &writer(2, &[&ops])).await;
    backup(&repo, &db, "b").await;
    let m = repo.manifest("b").await.unwrap();
    let blob = m.files.iter().flat_map(|f| &f.blobs).next().unwrap();
    let recovery = open(store.clone(), None, &reader(&ops)).await;
    let security = recovery.security().await.unwrap();
    let writing = repo.security().await.unwrap().sealed.unwrap();
    let valid = stored(&store, &blob.id).await;
    let plain = security.decode(&valid, &blob.id, blob.size).unwrap();
    assert_eq!(security.blob_id(&plain), blob.id);
    assert_eq!(writing.check_orphan(&valid, &blob.id).unwrap(), 1);
    let header = wraps_end(&valid) + 48;
    // One byte of each header field, of each part of the wrap and of the ciphertext.
    for at in (0..header).chain([header, valid.len() - 1]) {
        let mut bad = valid.clone();
        bad[at] ^= 1;
        assert!(
            security.decode(&bad, &blob.id, blob.size).is_err(),
            "byte {at}"
        );
        // A writer authenticates the header, and not the content.
        let checked = writing.check_orphan(&bad, &blob.id);
        assert_eq!(checked.is_err(), at < header, "byte {at}");
    }
    for end in [0, 31, 32, header - 1, header, valid.len() - 1] {
        let cut = &valid[..end];
        assert!(security.decode(cut, &blob.id, blob.size).is_err());
    }
    let other = "0".repeat(64);
    assert!(Header::parse(&valid).is_ok());
    assert!(security.decode(&valid, &other, blob.size).is_err());
    assert!(writing.check_orphan(&valid, &other).is_err());
    let mut newer = valid.clone();
    newer[7] = 2;
    for error in [
        security.decode(&newer, &blob.id, blob.size).unwrap_err(),
        writing.check_orphan(&newer, &blob.id).unwrap_err(),
    ] {
        assert_eq!(error.code(), Code::IncompatibleFormat);
        assert!(error.to_string().contains("newer release"), "{error}");
    }

    // A writer that swaps in wraps of another key under a valid tag changes nothing for
    // the content, which stays bound to its own key.
    let foreign = DataKey::generate(repo.id(), 1, &public(&[&ops])).unwrap();
    let resealed = writing.active().seal_data_blob(&foreign, &plain).unwrap();
    assert_eq!(resealed.id, blob.id);
    let mut spliced = resealed.bytes[..header].to_vec();
    spliced.extend_from_slice(&valid[header..]);
    writing.check_orphan(&spliced, &blob.id).unwrap();
    let error = security.decode(&spliced, &blob.id, blob.size).unwrap_err();
    assert_eq!(error.code(), Code::InvalidBackup);
    // A blob under the ordinary scheme is refused even when the master key sealed it.
    let ordinary = writing.active().seal_blob(&plain, true).unwrap();
    assert!(
        security
            .decode(&ordinary.bytes, &blob.id, blob.size)
            .is_err()
    );
    assert!(writing.check_orphan(&ordinary.bytes, &blob.id).is_err());

    // Corrupt ciphertext in the store: an exists check passes, a data check finds it.
    let mut bad = valid.clone();
    *bad.last_mut().unwrap() ^= 1;
    let key = layout::blob_key(&blob.id);
    store.put(&key, PutPayload::from(bad)).await.unwrap();
    let report = repo
        .verify(&[], &level(VerifyLevel::Exists, tmp.path()))
        .await
        .unwrap();
    assert_eq!(report.status, VerifyStatus::Ok);
    let report = recovery
        .verify(&[], &level(VerifyLevel::Data, tmp.path()))
        .await
        .unwrap();
    assert_eq!(report.status, VerifyStatus::Error);
    assert_eq!(report.backups[0].corrupt, std::slice::from_ref(&blob.id));

    // A data key format of a newer release is not corruption, for verification or restore.
    let target = tmp.path().join("unread");
    store.put(&key, PutPayload::from(newer)).await.unwrap();
    for names in [vec![], vec!["b".to_string()]] {
        for verify in [VerifyLevel::Data, VerifyLevel::Restore] {
            let error = recovery
                .verify(&names, &level(verify, tmp.path()))
                .await
                .unwrap_err();
            assert_eq!(error.code(), Code::IncompatibleFormat);
            assert_eq!(error.body()["blob"], blob.id);
        }
    }
    assert_eq!(
        refused_restore(&recovery, "b", &target).await,
        Code::IncompatibleFormat
    );

    // Neither is a host that has no protected memory left for the data key.
    store.put(&key, PutPayload::from(valid)).await.unwrap();
    let limited = open(store.clone(), None, &reader(&ops)).await;
    let snapshot = limited.security().await.unwrap().sealed.unwrap();
    snapshot.refuse_key_memory(true);
    for verify in [VerifyLevel::Data, VerifyLevel::Restore] {
        let error = limited
            .verify(&[], &level(verify, tmp.path()))
            .await
            .unwrap_err();
        assert_eq!(error.code(), Code::InvalidConfig);
        assert!(error.to_string().contains("memory"), "{error}");
    }
    assert_eq!(
        refused_restore(&limited, "b", &target).await,
        Code::InvalidConfig
    );
    snapshot.refuse_key_memory(false);
    let report = limited
        .verify(&[], &level(VerifyLevel::Data, tmp.path()))
        .await
        .unwrap();
    assert_eq!(report.status, VerifyStatus::Ok);
}

#[tokio::test]
async fn stored_sizes_stay_within_the_limits() {
    let store = Arc::new(InMemory::new());
    let suite = RecipientSuite::P384MlKem1024;
    let pairs: Vec<_> = (0..7).map(|i| pair(&format!("r{i}"), suite)).collect();
    let mut opts = writer(3, &pairs.iter().collect::<Vec<_>>());
    let repo = open(store.clone(), None, &opts).await;
    let security = repo.security().await.unwrap();
    let noise: Vec<u8> = (0..4096)
        .flat_map(|_| Uuid::new_v4().into_bytes())
        .collect();
    for plain in [&noise[..0], &noise[..1], &noise[..1000], &noise[..]] {
        let payload = security
            .encode(bytes::Bytes::copy_from_slice(plain))
            .unwrap();
        let (size, stored) = (plain.len() as u64, payload.content_length() as u64);
        assert!(security.plausible_size(size, stored));
        assert!(stored <= security.blob_limit(size).unwrap());
    }
    assert!(!security.plausible_size(0, 48));
    // The most recipients a repository can have still fit its format.
    let ninth: Vec<_> = (0..9).map(|i| pair(&format!("r{i}"), suite)).collect();
    let keys = ninth
        .iter()
        .map(|p| p.recipient.clone())
        .collect::<Vec<_>>();
    DataKey::generate(repo.id(), 1, &keys[..8]).unwrap();
    assert!(DataKey::generate(repo.id(), 1, &keys).is_err());
    assert!(DataKey::generate(repo.id(), 1, &[]).is_err());
    opts.recipients = keys[..8].to_vec();
    let error = try_open(Arc::new(InMemory::new()), None, &opts).await;
    assert_eq!(error.err().unwrap().code(), Code::InvalidConfig);
}

#[tokio::test]
async fn the_marker_and_slots_cannot_change_the_readers() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("db");
    fixture::make_db(&db);
    let (ops, spare, attacker) = (mlkem("ops"), mlkem("spare"), mlkem("attacker"));
    let store = Arc::new(InMemory::new());
    let opts = writer(4, &[&ops, &spare]);
    let repo = open(store.clone(), None, &opts).await;
    backup(&repo, &db, "b").await;
    let marker = marker_value(&store).await;
    let hash = slots::recipient_list(&public(&[&attacker])).remove(0);
    let refuse = |edit: fn(&mut serde_json::Value, &str)| {
        let mut bad = marker.clone();
        edit(&mut bad["encryption"], &hash);
        let (store, opts) = (store.clone(), options(4));
        async move {
            put_marker(&store, &bad).await;
            // Without a cache directory this host remembers nothing of the repository.
            try_open(store, None, &opts).await.err().unwrap().code()
        }
    };
    // Every edit that parses fails the descriptor's tag or disagrees with the slots.
    for (edit, code) in [
        (
            (|e, to| e["recipients"][0] = to.into()) as fn(&mut serde_json::Value, &str),
            Code::InvalidBackup,
        ),
        (
            |e, _| {
                e["recipients"].as_array_mut().unwrap().pop();
            },
            Code::InvalidBackup,
        ),
        (
            |e, _| {
                e["writeOnly"] = false.into();
                e.as_object_mut().unwrap().remove("recipients");
            },
            Code::InvalidConfig,
        ),
        (
            |e, _| {
                e.as_object_mut().unwrap().remove("mac");
            },
            Code::InvalidBackup,
        ),
        (
            |e, _| e["writeOnly"] = false.into(),
            Code::IncompatibleRepository,
        ),
        (
            |e, _| e["recipients"] = serde_json::json!([]),
            Code::IncompatibleRepository,
        ),
        (
            |e, to| e["recipients"] = serde_json::json!([to, to]),
            Code::IncompatibleRepository,
        ),
        (
            |e, _| e["recipients"][0] = "recipient:00".into(),
            Code::IncompatibleRepository,
        ),
        (
            |e, _| {
                e["scheme"] = "sparkles-repo-v1".into();
                e["ids"] = "hmac-sha256".into();
                e["kdf"] = "hkdf-sha256".into();
                e.as_object_mut().unwrap().remove("mac");
            },
            Code::IncompatibleRepository,
        ),
    ] {
        assert_eq!(refuse(edit).await, code);
    }
    put_marker(&store, &marker).await;

    // Without one recipient's slot the writer refuses to seal, so that no backup leaves
    // that recipient out. Other handles still read.
    let slots = repository::read_slots(&repo.store).await.unwrap();
    assert!(slots.iter().all(|s| s.format == 4 && s.write_only()));
    let lost = slots
        .iter()
        .find(|s| s.kek_id == spare.recipient.kek_id())
        .unwrap();
    store.delete(&repository::slot_key(lost.id)).await.unwrap();
    let writer = open(store.clone(), None, &opts).await;
    let backed_up = tmp.path().join("backed-up");
    copy_dir(&db, &backed_up);
    {
        let live = Store::open(&db, StoreOptions::default()).unwrap();
        fixture::upd(&live, "INSERT DATA { <urn:added> <urn:p> 1 }");
    }
    let create = CreateOptions {
        name: "short".into(),
        dataset_name: "d".into(),
        ..Default::default()
    };
    let error = writer
        .create(Source::from_closed_dir(&db).unwrap(), &create)
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::InvalidBackup);
    let error = writer.key_rotate(&Ctl::default()).await;
    // The configured recipients replace the damaged slots in a new epoch.
    assert_eq!(error.unwrap(), 2);
    assert_eq!(
        listed(&writer).await,
        slots::recipient_list(&opts.recipients)
    );
    restores(
        &open(store.clone(), None, &both(4, &ops)).await,
        "b",
        &backed_up,
        tmp.path(),
    )
    .await;

    // A slot whose public key was replaced, one of the other kind of repository, and one
    // that another master key wraps are all refused.
    let slots = repository::read_slots(&repo.store).await.unwrap();
    let good = slots
        .iter()
        .find(|s| s.epoch == 2 && s.kem.is_some())
        .unwrap();
    let forged = EpochKeys::new(repo.id(), 2, primitive::random_key().unwrap()).unwrap();
    let planted = Slot::recipient(&forged, &attacker.recipient, good.format).unwrap();
    let mut swapped = good.clone();
    swapped.public = planted.public.clone();
    assert!(Slot::parse(&serde_json::to_vec(&swapped).unwrap()).is_err());
    swapped.kek_id = planted.kek_id.clone();
    let other = Slot::recipient(&forged, &attacker.recipient, slots::SLOT_FORMAT).unwrap();
    assert!(other.public.is_none());
    let mut newer = good.clone();
    newer.format = 5;
    for (slot, code, text) in [
        (swapped, Code::InvalidBackup, "authentication"),
        (planted, Code::InvalidBackup, "authentication"),
        (other, Code::InvalidConfig, "kind of repository"),
        (newer, Code::InvalidConfig, "newer release"),
    ] {
        let key = repository::slot_key(slot.id);
        let replaced = repository::read_bounded_optional(&repo.store, &key, 1 << 20)
            .await
            .unwrap();
        let body = serde_json::to_vec(&slot).unwrap();
        store.put(&key, PutPayload::from(body)).await.unwrap();
        let error = try_open(store.clone(), None, &options(4)).await;
        let error = error.err().unwrap();
        assert_eq!(error.code(), code);
        assert!(error.to_string().contains(text), "{error}");
        match replaced {
            Some(body) => drop(store.put(&key, PutPayload::from(body)).await.unwrap()),
            None => store.delete(&key).await.unwrap(),
        }
    }
    open(store.clone(), None, &options(4)).await;
}

/// The blobs and manifests in the store.
async fn contents(store: &InMemory) -> BTreeSet<String> {
    let listed = store.list(None).map_ok(|meta| meta.location.to_string());
    let mut keys: BTreeSet<String> = listed.try_collect().await.unwrap();
    keys.retain(|key| key.starts_with("blobs/") || key.starts_with("backups/"));
    keys
}

#[tokio::test]
async fn a_long_lived_writer_needs_every_recipients_slot_for_each_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("db");
    fixture::make_db(&db);
    let (ops, spare, stranger) = (mlkem("ops"), mlkem("spare"), mlkem("stranger"));
    let ordinary = open(Arc::new(InMemory::new()), None, &options(18)).await;
    backup(&ordinary, &db, "copied").await;
    let store = Arc::new(InMemory::new());
    let opts = writer(19, &[&ops, &spare]);
    let repo = open(store.clone(), None, &opts).await;
    backup(&repo, &db, "first").await;
    let slots = repository::read_slots(&repo.store).await.unwrap();
    let id = spare.recipient.kek_id();
    let slot = slots.iter().find(|slot| slot.kek_id == id).unwrap();
    let key = repository::slot_key(slot.id);
    let before = contents(&store).await;

    let refuses = async |repo: &Repository| {
        let named = |name: &str| CreateOptions {
            name: name.into(),
            dataset_name: "d".into(),
            ..Default::default()
        };
        let source = || Source::from_closed_dir(&db).unwrap();
        let single = repo.create(source(), &named("single")).await;
        let run = repo
            .create_run(vec![(source(), named(""))], None, &named("run"))
            .await;
        let copy = ordinary.copy_to(repo, &CopyOptions::default()).await;
        for error in [
            single.err().unwrap(),
            run.err().unwrap(),
            copy.err().unwrap(),
        ] {
            assert_eq!(error.code(), Code::InvalidBackup);
            assert!(error.to_string().contains("recipients"), "{error}");
        }
        assert_eq!(contents(&store).await, before);
    };
    store.delete(&key).await.unwrap();
    refuses(&repo).await;
    // Another recipient's slot does not stand in for the missing one, even if a holder of
    // the writer key made it.
    let snapshot = repo.security().await.unwrap().sealed.unwrap();
    let other = Slot::recipient(snapshot.active(), &stranger.recipient, slot.format).unwrap();
    repository::put_slot(&repo.store, &other).await.unwrap();
    refuses(&repo).await;
    store.delete(&repository::slot_key(other.id)).await.unwrap();
    // The handle still reads what a writer reads, and an identity still restores.
    assert!(repo.manifest("first").await.is_ok());
    let full = open(store.clone(), None, &both(19, &ops)).await;
    restores(&full, "first", &db, tmp.path()).await;

    // Handles opened before and during the loss both work once the slot is back.
    let late = open(store.clone(), None, &opts).await;
    refuses(&late).await;
    let body = serde_json::to_vec(slot).unwrap();
    store.put(&key, PutPayload::from(body)).await.unwrap();
    backup(&repo, &db, "restored").await;
    backup(&late, &db, "late").await;

    // A rotation through the same handle replaces a lost slot.
    store.delete(&key).await.unwrap();
    assert_eq!(repo.key_rotate(&Ctl::default()).await.unwrap(), 2);
    backup(&repo, &db, "rotated").await;
}

#[tokio::test]
async fn initialization_checks_recipients_and_attachment_checks_the_access_mode() {
    let (ops, spare) = (mlkem("ops"), mlkem("spare"));
    let refused = async |opts: EncryptionOptions| {
        let store = Arc::new(InMemory::new());
        let error = try_open(store.clone(), None, &opts).await.err().unwrap();
        assert!(store.list(None).try_next().await.unwrap().is_none());
        error.code()
    };
    // Without a recipient nobody could read, and one recipient has the only capability.
    assert_eq!(refused(writer(5, &[])).await, Code::InvalidConfig);
    let mut single = writer(5, &[&ops]);
    single.single_key_ok = false;
    assert_eq!(refused(single).await, Code::InvalidConfig);
    // An identity cannot write.
    let mut only_identity = reader(&ops);
    only_identity.write_only = true;
    only_identity.single_key_ok = true;
    assert_eq!(refused(only_identity.clone()).await, Code::NotARepository);
    only_identity.recipients = public(&[&spare]);
    assert_eq!(refused(only_identity).await, Code::InvalidConfig);
    let mut twice = writer(5, &[&ops, &ops]);
    twice.recipients[1].label = "again".into();
    assert_eq!(refused(twice).await, Code::InvalidConfig);
    let mut two = writer(5, &[&ops, &spare]);
    two.single_key_ok = false;
    try_open(Arc::new(InMemory::new()), None, &two)
        .await
        .unwrap();

    // The policies apply to the recipients of data keys as to those of slots.
    for policy in KeyPolicy::ALL {
        for suite in RecipientSuite::ALL {
            let mut opts = writer(5, &[&pair("reader", suite)]);
            opts.policy = policy;
            let result = try_open(Arc::new(InMemory::new()), None, &opts).await;
            assert_eq!(result.is_ok(), policy.check_suite(suite).is_ok());
        }
    }

    // The option does not turn an existing repository into a write-only one, and an
    // identity stands beside a key only in a write-only repository.
    let store = Arc::new(InMemory::new());
    let ordinary = EncryptionOptions {
        write_only: false,
        ..writer(5, &[&ops])
    };
    open(store.clone(), None, &ordinary).await;
    for opts in [writer(5, &[&ops]), both(5, &ops)] {
        let error = try_open(store.clone(), None, &opts).await.err().unwrap();
        assert_eq!(error.code(), Code::InvalidConfig, "{error}");
    }
    let shared: Arc<dyn ObjectStore> = store.clone();
    let slots = repository::read_slots(&shared).await.unwrap();
    assert!(slots.iter().all(|s| s.format == 3));
    let marker = marker_value(&store).await;
    assert!(marker["encryption"].get("recipients").is_none());

    // Other recipients in the configuration do not change the repository by themselves.
    let store = Arc::new(InMemory::new());
    open(store.clone(), None, &writer(5, &[&ops])).await;
    let repo = open(store, None, &writer(5, &[&spare])).await;
    assert_eq!(listed(&repo).await, slots::recipient_list(&public(&[&ops])));
}

#[tokio::test]
async fn blobs_of_interrupted_and_concurrent_backups_are_reused() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("db");
    fixture::make_big_db(&db);
    let ops = mlkem("ops");
    let store = Arc::new(InMemory::new());
    let opts = writer(6, &[&ops]);
    let repo = open(store.clone(), None, &opts).await;
    backup(&repo, &db, "lost").await;
    let lost = repo.manifest("lost").await.unwrap();
    // As after an interruption: the blobs are there and no manifest lists them.
    store.delete(&layout::manifest_key("lost")).await.unwrap();
    let restarted = open(store.clone(), None, &opts).await;
    backup(&restarted, &db, "retry").await;
    let retry = restarted.manifest("retry").await.unwrap();
    assert_eq!(retry.stats.new_blobs, 0);
    assert_eq!(retry.files, lost.files);
    let recovery = open(store.clone(), None, &reader(&ops)).await;
    restores(&recovery, "retry", &db, tmp.path()).await;

    // Writers racing for the same new blobs each leave readable backups. Each reads its
    // own copy, since a process opens a database directory once.
    let copy = tmp.path().join("copy");
    copy_dir(&db, &copy);
    let store = Arc::new(InMemory::new());
    let (a, b) = (
        open(store.clone(), None, &opts).await,
        open(store.clone(), None, &opts).await,
    );
    tokio::join!(backup(&a, &db, "a"), backup(&b, &copy, "b"));
    let recovery = open(store.clone(), None, &reader(&ops)).await;
    for name in ["a", "b"] {
        restores(&recovery, name, &db, tmp.path()).await;
    }
}

#[tokio::test]
async fn rotation_changes_the_recipients_of_later_backups_only() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("db");
    fixture::make_db(&db);
    let (old, new) = (mlkem("old"), mlkem("new"));
    let store = Arc::new(InMemory::new());
    let repo = open(store.clone(), None, &writer(7, &[&old])).await;
    let ctl = Ctl::default();
    backup(&repo, &db, "before").await;
    // Without configured recipients a rotation keeps the current ones.
    let keyed = open(store.clone(), None, &both(7, &old)).await;
    assert_eq!(keyed.key_rotate(&ctl).await.unwrap(), 2);
    assert_eq!(listed(&repo).await, slots::recipient_list(&public(&[&old])));
    backup(&repo, &db, "kept").await;
    let repo = open(store.clone(), None, &writer(7, &[&new])).await;
    assert_eq!(repo.key_rotate(&ctl).await.unwrap(), 3);
    assert_eq!(listed(&repo).await, slots::recipient_list(&public(&[&new])));
    backup(&repo, &db, "after").await;
    // The new epoch shares nothing with the earlier ones.
    let after = repo.manifest("after").await.unwrap();
    assert!(after.parent.is_none());
    assert_eq!(after.stats.new_blobs as usize, ids(&after).len());
    assert!(ids(&after).is_disjoint(&ids(&repo.manifest("kept").await.unwrap())));

    // The new recipient reads the new epoch. The old one keeps the earlier epochs, but its
    // identity no longer opens the repository without a writer key.
    let current = open(store.clone(), None, &reader(&new)).await;
    restores(&current, "after", &db, tmp.path()).await;
    let target = tmp.path().join("x");
    let error = current
        .restore("before", &target, &RestoreOptions::default())
        .await;
    assert!(error.is_err());
    assert!(try_open(store.clone(), None, &reader(&old)).await.is_err());
    let past = open(store.clone(), None, &both(7, &old)).await;
    restores(&past, "before", &db, tmp.path()).await;
    restores(&past, "kept", &db, tmp.path()).await;
    assert_eq!(
        refused_restore(&past, "after", &target).await,
        Code::ReadCapabilityRequired
    );

    // The recipients belong to the epoch and are not added or removed alone.
    let add = repo.key_add_recipient(&old.recipient, &ctl).await;
    assert_eq!(add.unwrap_err().code(), Code::InvalidConfig);
    let slots = repo.key_list().await.unwrap();
    let slot = slots
        .iter()
        .find(|s| s.source == "recipient" && s.epoch == 3)
        .unwrap();
    assert_eq!(slot.kek_id, new.recipient.kek_id());
    let removed = repo.key_remove(slot.id, &ctl).await;
    assert_eq!(removed.unwrap_err().code(), Code::InvalidConfig);
    // Another writer key opens the repository without the read capability.
    let spare = LocalKey::new("dr", slots::LocalKeySource::File, [8; 32]).unwrap();
    assert_eq!(repo.key_add(&spare, &ctl).await.unwrap().len(), 3);
    let phrase = Passphrase::new("phrase", b"correct horse".to_vec()).unwrap();
    let added = repo.key_add_passphrase(&phrase, &ctl).await.unwrap();
    assert!(repo.key_remove(added[2].id, &ctl).await.unwrap());
    let mut spare = options(8);
    spare.keys[0].label = "dr".into();
    let spare = open(store.clone(), None, &spare).await;
    assert!(spare.check_read_capability().await.is_err());

    // An epoch retires once nothing stored needs it, judged from the blob headers.
    assert!(repo.key_retire(1, &ctl).await.is_err());
    repo.delete("before").await.unwrap();
    assert!(repo.key_retire(1, &ctl).await.is_err());
    let gc = GcOptions {
        grace: std::time::Duration::ZERO,
        ..Default::default()
    };
    repo.gc(&gc).await.unwrap();
    repo.key_retire(1, &ctl).await.unwrap();
    let current = open(store.clone(), None, &reader(&new)).await;
    restores(&current, "after", &db, tmp.path()).await;
}

#[tokio::test]
async fn an_interrupted_recipient_change_resumes_at_every_boundary() {
    let (old, new) = (mlkem("old"), mlkem("new"));
    let ctl = Ctl::default();
    for boundary in 0..=3 {
        let store = Arc::new(InMemory::new());
        let repo = open(store.clone(), None, &writer(9, &[&old])).await;
        let guard = repo
            .key_guard(LockOperation::KeyRotate, &ctl)
            .await
            .unwrap();
        let (previous, _) = marker(&repo.store).await.unwrap();
        let mut descriptor = Descriptor::parse(previous.encryption.as_ref().unwrap()).unwrap();
        descriptor.epochs[0].state = "retired".into();
        descriptor.epochs.push(Epoch {
            epoch: 2,
            state: "active".into(),
            created: crate::now_rfc3339(),
        });
        let to = writer(9, &[&new]);
        descriptor.recipients = slots::recipient_list(&to.recipients);
        let keys = EpochKeys::new(repo.id(), 2, primitive::random_key().unwrap()).unwrap();
        descriptor.sign(&keys).unwrap();
        let mut next = previous.clone();
        next.encryption = Some(serde_json::to_value(descriptor).unwrap());
        let mut intent = Rotation {
            format: 1,
            kind: "sparkles-repo-rotation".into(),
            previous,
            next,
            slots: repository::wrap_slots(Arc::new(keys), &to, true)
                .await
                .unwrap(),
        };
        intent.check(repo.id()).unwrap();
        let body = serde_json::to_vec(&intent).unwrap();
        store
            .put(&Key::from(ROTATION), PutPayload::from(body))
            .await
            .unwrap();
        for slot in intent.slots.iter().take(boundary.min(2)) {
            repository::put_slot(&repo.store, slot).await.unwrap();
        }
        if boundary == 3 {
            publish(&repo, &guard, &intent.previous, &intent.next, &ctl)
                .await
                .unwrap();
        }
        guard.release().await.unwrap();
        // The handle of the interrupted call, or one with the earlier configuration,
        // completes the change it finds.
        let reopened = open(store.clone(), None, &writer(9, &[&old])).await;
        let active = if boundary == 3 { &new } else { &old };
        assert_eq!(
            listed(&reopened).await,
            slots::recipient_list(&public(&[active]))
        );
        assert_eq!(reopened.key_rotate(&ctl).await.unwrap(), 2);
        assert_eq!(
            listed(&reopened).await,
            slots::recipient_list(&to.recipients)
        );
        assert!(store.head(&Key::from(ROTATION)).await.is_err());
        open(store.clone(), None, &reader(&new)).await;

        // An intent may not turn the repository into an ordinary one.
        let encryption = intent.next.encryption.as_mut().unwrap();
        encryption["writeOnly"] = false.into();
        encryption.as_object_mut().unwrap().remove("recipients");
        assert!(intent.check(repo.id()).is_err());
    }
}

#[tokio::test]
async fn copies_change_the_access_mode_and_need_the_source_identity() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("db");
    fixture::make_big_db(&db);
    let (ops, dr) = (mlkem("ops"), mlkem("dr"));
    let ordinary = open(Arc::new(InMemory::new()), None, &options(10)).await;
    backup(&ordinary, &db, "one").await;
    backup(&ordinary, &db, "two").await;
    let store = Arc::new(InMemory::new());
    let sealed = open(store.clone(), None, &writer(11, &[&ops])).await;
    let copy = CopyOptions::default();
    let report = ordinary.copy_to(&sealed, &copy).await.unwrap();
    assert_eq!(report.copied.len(), 2);
    // The second copied backup reuses the blobs of the first.
    let one = sealed.manifest("one").await.unwrap();
    assert_eq!(wraps(&store, &ids(&one)).await.len(), 1);
    let again = ordinary.copy_to(&sealed, &copy).await.unwrap();
    assert_eq!((again.already_present.len(), again.uploaded_blobs), (2, 0));

    let target_store = Arc::new(InMemory::new());
    let target = open(target_store.clone(), None, &writer(12, &[&dr])).await;
    let error = sealed.copy_to(&target, &copy).await.unwrap_err();
    assert_eq!(error.code(), Code::ReadCapabilityRequired);
    let source = open(store.clone(), None, &reader(&ops)).await;
    source.copy_to(&target, &copy).await.unwrap();
    let recovery = open(target_store, None, &reader(&dr)).await;
    restores(&recovery, "one", &db, tmp.path()).await;
    let back = open(Arc::new(InMemory::new()), None, &options(13)).await;
    source.copy_to(&back, &copy).await.unwrap();
    restores(&back, "two", &db, tmp.path()).await;
}

#[tokio::test]
async fn an_earlier_identity_does_not_stop_a_copy_from_reusing_blobs() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("db");
    fixture::make_db(&db);
    let (old, new) = (mlkem("old"), mlkem("new"));
    let ordinary = open(Arc::new(InMemory::new()), None, &options(20)).await;
    backup(&ordinary, &db, "one").await;
    let store = Arc::new(InMemory::new());
    open(store.clone(), None, &writer(21, &[&old])).await;
    let sealed = open(store.clone(), None, &writer(21, &[&new])).await;
    assert_eq!(sealed.key_rotate(&Ctl::default()).await.unwrap(), 2);
    let copy = CopyOptions::default();
    ordinary.copy_to(&sealed, &copy).await.unwrap();
    let copied = sealed.manifest("one").await.unwrap();

    // Without its manifest the backup is copied again and finds all of its blobs.
    let manifest = layout::manifest_key("one");
    let again = async |opts: &EncryptionOptions| {
        store.delete(&manifest).await.unwrap();
        let destination = open(store.clone(), None, opts).await;
        ordinary.copy_to(&destination, &copy).await
    };
    for opts in [writer(21, &[&new]), both(21, &old), both(21, &new)] {
        let report = again(&opts).await.unwrap();
        assert_eq!((report.copied.len(), report.uploaded_blobs), (1, 0));
    }
    // Only an identity of the active epoch reads the blobs back, and finds a damaged one.
    let blob = &copied.files[0].blobs[0];
    let mut bad = stored(&store, &blob.id).await;
    *bad.last_mut().unwrap() ^= 1;
    let key = layout::blob_key(&blob.id);
    store.put(&key, PutPayload::from(bad)).await.unwrap();
    again(&both(21, &old)).await.unwrap();
    let error = again(&both(21, &new)).await.unwrap_err();
    assert!(error.to_string().contains("checksum mismatch"), "{error}");
}

#[tokio::test]
async fn runs_seal_every_member_for_the_recipients() {
    let tmp = tempfile::tempdir().unwrap();
    let ops = mlkem("ops");
    let store = Arc::new(InMemory::new());
    let repo = open(store.clone(), None, &writer(14, &[&ops])).await;
    let opts = CreateOptions {
        name: "nightly".into(),
        ..Default::default()
    };
    let member = |name: &str| {
        let db = tmp.path().join(name);
        fixture::make_db(&db);
        (
            Source::from_closed_dir(&db).unwrap(),
            CreateOptions {
                dataset_name: name.into(),
                ..Default::default()
            },
        )
    };
    let input = vec![member("one"), member("two")];
    repo.create_run(input, None, &opts).await.unwrap();
    let recovery = open(store.clone(), None, &reader(&ops)).await;
    let report = recovery
        .verify(&[], &level(VerifyLevel::Restore, tmp.path()))
        .await
        .unwrap();
    assert_eq!(report.status, VerifyStatus::Ok);
    let error = repo
        .verify(&[], &level(VerifyLevel::Data, tmp.path()))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::ReadCapabilityRequired);
}

#[tokio::test]
async fn a_secret_key_beside_an_identity_authenticates_the_repository() {
    let ops = mlkem("ops");
    let phrase = |text: &str| Passphrase::new("offline", text.as_bytes().to_vec()).unwrap();
    let store = Arc::new(InMemory::new());
    let mut opts = writer(16, &[&ops]);
    opts.passphrases = vec![phrase("correct horse battery staple")];
    open(store.clone(), None, &opts).await;
    // Whoever writes the bucket can build a repository for the public recipient, which an
    // identity alone cannot tell from the original.
    open(store.clone(), None, &reader(&ops)).await;
    open(store.clone(), None, &both(16, &ops)).await;
    let error = try_open(store.clone(), None, &both(17, &ops)).await;
    assert_eq!(error.err().unwrap().code(), Code::WrongRepositoryKey);
    for (text, opens) in [
        ("correct horse battery staple", true),
        ("another passphrase", false),
    ] {
        let mut keys = reader(&ops);
        keys.identities[0].label = "restore".into();
        keys.passphrases = vec![phrase(text)];
        let result = try_open(store.clone(), None, &keys).await;
        assert_eq!(result.is_ok(), opens, "{text}");
    }
}
