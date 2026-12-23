//! Final-commit state machine, queue structures, and sink trait for stdio writes.

use crate::mcp::retained::{CancelHook, StagedResponse};
use rmcp::model::RequestId;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::AsyncWrite;
#[cfg(unix)]
use tokio::sync::Notify;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// Upper bound on queued/active non-blocking stdio protocol-error frames before stdin
/// applies backpressure, preventing unbounded memory growth under a blocked stdout sink.
pub(super) const MAX_PENDING_RAW_ERRORS: usize = 64;
pub(super) const MAX_PENDING_RAW_ERROR_BYTES: usize = 64 << 10;
/// Maximum time `receive()` waits for an already-submitted offloaded terminating-newline
/// write to report completion before treating a matching request ID as a duplicate.
/// Normal sequential reuse resolves as soon as the kernel returns from `write(2)`;
/// bounding the wait keeps a genuinely stalled descriptor from blocking `receive()`
/// past a subsequent stdin EOF.
pub(super) const STDIO_FINAL_COMMIT_WAIT_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(2);

pub(super) enum StdioWritePayload {
    Staged {
        staged: Box<StagedResponse>,
        max_timeout_secs: f64,
    },
    Raw(axum::body::Bytes),
}

pub(super) struct StdioWriteJob {
    pub(super) session_id: u64,
    pub(super) request_id: Option<RequestId>,
    pub(super) is_raw_error: bool,
    pub(super) raw_len: usize,
    pub(super) payload: StdioWritePayload,
    pub(super) on_drop: Option<CancelHook>,
    pub(super) cancel: CancellationToken,
    pub(super) done: Option<oneshot::Sender<std::io::Result<()>>>,
}

/// Lifecycle state of an offloaded terminating-newline commit.
///
/// On Unix pipes/FIFOs, TTYs, and regular files where stdout's shared open file
/// description must not be switched to `O_NONBLOCK`, `write(2)` runs on a dedicated
/// detached OS thread outside `StdioQueue`'s mutex. The state is packed into an
/// `AtomicU64` as `(attempt << 2) | state` so each offloaded `write(2)` attempt carries
/// a monotonically increasing generation. The transport enforces these invariants across
/// the offloaded commit boundary:
///
/// - **Strict non-overlap**: a matching incoming request ID is never admitted until the
///   prior response's terminating `\n` has reached `FINAL_COMMIT_COMMITTED`.
/// - **Immediate pre-syscall rejection (`FINAL_COMMIT_NOT_STARTED`)**: while body bytes
///   are still writing, readiness polling is pending, or the offloaded worker has not yet
///   entered `write(2)` (including pre-write scheduling delays), matching incoming request
///   IDs are rejected immediately with `-32600`.
/// - **Bounded per-attempt wait across the unobservable syscall window
///   (`FINAL_COMMIT_IN_SYSCALL`)**: between storing `(attempt, IN_SYSCALL)` immediately
///   before `libc::write(2)` and observing its return, userspace cannot distinguish
///   pre-copy preemption from post-copy return preemption (where a conforming client has
///   already read `\n` and legitimately reused the ID, even if a shared FIFO writer has
///   since refilled the pipe). Admission binds the parked waiter to the specific `attempt`
///   it observed and waits up to `STDIO_FINAL_COMMIT_WAIT_TIMEOUT` for that attempt to
///   resolve: `(attempt, COMMITTED)` admits the request strictly after commit (provided
///   commit publication becomes observable before the deadline), an error/short-write/
///   `WouldBlock` resets to `(attempt, NOT_STARTED)` and rejects that parked waiter with
///   `-32600` even if a later retry (`attempt + 1`) subsequently commits before the waiter
///   is scheduled, and an uncommitted timeout rejects with `-32600`. A non-conforming
///   duplicate that arrives during this narrow syscall window while that same `write(2)`
///   attempt finishes before the deadline is serialized strictly after Response 1 commits
///   and admitted, matching a pipelined duplicate buffered in stdin on a synchronous socket
///   when `write(2)` finishes just before `read(stdin)`.
/// - **Single-owner task retirement across submitted final writes**: before the final `\n`
///   chunk is submitted to the offloaded worker, the writer task owns the armed
///   [`CancelHook`] so cancellation, error, or teardown retires the task immediately.
///   Before submission, ownership of [`CancelHook`] transfers atomically into the submitted
///   `OffloadedWriteJob`: if teardown cancels the writer before `write(2)` runs, the worker
///   skips `write(2)` and retires the task; if `write(2)` delivers `\n` (even if the writer
///   was aborted before `COMMITTED` was published), the worker disarms the hook and keeps
///   the task alive; if `write(2)` fails (`EPIPE`, `Ok(0)`, etc.) or returns `WouldBlock`
///   after teardown, the worker retires the task immediately. While a submitted kernel
///   `write(2)` remains blocked in the OS, teardown (`StdioWriterGuard::drop` and runtime
///   shutdown) remains bounded without waiting on the worker thread, and the task remains
///   unretired until that kernel write resolves (disarmed on delivery, retired on failure).
/// - **Immediate post-write admission (`FINAL_COMMIT_COMMITTED`)**: once `write(2)` returns
///   after delivering `\n` to the kernel descriptor, matching incoming request IDs are
///   admitted immediately and the armed task retirement hook is disarmed even if post-write
///   completion reporting is delayed or the writer task is aborted.
pub(super) const FINAL_COMMIT_STATE_MASK: u64 = 0b11;
pub(super) const FINAL_COMMIT_NOT_STARTED: u64 = 0;
pub(super) const FINAL_COMMIT_IN_SYSCALL: u64 = 1;
pub(super) const FINAL_COMMIT_COMMITTED: u64 = 2;

