use super::{PostFailure, STDIO_EOF_DRAIN_TIMEOUT};
use parking_lot::Mutex;
use std::collections::HashSet;
use std::sync::Arc;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio::time::{Instant, timeout, timeout_at};
use tokio_util::sync::CancellationToken;

/// Counts both queued and active frames. Workers may each stage one additional frame.
const OUTPUT_SLOTS: usize = 12;
const OUTPUT_BYTES: usize = 32 << 20;

struct Frame {
    bytes: Vec<u8>,
    cancel: Option<CancellationToken>,
    disconnect: Option<CancellationToken>,
    deadline: Option<Instant>,
    written: Option<oneshot::Sender<Result<(), PostFailure>>>,
    _credit: OwnedSemaphorePermit,
    _rejection: Option<PendingRejection>,
}

#[derive(Default)]
struct Rejections(Mutex<HashSet<Arc<str>>>);

struct PendingRejection {
    key: Arc<str>,
    pending: Arc<Rejections>,
}

impl Drop for PendingRejection {
    fn drop(&mut self) {
        self.pending.0.lock().remove(&self.key);
    }
}

impl Frame {
    fn discard_reason(&self) -> Option<PostFailure> {
        if self
            .cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            Some(PostFailure::Cancelled)
        } else if self
            .disconnect
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            Some(PostFailure::DrainExpired)
        } else if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            Some(PostFailure::WatchAckExpired)
        } else {
            None
        }
    }
}

pub(super) struct Output {
    sender: mpsc::Sender<Frame>,
    credit: Arc<Semaphore>,
    pending_rejections: Arc<Rejections>,
    pub(super) failed: CancellationToken,
    finish: CancellationToken,
    done: CancellationToken,
}

pub(super) struct Writer {
    queue: mpsc::Receiver<Frame>,
    failed: CancellationToken,
    finish: CancellationToken,
    done: CancellationToken,
}

pub(super) fn channel() -> (Output, Writer) {
    // The receiver can additionally own the frame currently being written.
    let (sender, queue) = mpsc::channel(OUTPUT_SLOTS - 1);
    let failed = CancellationToken::new();
    let finish = CancellationToken::new();
    let done = CancellationToken::new();
    (
        Output {
            sender,
            credit: Arc::new(Semaphore::new(OUTPUT_BYTES)),
            pending_rejections: Arc::default(),
            failed: failed.clone(),
            finish: finish.clone(),
            done: done.clone(),
        },
        Writer {
            queue,
            failed,
            finish,
            done,
        },
    )
}

impl Output {
    pub(super) async fn enqueue(
        &self,
        bytes: Vec<u8>,
        cancel: &CancellationToken,
        disconnect: Option<&CancellationToken>,
        deadline: Option<Instant>,
    ) -> Result<oneshot::Receiver<Result<(), PostFailure>>, PostFailure> {
        let credit = self
            .credit
            .clone()
            .acquire_many_owned((bytes.capacity() + 1) as u32)
            .await
            .map_err(|_| PostFailure::OutputClosed)?;
        let (written, done) = oneshot::channel();
        self.sender
            .send(Frame {
                bytes,
                cancel: Some(cancel.clone()),
                disconnect: disconnect.cloned(),
                deadline,
                written: Some(written),
                _credit: credit,
                _rejection: None,
            })
            .await
            .map_err(|_| PostFailure::OutputClosed)?;
        Ok(done)
    }

    pub(super) fn has_rejection(&self, key: &str) -> bool {
        self.pending_rejections.0.lock().contains(key)
    }

    /// Intake can stage one rejection while it waits for the same queue and byte
    /// permits as other producers. One deadline covers both acquisitions.
    pub(super) async fn reject(&self, key: String, bytes: Vec<u8>) -> bool {
        let charge = (bytes.capacity() + key.len() + 1) as u32;
        let reservation = timeout(STDIO_EOF_DRAIN_TIMEOUT, async {
            let credit = self.credit.clone().acquire_many_owned(charge).await.ok()?;
            let slot = self.sender.reserve().await.ok()?;
            Some((slot, credit))
        });
        let (slot, credit) = tokio::select! {
            biased;
            () = self.failed.cancelled() => return false,
            result = reservation => match result {
                Ok(Some(reservation)) => reservation,
                _ => return false,
            }
        };
        let key = Arc::<str>::from(key);
        self.pending_rejections.0.lock().insert(key.clone());
        slot.send(Frame {
            bytes,
            cancel: None,
            disconnect: None,
            deadline: None,
            written: None,
            _credit: credit,
            _rejection: Some(PendingRejection {
                key,
                pending: self.pending_rejections.clone(),
            }),
        });
        true
    }

