mod common;

use object_store::{ObjectStoreExt, memory::InMemory, path::Path as Key};
use serde_json::{Value, json};
use sparkles_backup::{Code, Ctl, GcOptions, LockKind, Repository, blob, layout};
use sparkles_core::store::FileKind;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

#[derive(Clone, Default)]
struct Trace(Arc<Mutex<Vec<Value>>>);

impl Trace {
    fn observe(&self, action: &str, state: Value) {
        self.0
            .lock()
            .unwrap()
            .push(json!({"action":action,"state":state}));
    }

    fn write(&self, name: &str) {
        if let Some(dir) = std::env::var_os("SPARKLES_TLA_TRACE_DIR") {
            let mut jsonl = String::new();
            for step in self.0.lock().unwrap().iter() {
                jsonl.push_str(&step.to_string());
                jsonl.push('\n');
            }
            std::fs::write(
                std::path::Path::new(&dir).join(format!("{name}.jsonl")),
                jsonl,
            )
            .unwrap();
        }
    }

    async fn retained(&self, repo: &Repository, action: &str) {
        let mut retained = Vec::new();
        for backup in repo.list(&Default::default()).await.unwrap() {
            let manifest = repo.manifest(&backup.name).await.unwrap();
            retained.push(symbol(&layout::blob_key(&manifest.files[0].blobs[0].id)));
        }
        self.observe(action, json!({"retained":retained}));
    }

    async fn stored(&self, storage: &InMemory, action: &str) {
        use futures::TryStreamExt;
        use object_store::ObjectStore;
        let mut keys: Vec<_> = storage
            .list(Some(&Key::from(layout::BLOBS)))
            .map_ok(|meta| symbol(&meta.location))
            .try_collect()
            .await
            .unwrap();
        keys.sort();
        self.observe(action, json!({"blobs":keys}));
    }
}

fn symbol(key: &Key) -> usize {
    let (digest, generation) = layout::blob_address(layout::blob_id_of(key).unwrap()).unwrap();
    if generation != 0 {
        assert_eq!(generation, 1);
        assert_eq!(digest, blob::blob_id(b"one"));
        return 4;
    }
    [b"retained".as_slice(), b"one", b"two"]
        .iter()
        .position(|bytes| blob::blob_id(bytes) == digest)
        .unwrap()
        + 1
}

async fn writer_on(storage: Arc<InMemory>, trace: &Trace) -> Repository {
    let mut backend = common::Faulty::new(storage);
    let log = trace.clone();
    backend.hook = Some(Box::new(move |key, _| {
        // Each fixture issues a single conditional blob PUT, including reuse.
        if layout::blob_id_of(key).is_some() {
            log.observe("Upload", json!({"writer":symbol(key)}));
        }
        None
    }));
    common::open_on(Arc::new(backend), &common::memory_config("gc")).await
}

async fn save(repo: &Repository, trace: &Trace, name: &str, bytes: &[u8]) -> Key {
    let src = common::synthetic(vec![("CURRENT", FileKind::Meta, bytes.to_vec())]);
    repo.create(src, &common::opts(name, "db")).await.unwrap();
    let manifest = repo.manifest(name).await.unwrap();
    let key = layout::blob_key(&manifest.files[0].blobs[0].id);
    trace.retained(repo, "Publish").await;
    key
}

async fn collector(mut backend: common::Faulty, trace: &Trace) -> (Repository, GcOptions) {
    // Only this handle takes GC locks. The second PUT starts the exclusive
    // acquisition, after completion and release of the shared mark.
    let locks = AtomicUsize::new(0);
    let log = trace.clone();
    backend.hook = Some(Box::new(move |key, _| {
        if layout::lock_id_of(key).is_some() && locks.fetch_add(1, Ordering::Relaxed) == 1 {
            log.observe("Mark", json!({"phase":"marked"}));
        }
        None
    }));
    let repo = common::open_on(Arc::new(backend), &common::memory_config("gc")).await;
    let log = trace.clone();
    let options = GcOptions {
        ctl: Ctl {
            progress: Some(Arc::new(move |_, message| {
                if message == "re-reading manifests" {
                    log.observe("Acquire", json!({"phase":"sweep"}));
                }
            })),
            ..Default::default()
        },
        grace: Duration::ZERO,
        ..Default::default()
    };
    (repo, options)
}

