use crate::common::{self, make_db, memory_repo};
use sparkles_backup::{CreateOptions, RestoreOptions, Source};
use sparkles_core::{history::At, store::Store};

#[tokio::test]
async fn retained_format5_requires_the_declared_binary_sets() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("db");
    make_db(&dir);
    let options = sparkles_core::store::StoreOptions {
        build: sparkles_core::builder::BuildOptions::default()
            .with_index_format(sparkles_core::builder::IndexFormat::Flat),
        ..Default::default()
    };
    let db = Store::open(&dir, options).unwrap();
    db.compact().unwrap();
    common::upd(&db, "INSERT DATA { <urn:c> <urn:p> 3 }");
    db.create_snapshot("early", &At::Commit(4), None).unwrap();
    common::upd(&db, "INSERT DATA { <urn:d> <urn:p> 4 }");
    db.compact().unwrap();
    let capture = || Source::with_history(&db, "saved", &Default::default());
    let path = "gen-0002/stats.bin";
    assert!(capture().unwrap().file(path).is_some());
    let original = tmp.path().join("original");
    std::fs::rename(dir.join(path), &original).unwrap();
    assert!(capture().is_err());
    let mut bytes = std::fs::read(&original).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(dir.join(path), bytes).unwrap();
    assert!(capture().is_err());
    std::fs::rename(original, dir.join(path)).unwrap();
    let current = format!("{}/stats.bin", capture().unwrap().generation);
    for path in [path, current.as_str()] {
        let captured = capture().unwrap();
        assert_eq!(captured.index_format, 5);
        // An in-place change can still reach an already pinned descriptor.
        let mut bytes = std::fs::read(dir.join(path)).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(dir.join(path), &bytes).unwrap();
        let (repo, _) = memory_repo().await;
        let options = CreateOptions {
            name: "damaged".into(),
            dataset_name: "ds".into(),
            ..Default::default()
        };
        let err = repo.create(captured, &options).await.unwrap_err();
        assert!(err.to_string().contains(path), "{err}");
        assert!(repo.manifest("damaged").await.is_err());
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(dir.join(path), bytes).unwrap();
    }
}

#[tokio::test]
async fn retained_files_survive_collection_and_restore_the_original_pin() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("db");
    make_db(&dir);
    let db = Store::open(&dir, Default::default()).unwrap();
    db.create_snapshot(
        "early",
        &At::Commit(1),
        Some("pinned before compaction".into()),
    )
    .unwrap();
    db.compact().unwrap();
    let pins = std::fs::read(dir.join("history.json")).unwrap();
    let captured = Source::with_history(&db, "saved", &Default::default()).unwrap();
    assert_eq!(captured.retained.len(), 2);
    db.delete_snapshot("early").unwrap();
    db.try_collect_history();
    let (repo, _) = memory_repo().await;
    let options = CreateOptions {
        name: "saved".into(),
        dataset_name: "ds".into(),
        ..Default::default()
    };
    repo.create(captured, &options).await.unwrap();
    let m = repo.manifest("saved").await.unwrap();
    assert!(m.requires.iter().any(|f| f == "retained-history/1"));
    assert!(sparkles_core::formats::BACKUP_MANIFEST_FEATURES.contains(&"retained-history/1"));
    // Freeze the old reader's version and feature gates. It accepted the
    // dataset format but must refuse this backup before extracting any files.
    assert_eq!(older_reader(&m), Err("retained-history/1"));
    for case in 0..4 {
        let mut changed = m.clone();
        match case {
            0 => changed.requires.retain(|s| s != "retained-history/1"),
            1 => changed.requires.push("retained-history/2".into()),
            2 => changed.retained[1].end_seq += 1,
            _ => changed.files.retain(|f| f.path != "history.json"),
        }
        assert!(
            sparkles_backup::manifest::validate(
                &changed,
                repo.marker().piece_bytes,
                sparkles_core::formats::READABLE_INDEX_FORMATS
            )
            .is_err()
        );
    }
    let out = tmp.path().join("out");
    repo.restore("saved", &out, &RestoreOptions::default())
        .await
        .unwrap();
    assert_eq!(std::fs::read(out.join("history.json")).unwrap(), pins);
    let recovered = Store::open(&out, Default::default()).unwrap();
    for (i, n) in [0, 1, 2, 1].into_iter().enumerate() {
        assert_eq!(
            recovered
                .snapshot_at(&At::Commit(i as u64), &Default::default())
                .unwrap()
                .0
                .len(),
            n
        );
    }
    assert_eq!(recovered.named_snapshot("early").unwrap().seq, 1);
    let current = Source::from(recovered.backup_capture("current").unwrap());
    assert!(current.file("history.json").is_none());
    assert!(current.retained.is_empty());
}

