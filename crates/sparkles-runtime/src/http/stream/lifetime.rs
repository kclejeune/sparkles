//! Request-owned finite-body timers. No timer owns an engine or an admission share.
use super::{Chunk, copy_error};
use crate::ratelimit::Held;
use futures_util::Stream;
use parking_lot::Mutex;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll, Waker};
use std::time::Duration;
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use tokio::time::Instant;

#[derive(Clone, Copy, Debug)]
pub struct Timeouts {
    pub idle: Duration,
    pub transfer: Option<Duration>,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            idle: Duration::from_secs(60),
            transfer: None,
        }
    }
}

type Callback = Box<dyn FnOnce() + Send + 'static>;
fn finalize_callback(kind: &'static str, callback: Callback) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(callback)).is_err() {
        // These are the two fixed internal finalizers, not engine work or
        // public pool-waker callbacks. The abort's earlier real cause stays
        // primary; this secondary fault must not skip another finalizer or
        // body wake/notify, including during producer unwinding or late binding.
        tracing::error!(target: "sparkles::http::stream::lifetime", callback = kind, "stream body abort finalizer panicked");
    }
}
#[derive(Default)]
struct SignalState {
    aborted: bool,
    admission_bound: bool,
    observation_bound: bool,
    admission: Option<Callback>,
    observation: Option<Callback>,
}

/// Retains the abort fact for middleware registration races, without retaining a body.
#[derive(Clone, Default)]
pub struct Abort(Arc<Mutex<SignalState>>);
impl Abort {
    #[cfg(test)]
    pub fn is_aborted(&self) -> bool {
        self.0.lock().aborted
    }
    pub fn bind_admission(&self, callback: impl FnOnce() + Send + 'static) {
        self.bind(true, Box::new(callback));
    }
    pub fn bind_observation(&self, callback: impl FnOnce() + Send + 'static) {
        self.bind(false, Box::new(callback));
    }
    fn bind(&self, admission: bool, callback: Callback) {
        let immediate = {
            let mut state = self.0.lock();
            let bound = if admission {
                &mut state.admission_bound
            } else {
                &mut state.observation_bound
            };
            assert!(!*bound, "body lifetime callback registered twice");
            *bound = true;
            if state.aborted {
                Some(callback)
            } else {
                let slot = if admission {
                    &mut state.admission
                } else {
                    &mut state.observation
                };
                assert!(slot.is_none(), "body lifetime callback registered twice");
                *slot = Some(callback);
                None
            }
        };
        if let Some(callback) = immediate {
            finalize_callback(
                if admission {
                    "admission"
                } else {
                    "observation"
                },
                callback,
            );
        }
    }
    fn fire(&self) {
        let callbacks = {
            let mut state = self.0.lock();
            if state.aborted {
                return;
            }
            state.aborted = true;
            [state.admission.take(), state.observation.take()]
        };
        for (kind, callback) in ["admission", "observation"].into_iter().zip(callbacks) {
            if let Some(callback) = callback {
                finalize_callback(kind, callback);
            }
        }
    }
}

struct State {
    receiver: Option<mpsc::Receiver<Chunk>>,
    idle_at: Option<Instant>,
    transfer_at: Option<Instant>,
    producer_finished: bool,
    terminal_requested: bool,
    quiescent: bool,
    aborted: bool,
    dropped: bool,
    failure: Option<sparkles::Error>,
    waker: Option<Waker>,
}
struct Shared {
    state: Mutex<State>,
    changed: Notify,
    abort: Abort,
    cancelled: Arc<AtomicBool>,
    aborted: AtomicBool,
    timeouts: Timeouts,
}
struct AbortAction {
    receiver: Option<mpsc::Receiver<Chunk>>,
    waker: Option<Waker>,
}

