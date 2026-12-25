//! One download shared by every reader that needs the same cache file. The download has
//! its own thread, so that a reader can leave while the others keep waiting, and the last
//! reader to leave cancels it.
use super::*;
use crate::{guard::WriteOptions, task::Cancellation};
use parking_lot::Condvar;
use std::{
    any::Any,
    cell::{Cell, RefCell},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::{Duration, Instant},
};

/// How often a waiting reader or transfer checks its own cancellation and deadline.
pub(super) const POLL: Duration = Duration::from_millis(10);

/// Open caches of the process. Queries skip the bookkeeping of [`Waiter`] while it is zero.
pub(super) static TIERS: AtomicUsize = AtomicUsize::new(0);

/// What ends one reader's interest in a download.
#[derive(Clone, Default)]
pub(crate) struct Waiter {
    pub(crate) cancel: Option<Arc<AtomicBool>>,
    pub(crate) cancellation: Option<Cancellation>,
    pub(crate) deadline: Option<Instant>,
}

thread_local! {
    static WAITER: RefCell<Option<Arc<Waiter>>> = const { RefCell::new(None) };
    /// Set on the worker of a pool that runs one query only.
    static OWN_POOL: Cell<bool> = const { Cell::new(false) };
}

impl Waiter {
    pub(super) fn check(&self) -> Result<()> {
        if self
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            return Err(Error::Cancelled);
        }
        if let Some(c) = &self.cancellation {
            c.check()?;
        }
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(Error::Timeout);
        }
        Ok(())
    }

    pub(super) fn of(opts: &WriteOptions) -> Self {
        Self {
            cancel: opts.cancel.clone(),
            cancellation: opts.cancellation.clone(),
            deadline: opts.deadline,
        }
    }

    pub(super) fn current() -> Option<Arc<Self>> {
        WAITER.with_borrow(Clone::clone)
    }

    /// Apply `waiter` to the cold reads of a query's own thread. A worker of a shared Rayon
    /// pool can run another request's job while it joins, so a query on one waits without
    /// controls there. [`whole_query`] keeps a collected result off such a worker.
    pub(crate) fn query(waiter: impl FnOnce() -> Self) -> Option<Waiting> {
        (TIERS.load(Ordering::Relaxed) != 0).then(|| {
            let own = rayon::current_thread_index().is_none() || OWN_POOL.get();
            Waiting::enter(own.then(|| Arc::new(waiter())))
        })
    }
}

/// Restores the previous waiter of the thread, also on unwind.
pub(crate) struct Waiting(Option<Arc<Waiter>>);

impl Waiting {
    pub(super) fn enter(waiter: Option<Arc<Waiter>>) -> Self {
        Self(WAITER.replace(waiter))
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        WAITER.set(self.0.take());
    }
}

/// Whether a query that collects its whole result should leave the calling thread, because
/// that is a worker of a shared Rayon pool and the query can wait for a cold range. A range
/// that is local now can turn cold while the query runs, since a transfer changes the ranges
/// of open snapshots too. A caller that reads local files only never waits, and a query below
/// a writer, a callback or a view operation depends on state of its thread, so these stay.
pub(crate) fn needs_own_pool(snap: &crate::store::Snapshot) -> bool {
    TIERS.load(Ordering::Relaxed) != 0
        && rayon::current_thread_index().is_some()
        && !OWN_POOL.get()
        && !LocalOnly::active()
        && !crate::sparql::extensions::tracks_thread()
        && !crate::view_contract::operation::Operation::active()
        && snap.has_ranges()
}

/// Run a query that collects its whole result, with `own_pool` from [`needs_own_pool`] in a
/// pool of one thread. No other request's job can run there, so the query's cancellation and
/// deadline apply to every wait. The calling worker blocks meanwhile instead of taking
/// further jobs, which could nest without a limit, and the query needs none of its pool's
/// threads to finish. The cost is two thread starts and a serial query. Without a thread to
/// be had, the query runs where it is. `run` asks for the stack that it needs, since that of
/// the caller does not carry over.
pub(crate) fn whole_query<T: Send>(own_pool: bool, run: impl FnOnce() -> T + Send) -> T {
    if !own_pool {
        return run();
    }
    let span = tracing::Span::current();
    let in_backend = IN_BACKEND.get();
    let work = Mutex::new(Some(run));
    let done = std::thread::scope(|scope| {
        let thread = std::thread::Builder::new()
            .name("sparkles-tier-query".into())
            .spawn_scoped(scope, || {
                let pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(1)
                    .thread_name(|_| "sparkles-tier-query".into())
                    .build()
                    .ok()?;
                let run = work.lock().take()?;
                Some(pool.install(|| {
                    OWN_POOL.set(true);
                    let _call = in_backend.then(BackendCall::enter);
                    span.in_scope(run)
                }))
            })
            .ok()?;
        thread
            .join()
            .unwrap_or_else(|payload| std::panic::resume_unwind(payload))
    });
    done.unwrap_or_else(|| {
        let run = work.into_inner().expect("a query that has not started");
        run()
    })
}

