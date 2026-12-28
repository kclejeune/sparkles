//! Response bodies serialized on a blocking thread: returned whole while small, streamed
//! once they pass [`STREAM_AFTER`] bytes.
//!
//! A whole body keeps the ordinary behavior: `Content-Length`, a proper error status when
//! serialization fails, and a complete request report. A streamed body starts with what
//! was buffered and continues in [`CHUNK`]-sized pieces through a bounded channel, so
//! serialized-body buffering stays bounded. The query result itself may already be
//! materialized. An error after the switch aborts the transfer (the client sees a
//! truncated response), and a client that goes away stops the serialization. A body that
//! reaches the result-size budget after the switch first sends the bytes it had buffered,
//! so the client receives everything the serializer wrote before the budget stopped it.

use super::{ApiError, ApiResult, err};
use axum::body::Bytes;
use axum::http::StatusCode;
use sparkles::Error;
use sparkles::sparql::results::{LimitedWriter, RowLedger};
use std::io::{self, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

mod lifetime;
mod workers;
pub use lifetime::{Abort, Timeouts};
use sparkles_runtime::server_memory::transfer;

/// Bodies up to this size are returned whole.
pub const STREAM_AFTER: usize = 1 << 20;
/// An explicitly streamed body commits the response once it holds this many bytes, or
/// once its writer flushes after the first batch, whichever comes first.
pub const FIRST_BYTES_AFTER: usize = 64 << 10;
/// Size of the chunks of a streamed body.
pub const CHUNK: usize = 64 << 10;
/// Bounded in-flight channel entries per streamed response (16 entries). Post-switch
/// chunks are at most [`CHUNK`] (64 KiB), while a threshold-driven switch queues its
/// initial buffer as one entry (up to [`STREAM_AFTER`] + 1 byte before the remaining 15
/// chunks).
pub const CHANNEL_CAP: usize = 16;
/// A controlled writer checks its deadline whenever its buffer crosses a multiple of
/// 2^CONTROL_SHIFT bytes.
const CONTROL_SHIFT: u32 = 14;

type Chunk = io::Result<Bytes>;

/// A serialized response body.
pub(super) enum Serialized {
    Whole {
        body: Bytes,
        #[allow(dead_code)]
        serialize_ms: f64,
    },
    Streamed(axum::body::Body),
    Timed {
        body: axum::body::Body,
        abort: Abort,
    },
}

impl Serialized {
    pub fn abort_handle(&self) -> Option<Abort> {
        match self {
            Self::Timed { abort, .. } => Some(abort.clone()),
            _ => None,
        }
    }
}

/// How a streamed body ended, reported on the serializing thread.
pub struct StreamEnd {
    pub bytes: u64,
    pub serialize_ms: f64,
    pub error: Option<Error>,
    /// the client went away before the end
    pub disconnected: bool,
    /// The rows whose bytes the transport accepted, from the writer's row ledger, or
    /// `None` when the writer recorded no rows there or the body failed before it was
    /// committed. A row counts once the send that holds its end has enqueued.
    pub rows: Option<u64>,
    /// The response was committed: it switched to streaming, or its whole body went
    /// out. A body that failed before then is answered with an error status, and no
    /// row of it reached the client.
    pub committed: bool,
}

impl StreamEnd {
    /// The outcome and budget that the access log and the metrics record for a body that
    /// ended this way. A complete body has no outcome of its own.
    pub fn outcome(
        &self,
    ) -> (
        Option<sparkles_runtime::obs::Outcome>,
        Option<sparkles::BudgetKind>,
    ) {
        use sparkles_runtime::obs::Outcome as O;
        match &self.error {
            Some(Error::Timeout) => (Some(O::Timeout), None),
            Some(Error::Cancelled) => (Some(O::Cancelled), None),
            Some(Error::BudgetExceeded(b)) => (Some(O::Budget), Some(b.kind)),
            Some(_) if self.disconnected => (Some(O::Cancelled), None),
            Some(_) => (Some(O::Error), None),
            None => (None, None),
        }
    }

    /// The rows that the access log and the metrics report for a body that ended this way.
    /// A body that failed before it was committed is an error response, which sent none of
    /// its rows. One that failed after reports the rows whose ends the transport handed
    /// over, or for a writer that records none there the rows it `written` whole, and
    /// otherwise the `complete` count. A complete body reports `complete`.
    pub fn reported_rows(&self, written: Option<u64>, complete: Option<u64>) -> Option<u64> {
        if !self.committed {
            None
        } else if self.error.is_some() {
            self.rows.or(written).or(complete)
        } else {
            complete
        }
    }
}

enum Outcome {
    Whole(Bytes),
    Stream(mpsc::Receiver<Chunk>),
    Timed(lifetime::Receiver),
    Failed(Error),
    EarlyReturn,
}

/// The writer serializers write to: buffers until the threshold, then streams.
pub struct SwitchWriter {
    response: Option<transfer::Credit>,
    buf: Vec<u8>,
    /// Independent, fully charged chunks prepared before a cursor can yield.
    prefix: Vec<Bytes>,
    threshold: usize,
    signal: Option<oneshot::Sender<Outcome>>,
    tx: Option<mpsc::Sender<Chunk>>,
    deferred: bool,
    /// In-place cursor trial: keep accepting writes past `threshold` without failing with
    /// `WouldBlock`, so the cursor can pause cleanly at a row/batch boundary and hand off
    /// this writer to a blocking streaming task.
    handoff: bool,
    control: Option<StreamControl>,
    /// Whether a flush before the switch switches to streaming, so that the bytes of a
    /// cursor's first batch reach the client before the next batch is computed.
    commit_on_flush: bool,
    timeouts: Option<Timeouts>,
    timed: Option<lifetime::Producer>,
    held: Option<sparkles_runtime::ratelimit::Held>,
    /// where the writer's rows end, credited at each send that enqueued
    ledger: RowLedger,
    /// the bytes copied into `buf` since the start
    copied: u64,
    /// the bytes that have been enqueued into `tx`
    sent: u64,
    /// An error of a send that had already enqueued its chunk, such as the body timer
    /// aborting the transfer just after. The chunk's rows count, and the error is
    /// returned from the next write, flush or send.
    after_send: Option<io::Error>,
    #[cfg(test)]
    producer_gate: Option<Arc<super::algo::probe::Gate>>,
    #[cfg(test)]
    queued_producer_gate: Option<Arc<super::algo::probe::Gate>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeadlineScope {
    /// A query pauses its execution clock while waiting for the reader.
    Query,
    /// An export keeps its absolute deadline when it switches to streaming.
    Stream,
    /// Task results also time delivery of bodies below the switch threshold.
    WholeBody,
}

#[derive(Clone)]
pub(super) struct StreamControl {
    cancel: Arc<AtomicBool>,
    deadline: Option<Instant>,
    /// Reader wait time for metrics and the query execution clock.
    wait_ns: Arc<AtomicU64>,
    /// The longest the producer may wait for room in one stretch.
    stall: Option<Duration>,
    scope: DeadlineScope,
    #[cfg(test)]
    clock_advance_ns: Option<Arc<AtomicU64>>,
}

impl StreamControl {
    /// The control of a body that belongs to a task. It ends once `cancel` is set and at
    /// `deadline`, although its reader has stopped or its last byte is already queued.
    pub(super) fn of_task(cancel: Arc<AtomicBool>, deadline: Option<Instant>) -> Self {
        Self {
            scope: DeadlineScope::WholeBody,
            ..Self::new(cancel, deadline, Default::default(), None)
        }
    }
    pub(super) fn for_export(cancel: Arc<AtomicBool>, deadline: Option<Instant>) -> Self {
        Self {
            scope: DeadlineScope::Stream,
            ..Self::new(cancel, deadline, Default::default(), None)
        }
    }
    pub(super) fn new(
        cancel: Arc<AtomicBool>,
        deadline: Option<Instant>,
        pause: Arc<AtomicU64>,
        stall: Option<Duration>,
    ) -> Self {
        Self {
            cancel,
            deadline,
            wait_ns: pause,
            stall,
            scope: DeadlineScope::Query,
            #[cfg(test)]
            clock_advance_ns: None,
        }
    }
    fn check_cancel(&self) -> io::Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "query cancelled",
            ));
        }
        Ok(())
    }
    fn check(&self) -> io::Result<()> {
        self.check_cancel()?;
        if let Some(d) = self.deadline {
            // the deadline counts the query's own time, not the time it waited for the
            // reader, and a deadline too far out to represent never passes
            let paused = if self.scope == DeadlineScope::Query {
                Duration::from_nanos(self.wait_ns.load(Ordering::Relaxed))
            } else {
                Duration::ZERO
            };
            #[cfg(test)]
            let now = self
                .clock_advance_ns
                .as_ref()
                .map(|ns| Duration::from_nanos(ns.load(Ordering::Relaxed)))
                .and_then(|offset| Instant::now().checked_add(offset))
                .unwrap_or_else(Instant::now);
            #[cfg(not(test))]
            let now = Instant::now();
            if now >= d && d.checked_add(paused).is_some_and(|end| now >= end) {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "query timed out"));
            }
        }
        Ok(())
    }
    pub(super) fn classify(&self, error: Error) -> Error {
        if let Error::Io(io) = &error {
            if io.kind() == io::ErrorKind::TimedOut {
                return Error::Timeout;
            }
            if io.kind() == io::ErrorKind::ConnectionAborted {
                return Error::Cancelled;
            }
        }
        error
    }
    pub(super) fn wait_ms(&self) -> f64 {
        self.wait_ns.load(Ordering::Relaxed) as f64 / 1_000_000.0
    }
}