impl Shared {
    fn remember(state: &mut State, error: &sparkles::Error) {
        if state.failure.is_none() {
            state.failure = Some(copy_error(error));
        }
    }
    fn abort_locked(state: &mut State, error: &sparkles::Error) -> Option<AbortAction> {
        Self::remember(state, error);
        if state.aborted {
            return None;
        }
        state.aborted = true;
        Some(AbortAction {
            receiver: state.receiver.take(),
            waker: state.waker.take(),
        })
    }
    fn complete_abort(&self, action: Option<AbortAction>) {
        if let Some(action) = action {
            // Buffer ownership ends before body-side admission is released. Neither
            // receiver destruction nor callbacks run while the state is locked.
            drop(action.receiver);
            self.aborted.store(true, Ordering::Release);
            self.cancelled.store(true, Ordering::Relaxed);
            self.abort.fire();
            if let Some(waker) = action.waker {
                waker.wake();
            }
            self.changed.notify_one();
        }
    }
    fn due(state: &State, now: Instant) -> bool {
        state.idle_at.is_some_and(|at| now >= at) || state.transfer_at.is_some_and(|at| now >= at)
    }
    fn expire_locked(state: &mut State, now: Instant) -> Option<AbortAction> {
        if !state.aborted && !state.terminal_requested && Self::due(state, now) {
            let limit = if state.transfer_at.is_some_and(|at| now >= at) {
                "transfer"
            } else {
                "idle"
            };
            tracing::debug!(target: "sparkles::http::stream::lifetime", limit, "streamed response deadline expired");
            Self::abort_locked(state, &sparkles::Error::Timeout)
        } else {
            None
        }
    }
    fn arm(&self, state: &mut State, now: Instant) -> (Option<AbortAction>, bool) {
        let ready =
            state.producer_finished || state.receiver.as_ref().is_some_and(|r| !r.is_empty());
        if ready && state.idle_at.is_none() {
            match now.checked_add(self.timeouts.idle) {
                Some(at) => {
                    state.idle_at = Some(at);
                    return (None, true);
                }
                None => {
                    return (
                        Self::abort_locked(
                            state,
                            &sparkles::Error::Io(io::Error::other(
                                "response idle deadline is not representable",
                            )),
                        ),
                        false,
                    );
                }
            }
        } else if !ready {
            state.idle_at = None;
        }
        (None, false)
    }
    fn failure_io(state: &State) -> io::Error {
        let kind = match state.failure.as_ref() {
            Some(sparkles::Error::Timeout) => io::ErrorKind::TimedOut,
            Some(sparkles::Error::Cancelled) => io::ErrorKind::ConnectionAborted,
            _ => io::ErrorKind::Other,
        };
        io::Error::new(
            kind,
            state
                .failure
                .as_ref()
                .map_or_else(|| "response body ended".into(), ToString::to_string),
        )
    }
    fn abandoned(&self) {
        let action = {
            let mut state = self.state.lock();
            state.dropped = true;
            Self::abort_locked(&mut state, &sparkles::Error::Cancelled)
        };
        self.complete_abort(action);
    }
    async fn timer(self: Arc<Self>) {
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let (end, next, action) = {
                let mut state = self.state.lock();
                let end = state.aborted || state.dropped || state.terminal_requested;
                let action = if end {
                    None
                } else {
                    Self::expire_locked(&mut state, Instant::now())
                };
                (
                    end || state.aborted,
                    [state.idle_at, state.transfer_at]
                        .into_iter()
                        .flatten()
                        .min(),
                    action,
                )
            };
            self.complete_abort(action);
            if end {
                return;
            }
            match next {
                Some(at) => {
                    tokio::select! { _ = &mut notified => {}, _ = tokio::time::sleep_until(at) => {} }
                }
                None => notified.await,
            }
        }
    }
}

