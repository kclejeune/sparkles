//! X17 exercises the public store against an immutable, versioned namespace.
use sparkles_core::{
    Error, Result, commit,
    id::Id,
    index::Perm,
    sparql::{explain, query, update::update},
    store::{
        CompactOptions, PartialMode, Store, StoreOptions,
        tier::{Moved, SegmentBackend, SegmentTier},
    },
    task::{Cancel, Cancellation, Control},
};
use std::{
    collections::HashMap,
    fs,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

struct Backend {
    id: Uuid,
    root: PathBuf,
    objects: Mutex<HashMap<String, Vec<u8>>>,
    gets: AtomicUsize,
    fault: AtomicUsize,
    writer_probe: Mutex<std::sync::Weak<Store>>,
}

impl Backend {
    fn assert_writer_free(&self) {
        let store = self.writer_probe.lock().unwrap().upgrade();
        if let Some(store) = store {
            let options = sparkles_core::guard::WriteOptions {
                no_wait: true,
                ..Default::default()
            };
            let probe = store.try_write_with(commit::CommitKind::Update, options);
            if store.guard().is_some() {
                // The outer read or writer is filling a range this probe also needs.
                assert!(matches!(probe, Err(Error::WriterBusy)));
                assert!(store.try_pin_published_writer().is_some());
            } else {
                drop(probe.expect("a backend call must not hold the writer"));
            }
        }
    }
    fn new(root: &Path) -> Arc<Self> {
        Arc::new(Self {
            id: Uuid::new_v4(),
            root: root.into(),
            objects: Mutex::default(),
            gets: AtomicUsize::new(0),
            fault: AtomicUsize::new(0),
            writer_probe: Mutex::default(),
        })
    }
}
impl SegmentBackend for Backend {
    fn id(&self) -> Uuid {
        self.id
    }
    fn create(&self, key: &str, len: u64, input: &mut dyn Read) -> Result<String> {
        self.assert_writer_free();
        let dir = current(&self.root);
        assert!(dir.join("commit.json").is_file());
        assert!(!dir.join("BUILDING").exists());
        let mut bytes = Vec::new();
        input.read_to_end(&mut bytes)?;
        assert_eq!(bytes.len() as u64, len);
        if key.starts_with("v1/receipts/") {
            if self.fault.load(SeqCst) == 1 {
                return Err(Error::Cancelled);
            }
            let r: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_ne!(r["permutation"], "spo");
            if self.fault.load(SeqCst) == 6 && r["permutation"] == "pos" {
                return Err(Error::Cancelled);
            }
            assert!(self.objects.lock().unwrap().contains_key(&format!(
                "v1/objects/{}",
                r["dat"]["sha256"].as_str().unwrap()
            )));
        }
        self.objects
            .lock()
            .unwrap()
            .entry(key.into())
            .or_insert(bytes);
        Ok("immutable-1".into())
    }
    fn get(&self, key: &str, version: &str) -> Result<Box<dyn Read + Send>> {
        self.assert_writer_free();
        assert_eq!(version, "immutable-1");
        let mut data = self.objects.lock().unwrap()[key].clone();
        if key.starts_with("v1/objects/") {
            self.gets.fetch_add(1, SeqCst);
            match self.fault.load(SeqCst) {
                3 => data[0] ^= 1,
                4 => {
                    data.pop();
                }
                5 => data.push(0),
                _ => (),
            }
        } else if self.fault.load(SeqCst) == 2 {
            return Err(Error::Cancelled);
        }
        Ok(Box::new(Cursor::new(data)))
    }
}

fn current(root: &Path) -> PathBuf {
    root.join(fs::read_to_string(root.join("CURRENT")).unwrap().trim())
}
fn opts(tier: &Arc<SegmentTier>) -> StoreOptions {
    StoreOptions {
        segment_tier: Some(tier.clone()),
        cache_bytes: 0,
        result_cache_bytes: 0,
        ..crate::flat_options()
    }
}
fn compact() -> CompactOptions {
    CompactOptions {
        format6: true,
        partial: Some(PartialMode::Always),
        ..Default::default()
    }
}
fn seed(root: &Path, tier: &Arc<SegmentTier>) -> Store {
    let store = Store::open(root, opts(tier)).unwrap();
    update(&store,"INSERT DATA { <urn:s> <urn:p> <urn:o> . <urn:t> <urn:p> <urn:x> . GRAPH <urn:g> { <urn:s> <urn:q> <urn:x> } }",&Default::default()).unwrap();
    assert_eq!(store.tier_current().unwrap(), 0);
    assert_eq!(store.compact_with(&compact()).unwrap().mode, "full");
    store
}
fn files(dir: &Path, ext: &str) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == ext))
        .collect()
}

#[test]
fn switch_upload_receipt_evict_reopen_plan_write_and_fetch() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let cache = tmp.path().join("cache");
    let backend = Backend::new(&root);
    let tier = SegmentTier::open(&cache, backend.clone(), 1 << 20).unwrap();
    assert!(SegmentTier::open(&cache, backend.clone(), 1 << 20).is_err());
    let store = seed(&root, &tier);
    let dir = current(&root);
    assert_eq!(files(&dir, "tier").len(), 6);
    assert_eq!(
        commit::read_dataset_versions(&root)
            .unwrap()
            .unwrap()
            .minimum_reader,
        17
    );
    for (name, _) in store
        .snapshot()
        .generation
        .meta
        .directory
        .as_ref()
        .unwrap()
        .files()
    {
        let path = dir.join(&name);
        if name.ends_with(".dat") && !name.starts_with("spo-") && !name.starts_with("v-") {
            assert!(!path.exists());
            let proof = fs::read(path.with_extension("tier")).unwrap();
            assert!(
                backend
                    .objects
                    .lock()
                    .unwrap()
                    .values()
                    .any(|v| v == &proof)
            );
        } else {
            assert!(path.is_file(), "{name}");
        }
    }
    assert!(dir.join("wal.log").is_file());
    assert!(dir.join("delta.vocab").is_file());
    drop(store);
    backend.gets.store(0, SeqCst);
    let store = Store::open(&root, opts(&tier)).unwrap();
    let snap = store.snapshot();
    let id = |iri| snap.lookup_iri(iri).unwrap();
    let quad = [id("urn:s"), id("urn:p"), id("urn:o"), Id::DEFAULT_GRAPH];
    {
        let mut tx = store.write();
        assert!(tx.contains(&quad).unwrap());
        assert!(!tx.insert(quad).unwrap());
        assert!(snap.perm(Perm::Pos).decode_block(0).is_err());
    }
    let q = "SELECT ?s WHERE { ?s <urn:p> <urn:o> }";
    for source in [
        q,
        "SELECT ?s WHERE { ?s <urn:p> ?o . ?t <urn:p> ?o FILTER(?o=<urn:x>) }",
        "SELECT ?g WHERE { GRAPH ?g {} }",
        "SELECT * WHERE { <urn:s> <urn:p> ?x . ?y <urn:p> ?x . ?y <urn:q> ?z }",
        "SELECT * WHERE { { SELECT ?x WHERE { ?s <urn:p> ?x . ?s <urn:q> ?o } } ?t <urn:p> ?x }",
    ] {
        explain(snap.clone(), source, &Default::default()).unwrap();
    }
    assert_eq!(backend.gets.load(SeqCst), 0);
    let rows = query(snap, q, &Default::default()).unwrap();
    assert_eq!(rows.rows().unwrap().len(), 1);
    assert!(backend.gets.load(SeqCst) > 0);
    assert!(!files(&cache, "dat").is_empty());
    let dst = tmp.path().join("restore");
    store
        .backup_capture("cold")
        .unwrap()
        .write_to(&dst)
        .unwrap();
    assert_eq!(
        Store::open(&dst, crate::flat_options())
            .unwrap()
            .snapshot()
            .len(),
        3
    );
    let clone = tmp.path().join("clone");
    store.clone_to(&clone, &Default::default()).unwrap();
    assert_eq!(
        Store::open(&clone, crate::flat_options())
            .unwrap()
            .snapshot()
            .len(),
        3
    );
}