pub(super) const fn pack_final_commit(attempt: u64, state: u64) -> u64 {
    (attempt << 2) | (state & FINAL_COMMIT_STATE_MASK)
}

pub(super) const fn unpack_final_commit(packed: u64) -> (u64, u64) {
    (packed >> 2, packed & FINAL_COMMIT_STATE_MASK)
}

pub(super) const fn is_final_commit_committed(packed: u64) -> bool {
    (packed & FINAL_COMMIT_STATE_MASK) == FINAL_COMMIT_COMMITTED
}

#[cfg(unix)]
pub(super) fn begin_final_commit_attempt(state: &AtomicU64) -> u64 {
    let mut next_attempt = 0;
    let _ = state.try_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
        let (attempt, _) = unpack_final_commit(cur);
        next_attempt = attempt + 1;
        Some(pack_final_commit(next_attempt, FINAL_COMMIT_IN_SYSCALL))
    });
    next_attempt
}

pub(super) fn reset_final_commit_not_started(state: &AtomicU64) {
    let _ = state.try_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
        let (attempt, cur_state) = unpack_final_commit(cur);
        if cur_state == FINAL_COMMIT_COMMITTED {
            None
        } else {
            Some(pack_final_commit(attempt, FINAL_COMMIT_NOT_STARTED))
        }
    });
}

pub(super) fn mark_final_commit_committed_preserving_attempt(state: &AtomicU64) {
    let _ = state.try_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
        let (attempt, _) = unpack_final_commit(cur);
        Some(pack_final_commit(attempt, FINAL_COMMIT_COMMITTED))
    });
}

pub(super) struct FinalCommitTracker {
    #[cfg(unix)]
    pub(super) state: Arc<AtomicU64>,
    #[cfg(unix)]
    pub(super) commit_notify: Arc<Notify>,
    pub(super) cancel_hook: Option<CancelHook>,
}

/// Keeps an active write job's [`CancelHook`] armed until the response commits or ownership
/// is explicitly transferred to a submitted offloaded final write, while suppressing task
/// retirement on drop if `final_commit_state` has already reached `FINAL_COMMIT_COMMITTED`.
pub(super) struct ActiveCancelHook {
    hook: Option<CancelHook>,
    pub(super) final_commit_state: Arc<AtomicU64>,
}

