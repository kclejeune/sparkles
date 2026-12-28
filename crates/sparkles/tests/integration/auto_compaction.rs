use sparkles::store::{
    AutoCompactionOptions, CompactionPolicy, CompactionScheduler, CompactionSettings, Store,
};
use sparkles::{Dataset, Result};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn options() -> AutoCompactionOptions {
    AutoCompactionOptions {
        policy: CompactionPolicy {
            min_delta_quads: 1,
            delta_ratio: 0.0,
            ..Default::default()
        },
        threads: 1,
        ..Default::default()
    }
}

fn until(mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn worker_observes_settings_and_leases_and_releases_the_store_on_drop() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ds = Dataset::open(dir.path())?;
    ds.update("INSERT DATA { <urn:s> <urn:p> 1 }")?;
    let reader = ds.read_snapshot();
    ds.update("INSERT DATA { <urn:s> <urn:p> 2 }")?;
    let settings = ds.settings().compaction();
    settings.set(CompactionSettings {
        enabled: Some(false),
        ..Default::default()
    })?;
    let worker = ds.auto_compact(options())?;
    assert!(ds.auto_compact(options()).is_err());
    let lease = ds.store().backup_capture("test")?;
    settings.reset()?;
    assert_eq!(
        ds.store().compaction_blocker(true).unwrap().reason,
        "backup"
    );
    assert!(settings.measures().delta_quads > 0);
    drop(lease);
    until(|| settings.measures().delta_quads == 0);
    assert_eq!(ds.len(), 2);
    assert_eq!(reader.commit(), 1);
    assert!(
        !reader
            .query(
                "ASK { <urn:s> <urn:p> 2 }",
                &sparkles::QueryRequest::new(&ds)
            )?
            .boolean
    );
    drop(worker);
    drop(ds.auto_compact(options())?);
    drop(reader);
    drop(settings);
    drop(ds);
    assert_eq!(Dataset::open(dir.path())?.len(), 2);
    Ok(())
}

#[test]
fn rekey_can_release_the_scheduler_on_its_own_worker() -> Result<()> {
    use sparkles::store::Snapshot;
    use sparkles_core::guard::{
        Candidate, CommitGuard, GuardMode, GuardStatus, Severity, ValidationSummary,
    };
    use std::sync::{Mutex, mpsc};

    struct StopOnRekey {
        worker: Mutex<Option<CompactionScheduler>>,
        stopped: mpsc::Sender<()>,
    }
    impl CommitGuard for StopOnRekey {
        fn check(&self, _: &Candidate<'_>) -> Result<ValidationSummary> {
            Ok(ValidationSummary::empty(
                GuardStatus::Passed,
                GuardMode::Reject,
                Severity::Violation,
            ))
        }
        fn describe(&self) -> String {
            "stop on rekey".into()
        }
        fn rekey(&self, _: &Snapshot, _: &Snapshot) {
            let worker = self.worker.lock().unwrap().take().unwrap();
            drop(worker);
            self.stopped.send(()).unwrap();
        }
    }

    let dir = tempfile::tempdir()?;
    let store = Arc::new(Store::open(dir.path(), Default::default())?);
    let (stopped, rx) = mpsc::channel();
    let guard = Arc::new(StopOnRekey {
        worker: Mutex::default(),
        stopped,
    });
    store.set_guard(Some(guard.clone()));
    *guard.worker.lock().unwrap() = Some(CompactionScheduler::start(store.clone(), options())?);
    sparkles::sparql::update::update(
        &store,
        "INSERT DATA { <urn:s> <urn:p> 1 }",
        &Default::default(),
    )?;
    rx.recv_timeout(Duration::from_secs(10))
        .expect("rekey must return after dropping the worker");
    until(|| Arc::strong_count(&store) == 1);
    assert!(!store.compaction_measures().compacting);
    assert_eq!(store.compaction_measures().delta_quads, 0);
    store.set_guard(None);
    drop(CompactionScheduler::start(store, options())?);
    Ok(())
}

#[test]
fn dropping_the_store_scheduler_cancels_a_paced_build() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Arc::new(Store::open(dir.path(), Default::default())?);
    for i in 1..=2 {
        sparkles::sparql::update::update(
            &store,
            &format!("INSERT DATA {{ <urn:s> <urn:p> {i} }}"),
            &Default::default(),
        )?;
    }
    let mut opts = options();
    opts.io_bytes_per_sec = Some(1);
    let worker = CompactionScheduler::start(store.clone(), opts)?;
    until(|| store.compaction_measures().compacting);
    drop(worker);
    assert!(!store.compaction_measures().compacting);
    assert!(store.compaction_measures().delta_quads > 0);
    assert_eq!(Arc::strong_count(&store), 1);
    store.compact()?;
    Ok(())
}