#[test]
fn interrupted_transfer_retries_without_losing_local_data() {
    for fault in [1, 2, 3, 4, 5] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("db");
        let backend = Backend::new(&root);
        let tier = SegmentTier::open(&tmp.path().join("cache"), backend.clone(), 1 << 20).unwrap();
        backend.fault.store(fault, SeqCst);
        let store = seed(&root, &tier);
        let dir = current(&root);
        assert!(files(&dir, "tier").is_empty());
        assert_eq!(files(&dir, "dat").len(), 8);
        assert_eq!(
            commit::read_dataset_versions(&root)
                .unwrap()
                .unwrap()
                .minimum_reader,
            17
        );
        drop(store);
        backend.fault.store(0, SeqCst);
        let store = Arc::new(Store::open(&root, opts(&tier)).unwrap());
        *backend.writer_probe.lock().unwrap() = Arc::downgrade(&store);
        assert_eq!(store.tier_current().unwrap(), 6);
        assert_eq!(
            store
                .snapshot()
                .perm(Perm::Pos)
                .decode_block(0)
                .unwrap()
                .len(),
            3
        );
        assert_eq!(store.tier_current().unwrap(), 0);
    }
}

#[test]
fn partial_compaction_inherits_physical_evidence_and_old_reader_survives() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let backend = Backend::new(&root);
    let tier = SegmentTier::open(&tmp.path().join("cache"), backend.clone(), 1 << 20).unwrap();
    let store = seed(&root, &tier);
    let old = store.snapshot();
    let before = current(&root);
    let evidence = files(&before, "tier")
        .into_iter()
        .map(|p| (p.file_name().unwrap().to_owned(), fs::read(p).unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(evidence.len(), 6);
    backend.gets.store(0, SeqCst);
    let report = store.compact_with(&compact()).unwrap();
    assert_eq!(report.mode, "partial");
    let after = current(&root);
    assert_ne!(before, after);
    for (name, bytes) in evidence {
        assert_eq!(fs::read(after.join(&name)).unwrap(), bytes);
        assert!(!after.join(&name).with_extension("dat").exists());
    }
    assert_eq!(backend.gets.load(SeqCst), 0);
    assert_eq!(old.perm(Perm::Pso).decode_block(0).unwrap().len(), 3);
    drop(old);
    drop(store);
    let store = Store::open(&root, opts(&tier)).unwrap();
    assert_eq!(
        store
            .snapshot()
            .perm(Perm::Pso)
            .decode_block(0)
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn reject_unknown_and_misbound_evidence_and_corrupt_downloads() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let cache = tmp.path().join("cache");
    let backend = Backend::new(&root);
    let tier = SegmentTier::open(&cache, backend.clone(), 1 << 20).unwrap();
    drop(seed(&root, &tier));
    let evidence = files(&current(&root), "tier");
    let good = fs::read(&evidence[0]).unwrap();
    fs::write(&evidence[0], br#"{"format":42}"#).unwrap();
    assert!(matches!(
        Store::open(&root, opts(&tier)),
        Err(Error::Unsupported(_))
    ));
    fs::copy(&evidence[1], &evidence[0]).unwrap();
    assert!(Store::open(&root, opts(&tier)).is_err());
    fs::write(&evidence[0], good).unwrap();
    let store = Store::open(&root, opts(&tier)).unwrap();
    for fault in [3, 4, 5] {
        backend.fault.store(fault, SeqCst);
        assert!(store.snapshot().perm(Perm::Pos).decode_block(0).is_err());
        assert!(files(&cache, "dat").is_empty());
        assert!(files(&cache, "tmp").is_empty());
    }
    backend.fault.store(0, SeqCst);
    assert_eq!(
        store
            .snapshot()
            .perm(Perm::Pos)
            .decode_block(0)
            .unwrap()
            .len(),
        3
    );
    drop(store);
    drop(tier);
    fs::write(cache.join("cache.json"), br#"{"format":99}"#).unwrap();
    let orphan = cache.join(".tier-orphan.tmp");
    fs::write(&orphan, b"partial").unwrap();
    assert!(matches!(
        SegmentTier::open(&cache, backend, 1 << 20),
        Err(Error::Unsupported(_))
    ));
    assert!(orphan.exists());
}

#[test]
fn partially_transferred_branch_inherits_only_cold_receipts() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let backend = Backend::new(&root);
    let tier = SegmentTier::open(&tmp.path().join("cache"), backend.clone(), 1 << 20).unwrap();
    backend.fault.store(6, SeqCst);
    let store = seed(&root, &tier);
    let before = current(&root);
    let proofs = files(&before, "tier");
    assert_eq!(proofs.len(), 2);
    store.create_branch("dev", &Default::default()).unwrap();
    let dev = store.branch("dev").unwrap();
    assert_eq!(
        commit::read_dataset_versions(dev.root().unwrap())
            .unwrap()
            .unwrap()
            .minimum_reader,
        17
    );
    assert_eq!(dev.compact_with(&compact()).unwrap().mode, "partial");
    let after = current(dev.root().unwrap());
    assert_eq!(files(&after, "tier").len(), 2);
    for proof in proofs {
        assert_eq!(
            fs::read(after.join(proof.file_name().unwrap())).unwrap(),
            fs::read(&proof).unwrap()
        );
    }
    backend.fault.store(0, SeqCst);
    assert_eq!(dev.tier_current().unwrap(), 4);
    assert_eq!(files(&before, "tier").len(), 2);
    assert_eq!(files(&after, "tier").len(), 6);
    update(
        &dev,
        "INSERT DATA { <urn:s> <urn:p> <urn:x> }",
        &Default::default(),
    )
    .unwrap();
    assert_eq!(dev.compact_with(&compact()).unwrap().mode, "partial");
    assert_eq!(dev.snapshot().len(), 4);
    assert_eq!(store.snapshot().len(), 3);
    assert_eq!(
        dev.snapshot()
            .perm(Perm::Pos)
            .decode_block(0)
            .unwrap()
            .len(),
        4
    );
}

#[test]
fn identical_cold_members_check_and_clone_to_distinct_files() {
    use sparkles_core::check::{CheckOptions, check};
    use sparkles_core::store::{CloneMode, CloneOptions};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let backend = Backend::new(&root);
    let tier = SegmentTier::open(&tmp.path().join("cache"), backend, 1 << 20).unwrap();
    let store = Store::open(&root, opts(&tier)).unwrap();
    // the quad in a named graph keeps the GSPO files, which a base without one omits
    update(
        &store,
        "INSERT DATA { <urn:a> <urn:a> <urn:a> . GRAPH <urn:a> { <urn:a> <urn:a> <urn:a> } }",
        &Default::default(),
    )
    .unwrap();
    store.compact_with(&compact()).unwrap();
    assert_eq!(files(&current(&root), "tier").len(), 6);
    for quick in [true, false] {
        tier.evict().unwrap();
        let report = check(&root, &CheckOptions { quick }).unwrap();
        assert_eq!(report.errors, 0, "{}", report.to_text());
    }
    let dst = tmp.path().join("clone");
    store
        .clone_to(
            &dst,
            &CloneOptions {
                mode: CloneMode::Link,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        Store::open(&dst, crate::flat_options())
            .unwrap()
            .snapshot()
            .len(),
        2
    );
    let paths = files(&current(&dst), "dat");
    for (i, path) in paths.iter().enumerate() {
        for other in &paths[..i] {
            assert!(!same_file::is_same_file(path, other).unwrap());
        }
    }
}

#[cfg(feature = "geo")]
#[test]
fn geo_recovery_rebuilds_from_resident_spo() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let backend = Backend::new(&root);
    let tier = SegmentTier::open(&tmp.path().join("cache"), backend.clone(), 1 << 20).unwrap();
    let mut options = opts(&tier);
    options.geo_files = false;
    let store = Store::open(&root, options.clone()).unwrap();
    // the quad in a named graph keeps the GSPO files, which a base without one omits
    update(&store, r#"INSERT DATA { <urn:s> <http://www.opengis.net/ont/geosparql#asWKT> "POINT(1 2)"^^<http://www.opengis.net/ont/geosparql#wktLiteral> . GRAPH <urn:g> { <urn:s> <urn:p> <urn:o> } }"#, &Default::default()).unwrap();
    store.compact_with(&compact()).unwrap();
    assert_eq!(files(&current(&root), "tier").len(), 6);
    store.enable_geo(Default::default()).unwrap();
    drop(store);
    tier.evict().unwrap();
    backend.gets.store(0, SeqCst);
    let store = Store::open(&root, options).unwrap();
    let status = store.wait_geo().unwrap();
    assert_eq!(status.state.as_str(), "ready");
    assert_eq!(status.rows.base, 1);
    assert_eq!(backend.gets.load(SeqCst), 0);
}

struct AdmissionGuard;

impl sparkles_core::guard::CommitGuard for AdmissionGuard {
    fn check(
        &self,
        _: &sparkles_core::guard::Candidate<'_>,
    ) -> Result<sparkles_core::guard::ValidationSummary> {
        unreachable!("the test only opens transactions")
    }

    fn describe(&self) -> String {
        "admission guard".into()
    }
}

fn guarded_store(root: &Path) -> (Arc<Store>, Arc<Backend>) {
    let db = root.join("db");
    let backend = Backend::new(&db);
    let tier = SegmentTier::open(&root.join("cache"), backend.clone(), 1 << 20).unwrap();
    drop(seed(&db, &tier));
    tier.evict().unwrap();
    let store = Arc::new(Store::open(&db, opts(&tier)).unwrap());
    store.set_guard(Some(Arc::new(AdmissionGuard)));
    backend.gets.store(0, SeqCst);
    (store, backend)
}

#[test]
fn replica_guard_setup_can_pin_the_head_but_cannot_commit_data() {
    use sparkles_core::replication::{PrimaryRef, Role};
    let tmp = tempfile::tempdir().unwrap();
    let (store, backend) = guarded_store(tmp.path());
    store
        .set_role(Role::Replica {
            primary: PrimaryRef {
                url: "https://example.org".into(),
                dataset: "db".into(),
            },
        })
        .unwrap();
    assert!(matches!(
        store.pattern_writer(commit::CommitKind::Transaction, Default::default()),
        Err(Error::ReadReplica { .. })
    ));
    assert_eq!(backend.gets.load(SeqCst), 0);
    let txn = store.guard_config_writer().unwrap();
    assert!(backend.gets.load(SeqCst) > 0);
    assert!(matches!(txn.commit(), Err(Error::ReadReplica { .. })));
}

#[test]
fn guarded_no_wait_refuses_a_busy_writer_before_fetching() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, backend) = guarded_store(tmp.path());
    let _held = store.try_pin_published_writer().unwrap();
    let opts = sparkles_core::guard::WriteOptions {
        no_wait: true,
        ..Default::default()
    };
    assert!(matches!(
        store.try_write_with(commit::CommitKind::Update, opts),
        Err(Error::WriterBusy)
    ));
    assert_eq!(backend.gets.load(SeqCst), 0);
}

#[test]
fn guarded_no_wait_refuses_reentry_during_a_cold_fill() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, backend) = guarded_store(tmp.path());
    *backend.writer_probe.lock().unwrap() = Arc::downgrade(&store);
    let (done, result) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let admission = store.try_write_with(commit::CommitKind::Update, Default::default());
        done.send(admission.map(drop)).unwrap();
    });
    result
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("a guarded backend probe must not wait on its own fill")
        .unwrap();
    worker.join().unwrap();
    assert!(backend.gets.load(SeqCst) > 0);
}

