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
    assert!(!sparkles_core::formats::BACKUP_MANIFEST_FEATURES.contains(&"retained-history/1"));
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
