//! Ownership of startup, maintenance and drain for a deferred server.
use crate::{obs::Phase, startup, state::AppState};
use parking_lot::{Condvar, Mutex};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Default)]
struct Counts {
    started: bool,
    closed: bool,
    workers: usize,
}

#[derive(Default)]
pub(crate) struct Workers {
    counts: Mutex<Counts>,
    changed: Condvar,
}

pub(crate) struct Permit(Arc<Workers>);

impl Drop for Permit {
    fn drop(&mut self) {
        let mut counts = self.0.counts.lock();
        counts.workers -= 1;
        if counts.workers == 0 {
            self.0.changed.notify_all();
        }
    }
}

impl Workers {
    pub(crate) fn enter(self: &Arc<Self>) -> Option<Permit> {
        let mut counts = self.counts.lock();
        if counts.closed {
            return None;
        }
        counts.workers += 1;
        Some(Permit(self.clone()))
    }

    pub(crate) fn stop(&self) {
        self.counts.lock().closed = true;
        self.changed.notify_all();
    }

    fn join(&self, deadline: Instant) -> anyhow::Result<()> {
        let mut counts = self.counts.lock();
        while counts.workers != 0 {
            if self.changed.wait_until(&mut counts, deadline).timed_out() && counts.workers != 0 {
                anyhow::bail!(
                    "shutdown deadline elapsed with {} workers active",
                    counts.workers
                );
            }
        }
        Ok(())
    }
}

/// Maintenance yields to requests already waiting for pool admission.
pub(crate) fn background_ready(st: &AppState) -> bool {
    st.phase() == Phase::Ready && st.catalog.pool().is_none_or(|p| p.waiting() == 0)
}

pub(crate) fn supervise(
    st: Arc<AppState>,
    name: &str,
    tick: impl Fn(&Arc<AppState>) + Send + 'static,
) -> std::io::Result<()> {
    let Some(permit) = st.workers.enter() else {
        return Ok(());
    };
    let weak = Arc::downgrade(&st);
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            loop {
                let mut counts = permit.0.counts.lock();
                if !counts.closed {
                    permit
                        .0
                        .changed
                        .wait_for(&mut counts, Duration::from_secs(1));
                }
                if counts.closed {
                    break;
                }
                drop(counts);
                let Some(st) = weak.upgrade() else { break };
                if background_ready(&st) && st.task_queue.has_free_slot() {
                    tick(&st);
                }
            }
            drop(permit);
        })?;
    Ok(())
}

/// Check the planner statistics of the served persistent datasets on a background thread
/// once [`server_status`](crate::obs::server_status) reports ready, so that the first query
/// that plans a join does not wait while `stats.bin` is read and hashed (spec X07,
/// "Partitioned stores and the statistics check"). A server that a failed dataset keeps from
/// being ready checks nothing until it is. It reads no quads and no terms. A drain ends the
/// wait and the check that runs, and [`Managed::shutdown`] waits for the thread. Call after
/// [`Managed::start`].
pub fn check_statistics(st: &Arc<AppState>) -> std::io::Result<()> {
    let Some(permit) = st.workers.enter() else {
        return Ok(());
    };
    let weak = Arc::downgrade(st);
    std::thread::Builder::new()
        .name("check-stats".into())
        .spawn(move || {
            let workers = permit.0.clone();
            let stopped = || workers.counts.lock().closed;
            let checks = loop {
                // read without the workers' lock, since the status takes the catalog's
                let Some(st) = weak.upgrade() else { return };
                let pause = match st.phase() {
                    Phase::Draining => return,
                    Phase::Starting => Duration::from_millis(5),
                    Phase::Ready if crate::obs::server_status(&st).1 => {
                        break statistics_checks(&st);
                    }
                    // a dataset failed to open, which only an operator changes
                    Phase::Ready => Duration::from_secs(1),
                };
                drop(st);
                let mut counts = workers.counts.lock();
                if counts.closed {
                    return;
                }
                workers.changed.wait_for(&mut counts, pause);
            };
            for (name, check) in checks {
                let t = Instant::now();
                let Some(valid) = check(&stopped) else { return };
                tracing::debug!(target: "sparkles::lifecycle",
                    "checked the statistics of /{name} in {:?}, valid: {valid}", t.elapsed());
            }
        })?;
    Ok(())
}

type StatisticsCheck = Box<dyn FnOnce(&dyn Fn() -> bool) -> Option<bool> + Send>;

/// The checks still to run. They hold only the mapped files, so datasets can close.
fn statistics_checks(st: &AppState) -> Vec<(String, StatisticsCheck)> {
    (st.datasets().into_iter())
        .filter(|(_, ds)| ds.kind == crate::state::DbType::Persistent)
        .filter_map(|(name, ds)| Some((name, Box::new(ds.store.statistics_check()?) as _)))
        .collect()
}