fn copy_error(error: &Error) -> Error {
    match error {
        Error::BudgetExceeded(budget) => Error::BudgetExceeded(*budget),
        Error::Timeout => Error::Timeout,
        Error::Cancelled => Error::Cancelled,
        Error::Io(e) => Error::Io(io::Error::new(e.kind(), e.to_string())),
        Error::Invalid(m) => Error::Invalid(m.clone()),
        Error::Unsupported(m) => Error::Unsupported(m.clone()),
        Error::Service(m) => Error::Service(m.clone()),
        _ => Error::Io(io::Error::other(error.to_string())),
    }
}

/// The failure of a producer on its way through a body, which reads as the failure does. A
/// layer that holds the whole body back can still answer with the status of the failure.
#[derive(Debug)]
struct ProducerFailure {
    message: String,
    error: Error,
}

impl std::fmt::Display for ProducerFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ProducerFailure {}

/// The item that ends a body whose producer failed.
fn body_error(kind: io::ErrorKind, error: &Error) -> io::Error {
    io::Error::new(
        kind,
        ProducerFailure {
            message: error.to_string(),
            error: copy_error(error),
        },
    )
}

/// The failure of the producer behind an error of a body, below what other layers wrapped
/// around it.
pub(super) fn producer_failure(error: &(dyn std::error::Error + 'static)) -> Option<Error> {
    let mut next = Some(error);
    while let Some(error) = next {
        let failure = error
            .downcast_ref::<io::Error>()
            .and_then(io::Error::get_ref)
            .and_then(|inner| inner.downcast_ref::<ProducerFailure>());
        if let Some(failure) = failure {
            return Some(copy_error(&failure.error));
        }
        next = error.source();
    }
    None
}

fn gone() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "client disconnected")
}

/// A credit wait ends on cancellation even if no other response frees
/// space. The receiver's timer also enforces the total transfer deadline.
async fn wait_for_credit(
    credit: &mut transfer::Credit,
    extra: usize,
    tx: &mpsc::Sender<Chunk>,
    idle: Duration,
    control: Option<&StreamControl>,
    producer: Option<&lifetime::Producer>,
) -> io::Result<()> {
    let wait = credit.grow_wait(extra);
    let deadline = tokio::time::sleep(idle);
    tokio::pin!(wait, deadline);
    loop {
        tokio::select! {
            result = &mut wait => return result,
            _ = tx.closed() => return Err(gone()),
            _ = &mut deadline => {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "response credit wait expired"));
            }
            _ = tokio::time::sleep(Duration::from_millis(25)) => {
                if let Some(control) = control { control.check_cancel()?; }
                if let Some(producer) = producer { producer.check()?; }
            }
        }
    }
}

impl SwitchWriter {
    /// Switch to streaming: hand the receiver to the handler, then send what is
    /// buffered. The initial chunk is capped at `threshold + 1` bytes so an in-place
    /// hand-off preserves the ordinary pool switch bound; any remaining full `CHUNK`
    /// slices drain through the bounded channel with backpressure.
    fn switch(&mut self) -> io::Result<()> {
        let (tx, rx) = mpsc::channel(CHANNEL_CAP);
        let signal = self.signal.take().expect("signal before the switch");
        if let Some(timeouts) = self.timeouts {
            let cancel = self
                .control
                .as_ref()
                .map_or_else(|| Arc::new(AtomicBool::new(false)), |c| c.cancel.clone());
            let pause = self.control.as_ref().map(|c| c.wait_ns.clone());
            let (producer, receiver) =
                lifetime::Producer::new(rx, timeouts, cancel, self.held.take(), pause);
            if let Some(control) = self
                .control
                .as_ref()
                .filter(|c| c.scope != DeadlineScope::Query)
            {
                producer.bind_task(control.cancel.clone(), control.deadline);
            }
            self.timed = Some(producer);
            signal.send(Outcome::Timed(receiver)).map_err(|_| gone())?;
        } else {
            signal.send(Outcome::Stream(rx)).map_err(|_| gone())?;
        }
        self.tx = Some(tx);
        #[cfg(test)]
        if let Some(gate) = self.producer_gate.take() {
            gate.wait();
        }
        // In-place cursors seal the initial chunk and any full overflow
        // chunks as they go. No second allocation or credit is needed.
        let mut prefix = std::mem::take(&mut self.prefix).into_iter();
        let first = prefix.next().unwrap_or_else(|| self.take_buffer());
        self.send_bytes(first)?;
        #[cfg(test)]
        if let Some(gate) = self.queued_producer_gate.take() {
            gate.wait();
        }
        for chunk in prefix {
            self.send_bytes(chunk)?;
        }
        // An unfinished tail remains buffered until the writer resumes
        // or finishes successfully, and has not counted as delivered.
        Ok(())
    }