#[test]
fn guarded_no_wait_refuses_reentry_from_a_cold_pos_read() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, backend) = guarded_store(tmp.path());
    *backend.writer_probe.lock().unwrap() = Arc::downgrade(&store);
    let (done, result) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        // The guarded probe tries cold SOP before reaching the busy POS gate.
        let read = store.snapshot().perm(Perm::Pos).decode_block(0);
        done.send(read.map(drop)).unwrap();
    });
    result
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("a guarded backend probe must refuse re-entry promptly")
        .unwrap();
    worker.join().unwrap();
    assert_eq!(backend.gets.load(SeqCst), 1, "only the outer POS fetch");
}

#[test]
fn pattern_writes_and_clear_pin_cold_ranges_before_the_writer() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let backend = Backend::new(&root);
    let tier = SegmentTier::open(&tmp.path().join("cache"), backend.clone(), 1 << 20).unwrap();
    drop(seed(&root, &tier));
    for (request, count) in [
        (
            "DELETE { ?s <urn:p> ?o } INSERT { ?s <urn:r> ?o } WHERE { ?s <urn:p> ?o }",
            3,
        ),
        ("CLEAR NAMED", 2),
    ] {
        tier.evict().unwrap();
        let store = Arc::new(Store::open(&root, opts(&tier)).unwrap());
        *backend.writer_probe.lock().unwrap() = Arc::downgrade(&store);
        backend.gets.store(0, SeqCst);
        update(&store, request, &Default::default()).unwrap();
        assert!(backend.gets.load(SeqCst) > 0);
        assert_eq!(store.snapshot().len(), count);
        assert_eq!(
            query(
                store.snapshot(),
                "SELECT * WHERE { ?s <urn:r> ?o }",
                &Default::default()
            )
            .unwrap()
            .rows()
            .unwrap()
            .len(),
            2
        );
    }
}