/// A cloneable control for the owner of the HTTP listener.
#[derive(Clone)]
pub struct Control {
    st: std::sync::Weak<AppState>,
    stop: startup::StopFlag,
    reload: Arc<tokio::sync::Notify>,
}

impl Control {
    pub fn readiness(&self) -> (&'static str, bool) {
        self.st
            .upgrade()
            .map_or(("draining", false), |st| crate::obs::server_status(&st))
    }
    pub fn drain(&self) {
        if let Some(st) = self.st.upgrade() {
            startup::begin_shutdown(&st, &self.stop);
        }
    }
    /// Several signals before the next reload count as one.
    pub fn reload(&self) {
        self.reload.notify_one();
    }
    pub async fn reload_requested(&self) {
        self.reload.notified().await;
    }
}

pub struct Managed {
    st: Arc<AppState>,
    control: Control,
    opening: Option<startup::Startup>,
}

impl Managed {
    /// Call after binding, with the state and names returned by build_deferred.
    pub fn start(
        st: Arc<AppState>,
        pending: Vec<String>,
        options: startup::Options,
        then: impl FnOnce(&Arc<AppState>, &startup::StopFlag) -> anyhow::Result<()> + Send + 'static,
        fatal: impl FnOnce(anyhow::Error) + Send + 'static,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            options.threads > 0,
            "startup needs at least one opening thread"
        );
        anyhow::ensure!(
            !(options.require_all && st.ready_ignore_failed),
            "conflicting dataset readiness policies"
        );
        {
            let mut counts = st.workers.counts.lock();
            anyhow::ensure!(
                !counts.started && !counts.closed && st.phase() == Phase::Starting,
                "server already started or draining"
            );
            counts.started = true;
        }
        let failed = st.clone();
        let opening = startup::try_spawn(st.clone(), pending, options, then, move |e| {
            failed.set_phase(Phase::Draining);
            failed.stop_tasks();
            fatal(e);
        })
        .inspect_err(|_| st.workers.counts.lock().started = false)?;
        let control = Control {
            st: Arc::downgrade(&st),
            stop: opening.stop_flag(),
            reload: Default::default(),
        };
        let managed = Self {
            st: st.clone(),
            control,
            opening: Some(opening),
        };
        if st.residency.idle.is_some() {
            supervise(st.clone(), "idle-unload", |st| {
                st.sweep_idle(Instant::now())
            })?;
        }
        if !st.read_only {
            crate::compaction::spawn(st.clone());
            crate::tiering::spawn(st.clone());
            #[cfg(feature = "reasoning")]
            crate::reasoning::spawn_auto_reason(st.clone());
            crate::vector::spawn_embedders(st.clone());
            // requests to origins run on the runtime of the listener
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                supervise(st, "source-checks", move |st| {
                    crate::resources::monitor::tick(st, &runtime);
                    crate::resources::mirror::tick(st, &runtime);
                })?;
            }
        }
        Ok(managed)
    }

    pub fn control(&self) -> Control {
        self.control.clone()
    }

    pub fn shutdown(mut self, deadline: Instant) -> anyhow::Result<()> {
        self.control.drain();
        let result = self.st.workers.join(deadline);
        if let Some(opening) = self.opening.take() {
            opening.stop_and_join();
        }
        result
    }
}