    /// Hand over a complete body that belongs to a task as a timed stream although it is
    /// under the threshold. A whole body would report its end before its delivery. Until
    /// here a failure is still an error status.
    fn switch_whole_body(&mut self) -> io::Result<()> {
        if self.tx.is_none()
            && self.signal.is_some()
            && let Some(control) = self
                .control
                .as_ref()
                .filter(|c| c.scope == DeadlineScope::WholeBody)
        {
            control.check()?;
            self.switch()?;
        }
        Ok(())
    }

    /// A capped synchronous trial reached its byte threshold and will be retried
    /// on the blocking pool. That trial must not report final serialization timing.
    pub(super) fn deferred(&self) -> bool {
        self.deferred
    }

    /// The ledger in which a result writer records where its rows end.
    pub fn ledger(&self) -> RowLedger {
        self.ledger.clone()
    }

    /// A writer for draining a cursor in place: buffers into `buf` up to `threshold`,
    /// checks `control` on writes, and never fails with `WouldBlock` so the cursor can
    /// stop at a row or batch boundary and move `self` to a blocking streaming task.
    pub(super) fn new_in_place_cursor(threshold: usize, control: StreamControl) -> Self {
        SwitchWriter {
            response: transfer::response_credit(),
            buf: Vec::new(),
            prefix: Vec::new(),
            threshold,
            signal: None,
            tx: None,
            deferred: false,
            handoff: true,
            control: Some(control),
            commit_on_flush: false,
            timeouts: None,
            timed: None,
            held: None,
            ledger: RowLedger::with_split_prefix(threshold.saturating_add(1) as u64),
            copied: 0,
            sent: 0,
            after_send: None,
            #[cfg(test)]
            producer_gate: None,
            #[cfg(test)]
            queued_producer_gate: None,
        }
    }

    /// A bounded synchronous trial writer for repeatable results (such as ASK native JSON):
    /// checks `control`, stops immediately with `WouldBlock` (`deferred() == true`) before
    /// buffering past `threshold`, so oversized responses fall back to the pool without
    /// serializing the whole document twice.
    pub(super) fn new_in_place_trial(threshold: usize, control: StreamControl) -> Self {
        let mut sw = Self::new_in_place_cursor(threshold, control);
        sw.handoff = false;
        sw
    }

    /// Extract the completed buffered body after an in-place cursor finished whole,
    /// marking every copied row as delivered in its ledger.
    pub(super) fn into_whole_body(mut self) -> Bytes {
        self.ledger.handed_over(self.copied);
        self.take_buffer()
    }

    fn take_buffer(&mut self) -> Bytes {
        let data = Bytes::from(std::mem::take(&mut self.buf).into_boxed_slice());
        match self.response.as_mut() {
            Some(credit) => credit.split(credit.bytes()).attach(data),
            None => data,
        }
    }

    /// Reserve before growing the buffer, including in-place cursor rows.
    /// Once headers are committed, wait without holding an execution slot.
    fn append(&mut self, data: &[u8]) -> io::Result<()> {
        let needed = self.buf.len().saturating_add(data.len());
        if let Some(credit) = &mut self.response
            && needed > credit.bytes()
        {
            let held = credit.bytes();
            if let Some(tx) = &self.tx {
                // Reserve a full chunk to avoid a deadlock between
                // producers each holding a partially filled buffer.
                let extra = CHUNK - held;
                if credit.grow(extra).is_err() {
                    let began = Instant::now();
                    let idle = self.timeouts.unwrap_or_default().idle;
                    let waited = workers::stalled(|| {
                        tokio::runtime::Handle::current().block_on(wait_for_credit(
                            credit,
                            extra,
                            tx,
                            idle,
                            self.control.as_ref(),
                            self.timed.as_ref(),
                        ))
                    });
                    if let Some(control) = &self.control {
                        control.wait_ns.fetch_add(
                            began.elapsed().as_nanos().min(u64::MAX as u128) as u64,
                            Ordering::Relaxed,
                        );
                    }
                    waited?;
                }
            } else if !self.prefix.is_empty() {
                // A partial handoff tail must have room to complete its
                // chunk without waiting while it holds another reservation.
                credit.grow(CHUNK - held)?;
            } else {
                // The last byte before switching must not double the whole prefix.
                // Reserve its extra slot as soon as growth reaches the threshold.
                let rounded = needed
                    .max(4096)
                    .checked_next_power_of_two()
                    .unwrap_or(needed);
                let target = if rounded >= self.threshold {
                    self.threshold.saturating_add(1).max(needed)
                } else {
                    rounded
                };
                if credit.grow(target - held).is_err() {
                    credit.grow(needed - held)?;
                }
            }
            self.buf.reserve_exact(credit.bytes() - self.buf.len());
        }
        self.buf.extend_from_slice(data);
        Ok(())
    }

    fn attach_for_handoff(
        &mut self,
        signal: oneshot::Sender<Outcome>,
        timeouts: Timeouts,
        held: sparkles_runtime::ratelimit::Held,
        #[cfg(test)] probe: &super::algo::probe::Probe,
    ) {
        self.handoff = false;
        self.signal = Some(signal);
        self.timeouts = Some(timeouts);
        self.held = Some(held);
        #[cfg(test)]
        {
            if probe.producer.is_some() || probe.queued_producer.is_some() {
                self.threshold = 1;
            }
            self.producer_gate = probe.producer.clone();
            self.queued_producer_gate = probe.queued_producer.clone();
            if let Some(control) = &mut self.control {
                control.clock_advance_ns = probe.clock_advance_ns.clone();
            }
        }
    }

    fn switch_if_over_threshold(&mut self) -> io::Result<()> {
        if self.tx.is_none() && (!self.prefix.is_empty() || self.buf.len() > self.threshold) {
            if let Some(control) = &self.control {
                control.check()?;
            }
            self.switch()?;
        }
        Ok(())
    }