#[test]
fn parallel_scan_and_index_join_updates_never_fetch_under_the_writer() {
    use sparkles_core::io::{RdfFormat, Source};
    use std::fmt::Write;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let backend = Backend::new(&root);
    let tier = SegmentTier::open(&tmp.path().join("cache"), backend.clone(), 32 << 20).unwrap();
    let mut options = opts(&tier);
    options.cache_bytes = 64 << 20;
    let store = Store::open(&root, options.clone()).unwrap();
    let mut data = String::new();
    // One lookup per segment, above the 32-segment warm threshold.
    for i in 0..(64 * sparkles_core::index::SEG_ROWS) {
        writeln!(data, "<urn:s{i:06}> <urn:p> <urn:o> .").unwrap();
        if i % sparkles_core::index::SEG_ROWS == 0 {
            writeln!(data, "<urn:s{i:06}> <urn:select> <urn:yes> .").unwrap();
        }
    }
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    store.compact_with(&compact()).unwrap();
    drop(store);
    {
        // Exercise both worker paths on a true miss, without pre-pinning.
        // The warming pass ignores advisory errors. The scan must refuse.
        tier.evict().unwrap();
        let store = Arc::new(Store::open(&root, options.clone()).unwrap());
        *backend.writer_probe.lock().unwrap() = Arc::downgrade(&store);
        let snap = store.snapshot();
        backend.gets.store(0, SeqCst);
        let _txn = store.write();
        let blocks: Vec<_> = (0..snap.perm(Perm::Pso).blocks.len()).collect();
        assert!(blocks.len() >= 4);
        snap.cache
            .warm(snap.perm(Perm::Pso), &blocks, 15, &|| Ok(()))
            .unwrap();
        assert!(
            snap.par_blocks_in_ranges(
                Perm::Pso,
                &[([0; 4], [u64::MAX; 4])],
                15,
                2048,
                |_, _, _| Ok(())
            )
            .is_err()
        );
        assert_eq!(backend.gets.load(SeqCst), 0);
    }
    for (request, added) in [
        (
            "INSERT { ?s <urn:joined> ?o } WHERE { ?s <urn:select> <urn:yes> . ?s <urn:p> ?o }",
            64,
        ),
        (
            "INSERT { ?s <urn:scanned> ?o } WHERE { ?s <urn:p> ?o FILTER(?s = <urn:s000001>) }",
            1,
        ),
    ] {
        tier.evict().unwrap();
        let store = Arc::new(Store::open(&root, options.clone()).unwrap());
        *backend.writer_probe.lock().unwrap() = Arc::downgrade(&store);
        backend.gets.store(0, SeqCst);
        let before = store.snapshot().len();
        update(&store, request, &Default::default()).unwrap();
        assert_eq!(store.snapshot().len(), before + added);
        assert!(backend.gets.load(SeqCst) > 0);
    }
}

