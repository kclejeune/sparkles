//! The policy scheduler: one thread that sleeps until the earliest `nextRun` (at most
//! 60 s, so clock changes are noticed), starts one `backup-policy` task per due and
//! enabled policy (an overlapping run is recorded `skipped`), runs catch-up 60 s after
//! startup, and ticks history collection (`Store::try_collect_history`) hourly.
//! Time comes from a [`Clock`], so tests drive it.

use crate::state::AppState;
use chrono::{DateTime, TimeDelta, Utc};
use parking_lot::Mutex;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

/// The longest the scheduler sleeps between evaluations.
pub const MAX_SLEEP: Duration = Duration::from_secs(60);
/// The scheduler's first evaluation (and so any catch-up run) waits this long after
/// startup, so the server is ready first.
pub const STARTUP_DELAY: Duration = Duration::from_secs(60);
/// How often every dataset's unneeded history generations are collected.
const HISTORY_EVERY: TimeDelta = TimeDelta::hours(1);

/// The scheduler's time source.
pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
    /// Sleep for `d` (a test clock may advance instead). `false` as soon as `stop`
    /// disconnects, which ends the scheduler.
    fn sleep(&self, d: Duration, stop: &mpsc::Receiver<()>) -> bool {
        stop.recv_timeout(d) == Err(RecvTimeoutError::Timeout)
    }
}

/// The wall clock.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// The scheduler thread of a server, if one runs. Dropping the sender wakes the thread
/// and ends it, which a dropped state does too.
#[derive(Default)]
pub(super) struct Running(Mutex<Option<(mpsc::Sender<()>, JoinHandle<()>)>>);

impl Running {
    /// End the thread and wait for it. An evaluation in progress finishes first.
    pub(super) fn stop(&self) {
        let running = self.0.lock().take();
        if let Some((stop, thread)) = running {
            drop(stop);
            let _ = thread.join();
        }
    }

    pub(super) fn is_running(&self) -> bool {
        (self.0.lock().as_ref()).is_some_and(|(_, thread)| !thread.is_finished())
    }
}

/// Start the scheduler thread (a no-op on a server without `AppState::backup`), in place
/// of one that runs. The thread holds the state weakly and ends once it is dropped, or
/// with [`BackupState::stop_scheduler`](super::BackupState::stop_scheduler). `clock` also
/// becomes the time source of the policy routes (`nextRun`, previews, run times).
pub fn spawn(st: Arc<AppState>, clock: Arc<dyn Clock>) {
    let Some(b) = &st.backup else { return };
    b.scheduler.stop();
    b.policies.set_clock(clock.clone());
    let weak = Arc::downgrade(&st);
    let (stop, stopped) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("backup-scheduler".into())
        .spawn(move || run(weak, clock, stopped));
    match spawned {
        Ok(thread) => *b.scheduler.0.lock() = Some((stop, thread)),
        Err(e) => {
            tracing::error!(target: "sparkles::backup", "cannot start the policy scheduler: {e}");
        }
    }
}

fn run(weak: Weak<AppState>, clock: Arc<dyn Clock>, stop: mpsc::Receiver<()>) {
    let mut s = Scheduler::default();
    let mut wait = STARTUP_DELAY;
    while clock.sleep(wait, &stop) {
        let Some(st) = weak.upgrade() else { return };
        wait = s.step(&st, clock.now());
    }
}

/// The scheduler's loop state.
#[derive(Default)]
pub struct Scheduler {
    last_history: Option<DateTime<Utc>>,
}

impl Scheduler {
    /// One evaluation at `now`: start the due policy runs, collect history when an hour
    /// has passed since the last collection (or the clock went back), and return how
    /// long to sleep.
    pub fn step(&mut self, st: &Arc<AppState>, now: DateTime<Utc>) -> Duration {
        let next = st
            .backup
            .as_ref()
            .and_then(|b| b.policies.evaluate_all(st, now));
        if self
            .last_history
            .is_none_or(|t| now - t >= HISTORY_EVERY || now < t)
        {
            self.last_history = Some(now);
            collect_history(st);
        }
        next.and_then(|t| (t - now).to_std().ok())
            .unwrap_or(MAX_SLEEP)
            .clamp(Duration::from_millis(10), MAX_SLEEP)
    }
}

/// Best-effort collection of every dataset's unneeded history generations (skipped for
/// a dataset whose writer is busy).
fn collect_history(st: &AppState) {
    let datasets: Vec<_> = st.datasets().values().cloned().collect();
    for d in datasets {
        d.store.try_collect_history();
    }
}