/// The tier policy of a thread, captured before a parallel join and applied to the leaf
/// reads that belong to it.
pub(crate) struct Policy {
    local: bool,
    in_backend: bool,
    waiter: Option<Arc<Waiter>>,
}

impl Policy {
    pub(crate) fn capture() -> Self {
        Self {
            local: LocalOnly::active(),
            in_backend: IN_BACKEND.get(),
            waiter: Waiter::current(),
        }
    }

    pub(crate) fn enter(&self) -> impl Sized + use<> {
        (
            self.local.then(LocalOnly::enter),
            BackendCall::set(self.in_backend),
            Waiting::enter(self.waiter.clone()),
        )
    }
}

pub(super) enum Outcome {
    Done,
    Cancelled,
    /// The first waiter takes the error itself, and the others get its message.
    Failed(Option<Error>, String),
    Panicked(Option<Box<dyn Any + Send>>),
}

#[derive(Default)]
struct State {
    waiters: usize,
    outcome: Option<Outcome>,
}

#[derive(Default)]
pub(super) struct Flight {
    state: Mutex<State>,
    changed: Condvar,
    cancel: Arc<AtomicBool>,
}

impl Flight {
    /// A download without an outcome, and the seat of the reader that starts it.
    pub(super) fn start() -> (Arc<Self>, Seat) {
        let flight = Arc::new(Self::default());
        flight.state.lock().waiters = 1;
        (flight.clone(), Seat(flight))
    }

    /// Wait with the others, unless the download has ended or its last reader left.
    pub(super) fn join(self: &Arc<Self>) -> Option<Seat> {
        let mut state = self.state.lock();
        if state.outcome.is_some() || self.cancelled() {
            return None;
        }
        state.waiters += 1;
        Some(Seat(self.clone()))
    }

    pub(super) fn cancel_flag(&self) -> &Arc<AtomicBool> {
        &self.cancel
    }

    pub(super) fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(super) fn waiters(&self) -> usize {
        self.state.lock().waiters
    }

    pub(super) fn ended(&self) -> bool {
        self.state.lock().outcome.is_some()
    }

    pub(super) fn finish(&self, outcome: Outcome) {
        self.state.lock().outcome = Some(outcome);
        self.changed.notify_all();
    }

    /// Hold the state once the download has ended. A reader without controls waits for
    /// as long as the backend's own timeouts allow.
    fn end(&self, waiter: Option<&Waiter>) -> Result<parking_lot::MutexGuard<'_, State>> {
        let mut state = self.state.lock();
        while state.outcome.is_none() {
            match waiter {
                None => self.changed.wait(&mut state),
                Some(w) => {
                    // A cancellation predicate is the caller's code.
                    parking_lot::MutexGuard::unlocked(&mut state, || w.check())?;
                    if state.outcome.is_none() {
                        self.changed.wait_for(&mut state, POLL);
                    }
                }
            }
        }
        Ok(state)
    }

    /// Wait for a cancelled download to release its file and its reservation.
    pub(super) fn settle(&self, waiter: Option<&Waiter>) -> Result<()> {
        self.end(waiter).map(drop)
    }
}

/// One reader's interest in a download.
pub(super) struct Seat(Arc<Flight>);

impl Seat {
    pub(super) fn wait(self, waiter: Option<&Waiter>) -> Result<()> {
        let mut state = self.0.end(waiter)?;
        match state.outcome.as_mut().expect("an ended download") {
            Outcome::Done => Ok(()),
            Outcome::Cancelled => Err(Error::Cancelled),
            Outcome::Failed(error, message) => Err(error
                .take()
                .unwrap_or_else(|| Error::Io(std::io::Error::other(message.clone())))),
            Outcome::Panicked(payload) => match payload.take() {
                Some(payload) => {
                    drop(state);
                    std::panic::resume_unwind(payload)
                }
                None => Err(Error::Io(std::io::Error::other(
                    "segment cache download panicked",
                ))),
            },
        }
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        let mut state = self.0.state.lock();
        state.waiters -= 1;
        if state.waiters == 0 && state.outcome.is_none() {
            self.0.cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// Ends a transfer before its next read once the closure returns true, which also covers a
/// backend whose reader does not look at the flag itself.
pub(super) struct Checked<R, F>(pub(super) R, pub(super) F);

impl<R: Read, F: FnMut() -> bool> Read for Checked<R, F> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if (self.1)() {
            return Err(std::io::Error::other("segment transfer cancelled"));
        }
        self.0.read(buf)
    }
}