#[test]
fn raw_writer_index_topk_morsels_do_not_fetch() {
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::sparql::PlanInfo;
    use std::fmt::Write;
    fn topk(plan: &PlanInfo) -> bool {
        plan.operator == "IndexTopK" || plan.children.iter().any(topk)
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let backend = Backend::new(&root);
    let tier = SegmentTier::open(&tmp.path().join("cache"), backend.clone(), 32 << 20).unwrap();
    let store = Store::open(&root, opts(&tier)).unwrap();
    // Two whole blocks of unordered literals, then enough monotone IRIs
    // for the planner to choose the reordered POS scan.
    let block = sparkles_core::index::BLOCK_ROWS;
    let mut data = String::new();
    for i in 0..6 * block {
        let object = if i < 2 * block { "\"text\"" } else { "<urn:o>" };
        writeln!(data, "<urn:s{i}> <urn:p> {object} .").unwrap();
    }
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    store.compact_with(&compact()).unwrap();
    drop(store);
    tier.evict().unwrap();
    let store = Store::open(&root, opts(&tier)).unwrap();
    backend.gets.store(0, SeqCst);
    let tx = store.write();
    let view = Arc::new(tx.view());
    let q = "SELECT ?s ?v WHERE { ?s <urn:p> ?v } ORDER BY DESC(?v) LIMIT 5";
    let (_, plan) = explain(view.clone(), q, &Default::default()).unwrap();
    assert!(topk(&plan), "{plan:#?}");
    let result = query(view, q, &Default::default());
    assert_eq!(backend.gets.load(SeqCst), 0);
    let Err(err) = result else {
        panic!("the raw writer has no local POS range");
    };
    assert!(err.to_string().contains("local-only"), "{err:?}");
}

#[test]
fn nested_scan_join_can_run_an_unrelated_cold_reader() {
    use std::sync::mpsc::channel;
    use std::time::Duration;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let backend = Backend::new(&root);
    let tier = SegmentTier::open(&tmp.path().join("cache"), backend.clone(), 1 << 20).unwrap();
    drop(seed(&root, &tier));
    tier.evict().unwrap();
    let store = Store::open(&root, opts(&tier)).unwrap();
    backend.gets.store(0, SeqCst);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    let (ready, stolen) = channel();
    let (done, finish) = channel();
    let (stolen, finish) = (Mutex::new(stolen), Mutex::new(finish));
    let timeout = Duration::from_secs(10);
    let result = pool.install(|| {
        let _writer = store.write();
        let snap = store.snapshot();
        // The second worker takes the right half and waits. The left
        // worker must service the independent query while joining it.
        snap.par_blocks_in_ranges(
            Perm::Spo,
            &[([0; 4], [u64::MAX; 4])],
            15,
            2,
            |_, start, _| {
                if start == 0 {
                    stolen.lock().unwrap().recv_timeout(timeout).unwrap();
                    let reader = snap.clone();
                    let done = done.clone();
                    rayon::spawn(move || {
                        let rows = query(
                            reader,
                            "SELECT ?s WHERE { ?s <urn:p> <urn:o> }",
                            &Default::default(),
                        )
                        .map(|r| r.rows().unwrap().len());
                        let _ = done.send(rows);
                    });
                } else {
                    ready.send(()).unwrap();
                    assert_eq!(finish.lock().unwrap().recv_timeout(timeout).unwrap()?, 1);
                }
                Ok(())
            },
        )
    });
    assert_eq!(result.unwrap().unwrap().len(), 2);
    assert!(backend.gets.load(SeqCst) > 0);
}

#[test]
fn reason_writer_workers_refuse_cold_reads_even_in_nested_joins() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let backend = Backend::new(&root);
    let tier = SegmentTier::open(&tmp.path().join("cache"), backend.clone(), 1 << 20).unwrap();
    drop(seed(&root, &tier));
    tier.evict().unwrap();
    let store = Store::open(&root, opts(&tier)).unwrap();
    backend.gets.store(0, SeqCst);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    let writer = store.write_as(commit::CommitKind::Reason);
    let view = writer.worker_snapshot();
    let read = || view.scan_keys(Perm::Pos, &[]);
    pool.install(|| {
        let (a, (b, c)) = rayon::join(read, || rayon::join(read, read));
        assert!(a.is_err() && b.is_err() && c.is_err());
    });
    assert_eq!(backend.gets.load(SeqCst), 0);
    drop(writer);
    let rows = pool
        .install(|| store.snapshot().scan_keys(Perm::Pos, &[]))
        .unwrap();
    assert_eq!(rows.len(), 3);
    assert!(backend.gets.load(SeqCst) > 0);
}

