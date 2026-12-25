//! Observation is separate from starting or cancelling work. Waiting never
//! rebuilds an index or changes a compaction's cancellation flag.
use crate::handles::{GeoIndex, TextIndex, VectorIndexes};
use crate::store::{CompactOptions, CompactReport};
use crate::task::{Cancel, Control, Progress};
use crate::{Dataset, Error, Result};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitState {
    Ready,
    Missing,
    Failed,
    Cancelled,
    TimedOut,
}

/// A missing target keeps the last observed value if it disappeared mid-wait.
#[derive(Clone, Debug)]
pub struct Observation<T> {
    pub state: WaitState,
    pub last: Option<T>,
}

fn wait<T>(
    ctl: &Control,
    mut sample: impl FnMut() -> Option<T>,
    inspect: impl Fn(&T) -> (Option<WaitState>, f32, &str),
) -> Observation<T> {
    let interrupted = || {
        if ctl.cancel.is_cancelled() {
            Some(WaitState::Cancelled)
        } else if ctl.deadline.is_some_and(|d| Instant::now() >= d) {
            Some(WaitState::TimedOut)
        } else {
            None
        }
    };
    let mut last = None;
    let state = loop {
        if let Some(state) = interrupted() {
            break state;
        }
        let Some(value) = sample() else {
            break WaitState::Missing;
        };
        last = Some(value);
        let (terminal, fraction, message) = inspect(last.as_ref().unwrap());
        ctl.progress.report(fraction, message);
        if let Some(state) = interrupted().or(terminal) {
            break state;
        }
        let now = Instant::now();
        let interval = Duration::from_millis(10);
        std::thread::sleep(
            ctl.deadline
                .map_or(interval, |d| interval.min(d.saturating_duration_since(now))),
        );
    };
    Observation { state, last }
}

fn index(state: &str, progress: Option<f32>) -> (Option<WaitState>, f32, &str) {
    match state {
        "ready" => (Some(WaitState::Ready), 1.0, state),
        "building" | "rebuilding" => (None, progress.unwrap_or_default(), state),
        _ => (Some(WaitState::Failed), progress.unwrap_or_default(), state),
    }
}

/// The time between two samples of [`observed`].
const SAMPLE_EVERY: Duration = Duration::from_millis(500);

/// Run `work` on this thread, and pass the fraction that `sample` reads to `report` twice
/// a second until it returns. This follows work that publishes its progress in a status
/// but takes no callback, such as an index build. Without a thread to sample on, the work
/// runs unobserved.
pub fn observed<T>(
    work: impl FnOnce() -> T,
    sample: impl Fn() -> Option<f32> + Send,
    report: impl Fn(f32) + Send,
) -> T {
    std::thread::scope(|scope| {
        // Dropping the sender, also while `work` unwinds, ends the observer at once.
        let (running, ended) = std::sync::mpsc::channel::<()>();
        let observer = std::thread::Builder::new().name("sparkles-progress".into());
        let _ = observer.spawn_scoped(scope, move || {
            while let Err(RecvTimeoutError::Timeout) = ended.recv_timeout(SAMPLE_EVERY) {
                if let Some(fraction) = sample() {
                    report(fraction);
                }
            }
        });
        let result = work();
        drop(running);
        result
    })
}

/// A validated setup request. Moving it to a worker does not enqueue anything
/// until that worker calls `run`. Dropping it leaves the store unchanged.
#[must_use = "run the prepared operation to change the index"]
pub struct IndexWork<T>(Box<dyn FnOnce() -> Result<T> + Send>);

impl<T> IndexWork<T> {
    /// Run the underlying setup operation once. Store conflicts and publication
    /// failures are checked here against the then-current state.
    pub fn run(self) -> Result<T> {
        (self.0)()
    }
}

impl VectorIndexes {
    /// Validate the configuration without writing it or starting a build.
    pub fn prepare_put(
        &self,
        name: &str,
        config: crate::vector::VectorIndexConfig,
    ) -> Result<IndexWork<bool>> {
        crate::vector::config::validate_name(name)?;
        config.validate()?;
        let indexes = self.clone();
        let name = name.to_owned();
        Ok(IndexWork(Box::new(move || indexes.put(&name, config))))
    }

