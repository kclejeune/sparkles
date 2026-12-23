//! Dedicated cancellation-safe stdio writer task, queue control, and drain guard.

#[cfg(test)]
use super::stdio_commit::GenericAsyncWrite;
use super::stdio_commit::{
    ActiveCancelHook, EnqueueRaw, FINAL_COMMIT_COMMITTED, FINAL_COMMIT_IN_SYSCALL,
    FINAL_COMMIT_NOT_STARTED, FinalCommitTracker, InFlightCheck, MAX_PENDING_RAW_ERROR_BYTES,
    MAX_PENDING_RAW_ERRORS, ObservedCommitAttempt, STDIO_FINAL_COMMIT_WAIT_TIMEOUT, StdioActiveJob,
    StdioQueue, StdioWrite, StdioWriteJob, StdioWritePayload, is_final_commit_committed,
    mark_final_commit_committed_preserving_attempt, pack_final_commit,
    reset_final_commit_not_started, unpack_final_commit,
};
use crate::mcp::retained::{CancelHook, Framing};
use rmcp::model::RequestId;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
#[cfg(test)]
use tokio::io::AsyncWrite;
use tokio::io::AsyncWriteExt;
use tokio::sync::{Notify, oneshot};
use tokio_util::sync::CancellationToken;

/// Shared, cancellation-safe writer task handle for `CreditedStdioTransport`.
///
/// Owns stdout exclusively so `receive()` never awaits `write_all` inside a
/// `tokio::select!`-cancellable future, keeps partial writes atomic across short-writing
/// sinks, bounds queued protocol-error traffic under backpressure, drains accepted
/// protocol errors on clean stdin EOF, and lets `notifications/cancelled` drop queued or
/// not-yet-started frames even while stdout is backpressured.
#[derive(Clone)]
pub(super) struct StdioWriterHandle {
    pub(super) queue: Arc<parking_lot::Mutex<StdioQueue>>,
    notify: Arc<Notify>,
    raw_space_notify: Arc<Notify>,
    commit_notify: Arc<Notify>,
    shutdown: CancellationToken,
    #[cfg(test)]
    commit_wait_timeout: std::time::Duration,
}

impl StdioWriterHandle {
    #[cfg(test)]
    pub(super) fn spawn<W>(output: W) -> (Self, tokio::task::JoinHandle<()>)
    where
        W: AsyncWrite + Send + Unpin + 'static,
    {
        Self::spawn_sink(GenericAsyncWrite(output))
    }