    #[cfg(test)]
    fn new(threshold: usize, signal: Option<oneshot::Sender<Outcome>>) -> Self {
        SwitchWriter {
            response: transfer::response_credit(),
            buf: Vec::new(),
            prefix: Vec::new(),
            threshold,
            signal,
            tx: None,
            deferred: false,
            handoff: false,
            control: None,
            commit_on_flush: false,
            timeouts: None,
            timed: None,
            held: None,
            ledger: RowLedger::new(),
            copied: 0,
            sent: 0,
            after_send: None,
            #[cfg(test)]
            producer_gate: None,
            #[cfg(test)]
            queued_producer_gate: None,
        }
    }

    /// The error of an earlier send that enqueued and then failed.
    #[inline]
    fn failed_send(&mut self) -> io::Result<()> {
        match self.after_send.take() {
            None => Ok(()),
            Some(e) => {
                let copy = io::Error::new(e.kind(), e.to_string());
                self.after_send = Some(e);
                Err(copy)
            }
        }
    }

    /// The chunk enqueued: its bytes and rows count. A check that then fails is kept for
    /// the next call, so that the write that sent the chunk still counts its bytes.
    fn enqueued(&mut self, len: usize, after: io::Result<()>) {
        self.sent += len as u64;
        self.ledger.handed_over(self.sent);
        if let Err(e) = after {
            self.after_send = Some(e);
        }
    }

    fn send_bytes(&mut self, chunk: Bytes) -> io::Result<()> {
        self.failed_send()?;
        let Some(tx) = &self.tx else {
            return Ok(());
        };
        if chunk.is_empty() {
            return Ok(());
        }
        let len = chunk.len();
        if self.control.is_none() && self.timed.is_none() {
            workers::stalled(|| tx.blocking_send(Ok(chunk))).map_err(|_| gone())?;
            self.enqueued(len, Ok(()));
            return Ok(());
        }
        let mut item = Ok(chunk);
        let stalled = Instant::now();
        let after = loop {
            if let Some(control) = &self.control {
                control.check()?;
            }
            if let Some(producer) = &self.timed {
                producer.check()?;
            }
            let sent = match &self.timed {
                Some(producer) => producer.try_send(tx, item)?,
                None => tx.try_send(item),
            };
            match sent {
                Ok(()) => break self.timed.as_ref().map_or(Ok(()), |p| p.check()),
                Err(mpsc::error::TrySendError::Closed(_)) => return Err(gone()),
                Err(mpsc::error::TrySendError::Full(returned)) => {
                    item = returned;
                    let began = Instant::now();
                    let poll = Duration::from_millis(10);
                    let wait = self
                        .control
                        .as_ref()
                        .filter(|c| c.scope != DeadlineScope::Query)
                        .and_then(|c| c.deadline)
                        .map_or(poll, |d| poll.min(d.saturating_duration_since(began)));
                    let capacity = workers::stalled(|| {
                        tokio::runtime::Handle::current()
                            .block_on(async { tokio::time::timeout(wait, tx.reserve()).await })
                    });
                    if let Some(control) = &self.control {
                        let ns = began.elapsed().as_nanos().min(u64::MAX as u128) as u64;
                        let _ =
                            control
                                .wait_ns
                                .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                                    Some(n.saturating_add(ns))
                                });
                    }
                    match capacity {
                        Ok(Ok(permit)) => {
                            if let Some(control) = &self.control {
                                control.check()?;
                            }
                            if let Some(producer) = &self.timed {
                                producer.permit_send(permit, item)?;
                                break producer.check();
                            }
                            permit.send(item);
                            break Ok(());
                        }
                        Ok(Err(_)) => return Err(gone()),
                        Err(_) => {
                            // The configured body timer supersedes the old request-
                            // coupled stall bound, including while this thread works.
                            if self.timed.is_none()
                                && self
                                    .control
                                    .as_ref()
                                    .and_then(|c| c.stall)
                                    .is_some_and(|s| stalled.elapsed() >= s)
                            {
                                return Err(io::Error::new(
                                    io::ErrorKind::TimedOut,
                                    "the client read nothing for longer than the query timeout",
                                ));
                            }
                        }
                    }
                }
            }
        };
        self.enqueued(len, after);
        Ok(())
    }

    fn send_chunk(&mut self) -> io::Result<()> {
        self.failed_send()?;
        if self.tx.is_none() || self.buf.is_empty() {
            return Ok(());
        }
        // The switch already drained the split prefix down to less than one chunk.
        // Subsequent writes fill the chunk a piece at a time, so the send covers the
        // entire copied buffer.
        debug_assert!(self.buf.len() <= CHUNK);
        let chunk = self.take_buffer();
        self.send_bytes(chunk)
    }
}

impl Write for SwitchWriter {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.failed_send()?;
        if let Some(control) = &self.control {
            // Serializers write a few bytes at a time, and reading the clock on each
            // write took a third of a streamed response's time. The deadline is
            // checked when the buffer crosses a 16 KiB mark and before each chunk is
            // sent. The cancellation flag is checked on every write.
            let end = self.buf.len().saturating_add(b.len());
            if end >> CONTROL_SHIFT != self.buf.len() >> CONTROL_SHIFT {
                control.check()?;
            } else {
                control.check_cancel()?;
            }
        }
        if let Some(producer) = &self.timed {
            producer.check()?;
        }
        if self.signal.is_none() && self.tx.is_none() {
            // A quick result is tried synchronously, but its row count says nothing
            // about literal size. Stop before allocating beyond the byte threshold;
            // the caller retries this immutable result through the bounded stream.
            // An in-place cursor trial keeps writing until its row/batch boundary and
            // then moves `self` onto the blocking pool.
            if !self.handoff && b.len() > self.threshold.saturating_sub(self.buf.len()) {
                self.deferred = true;
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "response requires streaming",
                ));
            }
            let width = if self.prefix.is_empty() {
                self.threshold.saturating_add(1)
            } else {
                CHUNK
            };
            let n = b.len().min(width - self.buf.len());
            self.append(&b[..n])?;
            if self.buf.len() == width {
                let chunk = self.take_buffer();
                self.prefix.push(chunk);
            }
            self.copied += n as u64;
            self.ledger.copied(self.copied);
            return Ok(n);
        }
        // A serializer may hand us one enormous literal/body. Consume only the
        // prefix needed to switch, or to fill a streamed chunk, rather than
        // copying that entire slice before applying backpressure. `write_all`
        // retries the rest through the ordinary Write contract.
        let room = if self.tx.is_some() {
            CHUNK - self.buf.len()
        } else {
            self.threshold
                .saturating_sub(self.buf.len())
                .saturating_add(1)
        };
        let n = b.len().min(room);
        self.append(&b[..n])?;
        self.copied += n as u64;
        self.ledger.copied(self.copied);
        if self.tx.is_none() && self.buf.len() > self.threshold {
            self.switch()?;
        } else if self.tx.is_some() && self.buf.len() >= CHUNK {
            self.send_chunk()?;
        }
        Ok(n)
    }

    /// A flush commits an explicitly streamed response that has not switched yet. Every
    /// other flush leaves the buffer to fill its chunk.
    fn flush(&mut self) -> io::Result<()> {
        self.failed_send()?;
        if self.commit_on_flush
            && self.tx.is_none()
            && self.signal.is_some()
            && !self.buf.is_empty()
        {
            if let Some(control) = &self.control {
                control.check()?;
            }
            self.switch()?;
        }
        Ok(())
    }
}

