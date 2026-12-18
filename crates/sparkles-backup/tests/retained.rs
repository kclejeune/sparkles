mod common;
use common::{make_db, memory_repo};
use sparkles_backup::{CreateOptions, RestoreOptions, Source};
use sparkles_core::{history::At, store::Store};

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
    let mut future = m.clone();
    future.format = 3;
    assert_eq!(older_reader(&future), Err("format"));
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