impl ActiveCancelHook {
    pub(super) fn new(hook: Option<CancelHook>, final_commit_state: Arc<AtomicU64>) -> Self {
        Self {
            hook,
            final_commit_state,
        }
    }

    pub(super) fn take_hook(&mut self) -> Option<CancelHook> {
        self.hook.take()
    }

    pub(super) fn restore_hook(&mut self, hook: Option<CancelHook>) {
        if let Some(hook) = hook {
            self.hook = Some(hook);
        }
    }

    pub(super) fn take_disarmed(&mut self) -> Option<Box<dyn FnOnce() + Send>> {
        self.hook.as_mut().and_then(CancelHook::take_disarmed)
    }
}

impl Drop for ActiveCancelHook {
    fn drop(&mut self) {
        if is_final_commit_committed(self.final_commit_state.load(Ordering::SeqCst)) {
            let disarmed = self.take_disarmed();
            drop(disarmed);
        }
    }
}

pub(super) struct StdioActiveJob {
    pub(super) session_id: u64,
    pub(super) request_id: Option<RequestId>,
    pub(super) staged: bool,
    pub(super) has_cancel_hook: bool,
    pub(super) cancel: CancellationToken,
    pub(super) final_commit_state: Arc<AtomicU64>,
}

pub(super) struct ObservedCommitAttempt {
    pub(super) state: Arc<AtomicU64>,
    pub(super) attempt: u64,
}

pub(super) enum InFlightCheck {
    Free,
    Duplicate,
    Closed,
}

pub(super) struct StdioQueue {
    pub(super) failure: Option<String>,
    pub(super) undelivered: Vec<RequestId>,
    pub(super) eof_acks: Vec<(RequestId, oneshot::Receiver<std::io::Result<()>>)>,
    pub(super) jobs: VecDeque<StdioWriteJob>,
    pub(super) active: Option<StdioActiveJob>,
    pub(super) pending_raw_errors: usize,
    pub(super) pending_raw_error_bytes: usize,
    pub(super) draining: bool,
    pub(super) closed: bool,
}

pub(super) enum EnqueueRaw {
    Queued,
    Full(axum::body::Bytes),
    Closed,
}

/// Internal sink capability trait for [`StdioWriterHandle`].
///
/// Only sinks whose `poll_write` and `poll_flush` have a non-blocking guarantee
/// (`supports_sync_commit() == true`) are polled while holding `StdioQueue`'s mutex for
/// an atomic terminating-newline commit. Sinks backed by potentially blocking syscalls
/// (`WriteMode::Offloaded`) run their write and flush completely outside `queue.lock()`
/// and off Tokio's async worker threads so a stalled descriptor cannot block EOF drain
/// teardown, request admission, or cancellation.
pub(super) trait StdioWrite: AsyncWrite + Send + Unpin + 'static {
    fn supports_sync_commit(&self) -> bool {
        true
    }

    fn has_committed_write_in_flight(&self) -> bool {
        false
    }

    /// Wait for an offloaded sink (`!supports_sync_commit()`) to become ready to submit
    /// the terminating newline write without marking a write in flight yet.
    fn poll_ready_for_write(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    /// Arm or clear the final-commit tracker (carrying ownership of any armed
    /// [`CancelHook`]) used by an offloaded worker thread when executing `write(2)` for
    /// the terminating newline.
    fn set_final_commit_tracker(&mut self, _tracker: Option<FinalCommitTracker>) {}

    /// Reclaim any unsubmitted final-commit tracker (and its armed [`CancelHook`]) from an
    /// offloaded sink.
    fn take_final_commit_tracker(&mut self) -> Option<FinalCommitTracker> {
        None
    }
}

#[cfg(any(test, feature = "failpoints", not(unix)))]
pub(super) struct GenericAsyncWrite<W>(pub(super) W);

#[cfg(any(test, feature = "failpoints", not(unix)))]
impl<W: AsyncWrite + Unpin> AsyncWrite for GenericAsyncWrite<W> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

#[cfg(any(test, feature = "failpoints", not(unix)))]
impl<W: AsyncWrite + Send + Unpin + 'static> StdioWrite for GenericAsyncWrite<W> {}