/// Serialize a body with `write` on a blocking thread, under the result-size `limit`.
/// `on_stream_end` runs when a *streamed* body ends (whole bodies are
/// reported by the caller). An error before the switch is returned as the response
/// error.
pub(super) async fn serialize_timed<F, D>(
    limit: Option<u64>,
    timeouts: Timeouts,
    write: F,
    on_end: D,
) -> ApiResult<Serialized>
where
    F: FnOnce(&mut LimitedWriter<SwitchWriter>) -> sparkles::Result<()> + Send + 'static,
    D: FnOnce(StreamEnd) + Send + 'static,
{
    serialize_inner_timed(
        STREAM_AFTER,
        false,
        limit,
        None,
        Some(timeouts),
        write,
        on_end,
    )
    .await
}

#[cfg(test)]
pub(super) async fn serialize_with<F, D>(
    threshold: usize,
    limit: Option<u64>,
    write: F,
    on_stream_end: D,
) -> ApiResult<Serialized>
where
    F: FnOnce(&mut LimitedWriter<SwitchWriter>) -> sparkles::Result<()> + Send + 'static,
    D: FnOnce(StreamEnd) + Send + 'static,
{
    serialize_inner(threshold, false, limit, None, write, on_stream_end).await
}

/// Serialize a cursor's body under `control`. With `early`, for a request that asked
/// for streaming, the response commits after [`FIRST_BYTES_AFTER`] bytes or at the
/// writer's first flush, which the cursor writers send after their first batch.
/// Otherwise it commits after [`STREAM_AFTER`] bytes, as an eager body does. A failure
/// after the commit aborts the transfer.
pub(super) async fn serialize_controlled<F, D>(
    limit: Option<u64>,
    control: StreamControl,
    early: bool,
    timeouts: Timeouts,
    write: F,
    on_end: D,
) -> ApiResult<Serialized>
where
    F: FnOnce(&mut LimitedWriter<SwitchWriter>) -> sparkles::Result<()> + Send + 'static,
    D: FnOnce(StreamEnd) + Send + 'static,
{
    let threshold = if early {
        FIRST_BYTES_AFTER
    } else {
        STREAM_AFTER
    };
    serialize_inner_timed(
        threshold,
        early,
        limit,
        Some(control),
        Some(timeouts),
        write,
        on_end,
    )
    .await
}

#[cfg(test)]
async fn serialize_inner<F, D>(
    threshold: usize,
    commit_on_flush: bool,
    limit: Option<u64>,
    control: Option<StreamControl>,
    write: F,
    on_end: D,
) -> ApiResult<Serialized>
where
    F: FnOnce(&mut LimitedWriter<SwitchWriter>) -> sparkles::Result<()> + Send + 'static,
    D: FnOnce(StreamEnd) + Send + 'static,
{
    serialize_inner_timed(
        threshold,
        commit_on_flush,
        limit,
        control,
        None,
        write,
        on_end,
    )
    .await
}

async fn serialize_inner_timed<F, D>(
    threshold: usize,
    commit_on_flush: bool,
    limit: Option<u64>,
    control: Option<StreamControl>,
    timeouts: Option<Timeouts>,
    write: F,
    on_stream_end: D,
) -> ApiResult<Serialized>
where
    F: FnOnce(&mut LimitedWriter<SwitchWriter>) -> sparkles::Result<()> + Send + 'static,
    D: FnOnce(StreamEnd) + Send + 'static,
{
    let (signal, outcome) = oneshot::channel();
    // A terminal failure does not need space in the already full data channel.
    let terminal: Arc<std::sync::Mutex<Option<io::Error>>> = Default::default();
    let body_terminal = terminal.clone();
    let span = tracing::Span::current();
    let held = sparkles_runtime::ratelimit::hold();
    #[cfg(test)]
    let probe = super::algo::probe::current();
    #[cfg(test)]
    let threshold = if probe.producer.is_some() || probe.queued_producer.is_some() {
        1
    } else {
        threshold
    };
    let t0 = Instant::now();
    let response = transfer::response_credit();
    workers::spawn(move || {
        sparkles_runtime::cpus::place_request();
        #[cfg(test)]
        let _completion = probe.producer.clone().map(super::algo::probe::Completion);
        #[cfg(test)]
        let _queued_completion = probe
            .queued_producer
            .clone()
            .map(super::algo::probe::Completion);
        #[cfg(test)]
        let _completion_only = probe.completion.clone().map(super::algo::probe::Completion);
        #[cfg(test)]
        let _after_write_completion = probe
            .after_write
            .clone()
            .map(super::algo::probe::Completion);
        // A local binding drops the permit before the test completion observer,
        // including unwinding. Ordinary builds keep the original capture/drop path.
        #[cfg(test)]
        #[allow(clippy::redundant_locals)]
        let held = held;
        // released before the body is handed over: this may be the request span's last
        // handle, and the span ends (and is exported) when that drops, which must come
        // before the client can see the response
        let span = span.entered();
        let sw = SwitchWriter {
            response,
            buf: Vec::new(),
            prefix: Vec::new(),
            threshold,
            signal: Some(signal),
            tx: None,
            deferred: false,
            handoff: false,
            control: control.clone(),
            commit_on_flush,
            timeouts,
            timed: None,
            held: Some(held),
            ledger: RowLedger::new(),
            copied: 0,
            sent: 0,
            after_send: None,
            #[cfg(test)]
            producer_gate: probe.producer,
            #[cfg(test)]
            queued_producer_gate: probe.queued_producer,
        };
        // disconnects are noticed through the channel, not a cancellation flag
        let mut w = LimitedWriter::new(sw, limit, None::<Arc<AtomicBool>>);
        let result = if control.is_some() || timeouts.is_some() {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| write(&mut w))).unwrap_or_else(
                |_| {
                    Err(Error::Io(io::Error::other(
                        "query producer stopped unexpectedly",
                    )))
                },
            )
        } else {
            write(&mut w)
        };
        #[cfg(test)]
        if let Some(gate) = &probe.after_write {
            gate.wait();
        }
        finish_producer(
            w,
            result,
            control.as_ref(),
            t0,
            &terminal,
            span,
            on_stream_end,
            #[cfg(test)]
            (
                _completion,
                _queued_completion,
                _completion_only,
                _after_write_completion,
            ),
        );
    });
    receive_outcome(outcome, body_terminal, t0).await
}