    /// Observe a named build, including a terminal failure or an over-budget index.
    pub fn wait_with(
        &self,
        name: &str,
        ctl: &Control,
    ) -> Observation<crate::vector::VectorIndexStatus> {
        wait(ctl, || self.get(name), |s| index(&s.state, s.progress))
    }
}

impl GeoIndex {
    pub fn prepare_enable(
        &self,
        config: crate::geo::GeoConfig,
    ) -> Result<IndexWork<crate::geo::GeoStatus>> {
        config.validate()?;
        let index = self.clone();
        Ok(IndexWork(Box::new(move || index.enable(config))))
    }

    pub fn wait_with(&self, ctl: &Control) -> Observation<crate::geo::GeoStatus> {
        wait(ctl, || self.status(), |s| index(&s.state, s.progress))
    }
}

impl TextIndex {
    pub fn prepare_enable(
        &self,
        config: crate::text::TextConfig,
    ) -> Result<IndexWork<crate::text::TextStatus>> {
        let config = config.with_dictionaries()?;
        let index = self.clone();
        Ok(IndexWork(Box::new(move || index.enable(config))))
    }

    /// Recovery remains pending while the index is rebuilding. A stale index
    /// has fallen behind after an update failure and returns `WaitState::Failed`.
    pub fn wait_with(&self, ctl: &Control) -> Observation<crate::text::TextStatus> {
        wait(
            ctl,
            || self.status(),
            |s| {
                if s.state == "ready" && s.pending_config.is_some() {
                    index("building", None)
                } else {
                    index(&s.state, None)
                }
            },
        )
    }
}

/// The latest compaction phase or final outcome.
#[derive(Clone, Debug)]
pub enum CompactProgress {
    Pending,
    Running { fraction: f32, message: String },
    Complete(CompactReport),
    Failed(String),
    Cancelled,
}

/// The one owner allowed to start this compaction. A caller can move it to a worker.
pub struct CompactionWork {
    ds: Dataset,
    options: CompactOptions,
    observer: CompactionObserver,
}

/// Cloning this handle does not keep a dataset open or start a worker.
#[derive(Clone)]
pub struct CompactionObserver {
    state: Arc<Mutex<CompactProgress>>,
    cancel: Cancel,
}

impl Dataset {
    /// Prepare work without starting a thread. The caller chooses when and where to run it.
    pub fn compaction_work(&self, options: CompactOptions) -> (CompactionWork, CompactionObserver) {
        let observer = CompactionObserver {
            state: Arc::new(Mutex::new(CompactProgress::Pending)),
            cancel: options
                .cancel
                .clone()
                .map(Cancel::from_flag)
                .unwrap_or_default(),
        };
        (
            CompactionWork {
                ds: self.clone(),
                options,
                observer: observer.clone(),
            },
            observer,
        )
    }
}

impl CompactionWork {
    pub fn run(self) -> Result<CompactReport> {
        let state = self.observer.state.clone();
        let callback = self.options.progress.clone();
        let control = Control {
            cancel: self.observer.cancel.clone(),
            progress: Progress::new(move |fraction, message| {
                *state.lock() = CompactProgress::Running {
                    fraction,
                    message: message.into(),
                };
                if let Some(callback) = &callback {
                    callback(message);
                }
            }),
            deadline: None,
        };
        let result = self.ds.compact_with(&self.options, &control);
        *self.observer.state.lock() = match &result {
            Ok(report) => CompactProgress::Complete(report.clone()),
            Err(Error::Cancelled) => CompactProgress::Cancelled,
            Err(e) => CompactProgress::Failed(e.to_string()),
        };
        result
    }
}