#[cfg(unix)]
#[test]
fn format7_cold_seed_folds_without_runs() {
    if std::env::var("SPARKLES_FORMAT7_LSM").as_deref() != Ok("1") {
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .arg("format7_cold_seed_folds_without_runs")
                .env("SPARKLES_FORMAT7_LSM", "1")
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let backend = Backend::new(&root);
    let tier = SegmentTier::open(&tmp.path().join("cache"), backend, 1 << 20).unwrap();
    let store = seed(&root, &tier);
    assert!(!files(&current(&root), "tier").is_empty());
    update(
        &store,
        "INSERT DATA { <urn:s> <urn:q> 42 }",
        &Default::default(),
    )
    .unwrap();
    let report = store.compact_with(&compact()).unwrap();
    assert_eq!(report.mode, "full");
    assert_eq!(store.snapshot().generation.meta.format_version, 7);
    assert!(
        !store
            .snapshot()
            .generation
            .meta
            .directory
            .as_ref()
            .unwrap()
            .files()
            .iter()
            .any(|(n, _)| n.starts_with("run-"))
    );
    drop(store);
    assert_eq!(Store::open(&root, opts(&tier)).unwrap().snapshot().len(), 4);
}

#[cfg(unix)]
#[test]
fn format7_existing_format6_tier_and_link_fold() {
    let name = "format7_existing_format6_tier_and_link_fold";
    if let Some(root) = std::env::var_os("SPARKLES_LEGACY_SEED") {
        let store = Store::open(Path::new(&root), crate::flat_options()).unwrap();
        update(
            &store,
            "INSERT DATA { <urn:s> <urn:p> 1 }",
            &Default::default(),
        )
        .unwrap();
        store.compact_with(&compact()).unwrap();
        assert_eq!(store.snapshot().generation.meta.format_version, 6);
        store.create_branch("dev", &Default::default()).unwrap();
        return;
    }
    if std::env::var("SPARKLES_FORMAT7_LSM").as_deref() != Ok("1") {
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .arg(name)
                .env("SPARKLES_FORMAT7_LSM", "1")
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    assert!(
        std::process::Command::new(std::env::current_exe().unwrap())
            .arg(name)
            .env("SPARKLES_LEGACY_SEED", &root)
            .env("SPARKLES_FORMAT7_LSM", "0")
            .env_remove("SPARKLES_INDEX_FORMAT")
            .env("SPARKLES_FORMAT6_DEFAULT_GSPO", "0")
            .status()
            .unwrap()
            .success()
    );
    {
        let store = Store::open(&root, crate::flat_options()).unwrap();
        let dev = store.branch("dev").unwrap();
        assert!(dev.snapshot().generation.linked().is_some());
        assert_eq!(dev.compact_with(&compact()).unwrap().mode, "full");
        assert_eq!(dev.snapshot().generation.meta.format_version, 7);
    }
    let tier = SegmentTier::open(&tmp.path().join("cache"), Backend::new(&root), 1 << 20).unwrap();
    let store = Store::open(&root, opts(&tier)).unwrap();
    assert_eq!(store.snapshot().generation.meta.format_version, 6);
    assert!(store.tier_current().unwrap() > 0);
    assert!(!files(&current(&root), "tier").is_empty());
    assert_eq!(store.compact_with(&compact()).unwrap().mode, "full");
    assert_eq!(store.snapshot().generation.meta.format_version, 7);
}

/// Holds each request whose key contains `hold`, until the request is cancelled or the
/// hold ends.
struct Held {
    inner: Arc<Backend>,
    hold: Mutex<&'static str>,
    waiting: AtomicUsize,
}

impl Held {
    fn new(root: &Path) -> Arc<Self> {
        Arc::new(Self {
            inner: Backend::new(root),
            hold: Mutex::new(""),
            waiting: AtomicUsize::new(0),
        })
    }

    fn hold(&self, key: &'static str) {
        *self.hold.lock().unwrap() = key;
    }

    fn wait(&self, key: &str, cancel: &Cancellation) -> Result<()> {
        let held = || {
            let hold = *self.hold.lock().unwrap();
            !hold.is_empty() && key.contains(hold)
        };
        if held() {
            self.waiting.fetch_add(1, SeqCst);
            while held() {
                cancel.check()?;
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        Ok(())
    }

    /// Wait until the backend has held one more request than `before`.
    fn reached(&self, before: usize) {
        until("a held request", || self.waiting.load(SeqCst) > before);
    }
}

impl SegmentBackend for Held {
    fn id(&self) -> Uuid {
        self.inner.id
    }
    fn create(&self, _: &str, _: u64, _: &mut dyn Read) -> Result<String> {
        unreachable!("a transfer passes its cancellation")
    }
    fn create_cancellable(
        &self,
        key: &str,
        len: u64,
        body: &mut dyn Read,
        cancel: &Cancellation,
    ) -> Result<String> {
        self.wait(&format!("create {key}"), cancel)?;
        self.inner.create(key, len, body)
    }
    fn get(&self, _: &str, _: &str) -> Result<Box<dyn Read + Send>> {
        unreachable!("every download passes its cancellation")
    }
    fn get_cancellable(
        &self,
        key: &str,
        version: &str,
        cancel: &Cancellation,
    ) -> Result<Box<dyn Read + Send>> {
        self.wait(&format!("get {key}"), cancel)?;
        self.inner.get(key, version)
    }
}

fn until(what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A dataset with a local base and six ranges that wait for the caller's transfer.
fn local(dir: &Path, capacity: u64) -> (Store, Arc<SegmentTier>, Arc<Held>) {
    let root = dir.join("db");
    let backend = Held::new(&root);
    let tier = SegmentTier::open(&dir.join("cache"), backend.clone(), capacity).unwrap();
    tier.defer_transfers();
    let store = seed(&root, &tier);
    (store, tier, backend)
}

#[test]
fn a_whole_result_leaves_its_download_on_a_cancellation_and_a_deadline() {
    use sparkles_core::sparql::QueryOptions;
    let tmp = tempfile::tempdir().unwrap();
    let (store, tier, backend) = local(tmp.path(), 1 << 20);
    assert_eq!(store.tier_current().unwrap(), 6);
    drop(store);
    // On a thread of its own, and on the only worker of a Rayon pool.
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap();
    let sources = [
        "SELECT ?s WHERE { ?s <urn:p> <urn:o> }",
        "ASK { ?s <urn:p> <urn:o> }",
        "CONSTRUCT { ?s <urn:r> ?s } WHERE { ?s <urn:p> <urn:o> }",
        "DESCRIBE ?s WHERE { ?s <urn:p> <urn:o> }",
    ];
    for (source, pooled) in sources.into_iter().flat_map(|s| [(s, false), (s, true)]) {
        // The last run of a round maps the ranges, and an open store keeps recent mappings, so
        // only a new store reads them from the cache again.
        let store = Store::open(&tmp.path().join("db"), opts(&tier)).unwrap();
        let run = |options: &QueryOptions| {
            let read = || query(store.snapshot(), source, options).map(drop);
            if pooled { pool.install(read) } else { read() }
        };
        backend.hold("get v1/objects/");
        tier.evict().unwrap();
        let before = backend.waiting.load(SeqCst);
        let flag = Arc::new(AtomicBool::new(false));
        let options = QueryOptions {
            cancel: Some(flag.clone()),
            ..Default::default()
        };
        std::thread::scope(|scope| {
            let running = scope.spawn(|| run(&options));
            backend.reached(before);
            flag.store(true, SeqCst);
            let result = running.join().unwrap();
            assert!(matches!(result, Err(Error::Cancelled)), "{source} {pooled}");
        });
        let options = QueryOptions {
            timeout: Some(Duration::from_millis(200)),
            ..Default::default()
        };
        let result = run(&options);
        assert!(matches!(result, Err(Error::Timeout)), "{source} {pooled}");
        // the last reader of each download has left it
        until("the downloads", || {
            tier.status().unwrap().reserved_bytes == 0
        });
        backend.hold("");
        run(&Default::default()).unwrap();
    }
}

#[test]
fn a_description_leaves_its_download_on_a_cancellation_and_a_deadline() {
    use sparkles_core::sparql::{
        ExecutionMode, QueryOptions,
        describe::{DescribeMode, DescribeOptions},
        progress::Progress,
        query_execution,
    };
    let tmp = tempfile::tempdir().unwrap();
    let (store, tier, backend) = local(tmp.path(), 1 << 20);
    assert_eq!(store.tier_current().unwrap(), 6);
    drop(store);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap();
    // A watched query runs from its cursor also when its whole result is collected. The query
    // has no pattern, so only the description reads a cold range, for the incoming triples.
    for (mode, watched, pooled) in [
        (ExecutionMode::Eager, true, false),
        (ExecutionMode::Eager, true, true),
        (ExecutionMode::Streaming, false, false),
    ] {
        let case = format!("{mode:?}, watched {watched}, pooled {pooled}");
        let store = Store::open(&tmp.path().join("db"), opts(&tier)).unwrap();
        let options = |cancel: Option<Arc<AtomicBool>>, timeout| QueryOptions {
            cancel,
            timeout,
            describe: DescribeOptions {
                mode: DescribeMode::Scbd,
                ..Default::default()
            },
            progress: watched.then(Progress::new),
            ..Default::default()
        };
        let run = |options: &QueryOptions| {
            let read = || {
                query_execution(
                    store.snapshot(),
                    "DESCRIBE <urn:o>",
                    options,
                    &Default::default(),
                    mode,
                )?
                .collect()
                .map(|result| result.len())
            };
            let result = if pooled { pool.install(read) } else { read() };
            if let Some(progress) = &options.progress {
                assert!(progress.is_planned(), "{case}");
            }
            result
        };
        // The result of a query that ends while its download is held.
        let ended = |options: QueryOptions, stop: &dyn Fn()| {
            std::thread::scope(|scope| {
                let running = scope.spawn(|| run(&options));
                stop();
                let end = Instant::now() + Duration::from_secs(30);
                while !running.is_finished() && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(1));
                }
                let left = running.is_finished();
                if !left {
                    // let the thread end, so that the test fails instead of hanging
                    backend.hold("");
                }
                let result = running.join().unwrap();
                assert!(left, "the query waited for its download: {case}");
                result
            })
        };
        backend.hold("get v1/objects/");
        tier.evict().unwrap();
        let before = backend.waiting.load(SeqCst);
        let flag = Arc::new(AtomicBool::new(false));
        let result = ended(options(Some(flag.clone()), None), &|| {
            // a query that never asks for the range fails below
            let end = Instant::now() + Duration::from_secs(30);
            while backend.waiting.load(SeqCst) == before && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(1));
            }
            flag.store(true, SeqCst);
        });
        assert!(backend.waiting.load(SeqCst) > before, "{case}");
        assert!(matches!(result, Err(Error::Cancelled)), "{case}");
        let before = backend.waiting.load(SeqCst);
        let timeout = Some(Duration::from_millis(200));
        let result = ended(options(None, timeout), &|| ());
        assert!(backend.waiting.load(SeqCst) > before, "{case}");
        assert!(matches!(result, Err(Error::Timeout)), "{case}");
        until("the downloads", || {
            tier.status().unwrap().reserved_bytes == 0
        });
        backend.hold("");
        assert_eq!(run(&options(None, None)).unwrap(), 1, "{case}");
    }
}

#[test]
fn a_deep_whole_result_on_a_rayon_worker_has_the_stack_it_needs() {
    use sparkles_core::sparql::{ExecutionMode, query_execution};
    let tmp = tempfile::tempdir().unwrap();
    let (store, tier, _backend) = local(tmp.path(), 1 << 20);
    assert_eq!(store.tier_current().unwrap(), 6);
    drop(store);
    let store = Store::open(&tmp.path().join("db"), opts(&tier)).unwrap();
    // The chain is flat in the text, whose nesting is bounded, and folds into deep algebra.
    let source = format!(
        "SELECT ?s {{ {{ ?s <urn:p> <urn:o> }}{} }}",
        " UNION { VALUES ?s { 2 } }".repeat(400)
    );
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .stack_size(1 << 20)
        .build()
        .unwrap();
    let rows = pool.install(|| {
        let result = query_execution(
            store.snapshot(),
            &source,
            &Default::default(),
            &Default::default(),
            ExecutionMode::Eager,
        );
        result.unwrap().stats().emitted_rows
    });
    assert_eq!(rows, 401);
}

#[test]
fn queries_of_one_pool_keep_their_own_cancellation() {
    use sparkles_core::sparql::QueryOptions;
    let tmp = tempfile::tempdir().unwrap();
    let (store, tier, backend) = local(tmp.path(), 1 << 20);
    assert_eq!(store.tier_current().unwrap(), 6);
    drop(store);
    let store = Store::open(&tmp.path().join("db"), opts(&tier)).unwrap();
    tier.evict().unwrap();
    backend.hold("get v1/objects/");
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    let options = QueryOptions {
        cancel: Some(Arc::new(AtomicBool::new(false))),
        ..Default::default()
    };
    let source = "SELECT ?s WHERE { ?s <urn:p> <urn:o> }";
    let left = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let running = scope.spawn(|| {
            pool.join(
                || {
                    let result = query(store.snapshot(), source, &options).map(drop);
                    left.store(true, SeqCst);
                    result
                },
                || query(store.snapshot(), source, &Default::default()).map(|r| r.len()),
            )
        });
        backend.reached(0);
        options.cancel.as_ref().unwrap().store(true, SeqCst);
        until("the cancelled query", || left.load(SeqCst));
        backend.hold("");
        let (cancelled, other) = running.join().unwrap();
        assert!(matches!(cancelled, Err(Error::Cancelled)));
        assert_eq!(other.unwrap(), 1);
    });
}