impl Drop for Managed {
    fn drop(&mut self) {
        if self.opening.is_some() {
            self.control.drain();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[tokio::test]
    async fn repeated_start_drains_pending_work_and_releases_store() {
        let dir = tempfile::tempdir().unwrap();
        let wait = Duration::from_secs(3);
        for _ in 0..2 {
            let (st, pending) =
                AppState::deferred(dir.path(), Default::default(), wait, None).unwrap();
            let st = Arc::new(st);
            let managed = Managed::start(
                st.clone(),
                pending,
                Default::default(),
                |_, _| Ok(()),
                |e| panic!("{e}"),
            )
            .unwrap();
            let control = managed.control();
            assert!(
                Managed::start(
                    st.clone(),
                    vec![],
                    Default::default(),
                    |_, _| Ok(()),
                    |_| {}
                )
                .is_err()
            );
            control.reload();
            control.reload();
            control.reload_requested().await;
            assert!(
                tokio::time::timeout(Duration::from_millis(10), control.reload_requested())
                    .await
                    .is_err()
            );
            st.task_queue.set_max(1);
            let (tx, rx) = mpsc::channel();
            let first =
                st.start_task_opts(st.next_task_id(), "running", "", None, true, move |h| {
                    tx.send(()).unwrap();
                    while !h.is_cancelled() {
                        std::thread::park_timeout(Duration::from_millis(1));
                    }
                    Err(sparkles::Error::Cancelled.into())
                });
            rx.recv_timeout(wait).unwrap();
            let held = st.clone();
            let queued = st.start_task("queued", "", move |_| {
                drop(held);
                panic!("queued task ran")
            });
            control.drain();
            assert_eq!(control.readiness(), ("draining", false));
            managed.shutdown(Instant::now() + wait).unwrap();
            for task in [first, queued] {
                assert_eq!(
                    st.tasks
                        .lock()
                        .iter()
                        .find(|t| t.id == task.id)
                        .unwrap()
                        .state,
                    crate::state::task_state::CANCELLED
                );
            }
            assert_eq!(Arc::strong_count(&st), 1);
            assert!(AppState::deferred(dir.path(), Default::default(), wait, None).is_err());
            drop(st);
            assert_eq!(control.readiness(), ("draining", false));
        }
    }

    #[test]
    fn queued_foreground_request_suppresses_background_admission() {
        let dir = tempfile::tempdir().unwrap();
        let (st, _) = AppState::deferred(
            dir.path(),
            Default::default(),
            Duration::from_secs(1),
            Some(4096),
        )
        .unwrap();
        st.set_phase(Phase::Ready);
        let pool = st.catalog.pool().unwrap();
        let _busy = pool.try_grant(4096).unwrap();
        let request = pool.enter(4096, None);
        assert!(!background_ready(&st));
        drop(request);
        assert!(background_ready(&st));
    }

    #[tokio::test]
    async fn drain_releases_parked_followers_even_on_a_single_thread() {
        use crate::replication::{config::ReplicaSpec, follower};
        let dir = tempfile::tempdir().unwrap();
        let wait = Duration::from_secs(3);
        let (st, pending) = AppState::deferred(dir.path(), Default::default(), wait, None).unwrap();
        let st = Arc::new(st);
        let managed = Managed::start(
            st.clone(),
            pending,
            Default::default(),
            |_, _| Ok(()),
            |e| panic!("{e}"),
        )
        .unwrap();
        let spec = ReplicaSpec::from_primary_url("demo".into(), "http://127.0.0.1:9".into());
        let handle = follower::spawn_or_replace(st.clone(), "demo".into(), spec.clone());
        *handle.paused.lock() = true;
        tokio::task::yield_now().await;
        assert!(!*handle.stopped.lock());
        managed.shutdown(Instant::now() + wait).unwrap();
        assert!(*handle.stopped.lock());
        let late = follower::spawn_or_replace(st.clone(), "demo".into(), spec);
        assert!(*late.stopped.lock());
        assert!(st.replication.follower("demo").is_none());
        assert_eq!(Arc::strong_count(&st), 1);
        drop(st);
        AppState::deferred(dir.path(), Default::default(), wait, None).unwrap();
    }

    #[test]
    fn worker_timeout_still_joins_opening_thread() {
        let dir = tempfile::tempdir().unwrap();
        let wait = Duration::from_secs(3);
        let (st, pending) = AppState::deferred(dir.path(), Default::default(), wait, None).unwrap();
        let st = Arc::new(st);
        let held = st.workers.enter().unwrap();
        let (tx, rx) = mpsc::channel();
        let (done, joined) = mpsc::channel();
        let managed = Managed::start(
            st.clone(),
            pending,
            Default::default(),
            move |_, stop| {
                tx.send(()).unwrap();
                while !stop.stopped() {
                    std::thread::park_timeout(Duration::from_millis(1));
                }
                done.send(()).unwrap();
                Ok(())
            },
            |e| panic!("{e}"),
        )
        .unwrap();
        rx.recv_timeout(wait).unwrap();
        assert!(managed.shutdown(Instant::now()).is_err());
        joined
            .try_recv()
            .expect("startup must finish even on worker timeout");
        drop(held);
        st.workers.join(Instant::now() + wait).unwrap();
    }

    #[test]
    fn failed_start_never_becomes_ready() {
        let dir = tempfile::tempdir().unwrap();
        let wait = Duration::from_secs(3);
        let (st, pending) = AppState::deferred(dir.path(), Default::default(), wait, None).unwrap();
        let (tx, rx) = mpsc::channel();
        let managed = Managed::start(
            Arc::new(st),
            pending,
            Default::default(),
            |_, _| anyhow::bail!("failed attach"),
            move |e| tx.send(e).unwrap(),
        )
        .unwrap();
        assert_eq!(rx.recv_timeout(wait).unwrap().to_string(), "failed attach");
        assert_eq!(managed.control().readiness(), ("draining", false));
        managed.shutdown(Instant::now() + wait).unwrap();
    }

    /// A starting server with one persistent dataset whose statistics are not checked yet.
    fn unchecked(dir: &std::path::Path) -> Arc<AppState> {
        unchecked_beside(dir, false, false)
    }

    /// [`unchecked`] with a second dataset that fails to open when `bad` is set.
    fn unchecked_beside(dir: &std::path::Path, bad: bool, ignore_failed: bool) -> Arc<AppState> {
        let nt: String = (0..200)
            .map(|i| format!("<urn:s{i}> <urn:p{}> <urn:o{}> .\n", i % 7, i % 13))
            .collect();
        let data = dir.join("in.nt");
        std::fs::write(&data, nt).unwrap();
        let open = || {
            let mut st = AppState::new(dir, Default::default(), Duration::from_secs(30)).unwrap();
            st.ready_ignore_failed = ignore_failed;
            st.attach("ds", crate::state::DbType::Persistent, None)
                .unwrap();
            Arc::new(st)
        };
        let st = open();
        let ds = st.get("ds").unwrap();
        ds.dataset.load_file(&data).unwrap();
        ds.store.compact().unwrap();
        if bad {
            st.create("bad", crate::state::DbType::Persistent).unwrap();
        }
        drop((ds, st));
        if bad {
            // a registered dataset without its directory is refused alone
            std::fs::remove_dir_all(dir.join("databases/bad")).unwrap();
        }
        let st = open();
        assert_eq!(st.catalog.refusals().len(), usize::from(bad));
        st.set_phase(Phase::Starting);
        st
    }

    #[test]
    fn statistics_are_checked_only_after_the_server_is_ready() {
        let dir = tempfile::tempdir().unwrap();
        let st = unchecked(dir.path());
        let store = &st.get("ds").unwrap().store;
        check_statistics(&st).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(store.statistics_check().is_some(), "read before readiness");
        assert!(st.mark_ready());
        st.workers
            .join(Instant::now() + Duration::from_secs(60))
            .unwrap();
        assert!(store.statistics_check().is_none());
    }

    #[test]
    fn a_drain_ends_the_statistics_check() {
        let dir = tempfile::tempdir().unwrap();
        let st = unchecked(dir.path());
        let store = &st.get("ds").unwrap().store;
        check_statistics(&st).unwrap();
        assert!(st.workers.join(Instant::now()).is_err(), "it is tracked");
        st.stop_tasks();
        st.workers
            .join(Instant::now() + Duration::from_secs(60))
            .unwrap();
        assert!(store.statistics_check().is_some(), "nothing was read");
        // no worker starts once the server drains
        check_statistics(&st).unwrap();
        st.workers.join(Instant::now()).unwrap();
    }

    #[test]
    fn a_draining_server_does_not_check_statistics() {
        let dir = tempfile::tempdir().unwrap();
        let st = unchecked(dir.path());
        // the phase changes just before the workers close
        st.set_phase(Phase::Draining);
        check_statistics(&st).unwrap();
        st.workers
            .join(Instant::now() + Duration::from_secs(60))
            .unwrap();
        let store = &st.get("ds").unwrap().store;
        assert!(store.statistics_check().is_some(), "read while draining");
    }

    #[test]
    fn a_failed_dataset_holds_the_statistics_check_back_with_readiness() {
        for ignore_failed in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let st = unchecked_beside(dir.path(), true, ignore_failed);
            let store = &st.get("ds").unwrap().store;
            assert!(st.mark_ready());
            assert_eq!(crate::obs::server_status(&st), ("degraded", ignore_failed));
            check_statistics(&st).unwrap();
            if !ignore_failed {
                std::thread::sleep(Duration::from_millis(50));
                assert!(st.workers.join(Instant::now()).is_err(), "it waits");
                st.stop_tasks();
            }
            st.workers
                .join(Instant::now() + Duration::from_secs(60))
                .unwrap();
            assert_eq!(store.statistics_check().is_none(), ignore_failed);
        }
    }

    #[test]
    fn a_drain_ends_the_wait_for_a_check_that_a_query_runs() {
        let dir = tempfile::tempdir().unwrap();
        let st = unchecked(dir.path());
        let store = &st.get("ds").unwrap().store;
        let query = store.statistics_check().unwrap();
        let (running, started) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let query = std::thread::spawn(move || {
            query(&|| {
                running.send(()).unwrap();
                let _ = released.recv();
                true
            })
        });
        started.recv_timeout(Duration::from_secs(60)).unwrap();
        assert!(st.mark_ready());
        check_statistics(&st).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(st.workers.join(Instant::now()).is_err(), "it waits");
        st.stop_tasks();
        st.workers
            .join(Instant::now() + Duration::from_secs(30))
            .unwrap();
        release.send(()).unwrap();
        assert_eq!(query.join().unwrap(), None);
        assert!(store.statistics_check().is_some());
    }
}