async fn admitted(storage: &InMemory, trace: &Trace, key: &Key) {
    let id = layout::blob_id_of(key).unwrap();
    storage
        .head(&Key::from(format!("gc/retired/{id}/v1.0")))
        .await
        .unwrap();
    trace.observe(
        "Retire",
        json!({"retired":[symbol(key)],"target":symbol(key)}),
    );
    trace.observe("Admit", json!({"pending":true,"target":symbol(key)}));
}

async fn lose(repo: &Repository, trace: &Trace) {
    let locks = repo.locks().await.unwrap();
    assert_eq!(locks.len(), 1);
    assert_eq!(locks[0].kind, LockKind::Exclusive);
    assert!(repo.break_lock(&locks[0].id).await.unwrap());
    trace.observe("Break", json!({"ttl":0}));
}

#[tokio::test]
async fn lost_sweep_cannot_delete_a_reused_blob() {
    two_orphans(true).await;
}

#[tokio::test]
async fn uninterrupted_sweep_reclaims_both_orphans() {
    two_orphans(false).await;
}

async fn two_orphans(interrupt: bool) {
    let trace = Trace::default();
    let storage = Arc::new(InMemory::new());
    let mut backend = common::Faulty::new(storage.clone());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    if interrupt {
        backend.delete_step = Some(tx);
    }
    let repo = writer_on(storage.clone(), &trace).await;
    let keep = save(&repo, &trace, "keep", b"retained").await;
    let mut old = [
        (save(&repo, &trace, "one", b"one").await, b"one"),
        (save(&repo, &trace, "two", b"two").await, b"two"),
    ];
    old.sort();
    for name in ["one", "two"] {
        assert!(repo.delete(name).await.unwrap());
        trace.retained(&repo, "Prune").await;
    }
    let (gc, options) = collector(backend, &trace).await;
    if !interrupt {
        let report = gc.gc(&options).await.unwrap();
        assert_eq!((report.candidates, report.deleted), (2, 2));
        storage.head(&keep).await.unwrap();
        for (key, _) in old {
            assert!(matches!(
                storage.head(&key).await,
                Err(object_store::Error::NotFound { .. })
            ));
        }
        return;
    }
    let sweep = gc.gc(&options);
    tokio::pin!(sweep);
    let (pending, resume) = tokio::select! {
        step = rx.recv() => step.unwrap(),
        result = &mut sweep => panic!("missing admission: {result:?}"),
    };
    assert_eq!(pending, old[0].0);
    admitted(&storage, &trace, &pending).await;
    resume.send(()).unwrap();
    let (deleted, resume) = tokio::select! {
        step = rx.recv() => step.unwrap(),
        result = &mut sweep => panic!("missing delete: {result:?}"),
    };
    rx.close();
    assert_eq!(deleted, old[0].0);
    trace.stored(&storage, "Complete").await;
    lose(&repo, &trace).await;
    let reused = save(&repo, &trace, "replacement", old[1].1).await;
    assert_eq!(reused, old[1].0);
    resume.send(()).unwrap();
    assert_eq!(sweep.await.unwrap_err().code(), Code::RepositoryLocked);
    storage.head(&keep).await.unwrap();
    storage.head(&reused).await.unwrap();
    assert!(repo.last_gc().await.unwrap().is_none());
    trace.stored(&storage, "Abort").await;
    trace.write("LostSweep");
}

#[tokio::test]
async fn delayed_delete_and_retry_cannot_reach_replacement() {
    let trace = Trace::default();
    let storage = Arc::new(InMemory::new());
    let mut backend = common::Faulty::new(storage.clone());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    backend.retry_delete = true;
    backend.delete_step = Some(tx);
    let writer = writer_on(storage.clone(), &trace).await;
    let old = save(&writer, &trace, "old", b"one").await;
    assert!(writer.delete("old").await.unwrap());
    trace.retained(&writer, "Prune").await;
    let (gc, options) = collector(backend, &trace).await;
    let sweep = gc.gc(&options);
    tokio::pin!(sweep);
    let (pending, resume) = tokio::select! {
        step = rx.recv() => step.unwrap(),
        result = &mut sweep => panic!("missing delete: {result:?}"),
    };
    assert_eq!(pending, old);
    admitted(&storage, &trace, &pending).await;
    lose(&writer, &trace).await;
    let replacement = save(&writer, &trace, "replacement", b"one").await;
    storage.head(&old).await.unwrap();
    assert_ne!(old, replacement);
    resume.send(()).unwrap();
    let (deleted, resume) = tokio::select! {
        step = rx.recv() => step.unwrap(),
        result = &mut sweep => panic!("missing retry: {result:?}"),
    };
    assert_eq!(deleted, old);
    trace.stored(&storage, "Retry").await;
    resume.send(()).unwrap();
    assert_eq!(sweep.await.unwrap_err().code(), Code::RepositoryLocked);
    trace.stored(&storage, "Complete").await;
    let stored = storage
        .get(&replacement)
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(
        blob::decode(&stored, &blob::blob_id(b"one"), 3).unwrap(),
        b"one"
    );
    trace.stored(&storage, "Abort").await;
    trace.write("DelayedDelete");
}