#[allow(clippy::too_many_arguments)]
fn finish_producer<D>(
    w: LimitedWriter<SwitchWriter>,
    result: sparkles::Result<()>,
    control: Option<&StreamControl>,
    t0: Instant,
    terminal: &Arc<std::sync::Mutex<Option<io::Error>>>,
    span: tracing::span::EnteredSpan,
    on_stream_end: D,
    #[cfg(test)] observers: impl Send + 'static,
) where
    D: FnOnce(StreamEnd) + Send + 'static,
{
    let result = result
        .map_err(|e| w.classify(e))
        .map_err(|e| match control {
            Some(c) => c.classify(e),
            None => e,
        });
    let w_written = w.written();
    let mut sw = w.into_inner();
    if let (Some(producer), Err(error)) = (&sw.timed, &result) {
        producer.record_error(error);
    }
    let result = match result {
        Ok(()) => sw
            .switch_whole_body()
            .and_then(|()| sw.send_chunk())
            .map_err(Error::from),
        Err(e) => {
            // A body stopped by the result-size budget sends what it buffered before
            // it aborts, so that the client receives every row the report counts,
            // which are the rows the size limit let through. Its writes already
            // waited for the reader, so this wait is one more chunk of the same kind,
            // under a cursor's deadline and stall bound. Any other failure ends the
            // body at once. The bytes reported leave out what was not sent.
            if matches!(e, Error::BudgetExceeded(_)) && sw.tx.is_some() {
                let _ = sw.send_chunk();
            }
            Err(e)
        }
    };
    let bytes = if sw.tx.is_some() { sw.sent } else { w_written };
    let result = result.map_err(|e| match control {
        Some(c) => c.classify(e),
        None => e,
    });
    let serialize_ms = t0.elapsed().as_secs_f64() * 1000.0;
    if let Some(mut producer) = sw.timed.take() {
        // the producer is installed before the handoff, which can fail
        let committed = sw.tx.is_some();
        drop(sw.tx.take());
        let joined = producer.finish_async(result);
        let rows = committed.then(|| sw.ledger.delivered()).flatten();
        let span = span.exit();
        drop(sw);
        // The response can sit unread after the entire result was queued.
        // Only the completion future, connection permit and timer remain.
        workers::release();
        tokio::spawn(async move {
            #[cfg(test)]
            let _observers = observers;
            let result = joined.await;
            let serialize_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let disconnected = producer.disconnected();
            producer.release_permit();
            // The completion task must re-enter the request span for the cursor's
            // phase and operator spans. Enter only after the last await.
            let span = span.entered();
            on_stream_end(StreamEnd {
                bytes,
                serialize_ms,
                error: result.err(),
                disconnected,
                rows,
                committed,
            });
            drop(span);
            producer.publish();
        });
        return;
    }
    // The export handler reports buffered responses itself, including their
    // row counts. Its completion callback only owns streamed responses.
    let report_whole = control.is_some_and(|c| c.scope != DeadlineScope::Stream);
    match (sw.tx.take(), result) {
        (None, Ok(())) => {
            let body = sw.take_buffer();
            if report_whole {
                // a whole body delivers every row it holds
                sw.ledger.handed_over(sw.copied);
                on_stream_end(StreamEnd {
                    bytes,
                    serialize_ms,
                    error: None,
                    disconnected: false,
                    rows: sw.ledger.delivered(),
                    committed: true,
                });
            }
            drop(span);
            // Completion may wake the handler immediately. Release the
            // producer's share before publishing the buffered result.
            drop(sw.held.take());
            if let Some(s) = sw.signal.take() {
                let _ = s.send(Outcome::Whole(body));
            }
        }
        (None, Err(e)) => {
            if report_whole {
                on_stream_end(StreamEnd {
                    bytes,
                    serialize_ms,
                    error: Some(copy_error(&e)),
                    disconnected: false,
                    // the response is an error status, and none of its rows was sent
                    rows: None,
                    committed: false,
                });
                drop(span);
                drop(sw.held.take());
                if let Some(s) = sw.signal.take() {
                    let _ = s.send(Outcome::Failed(e));
                }
                return;
            }
            drop(span);
            drop(sw.held.take());
            if let Some(s) = sw.signal.take() {
                let _ = s.send(Outcome::Failed(e));
            }
        }
        (Some(tx), result) => {
            let disconnected = tx.is_closed();
            let error = result.err();
            let abort = error
                .as_ref()
                .filter(|_| !disconnected)
                .map(|e| body_error(io::ErrorKind::Other, e));
            // reported before the client can see the end of the body
            on_stream_end(StreamEnd {
                bytes,
                serialize_ms,
                error,
                disconnected,
                rows: sw.ledger.delivered(),
                committed: true,
            });
            drop(span);
            if let Some(failure) = abort {
                // an error item aborts the response: the client sees a truncated
                // transfer rather than a complete-looking one
                if control.is_some() {
                    *terminal.lock().expect("terminal error lock") = Some(failure);
                } else {
                    let _ = tx.blocking_send(Err(failure));
                }
            }
            // Closing the sender publishes EOF. The next request must not
            // observe the completed producer's concurrency permit.
            drop(sw.held.take());
            drop(tx);
        }
    }
}

async fn receive_outcome(
    outcome: oneshot::Receiver<Outcome>,
    body_terminal: Arc<std::sync::Mutex<Option<io::Error>>>,
    t0: Instant,
) -> ApiResult<Serialized> {
    match outcome.await {
        Ok(Outcome::Whole(body)) => Ok(Serialized::Whole {
            body,
            serialize_ms: t0.elapsed().as_secs_f64() * 1000.0,
        }),
        Ok(Outcome::Stream(rx)) => Ok(Serialized::Streamed(axum::body::Body::from_stream(
            ChunkStream {
                receiver: rx,
                terminal: body_terminal,
                done: false,
            },
        ))),
        Ok(Outcome::Timed(receiver)) => {
            let abort = receiver.abort_handle();
            Ok(Serialized::Timed {
                body: axum::body::Body::from_stream(receiver),
                abort,
            })
        }
        Ok(Outcome::Failed(e)) => Err(ApiError::from(e)),
        Ok(Outcome::EarlyReturn) => unreachable!("early return handled by open_and_serialize"),
        Err(_) => Err(err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the serializer stopped unexpectedly",
        )),
    }
}

/// What the open closure of [`open_and_serialize_controlled`] produced inside the single
/// blocking producer task.
pub(super) struct Opened<M, S> {
    pub(super) meta: M,
    pub(super) control: StreamControl,
    pub(super) state: S,
}