    pub(super) fn spawn_sink<W>(mut output: W) -> (Self, tokio::task::JoinHandle<()>)
    where
        W: StdioWrite,
    {
        let queue = Arc::new(parking_lot::Mutex::new(StdioQueue {
            failure: None,
            undelivered: Vec::new(),
            eof_acks: Vec::new(),
            jobs: VecDeque::new(),
            active: None,
            pending_raw_errors: 0,
            pending_raw_error_bytes: 0,
            draining: false,
            closed: false,
        }));
        let notify = Arc::new(Notify::new());
        let raw_space_notify = Arc::new(Notify::new());
        let commit_notify = Arc::new(Notify::new());
        let shutdown = CancellationToken::new();
        let handle = Self {
            queue: queue.clone(),
            notify: notify.clone(),
            raw_space_notify: raw_space_notify.clone(),
            commit_notify: commit_notify.clone(),
            shutdown: shutdown.clone(),
            #[cfg(test)]
            commit_wait_timeout: STDIO_FINAL_COMMIT_WAIT_TIMEOUT,
        };
        let task = tokio::spawn(async move {
            loop {
                let notified = notify.notified();
                tokio::pin!(notified);
                let next_job = {
                    let mut q = queue.lock();
                    if q.closed {
                        q.pending_raw_errors = 0;
                        q.pending_raw_error_bytes = 0;
                        let dropped = std::mem::take(&mut q.jobs);
                        drop(q);
                        raw_space_notify.notify_waiters();
                        commit_notify.notify_waiters();
                        drop(dropped);
                        return;
                    }
                    if let Some(job) = q.jobs.pop_front() {
                        if job.cancel.is_cancelled() {
                            let wake_raw = job.is_raw_error;
                            if job.is_raw_error {
                                q.pending_raw_errors = q.pending_raw_errors.saturating_sub(1);
                                q.pending_raw_error_bytes =
                                    q.pending_raw_error_bytes.saturating_sub(job.raw_len);
                            }
                            drop(q);
                            if wake_raw {
                                raw_space_notify.notify_waiters();
                            }
                            if let Some(done) = job.done {
                                let _ = done.send(Ok(()));
                            }
                            drop(job.payload);
                            drop(job.on_drop);
                            continue;
                        }
                        let final_commit_state = Arc::new(AtomicU64::new(pack_final_commit(
                            0,
                            FINAL_COMMIT_NOT_STARTED,
                        )));
                        q.active = Some(StdioActiveJob {
                            session_id: job.session_id,
                            request_id: job.request_id.clone(),
                            staged: matches!(job.payload, StdioWritePayload::Staged { .. }),
                            has_cancel_hook: job.on_drop.is_some(),
                            cancel: job.cancel.clone(),
                            final_commit_state: final_commit_state.clone(),
                        });
                        Some((job, final_commit_state))
                    } else if q.draining {
                        return;
                    } else {
                        notified.as_mut().enable();
                        None
                    }
                };
                let Some((job, final_commit_state)) = next_job else {
                    tokio::select! {
                        biased;
                        () = shutdown.cancelled() => {
                            let mut q = queue.lock();
                            q.closed = true;
                            q.pending_raw_errors = 0;
                            q.pending_raw_error_bytes = 0;
                            let dropped = std::mem::take(&mut q.jobs);
                            drop(q);
                            raw_space_notify.notify_waiters();
                            commit_notify.notify_waiters();
                            drop(dropped);
                            return;
                        }
                        () = &mut notified => continue,
                    }
                };
                drop(output.take_final_commit_tracker());
                let StdioWriteJob {
                    is_raw_error,
                    raw_len,
                    payload,
                    on_drop,
                    cancel,
                    done,
                    ..
                } = job;
                let mut on_drop = ActiveCancelHook::new(on_drop, final_commit_state.clone());
                if cancel.is_cancelled() || shutdown.is_cancelled() {
                    drop(payload);
                    drop(on_drop);
                    {
                        let mut q = queue.lock();
                        q.active = None;
                        if is_raw_error {
                            q.pending_raw_errors = q.pending_raw_errors.saturating_sub(1);
                            q.pending_raw_error_bytes =
                                q.pending_raw_error_bytes.saturating_sub(raw_len);
                        }
                    }
                    if is_raw_error {
                        raw_space_notify.notify_waiters();
                    }
                    commit_notify.notify_waiters();
                    if let Some(done) = done {
                        let _ = done.send(Ok(()));
                    }
                    continue;
                }
                let frame = match payload {
                    StdioWritePayload::Staged {
                        staged,
                        max_timeout_secs,
                    } => staged.into_frame_or_error(Framing::NdJson, max_timeout_secs),
                    StdioWritePayload::Raw(bytes) => bytes,
                };
                let body_len = frame.len().saturating_sub(1);
                let mut written = 0usize;
                let mut write_committed = false;
                let mut cancelled_before_wire = false;
                let mut write_res: std::io::Result<()> = Ok(());
                while written < body_len {
                    if written == 0 && !write_committed {
                        // Before the first byte is written or submitted to an offloaded
                        // syscall, cancelling the request drops the frame cleanly
                        // without tearing NDJSON.
                        let step = tokio::select! {
                            biased;
                            () = shutdown.cancelled() => {
                                write_res = Err(std::io::Error::new(
                                    std::io::ErrorKind::NotConnected,
                                    "Transport is closed",
                                ));
                                break;
                            }
                            () = cancel.cancelled() => {
                                cancelled_before_wire = true;
                                break;
                            }
                            res = std::future::poll_fn(|cx| {
                                match std::pin::Pin::new(&mut output)
                                    .poll_write(cx, &frame[..body_len])
                                {
                                    std::task::Poll::Ready(res) => {
                                        std::task::Poll::Ready(Some(res))
                                    }
                                    std::task::Poll::Pending
                                        if output.has_committed_write_in_flight() =>
                                    {
                                        std::task::Poll::Ready(None)
                                    }
                                    std::task::Poll::Pending => std::task::Poll::Pending,
                                }
                            }) => res,
                        };
                        match step {
                            None => {
                                write_committed = true;
                                continue;
                            }
                            Some(Ok(0)) => {
                                write_res = Err(std::io::Error::new(
                                    std::io::ErrorKind::WriteZero,
                                    "failed to write stdio frame",
                                ));
                                break;
                            }
                            Some(Ok(n)) => {
                                written += n;
                                write_committed = true;
                            }
                            Some(Err(e)) => {
                                write_res = Err(e);
                                break;
                            }
                        }
                    } else {
                        // Once a prefix of this NDJSON line is on stdout or submitted to
                        // an offloaded write, finish the line unless the transport shuts
                        // down or errors.
                        let step = tokio::select! {
                            biased;
                            () = shutdown.cancelled() => {
                                write_res = Err(std::io::Error::new(
                                    std::io::ErrorKind::NotConnected,
                                    "Transport is closed",
                                ));
                                break;
                            }
                            res = output.write(&frame[written..body_len]) => res,
                        };
                        match step {
                            Ok(0) => {
                                write_res = Err(std::io::Error::new(
                                    std::io::ErrorKind::WriteZero,
                                    "failed to write stdio frame",
                                ));
                                break;
                            }
                            Ok(n) => {
                                written += n;
                                write_committed = true;
                            }
                            Err(e) => {
                                write_res = Err(e);
                                break;
                            }
                        }
                    }
                }
                if write_res.is_ok() && !cancelled_before_wire {
                    // Keep `active.request_id` reserved and any task retirement hook armed
                    // until the terminating byte (`\n`) commits. For sinks with a nonblocking
                    // guarantee (`DuplexStream`, `StagedDeliverySink`, Unix sockets with
                    // `MSG_DONTWAIT`), run both `poll_write` and `poll_flush` inside
                    // `queue.lock()` so a client reading `\n` can reuse the ID immediately
                    // without racing `q.active`. For potentially blocking descriptors
                    // (`WriteMode::Offloaded`, including Unix pipes/FIFOs, TTYs, and regular
                    // files), run readiness polling, write, and flush completely outside
                    // `queue.lock()` and off async workers: wait for readiness while
                    // `FinalCommitTracker` remains `FINAL_COMMIT_NOT_STARTED` (rejecting
                    // duplicates immediately and retiring the task immediately on teardown),
                    // then transfer `FinalCommitTracker`—including sole ownership of any armed
                    // `CancelHook`—to the offloaded worker before submitting `write(2)`. The
                    // worker stamps `(attempt, FINAL_COMMIT_IN_SYSCALL)` before `write(2)` and
                    // settles both commit visibility and task retirement from the exact syscall
                    // outcome, even if this task is aborted while the syscall is in flight.
                    let mut final_commit_marked = false;
                    loop {
                        let sync_commit = output.supports_sync_commit();
                        let step = tokio::select! {
                            biased;
                            () = shutdown.cancelled() => {
                                write_res = Err(std::io::Error::new(
                                    std::io::ErrorKind::NotConnected,
                                    "Transport is closed",
                                ));
                                break;
                            }
                            () = cancel.cancelled(), if written == 0 && !write_committed => {
                                break;
                            }
                            res = std::future::poll_fn(|cx| {
                                if sync_commit {
                                    let mut disarmed_hook = None;
                                    let poll = {
                                        let mut q = queue.lock();
                                        let was_uncommitted = written == 0 && !write_committed;
                                        if written < frame.len() {
                                            match std::pin::Pin::new(&mut output)
                                                .poll_write(cx, &frame[written..])
                                            {
                                                std::task::Poll::Pending => {
                                                    let in_flight =
                                                        output.has_committed_write_in_flight();
                                                    if (was_uncommitted && in_flight)
                                                        || !output.supports_sync_commit()
                                                    {
                                                        write_committed |= in_flight;
                                                        std::task::Poll::Ready(Ok(false))
                                                    } else {
                                                        std::task::Poll::Pending
                                                    }
                                                }
                                                std::task::Poll::Ready(Ok(0)) => {
                                                    std::task::Poll::Ready(Err(std::io::Error::new(
                                                        std::io::ErrorKind::WriteZero,
                                                        "failed to write stdio frame",
                                                    )))
                                                }
                                                std::task::Poll::Ready(Ok(n)) => {
                                                    written += n;
                                                    write_committed = true;
                                                    if written < frame.len() {
                                                        std::task::Poll::Ready(Ok(false))
                                                    } else {
                                                        match std::pin::Pin::new(&mut output)
                                                            .poll_flush(cx)
                                                        {
                                                            std::task::Poll::Pending
                                                                if was_uncommitted =>
                                                            {
                                                                std::task::Poll::Ready(Ok(false))
                                                            }
                                                            std::task::Poll::Pending => {
                                                                std::task::Poll::Pending
                                                            }
                                                            std::task::Poll::Ready(Ok(())) => {
                                                                if let Some(active) =
                                                                    q.active.as_mut()
                                                                {
                                                                    active.request_id = None;
                                                                    mark_final_commit_committed_preserving_attempt(
                                                                        &active.final_commit_state,
                                                                    );
                                                                }
                                                                disarmed_hook =
                                                                    on_drop.take_disarmed();
                                                                std::task::Poll::Ready(Ok(true))
                                                            }
                                                            std::task::Poll::Ready(Err(e)) => {
                                                                std::task::Poll::Ready(Err(e))
                                                            }
                                                        }
                                                    }
                                                }
                                                std::task::Poll::Ready(Err(e)) => {
                                                    std::task::Poll::Ready(Err(e))
                                                }
                                            }
                                        } else {
                                            match std::pin::Pin::new(&mut output).poll_flush(cx) {
                                                std::task::Poll::Pending => {
                                                    std::task::Poll::Pending
                                                }
                                                std::task::Poll::Ready(Ok(())) => {
                                                    if let Some(active) = q.active.as_mut() {
                                                        active.request_id = None;
                                                        mark_final_commit_committed_preserving_attempt(
                                                            &active.final_commit_state,
                                                        );
                                                    }
                                                    disarmed_hook = on_drop.take_disarmed();
                                                    std::task::Poll::Ready(Ok(true))
                                                }
                                                std::task::Poll::Ready(Err(e)) => {
                                                    std::task::Poll::Ready(Err(e))
                                                }
                                            }
                                        }
                                    };
                                    drop(disarmed_hook);
                                    if matches!(poll, std::task::Poll::Ready(Ok(true))) {
                                        commit_notify.notify_waiters();
                                    }
                                    poll
                                } else {
                                    let was_uncommitted = written == 0 && !write_committed;
                                    if written < frame.len() {
                                        if !final_commit_marked {
                                            match std::pin::Pin::new(&mut output)
                                                .poll_ready_for_write(cx)
                                            {
                                                std::task::Poll::Pending => {
                                                    return std::task::Poll::Pending;
                                                }
                                                std::task::Poll::Ready(Err(e)) => {
                                                    return std::task::Poll::Ready(Err(e));
                                                }
                                                std::task::Poll::Ready(Ok(())) => {
                                                    output.set_final_commit_tracker(Some(
                                                        FinalCommitTracker {
                                                            #[cfg(unix)]
                                                            state: final_commit_state.clone(),
                                                            #[cfg(unix)]
                                                            commit_notify: commit_notify.clone(),
                                                            cancel_hook: on_drop.take_hook(),
                                                        },
                                                    ));
                                                    final_commit_marked = true;
                                                }
                                            }
                                        }
                                        match std::pin::Pin::new(&mut output)
                                            .poll_write(cx, &frame[written..])
                                        {
                                            std::task::Poll::Pending => {
                                                if output.has_committed_write_in_flight() {
                                                    if was_uncommitted {
                                                        write_committed = true;
                                                        std::task::Poll::Ready(Ok(false))
                                                    } else {
                                                        std::task::Poll::Pending
                                                    }
                                                } else {
                                                    if final_commit_marked {
                                                        if let Some(tracker) =
                                                            output.take_final_commit_tracker()
                                                        {
                                                            on_drop
                                                                .restore_hook(tracker.cancel_hook);
                                                        }
                                                        reset_final_commit_not_started(
                                                            &final_commit_state,
                                                        );
                                                        final_commit_marked = false;
                                                        commit_notify.notify_waiters();
                                                    }
                                                    std::task::Poll::Pending
                                                }
                                            }
                                            std::task::Poll::Ready(Ok(0)) => {
                                                std::task::Poll::Ready(Err(std::io::Error::new(
                                                    std::io::ErrorKind::WriteZero,
                                                    "failed to write stdio frame",
                                                )))
                                            }
                                            std::task::Poll::Ready(Ok(n)) => {
                                                written += n;
                                                write_committed = true;
                                                if written < frame.len() {
                                                    std::task::Poll::Ready(Ok(false))
                                                } else {
                                                    match std::pin::Pin::new(&mut output)
                                                        .poll_flush(cx)
                                                    {
                                                        std::task::Poll::Pending
                                                            if was_uncommitted =>
                                                        {
                                                            std::task::Poll::Ready(Ok(false))
                                                        }
                                                        std::task::Poll::Pending => {
                                                            std::task::Poll::Pending
                                                        }
                                                        std::task::Poll::Ready(Ok(())) => {
                                                            let returned_tracker =
                                                                output.take_final_commit_tracker();
                                                            let disarmed_hook = {
                                                                let mut q = queue.lock();
                                                                if let Some(active) =
                                                                    q.active.as_mut()
                                                                {
                                                                    active.request_id = None;
                                                                    mark_final_commit_committed_preserving_attempt(
                                                                        &active.final_commit_state,
                                                                    );
                                                                }
                                                                on_drop.take_disarmed()
                                                            };
                                                            let returned_disarmed = returned_tracker
                                                                .and_then(|mut t| {
                                                                    t.cancel_hook.as_mut().and_then(
                                                                        CancelHook::take_disarmed,
                                                                    )
                                                                });
                                                            drop(disarmed_hook);
                                                            drop(returned_disarmed);
                                                            commit_notify.notify_waiters();
                                                            std::task::Poll::Ready(Ok(true))
                                                        }
                                                        std::task::Poll::Ready(Err(e)) => {
                                                            std::task::Poll::Ready(Err(e))
                                                        }
                                                    }
                                                }
                                            }
                                            std::task::Poll::Ready(Err(e)) => {
                                                std::task::Poll::Ready(Err(e))
                                            }
                                        }
                                    } else {
                                        match std::pin::Pin::new(&mut output).poll_flush(cx) {
                                            std::task::Poll::Pending => std::task::Poll::Pending,
                                            std::task::Poll::Ready(Ok(())) => {
                                                let returned_tracker =
                                                    output.take_final_commit_tracker();
                                                let disarmed_hook = {
                                                    let mut q = queue.lock();
                                                    if let Some(active) = q.active.as_mut() {
                                                        active.request_id = None;
                                                        mark_final_commit_committed_preserving_attempt(
                                                            &active.final_commit_state,
                                                        );
                                                    }
                                                    on_drop.take_disarmed()
                                                };
                                                let returned_disarmed = returned_tracker.and_then(
                                                    |mut t| {
                                                        t.cancel_hook
                                                            .as_mut()
                                                            .and_then(CancelHook::take_disarmed)
                                                    },
                                                );
                                                drop(disarmed_hook);
                                                drop(returned_disarmed);
                                                commit_notify.notify_waiters();
                                                std::task::Poll::Ready(Ok(true))
                                            }
                                            std::task::Poll::Ready(Err(e)) => {
                                                std::task::Poll::Ready(Err(e))
                                            }
                                        }
                                    }
                                }
                            }) => res,
                        };
                        match step {
                            Ok(true) => break,
                            Ok(false) => continue,
                            Err(e) => {
                                write_res = Err(e);
                                break;
                            }
                        }
                    }
                    if let Some(tracker) = output.take_final_commit_tracker() {
                        on_drop.restore_hook(tracker.cancel_hook);
                    }
                }
                // Release `Bytes` / `FrameOwner` credit and drop any still-owned
                // `ActiveCancelHook` outside `queue.lock()` before waking `send()`. For an
                // offloaded sink whose final `\n` write was already submitted, ownership of
                // `CancelHook` moved into `OffloadedWriteJob` so the worker settles retirement
                // from the syscall outcome even if this task exited on shutdown or was aborted.
                drop(frame);
                drop(on_drop);
                let failed = write_res.is_err();
                let mut wake_raw = is_raw_error;
                let mut dropped_on_fail = None;
                {
                    let mut q = queue.lock();
                    let active = q.active.take();
                    if is_raw_error {
                        q.pending_raw_errors = q.pending_raw_errors.saturating_sub(1);
                        q.pending_raw_error_bytes =
                            q.pending_raw_error_bytes.saturating_sub(raw_len);
                    }
                    if let Err(error) = &write_res {
                        q.failure = Some(error.to_string());
                        q.undelivered.extend(active.and_then(|job| job.request_id));
                        q.closed = true;
                        q.pending_raw_errors = 0;
                        q.pending_raw_error_bytes = 0;
                        wake_raw = true;
                        let dropped = std::mem::take(&mut q.jobs);
                        q.undelivered
                            .extend(dropped.iter().filter_map(|job| job.request_id.clone()));
                        dropped_on_fail = Some(dropped);
                    }
                }
                drop(dropped_on_fail);
                commit_notify.notify_waiters();
                if wake_raw {
                    raw_space_notify.notify_waiters();
                }
                if let Some(done) = done {
                    let _ = done.send(write_res);
                }
                if failed {
                    // Wake intake even if the client left stdin open.
                    shutdown.cancel();
                    return;
                }
            }
        });
        (handle, task)
    }