#[tokio::test]
async fn retained_text_restores_after_live_text_is_disabled() {
    if !sparkles_core::formats::BACKUP_MANIFEST_FEATURES.contains(&"snapshot-text/1") {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("db");
    make_db(&dir);
    let db = Store::open(&dir, Default::default()).unwrap();
    db.enable_text(Default::default()).unwrap();
    db.create_snapshot_with_text("index", &At::Commit(1), &Default::default())
        .unwrap();
    db.rebase_snapshot("index", &Default::default()).unwrap();
    db.disable_text().unwrap();
    let (repo, _) = save(&db).await;
    let manifest = repo.manifest("saved").await.unwrap();
    assert!(manifest.requires.iter().any(|f| f == "snapshot-text/1"));
    let out = tmp.path().join("out");
    repo.restore("saved", &out, &RestoreOptions::default())
        .await
        .unwrap();
    let restored = Store::open(&out, Default::default()).unwrap();
    let pin = restored.named_snapshot("index").unwrap();
    assert_eq!(pin.seq, 1);
    assert!(pin.text_bytes > 0);
    assert!(!restored.text_enabled());
}

async fn save(
    db: &Store,
) -> (
    sparkles_backup::Repository,
    std::sync::Arc<object_store::memory::InMemory>,
) {
    let captured = Source::with_history(db, "saved", &Default::default()).unwrap();
    assert_eq!(captured.retained.len(), 2);
    let (repo, store) = memory_repo().await;
    repo.create(
        captured,
        &CreateOptions {
            name: "saved".into(),
            dataset_name: "ds".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    (repo, store)
}

#[tokio::test]
async fn expired_history_survives_verification_until_normal_open() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("db");
    make_db(&dir);
    let db = Store::open(&dir, Default::default()).unwrap();
    db.set_retention(sparkles_core::history::Retention {
        keep_age_ms: Some(0),
        ..Default::default()
    })
    .unwrap();
    let lease = db.backup_capture("old").unwrap();
    db.compact().unwrap();
    let (repo, _) = save(&db).await;
    drop(lease);
    let out = tmp.path().join("out");
    repo.restore("saved", &out, &RestoreOptions::default())
        .await
        .unwrap();
    assert!(out.join("gen-0001").exists());
    let report = repo
        .verify(
            &[],
            &sparkles_backup::VerifyOptions {
                level: sparkles_backup::VerifyLevel::Restore,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        report.status,
        sparkles_backup::VerifyStatus::Ok,
        "{report:?}"
    );
    let recovered = Store::open(&out, Default::default()).unwrap();
    assert_eq!(recovered.history().generations.len(), 1);
}

#[tokio::test]
async fn missing_retained_vocabulary_permutation_or_wal_prevents_publication() {
    use object_store::ObjectStoreExt;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("db");
    make_db(&dir);
    let db = Store::open(&dir, Default::default()).unwrap();
    db.create_snapshot("early", &At::Commit(1), None).unwrap();
    db.compact().unwrap();
    let (repo, store) = save(&db).await;
    let original = repo.manifest("saved").await.unwrap();
    for path in ["gen-0001/vocab.dat", "gen-0001/spo.dat", "gen-0001/wal.log"] {
        let mut m = original.clone();
        m.files.retain(|f| f.path != path);
        assert_eq!(m.files.len(), original.files.len() - 1, "{path}");
        store
            .put(
                &sparkles_backup::layout::manifest_key("saved"),
                serde_json::to_vec(&m).unwrap().into(),
            )
            .await
            .unwrap();
        let out = tmp.path().join("out");
        let error = repo
            .restore("saved", &out, &RestoreOptions::default())
            .await
            .unwrap_err();
        assert_eq!(
            error.code(),
            sparkles_backup::Code::RestoreMismatch,
            "{path}: {error}"
        );
        // a storage failure names the generation, and only the operator reads it
        let body = error.public().body();
        if path == "gen-0001/wal.log" {
            assert!(error.to_string().contains("gen-0001"), "{error}");
            assert!(error.message().contains("does not open"), "{error}");
        }
        assert_eq!(body["code"], "restore-mismatch", "{path}");
        assert!(!body.to_string().contains("gen-0001"), "{path}: {body}");
        assert!(!out.exists());
        let report = repo
            .verify_restore("saved", &Default::default())
            .await
            .unwrap();
        assert_eq!(
            report.status,
            sparkles_backup::VerifyStatus::Error,
            "{path}"
        );
        assert_eq!(report.check, Some(body), "{path}");
    }
}

fn older_reader(m: &sparkles_backup::Manifest) -> Result<(), &str> {
    const FEATURES: &[&str] = &[
        "definitions",
        "evidence-configuration-history/1",
        "evidence-configuration-history/2",
        "control/1",
        "fastcdc-2016/1",
    ];
    if ![1, 2].contains(&m.format) {
        return Err("format");
    }
    for required in &m.requires {
        if !FEATURES.contains(&required.as_str()) {
            return Err(required);
        }
    }
    Ok(())
}

#[test]
fn retained_capture_omits_temporary_and_quarantined_files() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("db");
    make_db(&dir);
    let db = Store::open(&dir, Default::default()).unwrap();
    db.create_snapshot("early", &At::Commit(1), None).unwrap();
    db.compact().unwrap();
    let paths = [
        "gen-0001/test.tmp",
        "gen-0001/file.deleting",
        "gen-0001/commits.bin.corrupt-123",
        "gen-0002/test.tmp",
        "gen-0002/file.deleting",
        "gen-0002/commits.bin.corrupt-123",
    ];
    for path in paths {
        std::fs::write(dir.join(path), b"skip").unwrap();
    }
    let src = Source::with_history(&db, "saved", &Default::default()).unwrap();
    for path in paths {
        assert!(src.file(path).is_none(), "{path}");
    }
}

#[tokio::test]
async fn format6_retained_cold_ranges_restore_without_backend() {
    use sparkles_core::store::{
        CompactOptions, StoreOptions,
        tier::{SegmentBackend, SegmentTier},
    };
    use std::{
        collections::HashMap,
        io::Read,
        sync::{Arc, Mutex},
    };
    use uuid::Uuid;
    struct Remote(Uuid, Mutex<HashMap<String, Vec<u8>>>);
    impl SegmentBackend for Remote {
        fn id(&self) -> Uuid {
            self.0
        }
        fn create(
            &self,
            key: &str,
            len: u64,
            body: &mut dyn Read,
        ) -> sparkles_core::Result<String> {
            let mut data = Vec::new();
            body.read_to_end(&mut data)?;
            assert_eq!(data.len() as u64, len);
            self.1
                .lock()
                .unwrap()
                .entry(key.to_string())
                .or_insert(data);
            Ok("first".into())
        }
        fn get(&self, key: &str, version: &str) -> sparkles_core::Result<Box<dyn Read + Send>> {
            assert_eq!(version, "first");
            Ok(Box::new(std::io::Cursor::new(
                self.1.lock().unwrap()[key].clone(),
            )))
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let src = {
        let tier = SegmentTier::open(
            &tmp.path().join("cache"),
            Arc::new(Remote(Uuid::new_v4(), Mutex::default())),
            1 << 20,
        )
        .unwrap();
        let db = Store::open(
            &root,
            StoreOptions {
                segment_tier: Some(tier),
                ..Default::default()
            },
        )
        .unwrap();
        let compact = CompactOptions {
            format6: true,
            ..Default::default()
        };
        common::upd(&db, "INSERT DATA { <urn:a> <urn:p> 1 }");
        db.compact_with(&compact).unwrap();
        let first = db.snapshot().generation.dir.clone().unwrap();
        assert!(
            std::fs::read_dir(&first).unwrap().any(|e| e
                .unwrap()
                .path()
                .extension()
                .is_some_and(|x| x == "tier"))
        );
        db.create_snapshot("first", &At::Commit(1), None).unwrap();
        common::upd(&db, "INSERT DATA { <urn:b> <urn:p> 2 }");
        db.compact_with(&compact).unwrap();
        let src = Source::with_history(&db, "saved", &Default::default()).unwrap();
        assert!(src.retained.iter().any(|g| root.join(&g.name) == first));
        assert!(src.files.iter().all(|f| !f.path.ends_with(".tier")));
        db.delete_snapshot("first").unwrap();
        db.try_collect_history();
        db.options().segment_tier.as_ref().unwrap().evict().unwrap();
        src
    };
    let (repo, _) = memory_repo().await;
    repo.create(
        src,
        &CreateOptions {
            name: "saved".into(),
            dataset_name: "db".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let out = tmp.path().join("out");
    repo.restore("saved", &out, &RestoreOptions::default())
        .await
        .unwrap();
    let db = Store::open(&out, Default::default()).unwrap();
    assert_eq!(db.snapshot().len(), 2);
    let (snap, _) = db.snapshot_at(&At::Commit(1), &Default::default()).unwrap();
    assert_eq!(snap.len(), 1);
    assert_eq!(
        snap.perm(sparkles_core::index::Perm::Pos)
            .decode_block(0)
            .unwrap()
            .len(),
        1
    );
}