/// Exists only on the blocking serializer thread. Owns and joins the one timer.
pub(super) struct Producer {
    shared: Arc<Shared>,
    task: Option<JoinHandle<()>>,
    runtime: tokio::runtime::Handle,
    held: Option<Held>,
    wait_ns: Option<Arc<AtomicU64>>,
    published: bool,
}
impl Producer {
    pub(super) fn new(
        receiver: mpsc::Receiver<Chunk>,
        timeouts: Timeouts,
        cancelled: Arc<AtomicBool>,
        held: Option<Held>,
        wait_ns: Option<Arc<AtomicU64>>,
    ) -> (Self, Receiver) {
        let now = Instant::now();
        let transfer_at = timeouts.transfer.and_then(|t| now.checked_add(t));
        let state = State {
            receiver: Some(receiver),
            idle_at: None,
            transfer_at,
            producer_finished: false,
            terminal_requested: false,
            quiescent: false,
            aborted: false,
            dropped: false,
            failure: None,
            waker: None,
        };
        let shared = Arc::new(Shared {
            state: Mutex::new(state),
            changed: Notify::new(),
            abort: Abort::default(),
            cancelled,
            aborted: AtomicBool::new(false),
            timeouts,
        });
        let runtime = tokio::runtime::Handle::current();
        let task = runtime.spawn(shared.clone().timer());
        let producer = Self {
            shared: shared.clone(),
            task: Some(task),
            runtime,
            held,
            wait_ns,
            published: false,
        };
        if timeouts.transfer.is_some() && transfer_at.is_none() {
            let action = Shared::abort_locked(
                &mut shared.state.lock(),
                &sparkles::Error::Io(io::Error::other(
                    "response transfer deadline is not representable",
                )),
            );
            shared.complete_abort(action);
        }
        (
            producer,
            Receiver {
                shared,
                done: false,
            },
        )
    }
    pub(super) fn check(&self) -> io::Result<()> {
        if !self.shared.aborted.load(Ordering::Acquire) {
            return Ok(());
        }
        let state = self.shared.state.lock();
        if state.aborted {
            Err(Shared::failure_io(&state))
        } else {
            Ok(())
        }
    }
    pub(super) fn try_send(
        &self,
        tx: &mpsc::Sender<Chunk>,
        item: Chunk,
    ) -> io::Result<Result<(), mpsc::error::TrySendError<Chunk>>> {
        let mut state = self.shared.state.lock();
        let action = Shared::expire_locked(&mut state, Instant::now());
        if state.aborted {
            let error = Shared::failure_io(&state);
            drop(state);
            self.shared.complete_abort(action);
            return Err(error);
        }
        let result = tx.try_send(item);
        let (action, wake_timer) = if result.is_ok() {
            self.shared.arm(&mut state, Instant::now())
        } else {
            (None, false)
        };
        drop(state);
        self.shared.complete_abort(action);
        if wake_timer {
            self.shared.changed.notify_one();
        }
        // the caller checks after it has counted the enqueued chunk
        Ok(result)
    }
    pub(super) fn permit_send(
        &self,
        permit: mpsc::Permit<'_, Chunk>,
        item: Chunk,
    ) -> io::Result<()> {
        let mut state = self.shared.state.lock();
        let action = Shared::expire_locked(&mut state, Instant::now());
        if state.aborted {
            let error = Shared::failure_io(&state);
            drop(state);
            self.shared.complete_abort(action);
            return Err(error);
        }
        permit.send(item);
        let (action, wake_timer) = self.shared.arm(&mut state, Instant::now());
        drop(state);
        self.shared.complete_abort(action);
        if wake_timer {
            self.shared.changed.notify_one();
        }
        // the caller checks after it has counted the enqueued chunk
        Ok(())
    }
    pub(super) fn record_error(&self, error: &sparkles::Error) {
        Shared::remember(&mut self.shared.state.lock(), error);
    }
    pub(super) fn finish(&mut self, result: sparkles::Result<()>) -> sparkles::Result<()> {
        {
            let mut state = self.shared.state.lock();
            if let Err(error) = &result {
                Shared::remember(&mut state, error);
            }
            state.producer_finished = true;
            let waker = state.waker.take();
            let (action, _) = self.shared.arm(&mut state, Instant::now());
            drop(state);
            self.shared.complete_abort(action);
            if let Some(waker) = waker {
                waker.wake();
            }
        }
        self.shared.changed.notify_one();
        let began = std::time::Instant::now();
        if let Some(task) = self.task.take()
            && let Err(error) = self.runtime.block_on(task)
        {
            let action = Shared::abort_locked(
                &mut self.shared.state.lock(),
                &sparkles::Error::Io(io::Error::other(format!(
                    "response timer stopped unexpectedly: {error}"
                ))),
            );
            self.shared.complete_abort(action);
        }
        if let Some(wait_ns) = &self.wait_ns {
            let ns = began.elapsed().as_nanos().min(u64::MAX as u128) as u64;
            let _ = wait_ns.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                Some(n.saturating_add(ns))
            });
        }
        self.shared
            .state
            .lock()
            .failure
            .as_ref()
            .map_or(Ok(()), |e| Err(copy_error(e)))
    }
    pub(super) fn disconnected(&self) -> bool {
        self.shared.state.lock().dropped
    }
    pub(super) fn release_permit(&mut self) {
        drop(self.held.take());
    }
    pub(super) fn publish(&mut self) {
        let (waker, action) = {
            let mut state = self.shared.state.lock();
            state.quiescent = true;
            let action = if state.terminal_requested {
                state
                    .failure
                    .as_ref()
                    .map(copy_error)
                    .and_then(|error| Shared::abort_locked(&mut state, &error))
            } else {
                None
            };
            (state.waker.take(), action)
        };
        self.published = true;
        self.shared.complete_abort(action);
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}
impl Drop for Producer {
    fn drop(&mut self) {
        if !self.published {
            let action = Shared::abort_locked(
                &mut self.shared.state.lock(),
                &sparkles::Error::Io(io::Error::other("response producer stopped unexpectedly")),
            );
            self.shared.complete_abort(action);
            self.shared.changed.notify_one();
            if let Some(task) = self.task.take() {
                // This guard never leaves its blocking producer. Do not spawn a
                // cleanup task or detach a still-running timer from Drop.
                let joined = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    self.runtime.block_on(task)
                }));
                if !matches!(joined, Ok(Ok(()))) {
                    // The already-latched producer failure remains primary. This
                    // branch cannot publish successful EOF after a failed join.
                    tracing::error!(target: "sparkles::http::stream::lifetime", "response timer join failed during producer cleanup");
                }
            }
            self.release_permit();
            self.publish();
        }
    }
}

