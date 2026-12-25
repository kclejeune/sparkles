//! Request-owned finite-body timers. No timer owns an engine or an admission share.
use super::{Chunk, body_error, copy_error};
use futures_util::Stream;
use parking_lot::Mutex;
use sparkles::sparql::progress::Outcome;
use sparkles_runtime::ratelimit::Held;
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

pub use sparkles_runtime::http::stream_abort::Abort;

/// How often the timer of a body that belongs to a task looks at the task's cancel flag,
/// which nothing announces.
const CANCEL_POLL: Duration = Duration::from_millis(25);

struct State {
    receiver: Option<mpsc::Receiver<Chunk>>,
    idle_at: Option<Instant>,
    transfer_at: Option<Instant>,
    /// the cancel flag of the task that the body belongs to
    task_cancel: Option<Arc<AtomicBool>>,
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
    /// The outcome of the first failure, which need not be the one that aborts the body.
    outcome: Outcome,
}

impl Shared {
    fn remember(state: &mut State, error: &sparkles::Error) {
        if state.failure.is_none() {
            state.failure = Some(copy_error(error));
        }
    }
    fn abort_locked(&self, state: &mut State, error: &sparkles::Error) -> Option<AbortAction> {
        Self::remember(state, error);
        if state.aborted {
            return None;
        }
        state.aborted = true;
        let outcome = Outcome::of(state.failure.as_ref().unwrap_or(error));
        // The observer and the query's registration read this if the body is dropped before
        // `complete_abort` runs their callbacks. A drop that the observer has already
        // recorded stays the first end.
        self.abort.latch_failure(outcome, outcome);
        Some(AbortAction {
            receiver: state.receiver.take(),
            waker: state.waker.take(),
            outcome,
        })
    }
    fn complete_abort(&self, action: Option<AbortAction>) {
        if let Some(action) = action {
            // Buffer ownership ends before body-side admission is released. Neither
            // receiver destruction nor callbacks run while the state is locked.
            drop(action.receiver);
            self.aborted.store(true, Ordering::Release);
            self.cancelled.store(true, Ordering::Relaxed);
            self.abort.fire(action.outcome);
            if let Some(waker) = action.waker {
                waker.wake();
            }
            self.changed.notify_one();
        }
    }
    fn due(state: &State, now: Instant) -> bool {
        state.idle_at.is_some_and(|at| now >= at) || state.transfer_at.is_some_and(|at| now >= at)
    }
    fn expire_locked(&self, state: &mut State, now: Instant) -> Option<AbortAction> {
        if state.aborted || state.terminal_requested {
            return None;
        }
        let cancel = state.task_cancel.as_ref();
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return self.abort_locked(state, &sparkles::Error::Cancelled);
        }
        if Self::due(state, now) {
            let limit = if state.transfer_at.is_some_and(|at| now >= at) {
                "transfer"
            } else {
                "idle"
            };
            tracing::debug!(target: "sparkles::http::stream::lifetime", limit, "streamed response deadline expired");
            // The observer can have recorded the client's drop just before the receiver's
            // own drop gets here. That body did not time out. A failure that was remembered
            // before either is the cause in both cases.
            let earlier = state.failure.as_ref().map(Outcome::of);
            let error = if self.abort.latch_failure(
                earlier.unwrap_or(Outcome::Timeout),
                earlier.unwrap_or(Outcome::Cancelled),
            ) {
                sparkles::Error::Timeout
            } else {
                sparkles::Error::Cancelled
            };
            self.abort_locked(state, &error)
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
                        self.abort_locked(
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
        match &state.failure {
            Some(error) => body_error(kind, error),
            None => io::Error::new(kind, "response body ended"),
        }
    }
    fn abandoned(&self) {
        let action = {
            let mut state = self.state.lock();
            state.dropped = true;
            self.abort.latch_drop();
            self.abort_locked(&mut state, &sparkles::Error::Cancelled)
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
                    self.expire_locked(&mut state, Instant::now())
                };
                let poll = state.task_cancel.is_some();
                let poll_at = poll.then(|| Instant::now() + CANCEL_POLL);
                (
                    end || state.aborted,
                    [state.idle_at, state.transfer_at, poll_at]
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

/// The serializer transfers the owned timer to the asynchronous completion task.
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
            task_cancel: None,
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
            let action = shared.abort_locked(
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
    /// End the body with the task it belongs to: when `cancel` is set, and at `deadline`,
    /// which also counts the time before the first byte. Both hold while the producer
    /// waits for the reader and after it has finished.
    pub(super) fn bind_task(&self, cancel: Arc<AtomicBool>, deadline: Option<std::time::Instant>) {
        {
            let mut state = self.shared.state.lock();
            state.task_cancel = Some(cancel);
            state.transfer_at = [state.transfer_at, deadline.map(Instant::from_std)]
                .into_iter()
                .flatten()
                .min();
        }
        self.shared.changed.notify_one();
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
        let action = self.shared.expire_locked(&mut state, Instant::now());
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
        let action = self.shared.expire_locked(&mut state, Instant::now());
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
    #[cfg(test)]
    pub(super) fn finish(&mut self, result: sparkles::Result<()>) -> sparkles::Result<()> {
        self.runtime.clone().block_on(self.finish_async(result))
    }

    pub(super) fn finish_async(
        &mut self,
        result: sparkles::Result<()>,
    ) -> impl Future<Output = sparkles::Result<()>> + Send + 'static {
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
        let task = self.task.take();
        let shared = self.shared.clone();
        let wait_ns = self.wait_ns.clone();
        async move {
            let began = std::time::Instant::now();
            if let Some(task) = task
                && let Err(error) = task.await
            {
                let action = shared.abort_locked(
                    &mut shared.state.lock(),
                    &sparkles::Error::Io(io::Error::other(format!(
                        "response timer stopped unexpectedly: {error}"
                    ))),
                );
                shared.complete_abort(action);
            }
            if let Some(wait_ns) = &wait_ns {
                let ns = began.elapsed().as_nanos().min(u64::MAX as u128) as u64;
                let _ = wait_ns.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                    Some(n.saturating_add(ns))
                });
            }
            shared
                .state
                .lock()
                .failure
                .as_ref()
                .map_or(Ok(()), |e| Err(copy_error(e)))
        }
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
                    .and_then(|error| self.shared.abort_locked(&mut state, &error))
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
            let action = self.shared.abort_locked(
                &mut self.shared.state.lock(),
                &sparkles::Error::Io(io::Error::other("response producer stopped unexpectedly")),
            );
            self.shared.complete_abort(action);
            self.shared.changed.notify_one();
            if let Some(task) = self.task.take() {
                // Before the asynchronous handoff the blocking owner
                // must join its timer even when serialization unwinds.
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
        let action = this.shared.expire_locked(&mut state, Instant::now());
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
                                Poll::Ready(Some(Err(body_error(io::ErrorKind::Other, error))))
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