impl Drop for CompactionWork {
    fn drop(&mut self) {
        let mut state = self.observer.state.lock();
        match &*state {
            CompactProgress::Pending => *state = CompactProgress::Cancelled,
            CompactProgress::Running { .. } => {
                *state = CompactProgress::Failed("compaction worker stopped".into())
            }
            _ => {}
        }
    }
}

impl CompactionObserver {
    pub fn status(&self) -> CompactProgress {
        self.state.lock().clone()
    }

    /// Request cancellation of the work itself.
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// Stop waiting on cancellation or deadline without stopping the worker.
    pub fn wait(&self, ctl: &Control) -> Observation<CompactProgress> {
        wait(
            ctl,
            || Some(self.status()),
            |state| match state {
                CompactProgress::Pending => (None, 0.0, "pending"),
                CompactProgress::Running { fraction, message } => {
                    (None, *fraction, message.as_str())
                }
                CompactProgress::Complete(_) => (Some(WaitState::Ready), 1.0, "compacted"),
                CompactProgress::Cancelled => (Some(WaitState::Cancelled), 0.0, "cancelled"),
                CompactProgress::Failed(message) => {
                    (Some(WaitState::Failed), 0.0, message.as_str())
                }
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observed_work_reports_until_it_returns() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (reported, first) = std::sync::mpsc::channel();
        let out = observed(
            || first.recv_timeout(Duration::from_secs(30)).is_ok(),
            || Some(0.25),
            {
                let seen = seen.clone();
                move |f| {
                    seen.lock().push(f);
                    let _ = reported.send(());
                }
            },
        );
        assert!(out, "a sample arrives while the work runs");
        let n = seen.lock().len();
        assert!(seen.lock().iter().all(|f| *f == 0.25));
        // the observer has ended with the work
        std::thread::sleep(SAMPLE_EVERY + Duration::from_millis(100));
        assert_eq!(seen.lock().len(), n);

        // short work is not sampled, nor is work without a progress
        fn none(_: f32) {
            panic!("reported")
        }
        assert_eq!(observed(|| 7, || Some(0.5), none), 7);
        observed(|| std::thread::sleep(SAMPLE_EVERY * 2), || None, none);
        // a panic in the work ends the observer too
        let r =
            std::panic::catch_unwind(|| observed::<()>(|| panic!("work"), || Some(0.5), |_| {}));
        assert!(r.is_err());
    }

    #[test]
    fn no_status_read_after_a_wait_is_already_stopped() {
        let ctl = Control::none();
        ctl.cancel.cancel();
        let report = wait(
            &ctl,
            || -> Option<&str> { panic!("sampled after cancellation") },
            |s| index(s, None),
        );
        assert_eq!(report.state, WaitState::Cancelled);
        assert!(report.last.is_none());
    }

    #[test]
    fn rebuilding_preserves_the_last_status_on_timeout_and_cancellation() {
        let mut ctl = Control {
            deadline: Some(Instant::now() + Duration::from_millis(50)),
            ..Default::default()
        };
        let observe = |ctl: &Control| wait(ctl, || Some("rebuilding"), |s| index(s, None));
        let timed = observe(&ctl);
        assert_eq!(timed.state, WaitState::TimedOut);
        assert_eq!(timed.last, Some("rebuilding"));
        let cancel = ctl.cancel.clone();
        ctl.deadline = None;
        ctl.progress = Progress::new(move |_, _| cancel.cancel());
        let stopped = observe(&ctl);
        assert_eq!(stopped.state, WaitState::Cancelled);
        assert_eq!(stopped.last, Some("rebuilding"));
    }

    #[test]
    fn failure_and_disappearance_keep_the_last_observed_status() {
        for state in ["failed", "over-budget", "stale"] {
            let report = wait(&Control::none(), || Some(state), |s| index(s, None));
            assert_eq!(report.state, WaitState::Failed);
            assert_eq!(report.last, Some(state));
        }
        let mut sample = Some("building");
        let report = wait(&Control::none(), || sample.take(), |s| index(s, None));
        assert_eq!(report.state, WaitState::Missing);
        assert_eq!(report.last, Some("building"));
    }
}
