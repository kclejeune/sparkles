//! Real captures and restores against a small graph and file model. Increase
//! PROPTEST_CASES for longer runs. All interleavings use explicit suspension points.

use crate::common::{self, InterruptedPut, WriteStep};
use chrono::{TimeDelta, Utc};
use futures::TryStreamExt;
use object_store::{ObjectStore, ObjectStoreExt, memory::InMemory, path::Path as Key};
use proptest::prelude::*;
use sparkles_backup::{
    Code, GcOptions, LockKind, LockOperation, OpenEnv, Repository, RestoreOptions, Retention,
    Source, VerifyLevel, VerifyOptions, VerifyStatus, blob, layout, lock, policy,
};
use sparkles_core::store::Store;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Clone, Copy, Debug)]
enum Fault {
    ShortBlob,
    ShortManifest,
    Rename,
    ExpireWriter,
}

#[derive(Clone, Copy, Debug)]
enum Action {
    Save(usize, Option<u8>),
    Prune {
        limit: u32,
        expire: bool,
        busy: bool,
    },
    Gc,
    InterruptGc,
    Fail(usize, Fault),
    Verify,
    CheckCorruption,
    Restore,
}

fn action() -> impl Strategy<Value = Action> {
    let fault = prop_oneof![
        Just(Fault::ShortBlob),
        Just(Fault::ShortManifest),
        Just(Fault::Rename),
        Just(Fault::ExpireWriter),
    ];
    prop_oneof![
        6 => (0..2usize, prop::option::of(0..4u8)).prop_map(|(d, q)| Action::Save(d, q)),
        3 => (1..=3u32, any::<bool>(), any::<bool>()).prop_map(|(limit, expire, busy)| Action::Prune {limit, expire, busy}),
        2 => Just(Action::Gc),
        1 => Just(Action::InterruptGc),
        3 => (0..2usize, fault).prop_map(|(d, f)| Action::Fail(d, f)),
        1 => Just(Action::Verify),
        1 => Just(Action::CheckCorruption),
        1 => Just(Action::Restore),
    ]
}

struct Snapshot {
    dataset: usize,
    quads: BTreeSet<String>,
    files: BTreeMap<String, Vec<u8>>,
    blobs: BTreeSet<Key>,
}

struct Simulation {
    db: [Store; 2],
    graphs: [BTreeSet<String>; 2],
    retained: BTreeMap<String, Snapshot>,
    storage: Arc<InMemory>,
    repo: Repository,
}

