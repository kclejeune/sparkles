use sparkles::task::{Control, Progress};
use sparkles::vector::VectorIndexConfig;
use sparkles::{CompactProgress, Dataset, Error, WaitState};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn deadline(ms: u64) -> Control {
    Control {
        deadline: Some(Instant::now() + Duration::from_millis(ms)),
        ..Default::default()
    }
}

#[test]
fn waiting_does_not_start_restart_or_cancel_a_vector_build() -> sparkles::Result<()> {
    let ds = Dataset::memory();
    let indexes = ds.indexes().vector();
    let missing = indexes.wait_with("items", &deadline(50));
    assert_eq!(missing.state, WaitState::Missing);
    assert!(missing.last.is_none());
    ds.store().pause_vector_builds(true);
    assert!(
        indexes
            .prepare_put("items", VectorIndexConfig::new("urn:v", 0))
            .is_err()
    );
    let work = indexes.prepare_put("items", VectorIndexConfig::new("urn:v", 2))?;
    assert!(indexes.get("items").is_none());
    assert!(work.run()?);
    let timed = indexes.wait_with("items", &deadline(30));
    assert_eq!(timed.state, WaitState::TimedOut);
    let last = timed.last.unwrap();
    assert_eq!(last.state, "building");
    assert!(last.progress.is_some());
    let mut ctl = deadline(2000);
    let cancel = ctl.cancel.clone();
    ctl.progress = Progress::new(move |_, _| cancel.cancel());
    let interrupted = indexes.wait_with("items", &ctl);
    assert_eq!(interrupted.state, WaitState::Cancelled);
    assert_eq!(interrupted.last.unwrap().name, "items");
    ds.store().pause_vector_builds(false);
    let ready = indexes.wait_with("items", &deadline(5000));
    assert_eq!(ready.state, WaitState::Ready);
    assert_eq!(ready.last.unwrap().state, "ready");
    Ok(())
}

#[test]
fn waiting_for_compaction_is_independent_of_running_or_cancelling_it() -> sparkles::Result<()> {
    let dir = tempfile::tempdir()?;
    let ds = Dataset::open(dir.path())?;
    ds.update("INSERT DATA {<urn:s> <urn:p> 1}")?;
    let phases = Arc::new(Mutex::new(Vec::new()));
    let seen = phases.clone();
    let opts = sparkles::store::CompactOptions {
        progress: Some(Arc::new(move |s| seen.lock().unwrap().push(s.to_owned()))),
        ..Default::default()
    };
    let (work, observer) = ds.compaction_work(opts);
    let timeout = observer.wait(&deadline(20));
    assert_eq!(timeout.state, WaitState::TimedOut);
    assert!(matches!(timeout.last, Some(CompactProgress::Pending)));
    let ctl = deadline(1000);
    ctl.cancel.cancel();
    assert_eq!(observer.wait(&ctl).state, WaitState::Cancelled);
    let report = work.run()?;
    let done = observer.wait(&deadline(1000));
    assert_eq!(done.state, WaitState::Ready);
    assert!(
        matches!(done.last,Some(CompactProgress::Complete(r)) if r.generation == report.generation)
    );
    let phases = phases.lock().unwrap();
    assert_eq!(phases.first().unwrap(), "compacting");
    assert_eq!(phases.last().unwrap(), "compacted");
    let (work, observer) = ds.compaction_work(Default::default());
    observer.cancel();
    assert!(matches!(work.run(), Err(Error::Cancelled)));
    assert_eq!(observer.wait(&deadline(1000)).state, WaitState::Cancelled);
    let (work, observer) = ds.compaction_work(Default::default());
    drop(work);
    assert_eq!(observer.wait(&deadline(1000)).state, WaitState::Cancelled);
    Ok(())
}

#[cfg(feature = "geo")]
#[test]
fn failed_spatial_index_reports_its_failure_without_the_cause() -> sparkles::Result<()> {
    let ds = Dataset::memory();
    let geo = ds.indexes().geo();
    let work = geo.prepare_enable(Default::default())?;
    assert!(!geo.enabled());
    work.run()?;
    assert_eq!(geo.wait_with(&deadline(1000)).state, WaitState::Ready);
    ds.store().fail_next_geo_commit();
    ds.update(
        r#"PREFIX geo: <http://www.opengis.net/ont/geosparql#>
        INSERT DATA { <urn:point> geo:asWKT "POINT(1 1)"^^geo:wktLiteral }"#,
    )?;
    let failed = geo.wait_with(&deadline(1000));
    assert_eq!(failed.state, WaitState::Failed);
    let last = failed.last.unwrap();
    assert_eq!(last.state, "failed");
    assert_eq!(last.code.as_deref(), Some("index-failed"));
    // the cause can name files, so only the log holds it
    assert_eq!(
        last.message.as_deref(),
        Some("the index could not be updated; rebuild it. The server's log holds the details")
    );
    Ok(())
}

#[test]
fn live_compaction_phase_is_observable_while_a_wait_expires() -> sparkles::Result<()> {
    use std::sync::mpsc;
    let dir = tempfile::tempdir()?;
    let ds = Dataset::open(dir.path())?;
    ds.update("INSERT DATA { <urn:a> <urn:b> 42 }")?;
    let (started, receive) = mpsc::sync_channel(1);
    let (resume, paused) = mpsc::sync_channel(1);
    let paused = Mutex::new(paused);
    let opts = sparkles::store::CompactOptions {
        progress: Some(Arc::new(move |phase| {
            if phase == "compacting" {
                started.send(()).unwrap();
                paused
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
            }
        })),
        ..Default::default()
    };
    let (work, observer) = ds.compaction_work(opts);
    let worker = std::thread::spawn(move || work.run());
    receive.recv_timeout(Duration::from_secs(5)).unwrap();
    let timed = observer.wait(&deadline(20));
    resume.send(()).unwrap();
    worker.join().unwrap()?;
    assert_eq!(timed.state, WaitState::TimedOut);
    assert!(
        matches!(timed.last, Some(CompactProgress::Running {message, ..}) if message == "compacting")
    );
    assert_eq!(observer.wait(&deadline(100)).state, WaitState::Ready);
    Ok(())
}