#[tokio::test]
async fn unknown_retirement_versions_block_reuse() {
    let (repo, storage) = common::memory_repo().await;
    let digest = blob::blob_id(b"one");
    storage
        .put(
            &Key::from(format!("gc/retired/{digest}/v2.0")),
            Default::default(),
        )
        .await
        .unwrap();
    let source = common::synthetic(vec![("CURRENT", FileKind::Meta, b"one".to_vec())]);
    let error = repo
        .create(source, &common::opts("future", "db"))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::IncompatibleFormat);
    assert_eq!(common::count(storage.as_ref(), layout::BACKUPS).await, 0);
}

#[cfg(feature = "fs")]
#[tokio::test]
async fn retirement_survives_reopening_and_repeated_copy_and_restore() {
    use sparkles_backup::{OpenEnv, RepoConfig, RestoreOptions};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    common::make_db(&db);
    let (source, _) = common::memory_repo().await;
    source
        .create(common::closed_source(&db), &common::opts("first", "db"))
        .await
        .unwrap();
    let config = RepoConfig {
        path: Some(dir.path().join("repo").display().to_string()),
        ..RepoConfig::from_url("target", "file:///unused").unwrap()
    };
    for generation in 0..=2 {
        let target = Repository::open(&config, &OpenEnv::default())
            .await
            .unwrap();
        source.copy_to(&target, &Default::default()).await.unwrap();
        let manifest = target.manifest("first").await.unwrap();
        assert_eq!(
            manifest.requires.iter().any(|f| f == "blob-generation/1"),
            generation > 0
        );
        for blob in manifest.files.iter().flat_map(|f| &f.blobs) {
            assert_eq!(layout::blob_address(&blob.id).unwrap().1, generation);
        }
        let retry = source.copy_to(&target, &Default::default()).await.unwrap();
        assert_eq!(retry.uploaded_blobs, 0);
        target
            .restore(
                "first",
                &dir.path().join(format!("restored-{generation}")),
                &RestoreOptions::default(),
            )
            .await
            .unwrap();
        assert!(target.delete("first").await.unwrap());
        let report = target
            .gc(&GcOptions {
                grace: Duration::ZERO,
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(report.deleted > 0);
    }
}

#[tokio::test]
async fn loss_during_retirement_prevents_delete_admission() {
    let trace = Trace::default();
    let (writer, storage) = common::memory_repo().await;
    let old = save(&writer, &trace, "old", b"one").await;
    assert!(writer.delete("old").await.unwrap());
    let mut backend = common::Faulty::new(storage.clone());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let id = layout::blob_id_of(&old).unwrap();
    backend.interrupted_put = Some(common::InterruptedPut {
        target: Key::from(format!("gc/retired/{id}/v1.0")),
        step: common::WriteStep::BeforeWrite,
        paused: tx,
        renames: AtomicUsize::new(0),
    });
    let (gc, options) = collector(backend, &trace).await;
    let sweep = gc.gc(&options);
    tokio::pin!(sweep);
    let (_, resume) = tokio::select! {
        step = rx.recv() => step.unwrap(),
        result = &mut sweep => panic!("missing retirement: {result:?}"),
    };
    lose(&writer, &trace).await;
    assert_eq!(save(&writer, &trace, "replacement", b"one").await, old);
    resume.send(()).unwrap();
    assert_eq!(sweep.await.unwrap_err().code(), Code::RepositoryLocked);
    storage.head(&old).await.unwrap();
}