async fn open(store: Arc<dyn ObjectStore>, concurrency: Option<u32>) -> Repository {
    let mut cfg = common::memory_config("history");
    cfg.max_concurrency = concurrency;
    Repository::open(
        &cfg,
        &OpenEnv {
            lock_wait: Duration::ZERO,
            store: Some(store),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

fn immediate() -> GcOptions {
    GcOptions {
        grace: Duration::ZERO,
        ..Default::default()
    }
}

impl Simulation {
    // Toggle one of four quads. The model never reads the database to learn the answer.
    fn toggle(&mut self, d: usize, q: u8) {
        let triple = format!("<urn:s{q}> <urn:p> <urn:o>");
        let (quad, pattern) = if q.is_multiple_of(2) {
            (format!("{triple} ."), triple)
        } else {
            (
                format!("{triple} <urn:g> ."),
                format!("GRAPH <urn:g> {{ {triple} }}"),
            )
        };
        let verb = if self.graphs[d].remove(&quad) {
            "DELETE"
        } else {
            self.graphs[d].insert(quad);
            "INSERT"
        };
        common::upd(&self.db[d], &format!("{verb} DATA {{ {pattern} }}"));
    }

    async fn save(&mut self, d: usize, name: String) {
        let src = Source::from(self.db[d].backup_capture(&name).unwrap());
        let files: BTreeMap<_, _> = src
            .files
            .iter()
            .map(|f| (f.path.clone(), Source::read_file(f).unwrap()))
            .collect();
        let mut options = common::opts(&name, &format!("db{d}"));
        options.policy = Some(("daily".into(), name.clone()));
        let id = src.dataset_id;
        self.repo.create(src, &options).await.unwrap();
        let m = self.repo.manifest(&name).await.unwrap();
        assert_eq!(m.dataset.id, id);
        let parent = self.retained.iter().rev().find(|(_, s)| s.dataset == d);
        assert_eq!(m.parent.as_ref(), parent.map(|(k, _)| k));
        if let Some((_, prior)) = parent {
            assert!(m.stats.reused_blobs > 0);
            let old = &prior.files["commits.bin"];
            let catalog = m.files.iter().find(|f| f.path == "commits.bin").unwrap();
            if !old.is_empty() && files["commits.bin"].len() > old.len() {
                assert!(catalog.blobs.len() > 1, "catalog prefix was not reused");
            }
        }
        // Check each segment against the pre-upload bytes before using its
        // address in the model. Small append-only files may have many segments.
        let mut blobs = BTreeSet::new();
        assert_eq!(m.files.len(), files.len());
        assert_eq!(m.commit.quads, self.graphs[d].len() as u64);
        for file in &m.files {
            assert_eq!(file.sha256, blob::blob_id(&files[&file.path]));
            let mut remaining = files[&file.path].as_slice();
            for b in &file.blobs {
                let (part, rest) = remaining.split_at(b.size as usize);
                assert_eq!(layout::blob_address(&b.id).unwrap().0, blob::blob_id(part));
                blobs.insert(layout::blob_key(&b.id));
                remaining = rest;
            }
            assert!(remaining.is_empty());
        }
        self.retained.insert(
            name,
            Snapshot {
                dataset: d,
                quads: self.graphs[d].clone(),
                files,
                blobs,
            },
        );
    }

    async fn prune(&mut self, limit: u32, expire: bool, busy: bool) {
        let listed = self.repo.list(&Default::default()).await.unwrap();
        let mut protected = HashSet::new();
        if busy && let Some(oldest) = self.retained.keys().next() {
            protected.insert(oldest.clone());
        }
        // Advance policy time far enough that only the minimum and busy backups survive.
        let policy = Retention {
            min_count: 1,
            max_count: Some(limit),
            expire_after: expire.then(|| "1d".into()),
        };
        let plan = policy::retention(
            &listed,
            "daily",
            &policy,
            Utc::now() + TimeDelta::days(2),
            &protected,
        );
        let keep_count = if expire { 1 } else { limit };
        let mut ranks = [0; 2];
        let mut remove = Vec::new();
        let mut keep = Vec::new();
        // Fixed-width names follow creation order, including ties at millisecond precision.
        for (name, snapshot) in self.retained.iter().rev() {
            let rank = &mut ranks[snapshot.dataset];
            *rank += 1;
            if *rank > keep_count && !protected.contains(name) {
                remove.push(name);
            } else {
                keep.push(name);
            }
        }
        assert_eq!(
            plan.delete.iter().map(|b| &b.name).collect::<Vec<_>>(),
            remove
        );
        assert_eq!(plan.keep.iter().map(|b| &b.name).collect::<Vec<_>>(), keep);
        for backup in plan.delete {
            assert!(self.repo.delete(&backup.name).await.unwrap());
            self.retained.remove(&backup.name);
        }
    }

    fn live(&self) -> BTreeSet<Key> {
        self.retained
            .values()
            .flat_map(|s| s.blobs.iter().cloned())
            .collect()
    }

    async fn stored(&self) -> BTreeSet<Key> {
        self.storage
            .list(Some(&Key::from(layout::BLOBS)))
            .map_ok(|m| m.location)
            .try_collect()
            .await
            .unwrap()
    }

    async fn verify(&self) {
        let live = self.live();
        let stored = self.stored().await;
        assert!(live.is_subset(&stored));
        let report = self
            .repo
            .verify(
                &[],
                &VerifyOptions {
                    level: VerifyLevel::Data,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let orphans = stored.len() - live.len();
        assert_eq!(report.orphans.unwrap().blobs, orphans as u64);
        assert_eq!(
            report.status,
            if orphans > 0 {
                VerifyStatus::Warning
            } else {
                VerifyStatus::Ok
            },
            "{report:?}"
        );
        assert_eq!(
            report.backups.iter().map(|b| &b.name).collect::<Vec<_>>(),
            self.retained.keys().collect::<Vec<_>>()
        );
        for b in report.backups {
            assert_eq!(b.status, VerifyStatus::Ok, "{b:?}");
        }
    }

    async fn check_corruption(&self) {
        // Damage a payload without changing the size. Only backups that
        // reference this exact chunk should fail the data check.
        let first = self.retained.values().next().unwrap();
        let digest = blob::blob_id(&first.files["dataset.json"]);
        let key = first
            .blobs
            .iter()
            .find(|key| {
                layout::blob_address(layout::blob_id_of(key).unwrap())
                    .unwrap()
                    .0
                    == digest
            })
            .unwrap()
            .clone();
        let original = self.storage.get(&key).await.unwrap().bytes().await.unwrap();
        let mut damaged = original.to_vec();
        *damaged.last_mut().unwrap() ^= 1;
        self.storage.put(&key, damaged.into()).await.unwrap();
        let report = self
            .repo
            .verify(
                &[],
                &VerifyOptions {
                    level: VerifyLevel::Data,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(report.status, VerifyStatus::Error);
        assert_eq!(report.backups.len(), self.retained.len());
        for backup in report.backups {
            if self.retained[&backup.name].blobs.contains(&key) {
                assert_eq!(backup.status, VerifyStatus::Error);
                assert_eq!(backup.corrupt, [layout::blob_id_of(&key).unwrap()]);
            } else {
                assert_eq!(backup.status, VerifyStatus::Ok);
            }
        }
        self.storage.put(&key, original.into()).await.unwrap();
        self.verify().await;
    }

    async fn restore(&self) {
        for (name, snapshot) in &self.retained {
            let temp = tempfile::tempdir().unwrap();
            let out = temp.path().join("restored");
            self.repo
                .restore(name, &out, &RestoreOptions::default())
                .await
                .unwrap();
            for (path, bytes) in &snapshot.files {
                assert_eq!(
                    &std::fs::read(out.join(path)).unwrap(),
                    bytes,
                    "{name}/{path}"
                );
            }
            let db = Store::open(&out, Default::default()).unwrap();
            let mut dump = Vec::new();
            assert_eq!(
                db.dump_nquads(&mut dump).unwrap(),
                snapshot.quads.len() as u64
            );
            let quads: BTreeSet<_> = String::from_utf8(dump)
                .unwrap()
                .lines()
                .map(String::from)
                .collect();
            assert_eq!(quads, snapshot.quads, "{name}");
            drop(db);
            temp.close().unwrap();
        }
    }

    async fn gc(&self) {
        let before = self.stored().await;
        let live = self.live();
        assert!(live.is_subset(&before));
        let orphan_count = (before.len() - live.len()) as u64;
        let young = self.repo.gc(&GcOptions::default()).await.unwrap();
        assert_eq!(young.kept_young, orphan_count);
        assert_eq!(self.stored().await, before);
        let preview = self
            .repo
            .gc(&GcOptions {
                dry_run: true,
                ..immediate()
            })
            .await
            .unwrap();
        assert_eq!(preview.deleted, orphan_count);
        assert_eq!(self.stored().await, before);
        let report = self.repo.gc(&immediate()).await.unwrap();
        assert_eq!(report.deleted, orphan_count);
        assert_eq!(report.referenced_blobs, live.len() as u64);
        assert_eq!(self.stored().await, live);
    }

    async fn interrupt_gc(&self) {
        // Even after a clean sweep there must be a second delete to interrupt.
        for payload in [b"left", b"over"] {
            let b = blob::encode(payload, false);
            self.storage
                .put(&layout::blob_key(&b.id), b.bytes.into())
                .await
                .unwrap();
        }
        let before = self.stored().await;
        let mut backend = common::Faulty::new(self.storage.clone());
        let deletes = AtomicUsize::new(0);
        backend.before_delete = Some(Arc::new(move |key| {
            (layout::blob_id_of(key).is_some() && deletes.fetch_add(1, Ordering::Relaxed) == 1)
                .then(|| common::generic("interrupted sweep"))
        }));
        let sweeper = open(Arc::new(backend), None).await;
        let err = sweeper.gc(&immediate()).await.unwrap_err();
        assert_eq!(err.code(), Code::RepositoryUnavailable);
        let after = self.stored().await;
        assert_eq!(before.len(), after.len() + 1);
        assert!(self.live().is_subset(&after));
        self.restore().await;
        self.gc().await;
    }

    async fn fail(&self, d: usize, name: &str, fault: Fault) {
        let mut opts = common::opts(name, &format!("db{d}"));
        let first = format!("first-{name}").into_bytes();
        let second = format!("second-{name}").into_bytes();
        let uploaded = layout::blob_key(&blob::blob_id(&first));
        let target = match fault {
            Fault::ShortBlob | Fault::ExpireWriter => layout::blob_key(&blob::blob_id(&second)),
            Fault::ShortManifest | Fault::Rename => layout::manifest_key(name),
        };
        opts.extra = vec![
            ("queries.json".into(), first),
            ("mappings.json".into(), second),
        ];
        let temp = layout::probe_key(uuid::Uuid::new_v4());
        let (pause, mut paused) = mpsc::unbounded_channel();
        let mut backend = common::Faulty::new(self.storage.clone());
        backend.interrupted_put = Some(InterruptedPut {
            target: target.clone(),
            step: match fault {
                Fault::ShortBlob | Fault::ShortManifest => WriteStep::ShortWrite(temp.clone()),
                Fault::Rename => WriteStep::BeforeRename(temp.clone()),
                Fault::ExpireWriter => WriteStep::BeforeWrite,
            },
            paused: pause,
            renames: AtomicUsize::new(0),
        });
        let backend = Arc::new(backend);
        // Give the two extra files of an interrupted upload a definite write order.
        let writer = open(backend.clone(), Some(1)).await;
        let src = Source::from(self.db[d].backup_capture(name).unwrap());
        let mut create = Box::pin(writer.create(src, &opts));
        let (bytes, resume) = tokio::select! {
            result = &mut create => panic!("missed {fault:?}: {result:?}"),
            write = paused.recv() => write.unwrap(),
        };
        drop(paused);
        let renames = &backend.interrupted_put.as_ref().unwrap().renames;
        assert_eq!(renames.load(Ordering::Relaxed), 0);
        let staged = || async {
            self.storage
                .get(&temp)
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap()
        };
        let expected = match fault {
            Fault::ShortBlob | Fault::ShortManifest => {
                assert!(bytes.len() > 1);
                Some(&bytes[..bytes.len() / 2])
            }
            Fault::Rename => Some(&bytes[..]),
            Fault::ExpireWriter => None,
        };
        if let Some(expected) = expected {
            assert_eq!(staged().await, expected);
        }
        let locks = self.repo.locks().await.unwrap();
        assert_eq!(locks.len(), 1);
        assert_eq!(locks[0].kind, LockKind::Shared);
        assert_eq!(locks[0].operation, LockOperation::Create);
        let before = self.stored().await;
        assert!(before.contains(&uploaded));
        let err = self.repo.gc(&immediate()).await.unwrap_err();
        assert_eq!(err.code(), Code::RepositoryLocked);
        assert_eq!(self.stored().await, before);

        // Advance just the suspended writer's lease or staging object's age.
        let expired = if matches!(fault, Fault::ExpireWriter) {
            layout::lock_key(&locks[0].id)
        } else {
            temp.clone()
        };
        let mut aged = common::Faulty::new(self.storage.clone());
        aged.backdate = Arc::new(move |_, key| {
            if *key == expired {
                TimeDelta::from_std(lock::STALE).unwrap() + TimeDelta::minutes(1)
            } else {
                TimeDelta::zero()
            }
        });
        let collector = open(Arc::new(aged), None).await;
        if matches!(fault, Fault::ExpireWriter) {
            assert!(collector.locks().await.unwrap()[0].stale);
            collector.gc(&immediate()).await.unwrap();
            assert_eq!(self.stored().await, self.live());
            assert!(self.repo.locks().await.unwrap().is_empty());
        }
        resume.send(()).unwrap();
        let error = create.await.unwrap_err();
        assert_eq!(
            renames.load(Ordering::Relaxed),
            usize::from(matches!(fault, Fault::Rename))
        );
        if let Some(expected) = expected {
            assert_eq!(error.code(), Code::RepositoryUnavailable);
            let message = if matches!(fault, Fault::Rename) {
                "rename denied"
            } else {
                "short write"
            };
            assert!(error.message().contains(message), "{error}");
            assert_eq!(staged().await, expected);
            assert!(matches!(
                self.storage.head(&target).await,
                Err(object_store::Error::NotFound { .. })
            ));
        } else {
            assert_eq!(error.code(), Code::RepositoryLocked);
        }
        assert_eq!(
            self.repo.manifest(name).await.unwrap_err().code(),
            Code::NoSuchBackup
        );
        self.restore().await;
        self.verify().await;
        if matches!(fault, Fault::ShortManifest | Fault::Rename) {
            // The publisher cannot tell whether an errored PUT might still
            // complete. The claim must survive the error and a full sweep.
            let claims: Vec<_> = self
                .storage
                .list(Some(&Key::from("gc/publishing")))
                .try_collect()
                .await
                .unwrap();
            assert_eq!(claims.len(), 1);
            collector.gc(&immediate()).await.unwrap();
            self.storage.head(&uploaded).await.unwrap();
            // Only this fixture knows the injected failure was terminal.
            self.storage.delete(&claims[0].location).await.unwrap();
        }
        collector.gc(&immediate()).await.unwrap();
        assert_eq!(self.stored().await, self.live());
        assert_eq!(common::count(self.storage.as_ref(), layout::PROBE).await, 0);
    }
}

async fn simulate(actions: &[Action]) {
    let root = tempfile::tempdir().unwrap();
    let storage = Arc::new(InMemory::new());
    let mut sim = Simulation {
        db: std::array::from_fn(|i| {
            Store::open(&root.path().join(format!("db{i}")), Default::default()).unwrap()
        }),
        graphs: Default::default(),
        retained: BTreeMap::new(),
        repo: open(storage.clone(), None).await,
        storage,
    };
    sim.save(0, "snap000".into()).await;
    for (i, action) in actions.iter().enumerate() {
        let name = format!("snap{:03}", i + 1);
        match *action {
            Action::Save(d, change) => {
                if let Some(q) = change {
                    sim.toggle(d, q);
                }
                sim.save(d, name).await;
            }
            Action::Prune {
                limit,
                expire,
                busy,
            } => sim.prune(limit, expire, busy).await,
            Action::Gc => sim.gc().await,
            Action::InterruptGc => sim.interrupt_gc().await,
            Action::Fail(d, fault) => sim.fail(d, &name, fault).await,
            Action::Verify => sim.verify().await,
            Action::CheckCorruption => sim.check_corruption().await,
            Action::Restore => sim.restore().await,
        }
        assert!(sim.repo.locks().await.unwrap().is_empty());
        assert!(sim.live().is_subset(&sim.stored().await));
    }
    sim.gc().await;
    sim.verify().await;
    sim.restore().await;
    drop(sim);
    root.close().unwrap();
}

#[tokio::test]
async fn prune_parents_and_recover_from_each_interruption() {
    use Action::*;
    Box::pin(simulate(&[
        Save(0, Some(1)),
        Save(1, Some(0)),
        Save(1, None),
        Save(0, Some(1)),
        CheckCorruption,
        Prune {
            limit: 2,
            expire: true,
            busy: true,
        },
        Gc,
        Fail(1, Fault::ShortBlob),
        Fail(0, Fault::ShortManifest),
        Fail(1, Fault::Rename),
        Fail(0, Fault::ExpireWriter),
        Prune {
            limit: 1,
            expire: false,
            busy: false,
        },
        InterruptGc,
    ]))
    .await;
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(5))]
    #[test]
    fn backup_history(actions in prop::collection::vec(action(), 4..10)) {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(simulate(&actions));
    }
}