#[test]
fn a_transfer_ends_at_every_wait_and_publishes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, _tier, backend) = local(tmp.path(), 1 << 20);
    let transfer = |control: &Control| {
        let mut moved = Moved::default();
        let result = store.tier_current_with(control, &mut moved);
        assert_eq!(moved, Moved::default());
        result
    };
    let late = || Control {
        deadline: Some(Instant::now() + Duration::from_millis(200)),
        ..Control::none()
    };
    for key in [
        "create v1/objects/",
        "get v1/objects/",
        "create v1/receipts/",
        "get v1/receipts/",
    ] {
        backend.hold(key);
        let before = backend.waiting.load(SeqCst);
        let control = Control::none();
        std::thread::scope(|scope| {
            let running = scope.spawn(|| transfer(&control));
            backend.reached(before);
            control.cancel.cancel();
            let result = running.join().unwrap();
            assert!(matches!(result, Err(Error::Cancelled)), "{key}");
        });
        assert!(matches!(transfer(&late()), Err(Error::Timeout)), "{key}");
    }
    backend.hold("");

    // The transfer needs the writer lock, which another write holds.
    let writer = store.write();
    let control = Control::none();
    std::thread::scope(|scope| {
        let running = scope.spawn(|| (transfer(&control), transfer(&late())));
        until("the transfer", || store.writers_waiting() > 0);
        control.cancel.cancel();
        let (cancelled, late) = running.join().unwrap();
        assert!(matches!(cancelled, Err(Error::Cancelled)));
        assert!(matches!(late, Err(Error::Timeout)));
    });
    drop(writer);

    // A cancellation after the last remote request still comes before the publication.
    let cancel = Cancel::new();
    let flag = cancel.clone();
    store.set_failpoint(
        "tier-publish-fenced",
        Some(Arc::new(move |_| flag.cancel())),
    );
    let control = Control {
        cancel,
        ..Control::none()
    };
    assert!(matches!(transfer(&control), Err(Error::Cancelled)));
    store.set_failpoint("tier-publish-fenced", None);
    let dir = current(&tmp.path().join("db"));
    assert!(files(&dir, "tier").is_empty());
    assert_eq!(files(&dir, "dat").len(), 8);
    assert_eq!(store.tier_current().unwrap(), 6);
}

