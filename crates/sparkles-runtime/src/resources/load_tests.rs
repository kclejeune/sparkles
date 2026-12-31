use super::*;
use sparkles::store::StoreOptions;

#[test]
fn a_busy_catalog_lock_obeys_the_load_deadline() {
    let lock = parking_lot::Mutex::new(());
    let held = lock.lock();
    let opts = WriteOptions {
        deadline: Some(Instant::now() + Duration::from_millis(5)),
        ..Default::default()
    };
    assert!(matches!(
        lock_checked(&lock, &opts),
        Err(sparkles::Error::Timeout)
    ));
    drop(held);
    assert!(lock_checked(&lock, &WriteOptions::default()).is_ok());
}

#[test]
fn catalog_staging_shares_memory_and_refuses_low_or_unknown_disk() {
    let dir = tempfile::tempdir().unwrap();
    let meter = Meter::new(128 << 10);
    let opts = WriteOptions::default();
    let limits = crate::state::Limits {
        max_upload_bytes: Some(128 << 10),
        min_free_disk_bytes: None,
        ..Default::default()
    };
    let frame = vec![7; 128 << 10];
    let mut out = Vec::new();
    let mut digest = Sha256::new();
    let mut disk = BodyBudget::new(&limits);
    let other = meter.reserve(1).unwrap();
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            stage_frame(
                &frame,
                &meter,
                &mut disk,
                dir.path(),
                &mut out,
                &mut digest,
                &opts,
            )
        });
        assert_eq!(
            worker.join().unwrap().unwrap_err().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    });
    drop(other);
    let mut low = BodyBudget::new(&limits);
    low.reserve = Some(u64::MAX);
    assert_eq!(
        stage_frame(
            &frame,
            &meter,
            &mut low,
            dir.path(),
            &mut out,
            &mut digest,
            &opts
        )
        .unwrap_err()
        .status(),
        StatusCode::INSUFFICIENT_STORAGE
    );
    let mut unknown = BodyBudget::new(&limits);
    assert!(
        stage_frame(
            &frame,
            &meter,
            &mut unknown,
            &dir.path().join("missing"),
            &mut out,
            &mut digest,
            &opts
        )
        .is_err()
    );
    assert!(out.is_empty());
    assert!(
        stage_frame(
            &frame,
            &meter,
            &mut disk,
            dir.path(),
            &mut out,
            &mut digest,
            &opts
        )
        .is_ok()
    );
    assert_eq!(
        stage_frame(
            &[1],
            &meter,
            &mut disk,
            dir.path(),
            &mut out,
            &mut digest,
            &opts
        )
        .unwrap_err()
        .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(out, frame);
    assert_eq!(digest.finalize(), Sha256::digest(&frame));
    assert!(meter.reserve(frame.len()).is_ok());
}

#[test]
fn cancellation_between_staging_writes_releases_the_whole_frame() {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct CancelAfterWrite(Arc<AtomicBool>, usize);
    impl Write for CancelAfterWrite {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.1 += buf.len();
            self.0.store(true, Ordering::Relaxed);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let meter = Meter::new(256 << 10);
    let mut out = CancelAfterWrite(Arc::new(AtomicBool::new(false)), 0);
    let opts = WriteOptions {
        cancel: Some(out.0.clone()),
        ..Default::default()
    };
    let mut disk = BodyBudget::new(&crate::state::Limits::default());
    let error = stage_frame(
        &vec![1; 256 << 10],
        &meter,
        &mut disk,
        dir.path(),
        &mut out,
        &mut Sha256::new(),
        &opts,
    )
    .unwrap_err();
    assert_eq!(error.audit_code(), "cancelled");
    assert_eq!(out.1, 64 << 10);
    assert!(meter.reserve(256 << 10).is_ok());
}

#[tokio::test]
async fn download_wait_rechecks_cancellation_on_completion_and_obeys_deadline() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let flag = Arc::new(AtomicBool::new(false));
    let opts = WriteOptions {
        cancel: Some(flag.clone()),
        ..Default::default()
    };
    let done = async { flag.store(true, Ordering::Relaxed) };
    assert!(matches!(
        until_cancelled(done, &opts).await,
        Err(sparkles::Error::Cancelled)
    ));
    let opts = WriteOptions {
        deadline: Some(Instant::now() + Duration::from_millis(5)),
        ..Default::default()
    };
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        until_cancelled(std::future::pending::<()>(), &opts),
    )
    .await
    .unwrap();
    assert!(matches!(result, Err(sparkles::Error::Timeout)));
}

#[test]
fn manifest_growth_reserves_before_allocation_and_rolls_back_on_drop() {
    let meter = Meter::new(512);
    let mut buf = ManifestBuffer {
        bytes: Vec::new(),
        credit: meter.reserve(0).unwrap(),
    };
    buf.write_all(&[0; 300]).unwrap();
    assert!(meter.reserve(1).is_err());
    assert_eq!(
        buf.write_all(&[0; 213]).unwrap_err().kind(),
        io::ErrorKind::OutOfMemory
    );
    assert_eq!(
        buf.write_all(&vec![0; MAX_MANIFEST_BYTES])
            .unwrap_err()
            .kind(),
        io::ErrorKind::FileTooLarge
    );
    assert_eq!(buf.bytes.len(), 300);
    drop(buf);
    assert!(meter.reserve(512).is_ok());
}

#[test]
fn a_failed_manifest_write_refuses_publication_until_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
    prepare_manifests(dir.path()).unwrap();
    let head = store.head_commit().seq;
    let path = location(dir.path(), head + 1);
    let blocked = path.with_extension("tmp");
    fs::create_dir(&blocked).unwrap();
    let memory = MemoryManifests::default();
    let intent = Intent {
        store: &store,
        memory: &memory,
        bytes: b"manifest".to_vec(),
    };
    let input = Source::from_bytes(
        b"<urn:s> <urn:p> <urn:o> .".to_vec(),
        oxrdfio::RdfFormat::NTriples,
        None,
    );
    let failed = store.replace_with_intent(
        ReplaceTarget::Default,
        std::slice::from_ref(&input),
        CommitKind::Load,
        &WriteOptions::default(),
        &intent,
        BTreeMap::new(),
    );
    assert!(failed.is_err());
    assert!(!path.exists());
    assert_eq!(store.head_commit().seq, head);
    assert!(matches!(
        store.try_write_with(CommitKind::Transaction, WriteOptions::default()),
        Err(sparkles::Error::Poisoned)
    ));
    drop(store);
    fs::remove_dir(blocked).unwrap();

    let reopened = Store::open(dir.path(), StoreOptions::default()).unwrap();
    assert_eq!(reopened.head_commit().seq, head);
    reopened.load(&[input]).unwrap();
    assert_eq!(reopened.head_commit().seq, head + 1);
}
