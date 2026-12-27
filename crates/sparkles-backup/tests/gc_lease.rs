mod common;

use object_store::{ObjectStoreExt, memory::InMemory, path::Path as Key};
use sparkles_backup::{Code, GcOptions, LockKind, Repository, layout};
use sparkles_core::store::FileKind;
use std::{sync::Arc, time::Duration};

async fn save(repo: &Repository, name: &str, bytes: &[u8]) -> Key {
    let src = common::synthetic(vec![("CURRENT", FileKind::Meta, bytes.to_vec())]);
    repo.create(src, &common::opts(name, "db")).await.unwrap();
    let manifest = repo.manifest(name).await.unwrap();
    layout::blob_key(&manifest.files[0].blobs[0].id)
}

#[tokio::test]
async fn lost_sweep_cannot_delete_a_reused_blob() {
    let storage = Arc::new(InMemory::new());
    let mut backend = common::Faulty::new(storage.clone());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    backend.deleted_blob = Some(tx);
    let repo = common::open_on(Arc::new(backend), &common::memory_config("gc")).await;
    let keep = save(&repo, "keep", b"retained").await;
    let mut old = [
        (save(&repo, "one", b"one").await, b"one"),
        (save(&repo, "two", b"two").await, b"two"),
    ];
    old.sort();
    for name in ["one", "two"] {
        assert!(repo.delete(name).await.unwrap());
    }
    let options = GcOptions {
        grace: Duration::ZERO,
        ..Default::default()
    };
    let sweep = repo.gc(&options);
    tokio::pin!(sweep);
    // Hold the stream after the first delete, before it polls the next key.
    let (deleted, resume) = tokio::select! {
        step = rx.recv() => step.unwrap(),
        result = &mut sweep => panic!("missing delete: {result:?}"),
    };
    rx.close();
    assert_eq!(deleted, old[0].0);
    let locks = repo.locks().await.unwrap();
    assert_eq!(locks.len(), 1);
    assert_eq!(locks[0].kind, LockKind::Exclusive);
    assert!(repo.break_lock(&locks[0].id).await.unwrap());
    let reused = save(&repo, "replacement", old[1].1).await;
    assert_eq!(reused, old[1].0);
    resume.send(()).unwrap();
    assert_eq!(sweep.await.unwrap_err().code(), Code::RepositoryLocked);
    storage.head(&keep).await.unwrap();
    storage.head(&reused).await.unwrap();
    assert!(repo.last_gc().await.unwrap().is_none());
}