#[test]
fn a_demoted_dataset_moves_nothing_and_keeps_what_has_moved() {
    use sparkles_core::replication::{PrimaryRef, Role};
    for role in [
        Role::Demoted,
        Role::Replica {
            primary: PrimaryRef {
                url: "https://example.org".into(),
                dataset: "db".into(),
            },
        },
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let (store, _tier, _backend) = local(tmp.path(), 1 << 20);
        let refused = |result: Result<()>| {
            assert!(
                matches!(result, Err(Error::Demoted | Error::ReadReplica { .. })),
                "{result:?}"
            );
        };
        // The role changes after the second upload and before its publication.
        let uploads = AtomicUsize::new(0);
        let next = role.clone();
        store.set_failpoint(
            "tier-before-publish",
            Some(Arc::new(move |s| {
                if uploads.fetch_add(1, SeqCst) == 1 {
                    s.set_role(next.clone()).unwrap();
                }
            })),
        );
        let mut moved = Moved::default();
        refused(store.tier_current_with(&Control::none(), &mut moved));
        assert_eq!(moved.ranges, 1);
        assert!(moved.bytes > 0);
        store.set_failpoint("tier-before-publish", None);
        let status = store.tier_status().unwrap();
        assert_eq!((status.tiered_ranges, status.pending_ranges), (1, 5));
        assert_eq!(status.tiered_bytes, moved.bytes);
        // and a new transfer stops before it pins a range
        let mut again = Moved::default();
        refused(store.tier_current_with(&Control::none(), &mut again));
        assert_eq!(again, Moved::default());
        store.set_role(Role::Primary).unwrap();
        assert_eq!(store.tier_current().unwrap(), 5);
    }
}

#[test]
fn a_branch_stops_its_transfer_when_its_dataset_is_demoted() {
    use sparkles_core::replication::Role;
    let tmp = tempfile::tempdir().unwrap();
    let (store, _tier, backend) = local(tmp.path(), 1 << 20);
    assert_eq!(store.tier_current().unwrap(), 6);
    let store = Arc::new(store);
    store.create_branch("dev", &Default::default()).unwrap();
    let dev = store.branch("dev").unwrap();
    update(
        &dev,
        "INSERT DATA { <urn:s> <urn:p> <urn:x> }",
        &Default::default(),
    )
    .unwrap();
    let full = CompactOptions {
        partial: Some(PartialMode::Off),
        ..compact()
    };
    dev.compact_with(&full).unwrap();
    assert_eq!(dev.tier_status().unwrap().pending_ranges, 6);
    let transfer = || {
        let mut moved = Moved::default();
        (dev.tier_current_with(&Control::none(), &mut moved), moved)
    };

    // The dataset is demoted while the branch uploads.
    backend.hold("create v1/objects/");
    std::thread::scope(|scope| {
        let running = scope.spawn(transfer);
        backend.reached(0);
        store.set_role(Role::Demoted).unwrap();
        backend.hold("");
        let (result, moved) = running.join().unwrap();
        assert!(matches!(result, Err(Error::Demoted)), "{result:?}");
        assert_eq!(moved, Moved::default());
    });
    assert_eq!(dev.role(), Role::Primary, "the branch keeps its own role");
    let (result, moved) = transfer();
    assert!(matches!(result, Err(Error::Demoted)), "{result:?}");
    assert_eq!(moved, Moved::default());
    assert_eq!(dev.tier_status().unwrap().pending_ranges, 6);
    store.set_role(Role::Primary).unwrap();

    // A demotion that comes during a publication waits for its end.
    let demoted = Arc::new(AtomicBool::new(false));
    let demotion = Arc::new(Mutex::new(None));
    let (main, done, slot) = (store.clone(), demoted.clone(), demotion.clone());
    dev.set_failpoint(
        "tier-reader-raised",
        Some(Arc::new(move |_| {
            let (main, done) = (main.clone(), done.clone());
            *slot.lock().unwrap() = Some(std::thread::spawn(move || {
                main.set_role(Role::Demoted).unwrap();
                done.store(true, SeqCst);
            }));
            std::thread::sleep(Duration::from_millis(100));
        })),
    );
    let done = demoted.clone();
    dev.set_failpoint(
        "tier-data-unlinked",
        Some(Arc::new(move |_| assert!(!done.load(SeqCst)))),
    );
    // The second range is published after the demotion, if its upload began before.
    let slot = demotion.clone();
    dev.set_failpoint(
        "tier-before-publish",
        Some(Arc::new(move |_| {
            let running = slot.lock().unwrap().take();
            if let Some(running) = running {
                running.join().unwrap();
            }
        })),
    );
    let (result, moved) = transfer();
    assert!(matches!(result, Err(Error::Demoted)), "{result:?}");
    assert_eq!(moved.ranges, 1);
    let running = demotion.lock().unwrap().take();
    if let Some(running) = running {
        running.join().unwrap();
    }
    assert!(demoted.load(SeqCst));
    for point in [
        "tier-reader-raised",
        "tier-data-unlinked",
        "tier-before-publish",
    ] {
        dev.set_failpoint(point, None);
    }
    store.set_role(Role::Primary).unwrap();
    assert_eq!(dev.tier_current().unwrap(), 5);
}

#[test]
fn ranges_above_the_cache_capacity_stay_local_and_readable() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, tier, _backend) = local(tmp.path(), 1);
    let status = store.tier_status().unwrap();
    assert_eq!(status.blocker, None);
    assert_eq!((status.pending_ranges, status.pending_bytes), (0, 0));
    assert_eq!((status.tiered_ranges, status.oversized_ranges), (0, 6));
    assert!(status.oversized_bytes > 6);
    assert_eq!(store.tier_current().unwrap(), 0);
    assert!(files(&current(&tmp.path().join("db")), "tier").is_empty());
    for perm in Perm::ALL {
        assert_eq!(store.snapshot().scan_keys(perm, &[]).unwrap().len(), 3);
    }
    drop((store, tier));

    // A cache as large as the largest file takes every range.
    let largest = files(&current(&tmp.path().join("db")), "dat")
        .into_iter()
        .map(|p| fs::metadata(p).unwrap().len())
        .max()
        .unwrap();
    let backend = Held::new(&tmp.path().join("db"));
    let tier = SegmentTier::open(&tmp.path().join("larger"), backend, largest).unwrap();
    let store = Store::open(&tmp.path().join("db"), opts(&tier)).unwrap();
    assert_eq!(store.tier_status().unwrap().pending_ranges, 6);
    assert_eq!(store.tier_current().unwrap(), 6);
}