    #[cfg(test)]
    pub(super) fn has_in_flight_request(&self, session_id: u64, request_id: &RequestId) -> bool {
        let q = self.queue.lock();
        if q.active.as_ref().is_some_and(|a| {
            a.session_id == session_id
                && a.request_id.as_ref() == Some(request_id)
                && !is_final_commit_committed(a.final_commit_state.load(Ordering::SeqCst))
        }) {
            return true;
        }
        q.jobs
            .iter()
            .any(|j| j.session_id == session_id && j.request_id.as_ref() == Some(request_id))
    }

    #[cfg(all(test, unix))]
    pub(super) fn active_final_commit_state(&self) -> Option<u64> {
        let q = self.queue.lock();
        q.active
            .as_ref()
            .map(|a| unpack_final_commit(a.final_commit_state.load(Ordering::SeqCst)).1)
    }

    fn commit_wait_timeout(&self) -> std::time::Duration {
        #[cfg(test)]
        {
            self.commit_wait_timeout
        }
        #[cfg(not(test))]
        {
            STDIO_FINAL_COMMIT_WAIT_TIMEOUT
        }
    }

    #[cfg(all(test, unix))]
    pub(super) fn with_commit_wait_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.commit_wait_timeout = timeout;
        self
    }

    pub(super) async fn check_in_flight_request(
        &self,
        session_id: u64,
        request_id: &RequestId,
        deadline: &mut Option<Instant>,
        observed_attempt: &mut Option<ObservedCommitAttempt>,
    ) -> InFlightCheck {
        loop {
            let notified = self.commit_notify.notified();
            tokio::pin!(notified);
            // Enable BEFORE reading `final_commit_state` because the offloaded OS writer
            // thread updates `final_commit_state` and calls `commit_notify.notify_waiters()`
            // outside `self.queue.lock()`.
            notified.as_mut().enable();
            let (in_syscall_state, attempt) = if let Some(obs) = observed_attempt.as_ref() {
                if self.shutdown.is_cancelled() || self.queue.lock().closed {
                    return InFlightCheck::Closed;
                }
                let (cur_attempt, cur_state) =
                    unpack_final_commit(obs.state.load(Ordering::SeqCst));
                if cur_attempt == obs.attempt {
                    match cur_state {
                        FINAL_COMMIT_COMMITTED => return InFlightCheck::Free,
                        FINAL_COMMIT_NOT_STARTED => return InFlightCheck::Duplicate,
                        FINAL_COMMIT_IN_SYSCALL => (obs.state.clone(), obs.attempt),
                        _ => unreachable!("invalid final commit state"),
                    }
                } else {
                    // A subsequent retry attempt started (or committed) after the specific
                    // attempt this waiter parked on failed (`WouldBlock` / short write);
                    // reject this request rather than letting the retry mask that failure.
                    return InFlightCheck::Duplicate;
                }
            } else {
                let q = self.queue.lock();
                if q.closed || self.shutdown.is_cancelled() {
                    return InFlightCheck::Closed;
                }
                if q.jobs.iter().any(|j| {
                    j.session_id == session_id && j.request_id.as_ref() == Some(request_id)
                }) {
                    return InFlightCheck::Duplicate;
                }
                match q.active.as_ref() {
                    Some(a)
                        if a.session_id == session_id
                            && a.request_id.as_ref() == Some(request_id) =>
                    {
                        let (cur_attempt, cur_state) =
                            unpack_final_commit(a.final_commit_state.load(Ordering::SeqCst));
                        match cur_state {
                            FINAL_COMMIT_COMMITTED => return InFlightCheck::Free,
                            FINAL_COMMIT_NOT_STARTED => return InFlightCheck::Duplicate,
                            FINAL_COMMIT_IN_SYSCALL => {
                                *observed_attempt = Some(ObservedCommitAttempt {
                                    state: a.final_commit_state.clone(),
                                    attempt: cur_attempt,
                                });
                                (a.final_commit_state.clone(), cur_attempt)
                            }
                            _ => unreachable!("invalid final commit state"),
                        }
                    }
                    _ => return InFlightCheck::Free,
                }
            };
            // On an offloaded blocking descriptor (pipe/FIFO/TTY/file), the exact kernel
            // copy point inside `libc::write(2)` is unobservable from userspace without
            // mutating `O_NONBLOCK` on stdout's shared open file description. Wait up to
            // `commit_wait_timeout()` for this specific `write(2)` attempt to resolve so a
            // conforming sequential client that already read `\n` is not falsely rejected as
            // long as commit publication becomes observable before the deadline (even if a
            // shared writer subsequently fills the pipe). Always recheck the exact
            // `(attempt, FINAL_COMMIT_COMMITTED)` pair on deadline expiry in case the worker
            // stored `COMMITTED` before notifying, without allowing a retry's commit to mask
            // an earlier failed attempt.
            let expected_committed = pack_final_commit(attempt, FINAL_COMMIT_COMMITTED);
            let dl = *deadline.get_or_insert_with(|| Instant::now() + self.commit_wait_timeout());
            let remaining = dl.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return if in_syscall_state.load(Ordering::SeqCst) == expected_committed {
                    InFlightCheck::Free
                } else {
                    InFlightCheck::Duplicate
                };
            }
            tokio::select! {
                biased;
                () = self.shutdown.cancelled() => return InFlightCheck::Closed,
                () = &mut notified => {}
                () = tokio::time::sleep(remaining) => {
                    return if in_syscall_state.load(Ordering::SeqCst) == expected_committed {
                        InFlightCheck::Free
                    } else {
                        InFlightCheck::Duplicate
                    };
                }
            }
        }
    }

    pub(super) async fn stopped(&self) {
        self.shutdown.cancelled().await;
    }

    /// rmcp has stopped polling send futures at EOF. Keep these acknowledgments
    /// until the single writer has drained, under its existing deadline.
    pub(super) fn enqueue_terminal(
        &self,
        session_id: u64,
        id: RequestId,
        frame: axum::body::Bytes,
    ) {
        let ack = self.enqueue_with_ack(
            session_id,
            Some(id.clone()),
            StdioWritePayload::Raw(frame),
            None,
        );
        self.queue.lock().eof_acks.push((id, ack));
    }

    pub(super) fn enqueue_with_ack(
        &self,
        session_id: u64,
        request_id: Option<RequestId>,
        payload: StdioWritePayload,
        on_drop: Option<CancelHook>,
    ) -> oneshot::Receiver<std::io::Result<()>> {
        let (tx, rx) = oneshot::channel();
        let mut q = self.queue.lock();
        if q.closed || q.draining || self.shutdown.is_cancelled() {
            if q.failure.is_some() {
                q.undelivered.extend(request_id);
            }
            drop(q);
            drop(payload);
            drop(on_drop);
            let _ = tx.send(Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "Transport is closed",
            )));
            return rx;
        }
        q.jobs.push_back(StdioWriteJob {
            session_id,
            request_id,
            is_raw_error: false,
            raw_len: 0,
            payload,
            on_drop,
            cancel: CancellationToken::new(),
            done: Some(tx),
        });
        drop(q);
        self.notify.notify_one();
        rx
    }

    fn raw_error_has_room(q: &StdioQueue, needed_bytes: usize) -> bool {
        q.pending_raw_errors == 0
            || (q.pending_raw_errors < MAX_PENDING_RAW_ERRORS
                && q.pending_raw_error_bytes.saturating_add(needed_bytes)
                    <= MAX_PENDING_RAW_ERROR_BYTES)
    }

    pub(super) fn try_enqueue_raw_error(
        &self,
        session_id: u64,
        bytes: axum::body::Bytes,
    ) -> EnqueueRaw {
        let mut q = self.queue.lock();
        if q.closed || q.draining || self.shutdown.is_cancelled() {
            return EnqueueRaw::Closed;
        }
        let raw_len = bytes.len();
        if !Self::raw_error_has_room(&q, raw_len) {
            return EnqueueRaw::Full(bytes);
        }
        q.pending_raw_errors += 1;
        q.pending_raw_error_bytes = q.pending_raw_error_bytes.saturating_add(raw_len);
        q.jobs.push_back(StdioWriteJob {
            session_id,
            request_id: None,
            is_raw_error: true,
            raw_len,
            payload: StdioWritePayload::Raw(bytes),
            on_drop: None,
            cancel: CancellationToken::new(),
            done: None,
        });
        drop(q);
        self.notify.notify_one();
        EnqueueRaw::Queued
    }

    pub(super) async fn wait_for_raw_error_space(&self, needed_bytes: usize) -> bool {
        loop {
            let notified = self.raw_space_notify.notified();
            tokio::pin!(notified);
            {
                let q = self.queue.lock();
                if q.closed || q.draining || self.shutdown.is_cancelled() {
                    return false;
                }
                if Self::raw_error_has_room(&q, needed_bytes) {
                    return true;
                }
                notified.as_mut().enable();
            }
            tokio::select! {
                biased;
                () = self.shutdown.cancelled() => return false,
                () = &mut notified => {}
            }
        }
    }

    pub(super) fn begin_drain(&self) {
        {
            let mut q = self.queue.lock();
            q.draining = true;
        }
        self.notify.notify_one();
        self.raw_space_notify.notify_waiters();
    }

    pub(super) fn cancel_request(&self, session_id: u64, request_id: &RequestId) {
        let mut removed = Vec::new();
        {
            let mut q = self.queue.lock();
            let mut i = 0;
            while i < q.jobs.len() {
                if q.jobs[i].session_id == session_id
                    && q.jobs[i].request_id.as_ref() == Some(request_id)
                {
                    if let Some(job) = q.jobs.remove(i) {
                        removed.push(job);
                    }
                } else {
                    i += 1;
                }
            }
            if let Some(active) = &q.active
                && active.session_id == session_id
                && active.request_id.as_ref() == Some(request_id)
                && !is_final_commit_committed(active.final_commit_state.load(Ordering::SeqCst))
            {
                active.cancel.cancel();
            }
        }
        for job in removed {
            if let Some(done) = job.done {
                let _ = done.send(Ok(()));
            }
            drop(job.payload);
            drop(job.on_drop);
        }
    }

    pub(super) fn cancel_session_staged(&self, session_id: u64) {
        let mut removed = Vec::new();
        {
            let mut q = self.queue.lock();
            let mut i = 0;
            while i < q.jobs.len() {
                if q.jobs[i].session_id == session_id
                    && (matches!(q.jobs[i].payload, StdioWritePayload::Staged { .. })
                        || q.jobs[i].on_drop.is_some())
                {
                    if let Some(job) = q.jobs.remove(i) {
                        removed.push(job);
                    }
                } else {
                    i += 1;
                }
            }
            if let Some(active) = &q.active
                && active.session_id == session_id
                && (active.staged || active.has_cancel_hook)
                && !is_final_commit_committed(active.final_commit_state.load(Ordering::SeqCst))
            {
                active.cancel.cancel();
            }
        }
        for job in removed {
            if let Some(done) = job.done {
                let _ = done.send(Err(std::io::Error::new(
                    std::io::ErrorKind::NotConnected,
                    "Transport is closed",
                )));
            }
            drop(job.payload);
            drop(job.on_drop);
        }
    }

    pub(super) fn shutdown(&self) {
        self.shutdown.cancel();
        let dropped = {
            let mut q = self.queue.lock();
            q.closed = true;
            q.pending_raw_errors = 0;
            q.pending_raw_error_bytes = 0;
            std::mem::take(&mut q.jobs)
        };
        self.notify.notify_one();
        self.raw_space_notify.notify_waiters();
        self.commit_notify.notify_waiters();
        for job in dropped {
            if let Some(done) = job.done {
                let _ = done.send(Err(std::io::Error::new(
                    std::io::ErrorKind::NotConnected,
                    "Transport is closed",
                )));
            }
            drop(job.payload);
            drop(job.on_drop);
        }
    }
}