pub(super) struct Receiver {
    shared: Arc<Shared>,
    done: bool,
}
impl Receiver {
    pub(super) fn abort_handle(&self) -> Abort {
        self.shared.abort.clone()
    }
}
impl Stream for Receiver {
    type Item = Chunk;
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.done {
            return Poll::Ready(None);
        }
        let mut state = this.shared.state.lock();
        state.waker = Some(cx.waker().clone());
        let action = Shared::expire_locked(&mut state, Instant::now());
        let result = if state.aborted {
            Poll::Ready(Some(Err(Shared::failure_io(&state))))
        } else {
            match state
                .receiver
                .as_mut()
                .expect("live response receiver")
                .poll_recv(cx)
            {
                Poll::Ready(Some(item)) => {
                    let prev_idle = state.idle_at;
                    if item.as_ref().is_ok_and(|bytes| !bytes.is_empty()) {
                        state.idle_at = None;
                    }
                    let (action, _) = this.shared.arm(&mut state, Instant::now());
                    // Only wake the timer when an idle deadline becomes armed or moves
                    // earlier. Extending an already-armed deadline needs no wakeup
                    // because `Shared::timer` re-reads `state.idle_at` on expiry and
                    // sleeps until the updated deadline.
                    let wake_timer = match (prev_idle, state.idle_at) {
                        (None, Some(_)) => true,
                        (Some(prev), Some(next)) => next < prev,
                        _ => false,
                    };
                    drop(state);
                    this.shared.complete_abort(action);
                    if wake_timer {
                        this.shared.changed.notify_one();
                    }
                    return Poll::Ready(Some(item));
                }
                Poll::Ready(None) if state.producer_finished => {
                    state.terminal_requested = true;
                    if state.quiescent {
                        match state.failure.as_ref() {
                            Some(error) => {
                                Poll::Ready(Some(Err(io::Error::other(error.to_string()))))
                            }
                            None => Poll::Ready(None),
                        }
                    } else {
                        Poll::Pending
                    }
                }
                Poll::Ready(None) => Poll::Pending,
                other => other,
            }
        };
        if matches!(result, Poll::Ready(None) | Poll::Ready(Some(Err(_)))) {
            this.done = true;
        }
        let wake_timer = state.terminal_requested || state.aborted;
        drop(state);
        this.shared.complete_abort(action);
        if wake_timer {
            this.shared.changed.notify_one();
        }
        result
    }
}
impl Drop for Receiver {
    fn drop(&mut self) {
        if !self.done {
            self.shared.abandoned();
        }
    }
}

#[cfg(test)]
#[path = "lifetime_tests.rs"]
mod tests;
