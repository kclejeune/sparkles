//! Opt-in automatic compaction for an embedded store.
use super::{CompactOptions, CompactionPolicy, Error, Result, Store};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Build limits and policy defaults for one embedded scheduler.
#[derive(Clone, Debug)]
pub struct AutoCompactionOptions {
    pub policy: CompactionPolicy,
    pub threads: usize,
    pub io_bytes_per_sec: Option<u64>,
}

impl Default for AutoCompactionOptions {
    fn default() -> Self {
        Self {
            policy: CompactionPolicy::default(),
            threads: thread::available_parallelism().map_or(1, |n| (n.get() / 4).max(1)),
            io_bytes_per_sec: None,
        }
    }
}

impl AutoCompactionOptions {
    /// The server and embedded workers use the same build limits.
    pub fn build_options(&self) -> CompactOptions {
        CompactOptions {
            threads: Some(self.threads.max(1)),
            low_priority: true,
            io_bytes_per_sec: self.io_bytes_per_sec.filter(|v| *v > 0),
            partial: Some(self.policy.partial),
            ..Default::default()
        }
    }

    pub fn retry_delay(failures: u32) -> Duration {
        Duration::from_secs((60 << failures.saturating_sub(1).min(6)).min(3600))
    }
}

/// Owns the background thread and keeps the store open until dropped.
/// Pass an `Arc<Store>` or an owned dataset to [Self::start].
#[must_use = "dropping the scheduler stops automatic compaction"]
pub struct CompactionScheduler {
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl CompactionScheduler {
    pub fn start(
        owner: impl AsRef<Store> + Send + 'static,
        options: AutoCompactionOptions,
    ) -> Result<Self> {
        let registration = Arc::new(());
        {
            let mut slot = owner.as_ref().compaction.scheduler.lock();
            if slot.upgrade().is_some() {
                return Err(Error::Conflict(
                    "automatic compaction is already enabled".into(),
                ));
            }
            *slot = Arc::downgrade(&registration);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let worker = thread::Builder::new()
            .name("auto-compact".into())
            .spawn(move || {
                let _registration = registration;
                let store = owner.as_ref();
                let mut ended: Option<Instant> = None;
                let mut failures = 0u32;
                while !stop.load(Ordering::Acquire) {
                    let policy = options.policy.with(&store.compaction_settings());
                    let gap = Duration::from_secs(policy.min_interval_seconds);
                    if options.policy.enabled
                        && policy.enabled
                        && ended.is_none_or(|t| {
                            t.elapsed() >= gap
                                && (failures == 0
                                    || t.elapsed() >= AutoCompactionOptions::retry_delay(failures))
                        })
                        && policy.verdict(&store.compaction_measures()).is_some()
                        && store.compaction_blocker(true).is_none()
                    {
                        let mut build = AutoCompactionOptions { policy, ..options }.build_options();
                        build.cancel = Some(stop.clone());
                        match store.compact_with(&build) {
                            Ok(report) if report.abandoned.is_none() => failures = 0,
                            Ok(_) | Err(Error::Cancelled) => (),
                            Err(error) => {
                                failures = failures.saturating_add(1);
                                tracing::warn!(
                                    target: "sparkles::store::compaction::scheduler",
                                    %error, failures, "automatic compaction failed"
                                );
                            }
                        }
                        ended = Some(Instant::now());
                    }
                    if !stop.load(Ordering::Acquire) {
                        thread::park_timeout(Duration::from_secs(1));
                    }
                }
            })?;
        Ok(Self {
            cancel,
            worker: Some(worker),
        })
    }
}

impl Drop for CompactionScheduler {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            // A commit guard may release the scheduler in rekey, on this
            // worker under the writer lock. Let that publication return
            // normally and the cancellation flag end the worker loop.
            if worker.thread().id() != thread::current().id() && worker.join().is_err() {
                tracing::error!(
                    target: "sparkles::store::compaction::scheduler",
                    "automatic compaction worker panicked"
                );
            }
        }
    }
}