pub(super) struct StdioWriterGuard {
    pub(super) handle: StdioWriterHandle,
    pub(super) task: Option<tokio::task::JoinHandle<()>>,
}

impl StdioWriterGuard {
    /// Let already-accepted frames (such as queued protocol errors and any started line)
    /// finish writing and flushing on stdin EOF up to `timeout`; if stdout stays stalled
    /// past `timeout` or this future is cancelled, `Drop` forces shutdown and aborts.
    pub(super) async fn drain(&mut self, timeout: std::time::Duration) -> anyhow::Result<()> {
        self.handle.begin_drain();
        let mut failure = None;
        if let Some(task) = self.task.as_mut() {
            match tokio::time::timeout(timeout, task).await {
                Ok(result) => {
                    self.task = None;
                    if let Err(e) = result {
                        failure = Some(e.to_string());
                    }
                }
                Err(_) => failure = Some("drain timed out".into()),
            }
        }
        // Report on stderr through the command's error path. Writing a fallback
        // frame here could append it to a partial response on stdout.
        let mut q = self.handle.queue.lock();
        let mut ids = std::mem::take(&mut q.undelivered);
        ids.extend(q.active.iter().filter_map(|job| job.request_id.clone()));
        ids.extend(q.jobs.iter().filter_map(|job| job.request_id.clone()));
        for (id, mut ack) in q.eof_acks.drain(..) {
            if !matches!(ack.try_recv(), Ok(Ok(()))) && !ids.contains(&id) {
                ids.push(id);
            }
        }
        let failure = q.failure.take().or(failure);
        drop(q);
        if !ids.is_empty() {
            let reason = failure.as_deref().unwrap_or("missing acknowledgment");
            anyhow::bail!(
                "MCP stdout {reason}. Undelivered request IDs {}. Write outcomes unknown",
                serde_json::to_string(&ids)?
            );
        }
        if let Some(reason) = failure {
            anyhow::bail!("MCP stdout {reason}");
        }
        Ok(())
    }
}

impl Drop for StdioWriterGuard {
    fn drop(&mut self) {
        self.handle.shutdown();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}
