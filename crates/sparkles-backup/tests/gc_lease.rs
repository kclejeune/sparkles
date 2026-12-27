mod common;

use object_store::{ObjectStoreExt, memory::InMemory, path::Path as Key};
use serde_json::{Value, json};
use sparkles_backup::{Code, Ctl, GcOptions, LockKind, Repository, blob, layout};
use sparkles_core::store::FileKind;
use std::{
    sync::{Arc, Mutex},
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
        let keys: Vec<_> = storage
            .list(Some(&Key::from(layout::BLOBS)))
            .map_ok(|meta| symbol(&meta.location))
            .try_collect()
            .await
            .unwrap();
        self.observe(action, json!({"blobs":keys}));
    }
}

fn symbol(key: &Key) -> usize {
    [b"retained".as_slice(), b"one", b"two"]
        .iter()
        .position(|bytes| layout::blob_key(&blob::blob_id(bytes)) == *key)
        .unwrap()
        + 1
}

async fn save(repo: &Repository, trace: &Trace, name: &str, bytes: &[u8]) -> Key {
    let src = common::synthetic(vec![("CURRENT", FileKind::Meta, bytes.to_vec())]);
    let mut options = common::opts(name, "db");
    let log = trace.clone();
    let writer = symbol(&layout::blob_key(&blob::blob_id(bytes)));
    options.ctl.progress = Some(Arc::new(move |_, message| {
        if message == "writing the manifest" {
            log.observe("Upload", json!({"writer":writer}));
        }
    }));
    repo.create(src, &options).await.unwrap();
    trace.retained(repo, "Publish").await;
    let manifest = repo.manifest(name).await.unwrap();
    layout::blob_key(&manifest.files[0].blobs[0].id)
}

#[tokio::test]
async fn lost_sweep_cannot_delete_a_reused_blob() {
    let trace = Trace::default();
    let storage = Arc::new(InMemory::new());
    let mut backend = common::Faulty::new(storage.clone());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    backend.deleted_blob = Some(tx);
    let repo = common::open_on(Arc::new(backend), &common::memory_config("gc")).await;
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
    let log = trace.clone();
    let options = GcOptions {
        ctl: Ctl {
            progress: Some(Arc::new(move |_, message| {
                if message == "re-reading manifests" {
                    log.observe("Mark", json!({"phase":"marked"}));
                }
            })),
            ..Default::default()
        },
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
    trace.observe(
        "Acquire",
        json!({"phase":"sweep","candidates":[symbol(&deleted),symbol(&old[1].0)]}),
    );
    trace.stored(&storage, "Delete").await;
    assert!(repo.break_lock(&locks[0].id).await.unwrap());
    trace.observe("Break", json!({"ttl":0}));
    let reused = save(&repo, &trace, "replacement", old[1].1).await;
    assert_eq!(reused, old[1].0);
    resume.send(()).unwrap();
    assert_eq!(sweep.await.unwrap_err().code(), Code::RepositoryLocked);
    storage.head(&keep).await.unwrap();
    storage.head(&reused).await.unwrap();
    assert!(repo.last_gc().await.unwrap().is_none());
    trace.stored(&storage, "Abort").await;
    if let Some(dir) = std::env::var_os("SPARKLES_TLA_TRACE_DIR") {
        let mut jsonl = String::new();
        for step in trace.0.lock().unwrap().iter() {
            jsonl.push_str(&step.to_string());
            jsonl.push('\n');
        }
        std::fs::write(std::path::Path::new(&dir).join("LostSweep.jsonl"), jsonl).unwrap();
    }
}