    pub(super) async fn finish(&self, deadline: Instant) -> bool {
        self.finish.cancel();
        if timeout_at(deadline, self.done.cancelled()).await.is_err() {
            self.failed.cancel();
            return false;
        }
        !self.failed.is_cancelled()
    }
}

impl Writer {
    #[cfg(test)]
    pub(super) fn queued(&self) -> usize {
        self.queue.len()
    }

    pub(super) async fn run<W: AsyncWrite + Unpin>(mut self, mut out: W) {
        let _done = self.done.drop_guard();
        loop {
            let frame = tokio::select! {
                biased;
                () = self.failed.cancelled() => return,
                () = self.finish.cancelled(), if !self.queue.is_closed() => {
                    self.queue.close();
                    continue;
                }
                frame = self.queue.recv() => frame,
            };
            let Some(frame) = frame else { return };
            if let Some(reason) = frame.discard_reason() {
                if let Some(sender) = frame.written {
                    let _ = sender.send(Err(reason));
                }
                continue;
            }
            // The writer owns a started line until it flushes or the transport closes.
            // A per-request cancellation can no longer interrupt the write.
            let written = tokio::select! {
                biased;
                () = self.failed.cancelled() => return,
                written = timeout(STDIO_EOF_DRAIN_TIMEOUT, async {
                    out.write_all(&frame.bytes).await?;
                    out.write_all(b"\n").await?;
                    out.flush().await
                }) => written,
            };
            if !matches!(written, Ok(Ok(()))) {
                tracing::warn!(target: "sparkles::mcp::bridge", ?written, "MCP bridge stdout failed");
                self.failed.cancel();
                return;
            }
            if let Some(sender) = frame.written {
                let _ = sender.send(Ok(()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, duplex};

    #[tokio::test(start_paused = true)]
    async fn rejections_are_bounded_by_count_and_allocated_bytes() {
        let (output, _writer) = channel();
        for id in 0..OUTPUT_SLOTS - 1 {
            assert!(output.reject(id.to_string(), vec![b'x']).await);
        }
        assert!(!output.reject("overflow".into(), vec![b'x']).await);
        assert!(!output.has_rejection("overflow"));

        let (output, _writer) = channel();
        let mut frame = Vec::with_capacity(OUTPUT_BYTES / 2);
        frame.push(b'x');
        assert!(output.reject("large".into(), frame).await);
        let mut frame = Vec::with_capacity(OUTPUT_BYTES / 2);
        frame.push(b'x');
        assert!(!output.reject("too many bytes".into(), frame).await);
        assert!(!output.has_rejection("too many bytes"));
    }

    #[tokio::test(start_paused = true)]
    async fn saturated_writer_closes_after_a_partial_line_with_input_still_open() {
        let (output, writer) = channel();
        let (sink, mut reader) = duplex(1);
        let writing = tokio::spawn(writer.run(sink));
        assert!(output.reject("first".into(), b"first".to_vec()).await);
        assert_eq!(reader.read_u8().await.unwrap(), b'f');
        for id in 0..OUTPUT_SLOTS - 1 {
            assert!(output.reject(id.to_string(), b"queued".to_vec()).await);
        }
        let start = Instant::now();
        assert!(!output.reject("last".into(), b"last".to_vec()).await);
        assert!(start.elapsed() <= STDIO_EOF_DRAIN_TIMEOUT + std::time::Duration::from_millis(1));
        writing.await.unwrap();
        assert!(output.failed.is_cancelled());
        let mut remainder = Vec::new();
        reader.read_to_end(&mut remainder).await.unwrap();
        assert!(b"irst".starts_with(&remainder), "{remainder:?}");
    }

    #[tokio::test]
    async fn cancelled_queued_frame_is_skipped_after_a_started_frame() {
        let (output, writer) = channel();
        let (sink, mut reader) = duplex(1);
        let writer = tokio::spawn(writer.run(sink));
        assert!(output.reject("first".into(), b"first".to_vec()).await);
        assert_eq!(reader.read_u8().await.unwrap(), b'f');
        assert!(output.has_rejection("first"));

        let cancelled = CancellationToken::new();
        let written = output
            .enqueue(b"discarded".to_vec(), &cancelled, None, None)
            .await
            .unwrap();
        cancelled.cancel();
        assert!(output.reject("last".into(), b"last".to_vec()).await);
        let mut bytes = [0; 10];
        reader.read_exact(&mut bytes).await.unwrap();
        assert_eq!(&bytes, b"irst\nlast\n");
        assert!(matches!(
            written.await.unwrap(),
            Err(PostFailure::Cancelled)
        ));
        assert!(
            output
                .finish(Instant::now() + STDIO_EOF_DRAIN_TIMEOUT)
                .await
        );
        assert!(!output.has_rejection("last"));
        writer.await.unwrap();
    }
}