/// Result returned to the async handler from [`open_and_serialize_controlled`].
pub(super) struct OpenedSerialized<M> {
    pub(super) meta: M,
    pub(super) serialized: ApiResult<Serialized>,
}

enum OpenSlot<M> {
    OpenErr(ApiError),
    Cursor(M),
}

/// Open a query execution and serialize its body in the same blocking-pool task
/// (item 534). Removes the return wake and second blocking-pool wake between opening
/// a cursor and writing its body.
pub(super) async fn open_and_serialize_controlled<M, S, O, W, D>(
    limit: Option<u64>,
    early: bool,
    timeouts: Timeouts,
    open: O,
    write: W,
    on_end: D,
) -> ApiResult<OpenedSerialized<M>>
where
    M: Send + 'static,
    S: Send + 'static,
    O: FnOnce() -> ApiResult<Opened<M, S>> + Send + 'static,
    W: FnOnce(S, &mut LimitedWriter<SwitchWriter>) -> sparkles::Result<()> + Send + 'static,
    D: FnOnce(StreamEnd) + Send + 'static,
{
    let (signal, outcome) = oneshot::channel();
    let terminal: Arc<std::sync::Mutex<Option<io::Error>>> = Default::default();
    let body_terminal = terminal.clone();
    let open_slot: Arc<parking_lot::Mutex<Option<OpenSlot<M>>>> = Default::default();
    let producer_slot = open_slot.clone();
    let span = tracing::Span::current();
    let held = sparkles_runtime::ratelimit::hold();
    #[cfg(test)]
    let probe = super::algo::probe::current();
    let base_threshold = if early {
        FIRST_BYTES_AFTER
    } else {
        STREAM_AFTER
    };
    #[cfg(test)]
    let threshold = if probe.producer.is_some() || probe.queued_producer.is_some() {
        1
    } else {
        base_threshold
    };
    #[cfg(not(test))]
    let threshold = base_threshold;
    let t0 = Instant::now();
    let response = transfer::response_credit();
    workers::spawn(move || {
        #[cfg(test)]
        let _blocking_completion = probe.blocking.clone().map(super::algo::probe::Completion);
        // Permit drops before the blocking test completion observer, including unwinding.
        #[cfg(test)]
        #[allow(clippy::redundant_locals)]
        let held = held;
        #[cfg(test)]
        if let Some(gate) = probe.blocking {
            gate.wait();
        }
        sparkles_runtime::cpus::place_request();
        let span = span.entered();
        let opened = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(open)) {
            Ok(res) => res,
            Err(p) => {
                let msg = p
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| p.downcast_ref::<String>().cloned())
                    .unwrap_or_default();
                Err(err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("the request panicked: {msg}"),
                ))
            }
        };
        let (control, state) = match opened {
            Err(open_err) => {
                *producer_slot.lock() = Some(OpenSlot::OpenErr(open_err));
                drop(span);
                drop(held);
                let _ = signal.send(Outcome::EarlyReturn);
                return;
            }
            Ok(Opened {
                meta,
                control,
                state,
            }) => {
                *producer_slot.lock() = Some(OpenSlot::Cursor(meta));
                (control, state)
            }
        };
        // Producer completion observers are installed only once this task actually becomes
        // the cursor producer; an eager return hands serialization to `serialize_timed`.
        #[cfg(test)]
        let _completion = probe.producer.clone().map(super::algo::probe::Completion);
        #[cfg(test)]
        let _queued_completion = probe
            .queued_producer
            .clone()
            .map(super::algo::probe::Completion);
        #[cfg(test)]
        let _completion_only = probe.completion.clone().map(super::algo::probe::Completion);
        #[cfg(test)]
        let _after_write_completion = probe
            .after_write
            .clone()
            .map(super::algo::probe::Completion);
        let sw = SwitchWriter {
            response,
            buf: Vec::new(),
            prefix: Vec::new(),
            threshold,
            signal: Some(signal),
            tx: None,
            deferred: false,
            handoff: false,
            control: Some(control.clone()),
            commit_on_flush: early,
            timeouts: Some(timeouts),
            timed: None,
            held: Some(held),
            ledger: RowLedger::new(),
            copied: 0,
            sent: 0,
            after_send: None,
            #[cfg(test)]
            producer_gate: probe.producer,
            #[cfg(test)]
            queued_producer_gate: probe.queued_producer,
        };
        let mut w = LimitedWriter::new(sw, limit, None::<Arc<AtomicBool>>);
        let write_t0 = Instant::now();
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| write(state, &mut w)))
                .unwrap_or_else(|_| {
                    Err(Error::Io(io::Error::other(
                        "query producer stopped unexpectedly",
                    )))
                });
        #[cfg(test)]
        if let Some(gate) = &probe.after_write {
            gate.wait();
        }
        finish_producer(
            w,
            result,
            Some(&control),
            write_t0,
            &terminal,
            span,
            on_end,
            #[cfg(test)]
            (
                _completion,
                _queued_completion,
                _completion_only,
                _after_write_completion,
            ),
        );
    });
    match outcome.await {
        Ok(Outcome::EarlyReturn) => match open_slot.lock().take().expect("early return payload") {
            OpenSlot::OpenErr(e) => Err(e),
            OpenSlot::Cursor(_) => unreachable!("cursor metadata with early return"),
        },
        other => {
            let Some(OpenSlot::Cursor(meta)) = open_slot.lock().take() else {
                return Err(err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "the serializer stopped unexpectedly",
                ));
            };
            let serialized = match other {
                Ok(Outcome::Whole(body)) => Ok(Serialized::Whole {
                    body,
                    serialize_ms: t0.elapsed().as_secs_f64() * 1000.0,
                }),
                Ok(Outcome::Stream(rx)) => Ok(Serialized::Streamed(axum::body::Body::from_stream(
                    ChunkStream {
                        receiver: rx,
                        terminal: body_terminal,
                        done: false,
                    },
                ))),
                Ok(Outcome::Timed(receiver)) => {
                    let abort = receiver.abort_handle();
                    Ok(Serialized::Timed {
                        body: axum::body::Body::from_stream(receiver),
                        abort,
                    })
                }
                Ok(Outcome::Failed(e)) => Err(ApiError::from(e)),
                Ok(Outcome::EarlyReturn) => unreachable!(),
                Err(_) => Err(err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "the serializer stopped unexpectedly",
                )),
            };
            Ok(OpenedSerialized { meta, serialized })
        }
    }
}

/// Continue streaming a cursor body that crossed its byte threshold during in-place
/// execution (item 534). Moves the already-buffered [`SwitchWriter`] onto a blocking task,
/// switches to streaming immediately when buffered bytes exceed the threshold, and drains
/// the remainder through `write`.
pub(super) async fn finish_handoff_controlled<F, D>(
    mut writer: LimitedWriter<SwitchWriter>,
    control: StreamControl,
    timeouts: Timeouts,
    began: Instant,
    write: F,
    on_end: D,
) -> ApiResult<Serialized>
where
    F: FnOnce(
            sparkles::Result<()>,
            &mut Option<LimitedWriter<SwitchWriter>>,
        ) -> sparkles::Result<()>
        + Send
        + 'static,
    D: FnOnce(StreamEnd) + Send + 'static,
{
    let (signal, outcome) = oneshot::channel();
    let terminal: Arc<std::sync::Mutex<Option<io::Error>>> = Default::default();
    let body_terminal = terminal.clone();
    let span = tracing::Span::current();
    let held = sparkles_runtime::ratelimit::hold();
    #[cfg(test)]
    let probe = super::algo::probe::current();
    let response = transfer::response_credit();
    workers::spawn(move || {
        sparkles_runtime::cpus::place_request();
        #[cfg(test)]
        let _completion = probe.producer.clone().map(super::algo::probe::Completion);
        #[cfg(test)]
        let _queued_completion = probe
            .queued_producer
            .clone()
            .map(super::algo::probe::Completion);
        #[cfg(test)]
        let _completion_only = probe.completion.clone().map(super::algo::probe::Completion);
        #[cfg(test)]
        let _after_write_completion = probe
            .after_write
            .clone()
            .map(super::algo::probe::Completion);
        let span = span.entered();
        // The credit already belongs to the serialized prefix.
        if writer.get_ref().response.is_none() {
            writer.get_mut().response = response;
        }
        writer.get_mut().attach_for_handoff(
            signal,
            timeouts,
            held,
            #[cfg(test)]
            &probe,
        );
        let mut writer_slot = Some(writer);
        let switched = writer_slot
            .as_mut()
            .expect("handoff writer installed")
            .get_mut()
            .switch_if_over_threshold()
            .map_err(|e| {
                let w = writer_slot.as_ref().expect("handoff writer installed");
                control.classify(w.classify(Error::from(e)))
            });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            write(switched, &mut writer_slot)
        }))
        .unwrap_or_else(|_| {
            Err(Error::Io(io::Error::other(
                "query producer stopped unexpectedly",
            )))
        });
        #[cfg(test)]
        if let Some(gate) = &probe.after_write {
            gate.wait();
        }
        let w = writer_slot.expect("handoff writer preserved across unwind");
        finish_producer(
            w,
            result,
            Some(&control),
            began,
            &terminal,
            span,
            on_end,
            #[cfg(test)]
            (
                _completion,
                _queued_completion,
                _completion_only,
                _after_write_completion,
            ),
        );
    });
    receive_outcome(outcome, body_terminal, began).await
}

/// Try a quick result on the current thread, buffering at most [`STREAM_AFTER`]
/// bytes. A larger result retries its repeatable serializer on the blocking pool,
/// where it can apply channel backpressure. Real errors retain their usual behavior.
#[cfg(test)]
#[cfg(test)]
pub(super) async fn serialize_quick<F, D>(
    limit: Option<u64>,
    write: F,
    on_stream_end: D,
) -> ApiResult<Serialized>
where
    F: Fn(&mut LimitedWriter<SwitchWriter>) -> sparkles::Result<()> + Send + 'static,
    D: FnOnce(StreamEnd) + Send + 'static,
{
    serialize_quick_inner(limit, None, write, on_stream_end).await
}

#[cfg(test)]
async fn serialize_quick_inner<F, D>(
    limit: Option<u64>,
    timeouts: Option<Timeouts>,
    write: F,
    on_stream_end: D,
) -> ApiResult<Serialized>
where
    F: Fn(&mut LimitedWriter<SwitchWriter>) -> sparkles::Result<()> + Send + 'static,
    D: FnOnce(StreamEnd) + Send + 'static,
{
    let t0 = Instant::now();
    if let Some(body) = try_serialize_now(STREAM_AFTER, limit, &write)? {
        Ok(body)
    } else {
        let trial_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let body = serialize_inner_timed(
            STREAM_AFTER,
            false,
            limit,
            None,
            timeouts,
            write,
            move |mut end| {
                end.serialize_ms += trial_ms;
                on_stream_end(end);
            },
        )
        .await?;
        Ok(match body {
            Serialized::Whole { body, serialize_ms } => Serialized::Whole {
                body,
                serialize_ms: trial_ms + serialize_ms,
            },
            body => body,
        })
    }
}

#[cfg(test)]
fn try_serialize_now<F>(
    threshold: usize,
    limit: Option<u64>,
    write: &F,
) -> ApiResult<Option<Serialized>>
where
    F: Fn(&mut LimitedWriter<SwitchWriter>) -> sparkles::Result<()>,
{
    let t0 = Instant::now();
    // No signal: reaching the threshold aborts this bounded trial.
    let sw = SwitchWriter {
        response: transfer::response_credit(),
        buf: Vec::new(),
        prefix: Vec::new(),
        threshold,
        signal: None,
        tx: None,
        deferred: false,
        handoff: false,
        control: None,
        commit_on_flush: false,
        timeouts: None,
        timed: None,
        held: None,
        ledger: RowLedger::new(),
        copied: 0,
        sent: 0,
        after_send: None,
        #[cfg(test)]
        producer_gate: None,
        #[cfg(test)]
        queued_producer_gate: None,
    };
    let mut w = LimitedWriter::new(sw, limit, None::<Arc<AtomicBool>>);
    let result = write(&mut w).map_err(|e| w.classify(e));
    if w.get_ref().deferred() {
        return Ok(None);
    }
    match result {
        Ok(()) => Ok(Some(Serialized::Whole {
            body: w.into_inner().into_whole_body(),
            serialize_ms: t0.elapsed().as_secs_f64() * 1000.0,
        })),
        Err(e) => Err(ApiError::from(e)),
    }
}

/// The receiving end of a [`SwitchWriter`] as a body stream. It keeps answering `None`
/// after the end, since the compression layer polls once more.
struct ChunkStream {
    receiver: mpsc::Receiver<Chunk>,
    terminal: Arc<std::sync::Mutex<Option<io::Error>>>,
    done: bool,
}

impl futures_util::Stream for ChunkStream {
    type Item = Chunk;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        if self.done {
            return std::task::Poll::Ready(None);
        }
        match self.receiver.poll_recv(cx) {
            std::task::Poll::Ready(None) => {
                self.done = true;
                let error = self.terminal.lock().expect("terminal error lock").take();
                std::task::Poll::Ready(error.map(Err))
            }
            result => result,
        }
    }
}

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "stream_timed_tests.rs"]
mod timed_tests;
