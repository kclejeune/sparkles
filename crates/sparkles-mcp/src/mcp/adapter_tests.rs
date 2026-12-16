use super::*;
use crate::mcp::STDIO_EOF_DRAIN_TIMEOUT;
use tokio::io::AsyncReadExt;

#[tokio::test]
async fn stdio_writer_bounds_pending_raw_errors_and_resumes_on_drain() {
    let (mut reader, writer_half) = tokio::io::duplex(64);
    let (handle, task) = StdioWriterHandle::spawn(writer_half);
    let mut guard = StdioWriterGuard {
        handle: handle.clone(),
        task: Some(task),
    };
    // Fill the duplex buffer with a blocking request response so raw errors queue up.
    let blocker_id = RequestId::Number(1);
    let blocker = axum::body::Bytes::from(vec![b'x'; 256]);
    let _ack = handle.enqueue_with_ack(
        1,
        Some(blocker_id.clone()),
        StdioWritePayload::Raw(blocker),
        None,
    );
    assert!(handle.has_in_flight_request(1, &blocker_id));

    let err_frame = axum::body::Bytes::from_static(
        b"{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32600,\"message\":\"Invalid request\"}}\n",
    );
    for _ in 0..MAX_PENDING_RAW_ERRORS {
        assert!(matches!(
            handle.try_enqueue_raw_error(1, err_frame.clone()),
            EnqueueRaw::Queued
        ));
    }
    // Next raw error must be refused with Full rather than growing StdioQueue unboundedly.
    assert!(matches!(
        handle.try_enqueue_raw_error(1, err_frame.clone()),
        EnqueueRaw::Full(_)
    ));

    // Draining stdout frees room so wait_for_raw_error_space wakes and admits more errors.
    let drain_task = tokio::spawn(async move {
        let mut out = Vec::new();
        let _ = reader.read_to_end(&mut out).await;
        out
    });
    assert!(handle.wait_for_raw_error_space(err_frame.len()).await);
    assert!(matches!(
        handle.try_enqueue_raw_error(1, err_frame),
        EnqueueRaw::Queued
    ));
    guard.drain(STDIO_EOF_DRAIN_TIMEOUT).await.unwrap();
    drop(guard);
    let output = drain_task.await.unwrap();
    let err_lines = String::from_utf8_lossy(&output).matches("-32600").count();
    assert_eq!(err_lines, MAX_PENDING_RAW_ERRORS + 1);
}

#[tokio::test]
async fn stdio_task_cancel_hook_retires_on_queued_cancel_or_reject_and_disarms_on_commit() {
    let (mut out_reader, out_writer) = tokio::io::duplex(64);
    let (handle, task) = StdioWriterHandle::spawn(out_writer);
    let mut guard = StdioWriterGuard {
        handle: handle.clone(),
        task: Some(task),
    };
    let (_in_writer, in_reader) = tokio::io::duplex(64);
    let mut transport = CreditedStdioTransport::new(
        1,
        Arc::new(tokio::sync::Mutex::new(BufReader::new(in_reader))),
        handle.clone(),
        30.0,
    );

    // Block stdout with a 256-byte frame so subsequent jobs queue in StdioQueue.
    let _blocker_ack = handle.enqueue_with_ack(
        1,
        Some(RequestId::Number(1)),
        StdioWritePayload::Raw(axum::body::Bytes::from(vec![b'x'; 256])),
        None,
    );

    // 1. Cancelling a queued task-creation reply behind a blocked line retires the task.
    let retired_queued = Arc::new(AtomicBool::new(false));
    let slot2 = ResponseSlot::open();
    let flag2 = retired_queued.clone();
    assert!(slot2.arm_cancel_hook(move || flag2.store(true, Ordering::SeqCst)));
    transport.pending.insert(RequestId::Number(2), slot2);
    let send2 = transport.send(ServerJsonRpcMessage::response(
        rmcp::model::ServerResult::empty(()),
        RequestId::Number(2),
    ));
    assert!(
        !retired_queued.load(Ordering::SeqCst),
        "armed retirement hook must survive transport.send() while queued"
    );
    handle.cancel_request(1, &RequestId::Number(2));
    assert!(
        retired_queued.load(Ordering::SeqCst),
        "cancelling queued task-creation response must fire retirement hook"
    );
    send2.await.unwrap();

    // 2. Committing a task-creation reply to stdout disarms retirement.
    let retired_committed = Arc::new(AtomicBool::new(false));
    let slot3 = ResponseSlot::open();
    let flag3 = retired_committed.clone();
    assert!(slot3.arm_cancel_hook(move || flag3.store(true, Ordering::SeqCst)));
    transport.pending.insert(RequestId::Number(3), slot3);
    let send3 = transport.send(ServerJsonRpcMessage::response(
        rmcp::model::ServerResult::empty(()),
        RequestId::Number(3),
    ));
    let drain_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        let _ = out_reader.read_to_end(&mut buf).await;
        buf
    });
    send3.await.unwrap();
    assert!(
        !retired_committed.load(Ordering::SeqCst),
        "committed task-creation reply must disarm retirement hook"
    );

    // 3. Rejecting an enqueue once the writer is draining/closed retires the task.
    guard.drain(STDIO_EOF_DRAIN_TIMEOUT).await.unwrap();
    drop(guard);
    let output = drain_task.await.unwrap();
    assert!(String::from_utf8_lossy(&output).contains("\"id\":3"));
    assert!(!retired_committed.load(Ordering::SeqCst));

    let retired_rejected = Arc::new(AtomicBool::new(false));
    let slot4 = ResponseSlot::open();
    let flag4 = retired_rejected.clone();
    assert!(slot4.arm_cancel_hook(move || flag4.store(true, Ordering::SeqCst)));
    transport.pending.insert(RequestId::Number(4), slot4);
    let send4 = transport.send(ServerJsonRpcMessage::response(
        rmcp::model::ServerResult::empty(()),
        RequestId::Number(4),
    ));
    assert!(
        retired_rejected.load(Ordering::SeqCst),
        "rejected enqueue on closed writer must fire retirement hook"
    );
    assert!(send4.await.is_err());
}

struct GatedNewlineState {
    hold_newline: bool,
    newline_blocked: bool,
    newline_waker: Option<std::task::Waker>,
    written: Vec<u8>,
}

struct GatedNewlineControl {
    state: Arc<parking_lot::Mutex<GatedNewlineState>>,
    blocked_notify: Arc<Notify>,
    committed_notify: Arc<Notify>,
}

impl GatedNewlineControl {
    async fn wait_newline_blocked(&self) {
        loop {
            let notified = self.blocked_notify.notified();
            tokio::pin!(notified);
            {
                let st = self.state.lock();
                if st.newline_blocked {
                    return;
                }
                notified.as_mut().enable();
            }
            notified.await;
        }
    }

    fn release_newline(&self) {
        let waker = {
            let mut st = self.state.lock();
            st.hold_newline = false;
            st.newline_blocked = false;
            st.newline_waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }

    async fn wait_newline_committed(&self) {
        loop {
            let notified = self.committed_notify.notified();
            tokio::pin!(notified);
            {
                let st = self.state.lock();
                if st.written.ends_with(b"\n") {
                    return;
                }
                notified.as_mut().enable();
            }
            notified.await;
        }
    }
}

struct GatedNewlineSink {
    state: Arc<parking_lot::Mutex<GatedNewlineState>>,
    blocked_notify: Arc<Notify>,
    committed_notify: Arc<Notify>,
}

impl AsyncWrite for GatedNewlineSink {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            if pos > 0 {
                self.state.lock().written.extend_from_slice(&buf[..pos]);
                return std::task::Poll::Ready(Ok(pos));
            }
            let mut st = self.state.lock();
            if st.hold_newline {
                st.newline_blocked = true;
                st.newline_waker = Some(cx.waker().clone());
                drop(st);
                self.blocked_notify.notify_waiters();
                return std::task::Poll::Pending;
            }
            st.written.push(b'\n');
            drop(st);
            self.committed_notify.notify_waiters();
            return std::task::Poll::Ready(Ok(1));
        }
        self.state.lock().written.extend_from_slice(buf);
        std::task::Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

#[tokio::test]
async fn stdio_holds_request_id_while_newline_blocked_and_allows_sequential_reuse() {
    let state = Arc::new(parking_lot::Mutex::new(GatedNewlineState {
        hold_newline: true,
        newline_blocked: false,
        newline_waker: None,
        written: Vec::new(),
    }));
    let blocked_notify = Arc::new(Notify::new());
    let committed_notify = Arc::new(Notify::new());
    let control = GatedNewlineControl {
        state: state.clone(),
        blocked_notify: blocked_notify.clone(),
        committed_notify: committed_notify.clone(),
    };
    let sink = GatedNewlineSink {
        state: state.clone(),
        blocked_notify,
        committed_notify,
    };
    let (handle, task) = StdioWriterHandle::spawn(sink);
    let mut guard = StdioWriterGuard {
        handle: handle.clone(),
        task: Some(task),
    };
    let (mut in_writer, in_reader) = tokio::io::duplex(4096);
    let mut transport = CreditedStdioTransport::new(
        1,
        Arc::new(tokio::sync::Mutex::new(BufReader::new(in_reader))),
        handle.clone(),
        30.0,
    );

    // Send response for id 1; the sink accepts the JSON body and holds `\n` pending.
    let send1 = transport.send(ServerJsonRpcMessage::response(
        rmcp::model::ServerResult::empty(()),
        RequestId::Number(1),
    ));
    control.wait_newline_blocked().await;
    assert!(
        handle.has_in_flight_request(1, &RequestId::Number(1)),
        "request ID must remain reserved while terminating newline is blocked"
    );

    // While `\n` is blocked, a duplicate id 1 must be rejected (-32600) so receive()
    // skips it and returns the next distinct request (id 2).
    in_writer
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n",
        )
        .await
        .unwrap();
    in_writer.flush().await.unwrap();
    let next_msg = tokio::time::timeout(std::time::Duration::from_secs(5), transport.receive())
        .await
        .unwrap()
        .expect("expected id 2 after rejecting duplicate id 1");
    match next_msg {
        ClientJsonRpcMessage::Request(req) => assert_eq!(req.id, RequestId::Number(2)),
        other => panic!("expected request id 2, got {other:?}"),
    }

    // Release `\n`: once the terminating byte is accepted, sequential reuse of id 1
    // must immediately be admitted without racing `q.active`.
    control.release_newline();
    control.wait_newline_committed().await;
    assert!(
        !handle.has_in_flight_request(1, &RequestId::Number(1)),
        "request ID must be released synchronously with terminating newline acceptance"
    );
    send1.await.unwrap();

    in_writer
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
        .await
        .unwrap();
    in_writer.flush().await.unwrap();
    let reused = tokio::time::timeout(std::time::Duration::from_secs(5), transport.receive())
        .await
        .unwrap()
        .expect("sequential reuse of id 1 after complete line must be accepted");
    match reused {
        ClientJsonRpcMessage::Request(req) => assert_eq!(req.id, RequestId::Number(1)),
        other => panic!("expected reused request id 1, got {other:?}"),
    }

    guard.drain(STDIO_EOF_DRAIN_TIMEOUT).await.unwrap();
    drop(guard);
    let written = String::from_utf8(state.lock().written.clone()).unwrap();
    let lines: Vec<Value> = written
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        lines.len(),
        2,
        "expected response 1 + -32600 error: {lines:?}"
    );
    assert_eq!(lines[0]["id"], 1);
    assert!(lines[0].get("result").is_some());
    assert_eq!(lines[1]["id"], 1);
    assert_eq!(lines[1]["error"]["code"], -32600);
}

#[tokio::test]
async fn stdio_idle_writer_drains_promptly_on_eof() {
    let start = Instant::now();
    for i in 0..50usize {
        let (mut reader, writer_half) = tokio::io::duplex(256);
        let (handle, task) = StdioWriterHandle::spawn(writer_half);
        let mut guard = StdioWriterGuard {
            handle: handle.clone(),
            task: Some(task),
        };
        if i % 2 == 1 {
            let ack = handle.enqueue_with_ack(
                1,
                None,
                StdioWritePayload::Raw(axum::body::Bytes::from_static(b"{}\n")),
                None,
            );
            ack.await.unwrap().unwrap();
            let mut buf = [0u8; 3];
            reader.read_exact(&mut buf).await.unwrap();
        } else {
            tokio::task::yield_now().await;
        }
        guard.drain(STDIO_EOF_DRAIN_TIMEOUT).await.unwrap();
        assert!(
            guard.task.is_none(),
            "idle writer must exit on begin_drain instead of hitting 5s timeout (iter {i})"
        );
        drop(guard);
    }
    assert!(
        start.elapsed() < std::time::Duration::from_secs(2),
        "50 idle EOF drains took {:?} (expected << 5s timeout)",
        start.elapsed()
    );
}

enum FlushDisposition {
    Hold,
    Deliver,
    FailBrokenPipe,
}

struct StagedDeliveryState {
    buffered: Vec<u8>,
    delivered: Vec<u8>,
    disposition: FlushDisposition,
    flush_waiting: bool,
    flush_waker: Option<std::task::Waker>,
}

struct StagedDeliveryControl {
    state: Arc<parking_lot::Mutex<StagedDeliveryState>>,
    flush_waiting_notify: Arc<Notify>,
    delivered_notify: Arc<Notify>,
}

impl StagedDeliveryControl {
    async fn wait_flush_blocked(&self) {
        loop {
            let notified = self.flush_waiting_notify.notified();
            tokio::pin!(notified);
            {
                let st = self.state.lock();
                if st.flush_waiting {
                    return;
                }
                notified.as_mut().enable();
            }
            notified.await;
        }
    }

    fn set_disposition(&self, disposition: FlushDisposition) {
        let waker = {
            let mut st = self.state.lock();
            st.disposition = disposition;
            st.flush_waiting = false;
            st.flush_waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }

    async fn wait_delivered_newline(&self) {
        loop {
            let notified = self.delivered_notify.notified();
            tokio::pin!(notified);
            {
                let st = self.state.lock();
                if st.delivered.ends_with(b"\n") {
                    return;
                }
                notified.as_mut().enable();
            }
            notified.await;
        }
    }
}

/// Sink that accepts writes immediately into an internal buffer (`poll_write` returns
/// `Ready(Ok(n))`) and separately controls delivery and error reporting in `poll_flush`.
struct StagedDeliverySink {
    state: Arc<parking_lot::Mutex<StagedDeliveryState>>,
    flush_waiting_notify: Arc<Notify>,
    delivered_notify: Arc<Notify>,
}

impl AsyncWrite for StagedDeliverySink {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        self.state.lock().buffered.extend_from_slice(buf);
        std::task::Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let mut st = self.state.lock();
        if st.buffered.is_empty() {
            return std::task::Poll::Ready(Ok(()));
        }
        match st.disposition {
            FlushDisposition::Hold => {
                st.flush_waiting = true;
                st.flush_waker = Some(cx.waker().clone());
                drop(st);
                self.flush_waiting_notify.notify_waiters();
                std::task::Poll::Pending
            }
            FlushDisposition::Deliver => {
                let pending = std::mem::take(&mut st.buffered);
                st.delivered.extend_from_slice(&pending);
                st.flush_waiting = false;
                drop(st);
                self.delivered_notify.notify_waiters();
                std::task::Poll::Ready(Ok(()))
            }
            FlushDisposition::FailBrokenPipe => {
                st.buffered.clear();
                st.flush_waiting = false;
                std::task::Poll::Ready(Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "simulated broken pipe on flush",
                )))
            }
        }
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

#[tokio::test]
async fn stdio_staged_flush_retains_id_and_retires_task_on_flush_error() {
    // Subcase 1: `poll_write(\n)` succeeds into buffer while `poll_flush` holds delivery.
    // Request ID must remain reserved and task retirement hook must remain armed until
    // `poll_flush` commits delivery, then immediately allow sequential reuse.
    let state = Arc::new(parking_lot::Mutex::new(StagedDeliveryState {
        buffered: Vec::new(),
        delivered: Vec::new(),
        disposition: FlushDisposition::Hold,
        flush_waiting: false,
        flush_waker: None,
    }));
    let flush_waiting_notify = Arc::new(Notify::new());
    let delivered_notify = Arc::new(Notify::new());
    let control = StagedDeliveryControl {
        state: state.clone(),
        flush_waiting_notify: flush_waiting_notify.clone(),
        delivered_notify: delivered_notify.clone(),
    };
    let sink = StagedDeliverySink {
        state: state.clone(),
        flush_waiting_notify,
        delivered_notify,
    };
    let (handle, task) = StdioWriterHandle::spawn(sink);
    let mut guard = StdioWriterGuard {
        handle: handle.clone(),
        task: Some(task),
    };
    let (mut in_writer, in_reader) = tokio::io::duplex(4096);
    let mut transport = CreditedStdioTransport::new(
        1,
        Arc::new(tokio::sync::Mutex::new(BufReader::new(in_reader))),
        handle.clone(),
        30.0,
    );

    let retired_ok = Arc::new(AtomicBool::new(false));
    let slot1 = ResponseSlot::open();
    let flag1 = retired_ok.clone();
    assert!(slot1.arm_cancel_hook(move || flag1.store(true, Ordering::SeqCst)));
    transport.pending.insert(RequestId::Number(1), slot1);

    let send1 = transport.send(ServerJsonRpcMessage::response(
        rmcp::model::ServerResult::empty(()),
        RequestId::Number(1),
    ));
    control.wait_flush_blocked().await;
    assert!(
        state.lock().buffered.ends_with(b"\n"),
        "newline must already be buffered via poll_write while flush is pending"
    );
    assert!(
        handle.has_in_flight_request(1, &RequestId::Number(1)),
        "request ID must stay reserved while poll_flush has not confirmed delivery"
    );
    assert!(
        !retired_ok.load(Ordering::SeqCst),
        "task hook must stay armed (not yet fired) while flush is pending"
    );

    // Duplicate id 1 arriving while flush is pending must be rejected (-32600), so
    // receive() skips it and delivers distinct id 2.
    in_writer
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n",
        )
        .await
        .unwrap();
    in_writer.flush().await.unwrap();
    let next = tokio::time::timeout(std::time::Duration::from_secs(5), transport.receive())
        .await
        .unwrap()
        .expect("expected id 2 after rejecting duplicate id 1 during pending flush");
    match next {
        ClientJsonRpcMessage::Request(req) => assert_eq!(req.id, RequestId::Number(2)),
        other => panic!("expected request id 2, got {other:?}"),
    }

    // Confirm flush delivery: ID releases synchronously and task hook disarms cleanly.
    control.set_disposition(FlushDisposition::Deliver);
    control.wait_delivered_newline().await;
    assert!(
        !handle.has_in_flight_request(1, &RequestId::Number(1)),
        "request ID must release atomically with flush delivery"
    );
    send1.await.unwrap();
    assert!(
        !retired_ok.load(Ordering::SeqCst),
        "committed flush must disarm task retirement hook"
    );

    // Immediate sequential reuse of id 1 must succeed.
    in_writer
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
        .await
        .unwrap();
    in_writer.flush().await.unwrap();
    let reused = tokio::time::timeout(std::time::Duration::from_secs(5), transport.receive())
        .await
        .unwrap()
        .expect("sequential reuse of id 1 after confirmed flush must be accepted");
    match reused {
        ClientJsonRpcMessage::Request(req) => assert_eq!(req.id, RequestId::Number(1)),
        other => panic!("expected reused request id 1, got {other:?}"),
    }

    // Subcase 2: Task-creation reply accepted by `poll_write(\n)` fails during `poll_flush`
    // (BrokenPipe) -> retirement hook MUST still be armed and fire!
    control.set_disposition(FlushDisposition::Hold);
    let retired_fail = Arc::new(AtomicBool::new(false));
    let slot3 = ResponseSlot::open();
    let flag3 = retired_fail.clone();
    assert!(slot3.arm_cancel_hook(move || flag3.store(true, Ordering::SeqCst)));
    transport.pending.insert(RequestId::Number(3), slot3);

    let send3 = transport.send(ServerJsonRpcMessage::response(
        rmcp::model::ServerResult::empty(()),
        RequestId::Number(3),
    ));
    control.wait_flush_blocked().await;
    assert!(
        !retired_fail.load(Ordering::SeqCst),
        "hook must not fire before flush fails"
    );
    control.set_disposition(FlushDisposition::FailBrokenPipe);
    let err = send3
        .await
        .expect_err("broken-pipe flush must report error to send()");
    assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);
    assert!(
        retired_fail.load(Ordering::SeqCst),
        "failed flush of task-creation reply must fire armed retirement hook"
    );

    let error = guard.drain(STDIO_EOF_DRAIN_TIMEOUT).await.unwrap_err();
    assert!(error.to_string().contains("unknown"), "{error}");
    drop(guard);
    let delivered = String::from_utf8(state.lock().delivered.clone()).unwrap();
    let lines: Vec<Value> = delivered
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(
        lines
            .iter()
            .any(|v| v["id"] == 1 && v.get("result").is_some()),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|v| v["id"] == 1 && v["error"]["code"] == -32600),
        "{lines:?}"
    );
}

#[cfg(unix)]
fn make_test_pipe() -> (std::os::fd::OwnedFd, std::os::fd::OwnedFd) {
    use std::os::fd::FromRawFd;
    let mut fds = [0; 2];
    // SAFETY: `fds` provides two writable `c_int` slots for `pipe(2)`.
    let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
    assert_eq!(rc, 0);
    // SAFETY: `pipe(2)` succeeded and returned two newly opened owned descriptors.
    unsafe {
        (
            std::os::fd::OwnedFd::from_raw_fd(fds[0]),
            std::os::fd::OwnedFd::from_raw_fd(fds[1]),
        )
    }
}

#[cfg(unix)]
fn try_shrink_test_pipe(pipe_w: std::os::fd::RawFd) {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `pipe_w` is an open pipe fd and `F_SETPIPE_SZ` takes a `c_int` byte size.
        let _ = unsafe { libc::fcntl(pipe_w, libc::F_SETPIPE_SZ, 4096) };
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pipe_w;
    }
}

#[cfg(unix)]
fn probe_pipe_writable_threshold() -> usize {
    use std::os::fd::AsRawFd;
    let (_pr, pw) = make_test_pipe();
    try_shrink_test_pipe(pw.as_raw_fd());
    // SAFETY: `pw` is an open owned descriptor for `fcntl(2)`.
    let fl = unsafe { libc::fcntl(pw.as_raw_fd(), libc::F_GETFL) };
    assert!(fl >= 0);
    // SAFETY: `pw` is an open owned descriptor and `F_SETFL` takes a status flag mask.
    let rc = unsafe { libc::fcntl(pw.as_raw_fd(), libc::F_SETFL, fl | libc::O_NONBLOCK) };
    assert_eq!(rc, 0);
    let chunk_size = libc::PIPE_BUF.clamp(1, 4096);
    let chunk = vec![b'p'; chunk_size];
    let mut total = 0usize;
    loop {
        let mut pfd = libc::pollfd {
            fd: pw.as_raw_fd(),
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: `pfd` is a valid initialized `pollfd` array of length 1.
        let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
        assert!(rc >= 0);
        if rc == 0 || (pfd.revents & libc::POLLOUT) == 0 {
            break;
        }
        // SAFETY: `chunk` points to `chunk.len()` readable bytes for `write(2)` on live fd `pw`.
        let n = unsafe { libc::write(pw.as_raw_fd(), chunk.as_ptr().cast(), chunk.len()) };
        if n > 0 {
            total += n as usize;
            assert!(total <= 16 << 20, "probe pipe exceeded 16 MiB bound");
        } else {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock, "{err}");
            break;
        }
    }
    assert!(total > 0, "probe pipe reported zero writable threshold");
    total
}

#[cfg(unix)]
fn configure_test_pipe_cap(pipe_w: std::os::fd::RawFd) -> usize {
    try_shrink_test_pipe(pipe_w);
    probe_pipe_writable_threshold()
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn stdio_pollable_fd_writer_syncs_pipe_newline_and_retires_on_epipe() {
    use std::io::{BufRead, Read};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    // Subcase 1: On a real OS pipe measured dynamically with the writer's exact
    // `poll(POLLOUT)` + `PIPE_BUF.clamp(1, 4096)` write sequence, a `(pipe_cap + 1)`-byte
    // NDJSON line fills the pipe with its `pipe_cap`-byte body so the terminating `\n`
    // itself blocks on `poll(POLLOUT)`. Verify duplicate ID rejection while blocked,
    // then immediate sequential reuse after reading `\n` without awaiting `ack`/`send()`.
    let (pipe_r, pipe_w) = make_test_pipe();
    let pipe_cap = configure_test_pipe_cap(pipe_w.as_raw_fd());

    let writer_fd = unix_stdout::PollableFdWriter::from_owned_fd(pipe_w).unwrap();
    assert!(
        !writer_fd.supports_sync_commit(),
        "Unix pipes must stay offloaded outside queue.lock()"
    );
    let (handle, task) = StdioWriterHandle::spawn_sink(writer_fd);
    let mut guard = StdioWriterGuard {
        handle: handle.clone(),
        task: Some(task),
    };
    let (mut in_writer, in_reader) = tokio::io::duplex(4096);
    let mut transport = CreditedStdioTransport::new(
        1,
        Arc::new(tokio::sync::Mutex::new(BufReader::new(in_reader))),
        handle.clone(),
        30.0,
    );

    // Build an exact `(pipe_cap + 1)`-byte NDJSON frame so `body` fills the OS pipe
    // completely and the single trailing `\n` blocks on `POLLOUT`.
    let prefix = "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"pad\":\"";
    let suffix = "\"}}\n";
    let pad_len = (pipe_cap + 1)
        .checked_sub(prefix.len() + suffix.len())
        .expect("pipe_cap fits JSON envelope");
    let mut exact_frame = String::with_capacity(pipe_cap + 1);
    exact_frame.push_str(prefix);
    for _ in 0..pad_len {
        exact_frame.push('a');
    }
    exact_frame.push_str(suffix);
    assert_eq!(exact_frame.len(), pipe_cap + 1);

    let retired_ok = Arc::new(AtomicBool::new(false));
    let slot1 = ResponseSlot::open();
    let flag1 = retired_ok.clone();
    assert!(slot1.arm_cancel_hook(move || flag1.store(true, Ordering::SeqCst)));
    let (_, hook1) = slot1.take_with_cancel_hook();
    let ack1 = handle.enqueue_with_ack(
        1,
        Some(RequestId::Number(1)),
        StdioWritePayload::Raw(axum::body::Bytes::from(exact_frame.into_bytes())),
        hook1,
    );

    // Wait until the OS pipe holds all `pipe_cap` body bytes while `\n` is blocked.
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let mut readable: libc::c_int = 0;
        // SAFETY: `pipe_r` is an open pipe fd and `&mut readable` is writable `c_int` storage for `FIONREAD`.
        let rc = unsafe { libc::ioctl(pipe_r.as_raw_fd(), libc::FIONREAD, &mut readable) };
        if rc == 0 && (readable as usize) == pipe_cap {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "OS pipe did not fill to {pipe_cap} bytes (readable={readable})"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    // Give the writer task a turn to hit `poll(POLLOUT) == 0` on `\n`, and verify
    // `\n` itself has not entered the pipe.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let mut readable_check: libc::c_int = 0;
    // SAFETY: `pipe_r` is an open pipe fd and `&mut readable_check` is writable `c_int` storage for `FIONREAD`.
    let rc = unsafe { libc::ioctl(pipe_r.as_raw_fd(), libc::FIONREAD, &mut readable_check) };
    assert_eq!(rc, 0);
    assert_eq!(
        readable_check as usize, pipe_cap,
        "terminating newline must still be blocked outside the full OS pipe"
    );
    assert!(
        handle.has_in_flight_request(1, &RequestId::Number(1)),
        "request ID must stay reserved while terminating newline blocks on full OS pipe"
    );

    // Duplicate id 1 while `\n` is blocked on the real OS pipe must be rejected (-32600).
    in_writer
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n",
        )
        .await
        .unwrap();
    in_writer.flush().await.unwrap();
    let next = tokio::time::timeout(std::time::Duration::from_secs(5), transport.receive())
        .await
        .unwrap()
        .expect("expected id 2 after rejecting duplicate id 1 on full OS pipe");
    match next {
        ClientJsonRpcMessage::Request(req) => assert_eq!(req.id, RequestId::Number(2)),
        other => panic!("expected request id 2, got {other:?}"),
    }

    // Drain the first line (including `\n`) from the OS pipe on a blocking reader and
    // immediately reuse id 1 across 20 back-to-back iterations without awaiting `ack`.
    let mut pipe_reader = std::io::BufReader::new(std::fs::File::from(pipe_r));
    let (line_tx, mut line_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let reader_thread = std::thread::spawn(move || {
        let mut line = String::new();
        loop {
            line.clear();
            match pipe_reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if line_tx.send(line.clone()).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let first_line = tokio::time::timeout(std::time::Duration::from_secs(5), line_rx.recv())
        .await
        .unwrap()
        .expect("first line from OS pipe");
    let first_v: Value = serde_json::from_str(&first_line).unwrap();
    assert_eq!(first_v["id"], 1);
    // Immediate reuse before awaiting `ack1` must succeed on offloaded Unix pipes too.
    in_writer
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
        .await
        .unwrap();
    in_writer.flush().await.unwrap();
    let reused = tokio::time::timeout(std::time::Duration::from_secs(5), transport.receive())
        .await
        .unwrap()
        .expect("immediate reuse of id 1 after reading newline from OS pipe");
    match reused {
        ClientJsonRpcMessage::Request(req) => assert_eq!(req.id, RequestId::Number(1)),
        other => panic!("expected reused id 1, got {other:?}"),
    }
    ack1.await.unwrap().unwrap();
    assert!(!retired_ok.load(Ordering::SeqCst));

    // Drain the queued duplicate -32600 error line for id 1.
    let err_line = tokio::time::timeout(std::time::Duration::from_secs(5), line_rx.recv())
        .await
        .unwrap()
        .expect("duplicate error line");
    let err_v: Value = serde_json::from_str(&err_line).unwrap();
    assert_eq!(err_v["id"], 1);
    assert_eq!(err_v["error"]["code"], -32600);

    for round in 0..20usize {
        let send_fut = transport.send(ServerJsonRpcMessage::response(
            rmcp::model::ServerResult::empty(()),
            RequestId::Number(1),
        ));
        let line = tokio::time::timeout(std::time::Duration::from_secs(5), line_rx.recv())
            .await
            .unwrap()
            .expect("sequential response line");
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["id"], 1, "round {round}: {v}");
        assert!(v.get("result").is_some(), "round {round}: {v}");

        in_writer
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
            .await
            .unwrap();
        in_writer.flush().await.unwrap();
        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), transport.receive())
            .await
            .unwrap()
            .expect("sequential reuse must not trigger late-release duplicate error");
        match msg {
            ClientJsonRpcMessage::Request(req) => assert_eq!(req.id, RequestId::Number(1)),
            other => panic!("round {round}: expected id 1, got {other:?}"),
        }
        send_fut.await.unwrap();
    }

    guard.drain(STDIO_EOF_DRAIN_TIMEOUT).await.unwrap();
    drop(guard);
    let _ = reader_thread.join();

    // Subcase 2: Broken pipe while terminating `\n` of a task-creation reply is blocked
    // on a real OS pipe must report EPIPE on `\n` itself and fire the retirement hook.
    let (epipe_r, epipe_w) = make_test_pipe();
    let epipe_cap = configure_test_pipe_cap(epipe_w.as_raw_fd());

    let epipe_writer = unix_stdout::PollableFdWriter::from_owned_fd(epipe_w).unwrap();
    let (epipe_handle, epipe_task) = StdioWriterHandle::spawn_sink(epipe_writer);
    let epipe_guard = StdioWriterGuard {
        handle: epipe_handle.clone(),
        task: Some(epipe_task),
    };
    let mut task_frame = vec![b'x'; epipe_cap];
    task_frame.push(b'\n');

    let retired_epipe = Arc::new(AtomicBool::new(false));
    let slot_epipe = ResponseSlot::open();
    let flag_epipe = retired_epipe.clone();
    assert!(slot_epipe.arm_cancel_hook(move || flag_epipe.store(true, Ordering::SeqCst)));
    let (_, hook_epipe) = slot_epipe.take_with_cancel_hook();
    let ack_epipe = epipe_handle.enqueue_with_ack(
        1,
        Some(RequestId::Number(99)),
        StdioWritePayload::Raw(axum::body::Bytes::from(task_frame)),
        hook_epipe,
    );

    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let mut readable: libc::c_int = 0;
        // SAFETY: `epipe_r` is an open pipe fd and `&mut readable` is writable `c_int` storage for `FIONREAD`.
        let rc = unsafe { libc::ioctl(epipe_r.as_raw_fd(), libc::FIONREAD, &mut readable) };
        if rc == 0 && (readable as usize) == epipe_cap {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "epipe OS pipe did not fill to {epipe_cap} bytes (readable={readable})"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let mut epipe_readable: libc::c_int = 0;
    // SAFETY: `epipe_r` is an open pipe fd and `&mut epipe_readable` is writable `c_int` storage for `FIONREAD`.
    let rc = unsafe { libc::ioctl(epipe_r.as_raw_fd(), libc::FIONREAD, &mut epipe_readable) };
    assert_eq!(rc, 0);
    assert_eq!(
        epipe_readable as usize, epipe_cap,
        "all body bytes must be buffered while only the terminating newline is blocked"
    );
    assert!(epipe_handle.has_in_flight_request(1, &RequestId::Number(99)));
    assert!(!retired_epipe.load(Ordering::SeqCst));

    // Close the read end before `\n` is delivered: writer must see EPIPE on `\n` and
    // fire the armed task retirement hook.
    let mut _drain_none = [0u8; 0];
    let _ = std::fs::File::from(epipe_r).read(&mut _drain_none);
    let err = tokio::time::timeout(std::time::Duration::from_secs(5), ack_epipe)
        .await
        .unwrap()
        .unwrap()
        .expect_err("closed OS pipe must fail terminating newline write");
    assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);
    assert!(
        retired_epipe.load(Ordering::SeqCst),
        "EPIPE on terminating newline of task-creation reply must fire retirement hook"
    );
    drop(epipe_guard);

    // Subcase 3: Unix stream socket (`MSG_DONTWAIT`) supports synchronized newline
    // commit on every Unix platform (including macOS), so immediate sequential ID reuse
    // without awaiting `send()` never races `q.active`.
    let mut sv = [0; 2];
    // SAFETY: `sv` provides two writable `c_int` slots for `socketpair(2)`.
    let rc = unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, sv.as_mut_ptr()) };
    assert_eq!(rc, 0);
    // SAFETY: `socketpair(2)` succeeded and returned two newly opened owned descriptors.
    let (sock_r, sock_w) = unsafe { (OwnedFd::from_raw_fd(sv[0]), OwnedFd::from_raw_fd(sv[1])) };
    let sock_writer = unix_stdout::PollableFdWriter::from_owned_fd(sock_w).unwrap();
    assert!(sock_writer.supports_sync_commit());
    let (sock_handle, sock_task) = StdioWriterHandle::spawn_sink(sock_writer);
    let mut sock_guard = StdioWriterGuard {
        handle: sock_handle.clone(),
        task: Some(sock_task),
    };
    let (mut sock_in_w, sock_in_r) = tokio::io::duplex(4096);
    let mut sock_transport = CreditedStdioTransport::new(
        1,
        Arc::new(tokio::sync::Mutex::new(BufReader::new(sock_in_r))),
        sock_handle.clone(),
        30.0,
    );
    let mut sock_reader = std::io::BufReader::new(std::fs::File::from(sock_r));
    let (sline_tx, mut sline_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let sock_reader_thread = std::thread::spawn(move || {
        let mut line = String::new();
        loop {
            line.clear();
            match sock_reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if sline_tx.send(line.clone()).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    for round in 0..20usize {
        let send_fut = sock_transport.send(ServerJsonRpcMessage::response(
            rmcp::model::ServerResult::empty(()),
            RequestId::Number(7),
        ));
        let line = tokio::time::timeout(std::time::Duration::from_secs(5), sline_rx.recv())
            .await
            .unwrap()
            .expect("socket response line");
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["id"], 7, "socket round {round}: {v}");
        sock_in_w
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"ping\"}\n")
            .await
            .unwrap();
        sock_in_w.flush().await.unwrap();
        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), sock_transport.receive())
            .await
            .unwrap()
            .expect("immediate reuse on Unix socket must not race q.active");
        match msg {
            ClientJsonRpcMessage::Request(req) => assert_eq!(req.id, RequestId::Number(7)),
            other => panic!("socket round {round}: expected id 7, got {other:?}"),
        }
        send_fut.await.unwrap();
    }
    sock_guard.drain(STDIO_EOF_DRAIN_TIMEOUT).await.unwrap();
    drop(sock_guard);
    let _ = sock_reader_thread.join();
}

/// Helper to fill a pipe to `!POLLOUT` from a shared writer fd, aligning past any
/// partial page first so Linux cannot coalesce a 1-byte `\n` into a partially filled
/// final pipe buffer slot.
#[cfg(unix)]
fn fill_shared_pipe_until_not_writable(shared_fd: std::os::fd::RawFd, already_written_len: usize) {
    // SAFETY: `sysconf(_SC_PAGESIZE)` has no memory-safety preconditions.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as usize;
    let align_rem = page_size.saturating_sub(already_written_len % page_size);
    if align_rem > 0 && align_rem < page_size {
        let mut rem = align_rem;
        let pad = vec![b'z'; libc::PIPE_BUF.clamp(1, 4096)];
        while rem > 0 {
            let step = rem.min(pad.len());
            // SAFETY: `pad` points to at least `step` readable bytes for `write(2)` on `shared_fd`.
            let n = unsafe { libc::write(shared_fd, pad.as_ptr().cast(), step) };
            if n <= 0 {
                break;
            }
            rem -= n as usize;
        }
    }
    let chunk = vec![b'z'; libc::PIPE_BUF.clamp(1, 4096)];
    loop {
        let mut pfd = libc::pollfd {
            fd: shared_fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: `pfd` is a valid initialized `pollfd` array of length 1.
        let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
        if rc <= 0 || (pfd.revents & libc::POLLOUT) == 0 {
            break;
        }
        // SAFETY: `chunk` points to `chunk.len()` readable bytes for `write(2)` on `shared_fd`.
        let n = unsafe { libc::write(shared_fd, chunk.as_ptr().cast(), chunk.len()) };
        if n <= 0 {
            break;
        }
    }
}

/// Regression: on the production offloaded Unix pipe path, cover every boundary around
/// the terminating-newline `write(2)` syscall with controlled gates:
/// 1. Full pipe before submission (`NOT_STARTED`) -> duplicate rejected (`-32600`).
/// 2. `before_write` gate holding `\n` (`NOT_STARTED`, released promptly) -> `-32600`.
/// 3. Shared pipe writer filling the pipe after `poll()` so `write(2)` blocks in the
///    kernel past the bounded commit-wait deadline -> duplicate rejected (`-32600`).
/// 4. Post-write `before_commit` delay with a NONWRITABLE pipe (`!POLLOUT`, filled by a
///    shared writer after the client reads `\n`) -> valid sequential reuse succeeds (`Free`).
/// 5. Preemption after publishing `IN_SYSCALL` and before `libc::write(2)`
///    (`after_in_syscall`): stays parked while uncommitted, serializes after commit if
///    released before deadline, and rejects (`-32600`) when held past deadline.
/// 6. Parked waiter reaching its deadline while the worker is paused between storing
///    `FINAL_COMMIT_COMMITTED` and calling `notify_waiters()` (`after_commit_before_notify`)
///    -> recheck on deadline expiry admits `Free`.
/// 7. Failed `WouldBlock` attempt followed by a successful retry while the parked waiter
///    remains unscheduled -> rejects with `-32600` across notification wakeup, deadline
///    recheck, and `select!` cancellation.
/// 8. `after_write` gate holding completion reporting indefinitely after `\n` is readable ->
///    valid sequential reuse admitted immediately while the gate is STILL held.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn stdio_offloaded_pipe_delayed_completion_allows_reuse_and_rejects_blocked_duplicate() {
    use std::io::BufRead;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    // Subcase 1: Full pipe before submission AND `after_write` gate holding completion
    // reporting indefinitely after `\n` becomes readable.
    {
        let (pipe_r, pipe_w) = make_test_pipe();
        let pipe_cap = configure_test_pipe_cap(pipe_w.as_raw_fd());

        let (after_entered_tx, after_entered_rx) = std::sync::mpsc::channel::<()>();
        let (after_release_tx, after_release_rx) = std::sync::mpsc::channel::<()>();
        let after_entered_tx = Arc::new(parking_lot::Mutex::new(Some(after_entered_tx)));
        let after_release_rx = Arc::new(parking_lot::Mutex::new(after_release_rx));
        let gate_armed = Arc::new(AtomicBool::new(true));
        let gate_armed_hook = gate_armed.clone();

        let hooks = unix_stdout::OffloadedWriteTestHooks {
            after_write: Some(Arc::new(move |data, n| {
                if n > 0
                    && data[..n].contains(&b'\n')
                    && gate_armed_hook.swap(false, Ordering::SeqCst)
                {
                    if let Some(tx) = after_entered_tx.lock().take() {
                        let _ = tx.send(());
                    }
                    let _ = after_release_rx.lock().recv();
                }
            })),
            ..Default::default()
        };
        let writer_fd =
            unix_stdout::PollableFdWriter::from_owned_fd_with_hooks(pipe_w, hooks).unwrap();
        assert!(!writer_fd.supports_sync_commit());
        let (handle, task) = StdioWriterHandle::spawn_sink(writer_fd);
        let mut guard = StdioWriterGuard {
            handle: handle.clone(),
            task: Some(task),
        };
        let (mut in_writer, in_reader) = tokio::io::duplex(4096);
        let mut transport = CreditedStdioTransport::new(
            1,
            Arc::new(tokio::sync::Mutex::new(BufReader::new(in_reader))),
            handle.clone(),
            30.0,
        );

        let prefix = "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"pad\":\"";
        let suffix = "\"}}\n";
        let pad_len = (pipe_cap + 1)
            .checked_sub(prefix.len() + suffix.len())
            .expect("pipe_cap fits JSON envelope");
        let mut exact_frame = String::with_capacity(pipe_cap + 1);
        exact_frame.push_str(prefix);
        for _ in 0..pad_len {
            exact_frame.push('a');
        }
        exact_frame.push_str(suffix);
        assert_eq!(exact_frame.len(), pipe_cap + 1);

        let ack1 = handle.enqueue_with_ack(
            1,
            Some(RequestId::Number(1)),
            StdioWritePayload::Raw(axum::body::Bytes::from(exact_frame.into_bytes())),
            None,
        );

        // Wait until all `pipe_cap` body bytes fill the pipe so `\n` is parked on `POLLOUT`.
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let mut readable: libc::c_int = 0;
            // SAFETY: `pipe_r` is an open pipe fd and `&mut readable` is writable `c_int` storage for `FIONREAD`.
            let rc = unsafe { libc::ioctl(pipe_r.as_raw_fd(), libc::FIONREAD, &mut readable) };
            if rc == 0 && (readable as usize) == pipe_cap {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "OS pipe did not fill to {pipe_cap} bytes (readable={readable})"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        // While `\n` is blocked on the full pipe, duplicate id 1 MUST still be rejected.
        in_writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n",
            )
            .await
            .unwrap();
        in_writer.flush().await.unwrap();
        let next = tokio::time::timeout(std::time::Duration::from_secs(5), transport.receive())
            .await
            .unwrap()
            .expect("expected id 2 after rejecting duplicate id 1 while newline is blocked");
        match next {
            ClientJsonRpcMessage::Request(req) => assert_eq!(req.id, RequestId::Number(2)),
            other => panic!("expected request id 2, got {other:?}"),
        }

        // Start reading from the pipe so `\n` is written and becomes readable, while
        // the `after_write` gate holds completion reporting (`job.done.send`) indefinitely.
        let mut pipe_reader = std::io::BufReader::new(std::fs::File::from(pipe_r));
        let (line_tx, mut line_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let reader_thread = std::thread::spawn(move || {
            let mut line = String::new();
            loop {
                line.clear();
                match pipe_reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        if line_tx.send(line.clone()).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        let first_line = tokio::time::timeout(std::time::Duration::from_secs(5), line_rx.recv())
            .await
            .unwrap()
            .expect("first line from OS pipe");
        let first_v: Value = serde_json::from_str(&first_line).unwrap();
        assert_eq!(first_v["id"], 1);
        after_entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("after_write gate did not engage after newline write");

        // WHILE `after_write` is STILL HELD (completion report blocked!), immediate
        // sequential reuse of id 1 MUST succeed without waiting for completion reporting.
        in_writer
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
            .await
            .unwrap();
        in_writer.flush().await.unwrap();
        let reused = tokio::time::timeout(std::time::Duration::from_secs(1), transport.receive())
            .await
            .expect("valid reuse must succeed even while after_write holds completion")
            .expect("reused id 1 request");
        match reused {
            ClientJsonRpcMessage::Request(req) => assert_eq!(req.id, RequestId::Number(1)),
            other => panic!("expected reused id 1, got {other:?}"),
        }

        // Release the after_write gate only AFTER proving reuse succeeded!
        drop(after_release_tx);
        ack1.await.unwrap().unwrap();

        // Drain the queued duplicate -32600 error for the blocked-phase duplicate id 1.
        let err_line = tokio::time::timeout(std::time::Duration::from_secs(5), line_rx.recv())
            .await
            .unwrap()
            .expect("duplicate error line");
        let err_v: Value = serde_json::from_str(&err_line).unwrap();
        assert_eq!(err_v["id"], 1);
        assert_eq!(err_v["error"]["code"], -32600);

        guard.drain(STDIO_EOF_DRAIN_TIMEOUT).await.unwrap();
        drop(guard);
        let _ = reader_thread.join();
    }

    // Subcase 2: Matching input consumed while the `before_write` gate holds `\n` MUST
    // produce `-32600` even when the gate is released promptly (well under 2 s).
    {
        let (pipe_r, pipe_w) = make_test_pipe();
        let (before_entered_tx, before_entered_rx) = std::sync::mpsc::channel::<()>();
        let (before_release_tx, before_release_rx) = std::sync::mpsc::channel::<()>();
        let before_entered_tx = Arc::new(parking_lot::Mutex::new(Some(before_entered_tx)));
        let before_release_rx = Arc::new(parking_lot::Mutex::new(before_release_rx));

        let hooks = unix_stdout::OffloadedWriteTestHooks {
            before_write: Some(Arc::new(move |data| {
                if data == b"\n" {
                    if let Some(tx) = before_entered_tx.lock().take() {
                        let _ = tx.send(());
                    }
                    let _ = before_release_rx.lock().recv();
                }
            })),
            ..Default::default()
        };
        let writer_fd =
            unix_stdout::PollableFdWriter::from_owned_fd_with_hooks(pipe_w, hooks).unwrap();
        let (handle, task) = StdioWriterHandle::spawn_sink(writer_fd);
        let mut guard = StdioWriterGuard {
            handle: handle.clone(),
            task: Some(task),
        };
        let (mut in_writer, in_reader) = tokio::io::duplex(4096);
        let mut transport = CreditedStdioTransport::new(
            1,
            Arc::new(tokio::sync::Mutex::new(BufReader::new(in_reader))),
            handle.clone(),
            30.0,
        );

        let ack1 = handle.enqueue_with_ack(
            1,
            Some(RequestId::Number(1)),
            StdioWritePayload::Raw(axum::body::Bytes::from_static(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n",
            )),
            None,
        );
        before_entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("before_write gate did not engage on terminating newline");

        // While `before_write` holds `\n`, duplicate id 1 MUST be rejected immediately
        // (and id 2 admitted), even before releasing the gate promptly.
        in_writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n",
            )
            .await
            .unwrap();
        in_writer.flush().await.unwrap();
        let next = tokio::time::timeout(std::time::Duration::from_secs(1), transport.receive())
            .await
            .expect("duplicate during before_write gate must be rejected immediately")
            .expect("expected id 2 after rejecting duplicate id 1");
        match next {
            ClientJsonRpcMessage::Request(req) => assert_eq!(req.id, RequestId::Number(2)),
            other => panic!("expected request id 2, got {other:?}"),
        }

        // Release `before_write` promptly so response 1 and the `-32600` error flush.
        drop(before_release_tx);
        ack1.await.unwrap().unwrap();
        guard.drain(STDIO_EOF_DRAIN_TIMEOUT).await.unwrap();
        drop(guard);

        let mut pipe_reader = std::io::BufReader::new(std::fs::File::from(pipe_r));
        let mut line1 = String::new();
        pipe_reader.read_line(&mut line1).unwrap();
        let v1: Value = serde_json::from_str(&line1).unwrap();
        assert_eq!(v1["id"], 1);
        assert!(v1.get("result").is_some(), "{v1}");

        let mut line2 = String::new();
        pipe_reader.read_line(&mut line2).unwrap();
        let v2: Value = serde_json::from_str(&line2).unwrap();
        assert_eq!(v2["id"], 1);
        assert_eq!(v2["error"]["code"], -32600, "{v2}");
    }

    // Subcase 3: A shared pipe writer fills the pipe AFTER `poll_ready_for_write()`
    // succeeds and BEFORE `write(2)` runs so `libc::write(fd, "\n", 1)` blocks inside
    // the kernel (`FINAL_COMMIT_IN_SYSCALL`). While the pipe stays full past the
    // bounded commit-wait deadline, a matching request MUST be rejected with `-32600`.
    {
        let (pipe_r, pipe_w) = make_test_pipe();
        // SAFETY: `pipe_w` is an open owned descriptor for `dup(2)`.
        let dup_fd = unsafe { libc::dup(pipe_w.as_raw_fd()) };
        assert!(dup_fd >= 0);
        // SAFETY: `dup(2)` succeeded and returned a newly opened owned descriptor.
        let shared_w = unsafe { OwnedFd::from_raw_fd(dup_fd) };
        let (filled_tx, filled_rx) = std::sync::mpsc::channel::<()>();
        let filled_tx = Arc::new(parking_lot::Mutex::new(Some(filled_tx)));
        let shared_w = Arc::new(parking_lot::Mutex::new(Some(shared_w)));
        let frame_bytes = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n";
        let body_len = frame_bytes.len() - 1;

        let hooks = unix_stdout::OffloadedWriteTestHooks {
            before_write: Some(Arc::new(move |data| {
                if data == b"\n"
                    && let Some(shared_fd) = shared_w.lock().take()
                {
                    fill_shared_pipe_until_not_writable(shared_fd.as_raw_fd(), body_len);
                    if let Some(tx) = filled_tx.lock().take() {
                        let _ = tx.send(());
                    }
                }
            })),
            ..Default::default()
        };

        let writer_fd =
            unix_stdout::PollableFdWriter::from_owned_fd_with_hooks(pipe_w, hooks).unwrap();
        let (handle, task) = StdioWriterHandle::spawn_sink(writer_fd);
        let handle = handle.with_commit_wait_timeout(std::time::Duration::from_millis(120));
        let mut guard = StdioWriterGuard {
            handle: handle.clone(),
            task: Some(task),
        };
        let (mut in_writer, in_reader) = tokio::io::duplex(4096);
        let mut transport = CreditedStdioTransport::new(
            1,
            Arc::new(tokio::sync::Mutex::new(BufReader::new(in_reader))),
            handle.clone(),
            30.0,
        );

        let ack1 = handle.enqueue_with_ack(
            1,
            Some(RequestId::Number(1)),
            StdioWritePayload::Raw(axum::body::Bytes::from_static(frame_bytes)),
            None,
        );
        filled_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("shared-writer hook did not fill pipe before newline write");

        // Wait until the offloaded thread has entered `FINAL_COMMIT_IN_SYSCALL` (and
        // blocked inside kernel `libc::write(2)` on the now-full pipe).
        let state_deadline = Instant::now() + std::time::Duration::from_secs(5);
        while handle.active_final_commit_state() != Some(FINAL_COMMIT_IN_SYSCALL) {
            assert!(
                Instant::now() < state_deadline,
                "writer did not enter FINAL_COMMIT_IN_SYSCALL"
            );
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }

        // Duplicate id 1 MUST be rejected once the bounded commit-wait deadline expires
        // while `write(2)` remains blocked in the kernel.
        in_writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n",
            )
            .await
            .unwrap();
        in_writer.flush().await.unwrap();
        let next = tokio::time::timeout(std::time::Duration::from_secs(2), transport.receive())
            .await
            .expect("duplicate during blocked kernel write(2) must be rejected at deadline")
            .expect("expected id 2 after rejecting duplicate id 1");
        match next {
            ClientJsonRpcMessage::Request(req) => assert_eq!(req.id, RequestId::Number(2)),
            other => panic!("expected request id 2, got {other:?}"),
        }

        // Drain `pipe_r` so the blocked `write(2)` finishes and the `-32600` error flushes.
        let mut pipe_reader = std::io::BufReader::new(std::fs::File::from(pipe_r));
        let (line_tx, mut line_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let reader_thread = std::thread::spawn(move || {
            let mut line = String::new();
            loop {
                line.clear();
                match pipe_reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        if line_tx.send(line.clone()).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        ack1.await.unwrap().unwrap();
        let _first = tokio::time::timeout(std::time::Duration::from_secs(5), line_rx.recv())
            .await
            .unwrap()
            .expect("first line");
        let err_line = tokio::time::timeout(std::time::Duration::from_secs(5), line_rx.recv())
            .await
            .unwrap()
            .expect("duplicate error line after shared-pipe unblock");
        let err_v: Value = serde_json::from_str(&err_line).unwrap();
        assert_eq!(err_v["id"], 1);
        assert_eq!(err_v["error"]["code"], -32600, "{err_v}");

        guard.drain(STDIO_EOF_DRAIN_TIMEOUT).await.unwrap();
        drop(guard);
        let _ = reader_thread.join();
    }

    // Subcase 4: Post-write delay (`before_commit`) WITH a nonwritable pipe (`!POLLOUT`)
    // filled by a shared writer after the client reads `\n` and before `COMMITTED` is
    // published. Valid sequential reuse MUST wait for `COMMITTED` and succeed (`Free`)
    // rather than falsely rejecting because of `!POLLOUT`.
    {
        let (pipe_r, pipe_w) = make_test_pipe();
        // SAFETY: `pipe_w` is an open owned descriptor for `dup(2)`.
        let dup_fd = unsafe { libc::dup(pipe_w.as_raw_fd()) };
        assert!(dup_fd >= 0);
        // SAFETY: `dup(2)` succeeded and returned a newly opened owned descriptor.
        let shared_w = unsafe { OwnedFd::from_raw_fd(dup_fd) };
        let (commit_entered_tx, commit_entered_rx) = std::sync::mpsc::channel::<()>();
        let (commit_release_tx, commit_release_rx) = std::sync::mpsc::channel::<()>();
        let commit_entered_tx = Arc::new(parking_lot::Mutex::new(Some(commit_entered_tx)));
        let commit_release_rx = Arc::new(parking_lot::Mutex::new(commit_release_rx));

        let hooks = unix_stdout::OffloadedWriteTestHooks {
            before_commit: Some(Arc::new(move |data, n| {
                if n > 0 && data[..n].contains(&b'\n') {
                    if let Some(tx) = commit_entered_tx.lock().take() {
                        let _ = tx.send(());
                    }
                    let _ = commit_release_rx.lock().recv();
                }
            })),
            ..Default::default()
        };
        let writer_fd =
            unix_stdout::PollableFdWriter::from_owned_fd_with_hooks(pipe_w, hooks).unwrap();
        let (handle, task) = StdioWriterHandle::spawn_sink(writer_fd);
        let mut guard = StdioWriterGuard {
            handle: handle.clone(),
            task: Some(task),
        };
        let (mut in_writer, in_reader) = tokio::io::duplex(4096);
        let mut transport = CreditedStdioTransport::new(
            1,
            Arc::new(tokio::sync::Mutex::new(BufReader::new(in_reader))),
            handle.clone(),
            30.0,
        );

        let ack1 = handle.enqueue_with_ack(
            1,
            Some(RequestId::Number(1)),
            StdioWritePayload::Raw(axum::body::Bytes::from_static(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n",
            )),
            None,
        );
        commit_entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("before_commit gate did not engage");

        // Client reads the complete response line (including `\n`).
        let mut pipe_reader = std::io::BufReader::new(std::fs::File::from(pipe_r));
        let mut first_line = String::new();
        pipe_reader.read_line(&mut first_line).unwrap();
        let v1: Value = serde_json::from_str(&first_line).unwrap();
        assert_eq!(v1["id"], 1);

        // A shared writer now fills the FIFO completely (`!POLLOUT`) while the worker is
        // still paused before storing `FINAL_COMMIT_COMMITTED`.
        fill_shared_pipe_until_not_writable(shared_w.as_raw_fd(), 0);
        let mut pfd = libc::pollfd {
            fd: shared_w.as_raw_fd(),
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: `pfd` is a valid initialized `pollfd` array of length 1.
        let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
        assert_eq!(rc, 0);
        drop(shared_w);

        // Client sends a valid sequential reuse of id 1 followed by id 2.
        in_writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n",
            )
            .await
            .unwrap();
        in_writer.flush().await.unwrap();

        // Admission MUST park awaiting `COMMITTED` (NOT immediately reject with `-32600`
        // because of `!POLLOUT`), and admit id 1 once `before_commit` releases.
        let parked = tokio::select! {
            _ = transport.receive() => false,
            () = tokio::time::sleep(std::time::Duration::from_millis(30)) => true,
        };
        assert!(
            parked,
            "valid reuse during before_commit with !POLLOUT pipe must wait for COMMITTED, not reject immediately"
        );

        drop(commit_release_tx);
        let reused = tokio::time::timeout(std::time::Duration::from_secs(2), transport.receive())
            .await
            .unwrap()
            .expect("reused id 1 must be admitted once COMMITTED is stored");
        match reused {
            ClientJsonRpcMessage::Request(req) => assert_eq!(req.id, RequestId::Number(1)),
            other => panic!("expected reused id 1, got {other:?}"),
        }
        ack1.await.unwrap().unwrap();
        drop(pipe_reader);
        guard.drain(STDIO_EOF_DRAIN_TIMEOUT).await.unwrap();
        drop(guard);
    }

    // Subcase 5: Preemption AFTER publishing `FINAL_COMMIT_IN_SYSCALL` and BEFORE calling
    // `libc::write(2)` (`after_in_syscall`).
    // (5a) Admission MUST remain parked while `\n` is uncommitted, then serialize strictly
    // after `\n` commits when released before the deadline.
    {
        let (pipe_r, pipe_w) = make_test_pipe();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let entered_tx = Arc::new(parking_lot::Mutex::new(Some(entered_tx)));
        let release_rx = Arc::new(parking_lot::Mutex::new(release_rx));

        let hooks = unix_stdout::OffloadedWriteTestHooks {
            after_in_syscall: Some(Arc::new(move |data| {
                if data == b"\n" {
                    if let Some(tx) = entered_tx.lock().take() {
                        let _ = tx.send(());
                    }
                    let _ = release_rx.lock().recv();
                }
            })),
            ..Default::default()
        };
        let writer_fd =
            unix_stdout::PollableFdWriter::from_owned_fd_with_hooks(pipe_w, hooks).unwrap();
        let (handle, task) = StdioWriterHandle::spawn_sink(writer_fd);
        let mut guard = StdioWriterGuard {
            handle: handle.clone(),
            task: Some(task),
        };
        let (mut in_writer, in_reader) = tokio::io::duplex(4096);
        let mut transport = CreditedStdioTransport::new(
            1,
            Arc::new(tokio::sync::Mutex::new(BufReader::new(in_reader))),
            handle.clone(),
            30.0,
        );

        let ack1 = handle.enqueue_with_ack(
            1,
            Some(RequestId::Number(1)),
            StdioWritePayload::Raw(axum::body::Bytes::from_static(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n",
            )),
            None,
        );
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("after_in_syscall gate did not engage");
        assert_eq!(
            handle.active_final_commit_state(),
            Some(FINAL_COMMIT_IN_SYSCALL)
        );

        in_writer
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
            .await
            .unwrap();
        in_writer.flush().await.unwrap();

        // Must NOT be admitted while `\n` has not yet committed.
        let parked = tokio::select! {
            _ = transport.receive() => false,
            () = tokio::time::sleep(std::time::Duration::from_millis(30)) => true,
        };
        assert!(
            parked,
            "request arriving during after_in_syscall must stay parked until \\n commits"
        );

        // Releasing `after_in_syscall` commits `\n` first, then admits id 1 strictly after.
        drop(release_tx);
        let admitted = tokio::time::timeout(std::time::Duration::from_secs(2), transport.receive())
            .await
            .unwrap()
            .expect("serialized id 1 after commit");
        match admitted {
            ClientJsonRpcMessage::Request(req) => assert_eq!(req.id, RequestId::Number(1)),
            other => panic!("expected id 1, got {other:?}"),
        }
        ack1.await.unwrap().unwrap();
        let mut pipe_reader = std::io::BufReader::new(std::fs::File::from(pipe_r));
        let mut line1 = String::new();
        pipe_reader.read_line(&mut line1).unwrap();
        let v1: Value = serde_json::from_str(&line1).unwrap();
        assert_eq!(v1["id"], 1);
        assert!(v1.get("result").is_some(), "{v1}");
        guard.drain(STDIO_EOF_DRAIN_TIMEOUT).await.unwrap();
        drop(guard);
    }

    // (5b) When `after_in_syscall` stays stalled past the bounded deadline, admission
    // rejects id 1 with `-32600` and moves on to id 2.
    {
        let (pipe_r, pipe_w) = make_test_pipe();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let entered_tx = Arc::new(parking_lot::Mutex::new(Some(entered_tx)));
        let release_rx = Arc::new(parking_lot::Mutex::new(release_rx));

        let hooks = unix_stdout::OffloadedWriteTestHooks {
            after_in_syscall: Some(Arc::new(move |data| {
                if data == b"\n" {
                    if let Some(tx) = entered_tx.lock().take() {
                        let _ = tx.send(());
                    }
                    let _ = release_rx.lock().recv();
                }
            })),
            ..Default::default()
        };
        let writer_fd =
            unix_stdout::PollableFdWriter::from_owned_fd_with_hooks(pipe_w, hooks).unwrap();
        let (handle, task) = StdioWriterHandle::spawn_sink(writer_fd);
        let handle = handle.with_commit_wait_timeout(std::time::Duration::from_millis(60));
        let mut guard = StdioWriterGuard {
            handle: handle.clone(),
            task: Some(task),
        };
        let (mut in_writer, in_reader) = tokio::io::duplex(4096);
        let mut transport = CreditedStdioTransport::new(
            1,
            Arc::new(tokio::sync::Mutex::new(BufReader::new(in_reader))),
            handle.clone(),
            30.0,
        );

        let ack1 = handle.enqueue_with_ack(
            1,
            Some(RequestId::Number(1)),
            StdioWritePayload::Raw(axum::body::Bytes::from_static(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n",
            )),
            None,
        );
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("after_in_syscall gate did not engage");

        in_writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n",
            )
            .await
            .unwrap();
        in_writer.flush().await.unwrap();

        let next = tokio::time::timeout(std::time::Duration::from_secs(2), transport.receive())
            .await
            .unwrap()
            .expect("expected id 2 after deadline rejection of id 1");
        match next {
            ClientJsonRpcMessage::Request(req) => assert_eq!(req.id, RequestId::Number(2)),
            other => panic!("expected id 2, got {other:?}"),
        }

        drop(release_tx);
        ack1.await.unwrap().unwrap();
        guard.drain(STDIO_EOF_DRAIN_TIMEOUT).await.unwrap();
        drop(guard);

        let mut pipe_reader = std::io::BufReader::new(std::fs::File::from(pipe_r));
        let mut line1 = String::new();
        pipe_reader.read_line(&mut line1).unwrap();
        let mut line2 = String::new();
        pipe_reader.read_line(&mut line2).unwrap();
        let v2: Value = serde_json::from_str(&line2).unwrap();
        assert_eq!(v2["id"], 1);
        assert_eq!(v2["error"]["code"], -32600, "{v2}");
    }

    // Subcase 6: Parked waiter reaching its deadline while the worker is paused between
    // storing `FINAL_COMMIT_COMMITTED` and calling `commit_notify.notify_waiters()`.
    // Rechecking `final_commit_state` on deadline expiry MUST admit `Free` rather than
    // returning `Duplicate`.
    {
        let (pipe_r, pipe_w) = make_test_pipe();
        let (before_commit_entered_tx, before_commit_entered_rx) = std::sync::mpsc::channel::<()>();
        let (before_commit_release_tx, before_commit_release_rx) = std::sync::mpsc::channel::<()>();
        let (after_commit_entered_tx, after_commit_entered_rx) = std::sync::mpsc::channel::<()>();
        let (after_commit_release_tx, after_commit_release_rx) = std::sync::mpsc::channel::<()>();
        let before_commit_entered_tx =
            Arc::new(parking_lot::Mutex::new(Some(before_commit_entered_tx)));
        let before_commit_release_rx = Arc::new(parking_lot::Mutex::new(before_commit_release_rx));
        let after_commit_entered_tx =
            Arc::new(parking_lot::Mutex::new(Some(after_commit_entered_tx)));
        let after_commit_release_rx = Arc::new(parking_lot::Mutex::new(after_commit_release_rx));

        let hooks = unix_stdout::OffloadedWriteTestHooks {
            before_commit: Some(Arc::new(move |data, n| {
                if n > 0 && data[..n].contains(&b'\n') {
                    if let Some(tx) = before_commit_entered_tx.lock().take() {
                        let _ = tx.send(());
                    }
                    let _ = before_commit_release_rx.lock().recv();
                }
            })),
            after_commit_before_notify: Some(Arc::new(move |data, n| {
                if n > 0 && data[..n].contains(&b'\n') {
                    if let Some(tx) = after_commit_entered_tx.lock().take() {
                        let _ = tx.send(());
                    }
                    let _ = after_commit_release_rx.lock().recv();
                }
            })),
            ..Default::default()
        };
        let writer_fd =
            unix_stdout::PollableFdWriter::from_owned_fd_with_hooks(pipe_w, hooks).unwrap();
        let (handle, task) = StdioWriterHandle::spawn_sink(writer_fd);
        let handle = handle.with_commit_wait_timeout(std::time::Duration::from_millis(200));
        let mut guard = StdioWriterGuard {
            handle: handle.clone(),
            task: Some(task),
        };
        let (mut in_writer, in_reader) = tokio::io::duplex(4096);
        let mut transport = CreditedStdioTransport::new(
            1,
            Arc::new(tokio::sync::Mutex::new(BufReader::new(in_reader))),
            handle.clone(),
            30.0,
        );

        let ack1 = handle.enqueue_with_ack(
            1,
            Some(RequestId::Number(1)),
            StdioWritePayload::Raw(axum::body::Bytes::from_static(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n",
            )),
            None,
        );
        before_commit_entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("before_commit gate did not engage");

        // Client reads response 1 and sends valid reuse id 1, followed by id 2.
        let mut pipe_reader = std::io::BufReader::new(std::fs::File::from(pipe_r));
        let mut line1 = String::new();
        pipe_reader.read_line(&mut line1).unwrap();
        in_writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n",
            )
            .await
            .unwrap();
        in_writer.flush().await.unwrap();

        // Park `transport.receive()` on `notified` + `sleep(200ms)` while state is still
        // `IN_SYSCALL`, then let the worker store `COMMITTED` and pause BEFORE calling
        // `commit_notify.notify_waiters()` so the waiter wakes ONLY via timer expiry.
        let mut recv_fut = Box::pin(transport.receive());
        let parked = tokio::select! {
            _ = &mut recv_fut => false,
            () = tokio::time::sleep(std::time::Duration::from_millis(20)) => true,
        };
        assert!(parked, "receive() must park in IN_SYSCALL before release");

        drop(before_commit_release_tx);
        after_commit_entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("after_commit_before_notify gate did not engage");
        assert_eq!(
            handle.active_final_commit_state(),
            Some(FINAL_COMMIT_COMMITTED)
        );

        // While `notify_waiters()` is STILL held, the 200 ms deadline expires; rechecking
        // `(attempt, FINAL_COMMIT_COMMITTED)` MUST admit id 1 (`Free`) instead of rejecting `-32600`.
        let reused = tokio::time::timeout(std::time::Duration::from_secs(2), recv_fut)
            .await
            .expect("deadline expiry must recheck COMMITTED without waiting for notify")
            .expect("reused id 1 must be admitted on deadline recheck");
        match reused {
            ClientJsonRpcMessage::Request(req) => assert_eq!(req.id, RequestId::Number(1)),
            other => panic!("expected reused id 1, got {other:?}"),
        }

        drop(after_commit_release_tx);
        ack1.await.unwrap().unwrap();
        guard.drain(STDIO_EOF_DRAIN_TIMEOUT).await.unwrap();
        drop(guard);
    }

    // Subcase 7: A retry after `WouldBlock` on an inherited `O_NONBLOCK` pipe MUST NOT
    // mask the failed attempt that a parked request was waiting on—across notification
    // wakeup, deadline expiry recheck, and `select!` cancellation of `receive()`.
    #[derive(Clone, Copy, Debug)]
    enum RetryWaitMode {
        NotifiedWakeup,
        DeadlineRecheck,
        SelectCancelResume,
    }
    for mode in [
        RetryWaitMode::NotifiedWakeup,
        RetryWaitMode::DeadlineRecheck,
        RetryWaitMode::SelectCancelResume,
    ] {
        let (pipe_r, pipe_w) = make_test_pipe();
        // Do NOT shrink the pipe to 1 page (4096 B): on Linux `poll(POLLOUT)` needs
        // `>= PIPE_BUF` free bytes, so shrinking to 4096 B would make `poll_ready_for_write`
        // block right after the 37-byte body write.
        // Model a pipe/TTY that inherited `O_NONBLOCK` from its parent process.
        // SAFETY: `pipe_w` is an open owned descriptor for `fcntl(2)`.
        let fl = unsafe { libc::fcntl(pipe_w.as_raw_fd(), libc::F_GETFL) };
        assert!(fl >= 0);
        // SAFETY: `pipe_w` is an open owned descriptor and `F_SETFL` takes a status flag mask.
        let rc = unsafe { libc::fcntl(pipe_w.as_raw_fd(), libc::F_SETFL, fl | libc::O_NONBLOCK) };
        assert!(rc >= 0);
        // SAFETY: `pipe_w` is an open owned descriptor for `dup(2)`.
        let dup_fd = unsafe { libc::dup(pipe_w.as_raw_fd()) };
        assert!(dup_fd >= 0);
        // SAFETY: `dup(2)` succeeded and returned a newly opened owned descriptor.
        let shared_w = unsafe { OwnedFd::from_raw_fd(dup_fd) };

        let (attempt1_entered_tx, attempt1_entered_rx) = std::sync::mpsc::channel::<()>();
        let (attempt1_release_tx, attempt1_release_rx) = std::sync::mpsc::channel::<()>();
        let attempt1_entered_tx = Arc::new(parking_lot::Mutex::new(Some(attempt1_entered_tx)));
        let attempt1_release_rx = Arc::new(parking_lot::Mutex::new(attempt1_release_rx));
        let attempt_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let hooks = unix_stdout::OffloadedWriteTestHooks {
            after_in_syscall: Some(Arc::new(move |data| {
                if data == b"\n" && attempt_count.fetch_add(1, Ordering::SeqCst) == 0 {
                    if let Some(tx) = attempt1_entered_tx.lock().take() {
                        let _ = tx.send(());
                    }
                    let _ = attempt1_release_rx.lock().recv();
                }
            })),
            ..Default::default()
        };
        let writer_fd =
            unix_stdout::PollableFdWriter::from_owned_fd_with_hooks(pipe_w, hooks).unwrap();
        let (handle, task) = StdioWriterHandle::spawn_sink(writer_fd);
        let handle = if matches!(mode, RetryWaitMode::DeadlineRecheck) {
            handle.with_commit_wait_timeout(std::time::Duration::from_millis(80))
        } else {
            handle
        };
        let mut guard = StdioWriterGuard {
            handle: handle.clone(),
            task: Some(task),
        };
        let (mut in_writer, in_reader) = tokio::io::duplex(4096);
        let mut transport = CreditedStdioTransport::new(
            1,
            Arc::new(tokio::sync::Mutex::new(BufReader::new(in_reader))),
            handle.clone(),
            30.0,
        );

        let resp_bytes = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n";
        let ack1 = handle.enqueue_with_ack(
            1,
            Some(RequestId::Number(1)),
            StdioWritePayload::Raw(axum::body::Bytes::from_static(resp_bytes)),
            None,
        );
        attempt1_entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("attempt 1 after_in_syscall gate did not engage");
        assert_eq!(
            handle.active_final_commit_state(),
            Some(FINAL_COMMIT_IN_SYSCALL)
        );

        // Fill the pipe via the shared descriptor (aligning past the body bytes already in
        // the pipe so Linux cannot coalesce `\n`) so Attempt 1's `O_NONBLOCK` `write(2)`
        // returns `WouldBlock` (`EAGAIN`).
        fill_shared_pipe_until_not_writable(shared_w.as_raw_fd(), resp_bytes.len() - 1);
        drop(shared_w);

        // Send duplicate id=1 followed by id=2 and park `receive()` on Attempt 1.
        in_writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n",
            )
            .await
            .unwrap();
        in_writer.flush().await.unwrap();

        let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let mut pipe_r_opt = Some(pipe_r);
        let mut attempt1_release_opt = Some(attempt1_release_tx);
        let mut ack1_opt = Some(ack1);

        let (next, reader_thread) = if matches!(mode, RetryWaitMode::SelectCancelResume) {
            let cancelled = tokio::select! {
                _ = transport.receive() => false,
                () = tokio::time::sleep(std::time::Duration::from_millis(25)) => true,
            };
            assert!(cancelled, "{mode:?}: receive() must park on Attempt 1");

            // Release Attempt 1 while leaving the cancelled receive unpolled.
            drop(attempt1_release_opt.take());
            let fail_deadline = Instant::now() + std::time::Duration::from_secs(5);
            while handle.active_final_commit_state() != Some(FINAL_COMMIT_NOT_STARTED) {
                assert!(
                    Instant::now() < fail_deadline,
                    "{mode:?}: Attempt 1 did not observe WouldBlock and reset to NOT_STARTED"
                );
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            let pipe_r = pipe_r_opt.take().unwrap();
            let reader_thread = std::thread::spawn(move || {
                use std::io::Read;
                let mut f = std::fs::File::from(pipe_r);
                let mut buf = [0u8; 4096];
                loop {
                    match f.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if out_tx.send(buf[..n].to_vec()).is_err() {
                                break;
                            }
                        }
                    }
                }
            });
            tokio::time::timeout(std::time::Duration::from_secs(5), ack1_opt.take().unwrap())
                .await
                .expect("Attempt 2 retry must commit after pipe drains")
                .unwrap()
                .unwrap();

            let next = tokio::time::timeout(std::time::Duration::from_secs(2), transport.receive())
                .await
                .unwrap()
                .expect("expected id 2 after rejecting failed Attempt 1 across select! cancel");
            (next, reader_thread)
        } else {
            let mut fut = Box::pin(transport.receive());
            let parked = tokio::select! {
                _ = &mut fut => false,
                () = tokio::time::sleep(std::time::Duration::from_millis(25)) => true,
            };
            assert!(parked, "{mode:?}: receive() must park on Attempt 1");

            // Release Attempt 1 while leaving the parked waiter unscheduled.
            drop(attempt1_release_opt.take());
            let fail_deadline = Instant::now() + std::time::Duration::from_secs(5);
            while handle.active_final_commit_state() != Some(FINAL_COMMIT_NOT_STARTED) {
                assert!(
                    Instant::now() < fail_deadline,
                    "{mode:?}: Attempt 1 did not observe WouldBlock and reset to NOT_STARTED"
                );
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            let pipe_r = pipe_r_opt.take().unwrap();
            let reader_thread = std::thread::spawn(move || {
                use std::io::Read;
                let mut f = std::fs::File::from(pipe_r);
                let mut buf = [0u8; 4096];
                loop {
                    match f.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if out_tx.send(buf[..n].to_vec()).is_err() {
                                break;
                            }
                        }
                    }
                }
            });
            tokio::time::timeout(std::time::Duration::from_secs(5), ack1_opt.take().unwrap())
                .await
                .expect("Attempt 2 retry must commit after pipe drains")
                .unwrap()
                .unwrap();

            if matches!(mode, RetryWaitMode::DeadlineRecheck) {
                tokio::time::sleep(std::time::Duration::from_millis(90)).await;
            }

            let next = tokio::time::timeout(std::time::Duration::from_secs(2), fut)
                .await
                .unwrap()
                .expect("expected id 2 after rejecting failed Attempt 1");
            (next, reader_thread)
        };
        match next {
            ClientJsonRpcMessage::Request(req) => assert_eq!(
                req.id,
                RequestId::Number(2),
                "{mode:?}: Attempt 2 retry must not mask Attempt 1 WouldBlock failure"
            ),
            other => panic!("{mode:?}: expected id 2, got {other:?}"),
        }

        guard.drain(STDIO_EOF_DRAIN_TIMEOUT).await.unwrap();
        drop(guard);
        let _ = reader_thread.join();

        let mut all_out = Vec::new();
        while let Ok(chunk) = out_rx.try_recv() {
            all_out.extend_from_slice(&chunk);
        }
        let text = String::from_utf8_lossy(&all_out);
        let err_v: Value = text
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|v| v["id"] == 1 && v.get("error").is_some())
            .unwrap_or_else(|| {
                panic!("{mode:?}: expected -32600 duplicate error for id 1 in output: {text}")
            });
        assert_eq!(err_v["error"]["code"], -32600, "{mode:?}: {err_v}");
    }
}

#[cfg(unix)]
fn read_line_before_fd(fd: std::os::fd::RawFd, deadline: Instant, label: &str) -> String {
    let mut buf = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "timed out waiting for {label}");
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let timeout_ms = remaining.as_millis().min(i32::MAX as u128) as libc::c_int;
        // SAFETY: `pfd` is a valid initialized `pollfd` array of length 1.
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            panic!("poll failed waiting for {label}: {err}");
        }
        assert!(rc > 0, "timed out waiting for {label}");
        let mut byte = 0u8;
        // SAFETY: `&mut byte` provides 1 writable byte for `read(2)` on live fd `fd`.
        let n = unsafe { libc::read(fd, (&mut byte as *mut u8).cast(), 1) };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            panic!("read failed waiting for {label}: {err}");
        }
        assert!(n > 0, "unexpected EOF while waiting for {label}");
        buf.push(byte);
        if byte == b'\n' {
            return String::from_utf8(buf).expect("valid UTF-8 JSON-RPC line");
        }
    }
}

/// Regression: aborting `spawn_sink`—whether directly via `JoinHandle::abort()` at its
/// `.await` point, via `StdioWriterGuard::drop`, or after an expired EOF `drain()`—MUST
/// NOT retire a task whose `taskId` was already written to stdout and read by the client,
/// BOTH before `FINAL_COMMIT_COMMITTED` is published (`before_commit` while state is still
/// `FINAL_COMMIT_IN_SYSCALL`) and after publication (`after_write`).
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn stdio_abort_after_offloaded_commit_does_not_retire_task() {
    use std::os::fd::AsRawFd;

    #[derive(Clone, Copy, Debug)]
    enum CommitGate {
        BeforeCommit,
        AfterWrite,
    }
    #[derive(Clone, Copy, Debug)]
    enum TeardownMode {
        ExplicitTaskAbort,
        DirectGuardDrop,
        DrainTimeoutThenGuardDrop,
    }

    for gate in [CommitGate::BeforeCommit, CommitGate::AfterWrite] {
        for mode in [
            TeardownMode::ExplicitTaskAbort,
            TeardownMode::DirectGuardDrop,
            TeardownMode::DrainTimeoutThenGuardDrop,
        ] {
            let (pipe_r, pipe_w) = make_test_pipe();
            let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            let (settled_tx, settled_rx) = std::sync::mpsc::channel::<()>();
            let entered_tx = Arc::new(parking_lot::Mutex::new(Some(entered_tx)));
            let release_rx = Arc::new(parking_lot::Mutex::new(release_rx));
            let settled_tx = Arc::new(parking_lot::Mutex::new(Some(settled_tx)));

            let hooks = match gate {
                CommitGate::BeforeCommit => unix_stdout::OffloadedWriteTestHooks {
                    before_commit: Some(Arc::new(move |data, n| {
                        if n > 0 && data[..n].contains(&b'\n') {
                            if let Some(tx) = entered_tx.lock().take() {
                                let _ = tx.send(());
                            }
                            let _ = release_rx.lock().recv();
                        }
                    })),
                    after_write: Some(Arc::new(move |data, n| {
                        if n > 0
                            && data[..n].contains(&b'\n')
                            && let Some(tx) = settled_tx.lock().take()
                        {
                            let _ = tx.send(());
                        }
                    })),
                    ..Default::default()
                },
                CommitGate::AfterWrite => unix_stdout::OffloadedWriteTestHooks {
                    after_write: Some(Arc::new(move |data, n| {
                        if n > 0 && data[..n].contains(&b'\n') {
                            if let Some(tx) = entered_tx.lock().take() {
                                let _ = tx.send(());
                            }
                            let _ = release_rx.lock().recv();
                            if let Some(tx) = settled_tx.lock().take() {
                                let _ = tx.send(());
                            }
                        }
                    })),
                    ..Default::default()
                },
            };
            let writer_fd =
                unix_stdout::PollableFdWriter::from_owned_fd_with_hooks(pipe_w, hooks).unwrap();
            let (handle, task) = StdioWriterHandle::spawn_sink(writer_fd);
            let mut guard = StdioWriterGuard {
                handle: handle.clone(),
                task: Some(task),
            };

            // Register a real task in `Tasks` and arm its retirement hook on `ResponseSlot`.
            let tasks = Arc::new(super::super::tasks::Tasks::default());
            let cancel_flag = Arc::new(AtomicBool::new(false));
            let (_work_tx, work_rx) = oneshot::channel::<()>();
            let work = tokio::spawn(async move {
                let _ = work_rx.await;
                rmcp::model::CallToolResult::default()
            });
            let created = tasks.start("owner-1".into(), work, cancel_flag);
            let task_id = created.task_id.clone();
            assert_eq!(tasks.len(), 1);

            let retired = Arc::new(AtomicBool::new(false));
            let slot = ResponseSlot::open();
            let tasks_hook = tasks.clone();
            let id_hook = task_id.clone();
            let retired_hook = retired.clone();
            assert!(slot.arm_cancel_hook(move || {
                retired_hook.store(true, Ordering::SeqCst);
                tasks_hook.retire(&id_hook);
            }));
            let (_, hook) = slot.take_with_cancel_hook();

            let resp = format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{{\"task\":{{\"taskId\":\"{task_id}\"}}}}}}\n"
            );
            let ack = handle.enqueue_with_ack(
                1,
                Some(RequestId::Number(7)),
                StdioWritePayload::Raw(axum::body::Bytes::from(resp)),
                hook,
            );

            // Wait on the bounded hook gate FIRST so `read_line_before_fd` never blocks on
            // an undelivered newline, then verify the client reads the complete line with
            // `taskId` while the worker is still held at `gate`.
            entered_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap_or_else(|e| panic!("{gate:?}/{mode:?}: hook gate did not engage: {e}"));
            let expected_state = match gate {
                CommitGate::BeforeCommit => FINAL_COMMIT_IN_SYSCALL,
                CommitGate::AfterWrite => FINAL_COMMIT_COMMITTED,
            };
            assert_eq!(
                handle.active_final_commit_state(),
                Some(expected_state),
                "{gate:?}/{mode:?}: unexpected commit state at gate"
            );
            let line = read_line_before_fd(
                pipe_r.as_raw_fd(),
                Instant::now() + std::time::Duration::from_secs(5),
                "committed task-creation reply",
            );
            let v: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(v["result"]["task"]["taskId"], task_id);

            match mode {
                TeardownMode::ExplicitTaskAbort => {
                    // Explicitly abort and join the writer task WITHOUT cancelling `shutdown`
                    // first, proving the future is destroyed at its `.await` point rather than
                    // exiting through the normal shutdown epilogue.
                    let writer_task = guard.task.take().expect("writer task still live");
                    writer_task.abort();
                    let join_err =
                        tokio::time::timeout(std::time::Duration::from_secs(2), writer_task)
                            .await
                            .expect("aborted writer task must finish promptly")
                            .expect_err("explicitly aborted writer task must report JoinError");
                    assert!(
                        join_err.is_cancelled(),
                        "{gate:?}/{mode:?}: expected cancellation JoinError, got {join_err:?}"
                    );
                    let ack_res = tokio::time::timeout(std::time::Duration::from_secs(2), ack)
                        .await
                        .expect("aborted writer task must drop ack sender promptly");
                    assert!(
                        ack_res.is_err(),
                        "{gate:?}/{mode:?}: explicit abort at await point must drop ack without sending epilogue result: {ack_res:?}"
                    );
                }
                TeardownMode::DirectGuardDrop => {
                    drop(guard);
                    let ack_res = tokio::time::timeout(std::time::Duration::from_secs(2), ack)
                        .await
                        .expect("dropped guard must complete ack promptly");
                    assert!(
                        ack_res.is_err() || matches!(ack_res, Ok(Err(_))),
                        "{gate:?}/{mode:?}: unexpected ack result on drop: {ack_res:?}"
                    );
                }
                TeardownMode::DrainTimeoutThenGuardDrop => {
                    guard
                        .drain(std::time::Duration::from_millis(40))
                        .await
                        .unwrap_err();
                    assert!(
                        guard.task.is_some(),
                        "{gate:?}/{mode:?}: drain should time out while gate is held"
                    );
                    drop(guard);
                    let ack_res = tokio::time::timeout(std::time::Duration::from_secs(2), ack)
                        .await
                        .expect("dropped guard after drain timeout must complete ack promptly");
                    assert!(
                        ack_res.is_err() || matches!(ack_res, Ok(Err(_))),
                        "{gate:?}/{mode:?}: unexpected ack result on drain+drop: {ack_res:?}"
                    );
                }
            }

            // Task MUST NOT be retired while the worker is still paused at `gate`.
            assert!(
                !retired.load(Ordering::SeqCst),
                "{gate:?}/{mode:?}: aborting writer after kernel newline delivery must not retire task"
            );
            assert_eq!(
                tasks.len(),
                1,
                "{gate:?}/{mode:?}: task must remain in Tasks"
            );
            assert!(
                tasks.get_retained("owner-1", &task_id).is_ok(),
                "{gate:?}/{mode:?}: task must remain queryable via tasks/get"
            );

            // Release the worker and wait for it to finish settling the write; task MUST
            // STILL remain unretired and queryable.
            drop(release_tx);
            settled_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap_or_else(|e| panic!("{gate:?}/{mode:?}: worker did not settle: {e}"));
            assert!(
                !retired.load(Ordering::SeqCst),
                "{gate:?}/{mode:?}: worker settling delivered write must disarm retirement hook"
            );
            assert_eq!(tasks.len(), 1);
            assert!(tasks.get_retained("owner-1", &task_id).is_ok());

            drop(pipe_r);
        }
    }
}

/// Regression: failed final `\n` writes (`EPIPE`), writer abort prior to `write(2)`
/// (`after_in_syscall`), and kernel-blocked `\n` writes that later resolve with either
/// `EPIPE` or delivery MUST settle task retirement strictly according to whether `\n` was
/// delivered to stdout.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn stdio_failed_and_blocked_offloaded_newline_settle_task_retirement() {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    fn arm_test_task() -> (
        Arc<super::super::tasks::Tasks>,
        String,
        Arc<AtomicBool>,
        Option<CancelHook>,
        oneshot::Sender<()>,
    ) {
        let tasks = Arc::new(super::super::tasks::Tasks::default());
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let (work_tx, work_rx) = oneshot::channel::<()>();
        let work = tokio::spawn(async move {
            let _ = work_rx.await;
            rmcp::model::CallToolResult::default()
        });
        let created = tasks.start("owner-1".into(), work, cancel_flag);
        let task_id = created.task_id.clone();
        let retired = Arc::new(AtomicBool::new(false));
        let slot = ResponseSlot::open();
        let tasks_hook = tasks.clone();
        let id_hook = task_id.clone();
        let retired_hook = retired.clone();
        assert!(slot.arm_cancel_hook(move || {
            retired_hook.store(true, Ordering::SeqCst);
            tasks_hook.retire(&id_hook);
        }));
        let (_, hook) = slot.take_with_cancel_hook();
        (tasks, task_id, retired, hook, work_tx)
    }

    // Case 1: `EPIPE` on the final `\n` write during normal execution retires the task
    // immediately before `ack` reports the write error.
    {
        let (pipe_r, pipe_w) = make_test_pipe();
        let pipe_r = Arc::new(parking_lot::Mutex::new(Some(pipe_r)));
        let pipe_r_hook = pipe_r.clone();
        let hooks = unix_stdout::OffloadedWriteTestHooks {
            before_write: Some(Arc::new(move |data| {
                if data == b"\n" {
                    // Close read end right after body bytes wrote, forcing `EPIPE` on `\n`.
                    drop(pipe_r_hook.lock().take());
                }
            })),
            ..Default::default()
        };
        let writer_fd =
            unix_stdout::PollableFdWriter::from_owned_fd_offloaded_with_hooks(pipe_w, false, hooks)
                .unwrap();
        let (handle, task) = StdioWriterHandle::spawn_sink(writer_fd);
        let _guard = StdioWriterGuard {
            handle: handle.clone(),
            task: Some(task),
        };
        let (tasks, task_id, retired, hook, _work_tx) = arm_test_task();
        let resp = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":11,\"result\":{{\"task\":{{\"taskId\":\"{task_id}\"}}}}}}\n"
        );
        let ack = handle.enqueue_with_ack(
            1,
            Some(RequestId::Number(11)),
            StdioWritePayload::Raw(axum::body::Bytes::from(resp)),
            hook,
        );
        let res = tokio::time::timeout(std::time::Duration::from_secs(5), ack)
            .await
            .expect("failed final write must complete ack")
            .expect("ack channel open");
        assert!(
            res.is_err(),
            "EPIPE on final newline must return Err: {res:?}"
        );
        assert!(
            retired.load(Ordering::SeqCst),
            "EPIPE on final newline must retire the task"
        );
        assert_eq!(tasks.len(), 0);
    }

    // Case 2: Explicit `task.abort()` while worker is paused in `after_in_syscall` (before
    // `libc::write(2)` runs) with `pipe_r` still open: worker observes closed ack receiver,
    // skips `write(2)`, retires the task, and never emits `\n`.
    {
        let (pipe_r, pipe_w) = make_test_pipe();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let entered_tx = Arc::new(parking_lot::Mutex::new(Some(entered_tx)));
        let release_rx = Arc::new(parking_lot::Mutex::new(release_rx));
        let hooks = unix_stdout::OffloadedWriteTestHooks {
            after_in_syscall: Some(Arc::new(move |data| {
                if data == b"\n" {
                    if let Some(tx) = entered_tx.lock().take() {
                        let _ = tx.send(());
                    }
                    let _ = release_rx.lock().recv();
                }
            })),
            ..Default::default()
        };
        let writer_fd =
            unix_stdout::PollableFdWriter::from_owned_fd_with_hooks(pipe_w, hooks).unwrap();
        let (handle, task) = StdioWriterHandle::spawn_sink(writer_fd);
        let (tasks, task_id, retired, hook, _work_tx) = arm_test_task();
        let resp = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":12,\"result\":{{\"task\":{{\"taskId\":\"{task_id}\"}}}}}}\n"
        );
        let ack = handle.enqueue_with_ack(
            1,
            Some(RequestId::Number(12)),
            StdioWritePayload::Raw(axum::body::Bytes::from(resp)),
            hook,
        );
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("after_in_syscall gate did not engage");
        task.abort();
        let join_err = tokio::time::timeout(std::time::Duration::from_secs(2), task)
            .await
            .unwrap()
            .expect_err("aborted task must report JoinError");
        assert!(join_err.is_cancelled());
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(2), ack)
                .await
                .unwrap()
                .is_err()
        );

        // Release worker: it must skip `write(2)` and retire the task.
        drop(release_tx);
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        while !retired.load(Ordering::SeqCst) {
            assert!(
                Instant::now() < deadline,
                "aborted pre-syscall final write must retire task upon waking"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(tasks.len(), 0);
        // Verify the pipe reached EOF without receiving `\n`.
        let mut rest = Vec::new();
        std::io::Read::read_to_end(&mut std::fs::File::from(pipe_r), &mut rest).unwrap();
        assert!(
            !rest.contains(&b'\n'),
            "pre-syscall aborted write must not emit newline: {:?}",
            String::from_utf8_lossy(&rest)
        );
    }

    // Case 3: Real kernel-blocked `libc::write(2)` on `b"\n"` when `task.abort()` runs:
    // task stays unretired while blocked in the kernel; closing `pipe_r` (`EPIPE`) retires
    // it, while draining `pipe_r` delivers `\n` and preserves the task.
    for close_reader in [true, false] {
        let (pipe_r, pipe_w) = make_test_pipe();
        try_shrink_test_pipe(pipe_w.as_raw_fd());
        // SAFETY: `pipe_w` is an open owned descriptor for `dup(2)`.
        let dup_fd = unsafe { libc::dup(pipe_w.as_raw_fd()) };
        assert!(dup_fd >= 0);
        // SAFETY: `dup(2)` succeeded and returned a newly opened owned descriptor.
        let shared_w = unsafe { OwnedFd::from_raw_fd(dup_fd) };

        let (before_entered_tx, before_entered_rx) = std::sync::mpsc::channel::<()>();
        let (before_release_tx, before_release_rx) = std::sync::mpsc::channel::<()>();
        let (settled_tx, settled_rx) = std::sync::mpsc::channel::<()>();
        let before_entered_tx = Arc::new(parking_lot::Mutex::new(Some(before_entered_tx)));
        let before_release_rx = Arc::new(parking_lot::Mutex::new(before_release_rx));
        let settled_tx = Arc::new(parking_lot::Mutex::new(Some(settled_tx)));

        let hooks = unix_stdout::OffloadedWriteTestHooks {
            before_write: Some(Arc::new(move |data| {
                if data == b"\n" {
                    if let Some(tx) = before_entered_tx.lock().take() {
                        let _ = tx.send(());
                    }
                    let _ = before_release_rx.lock().recv();
                }
            })),
            after_write: Some(Arc::new(move |data, n| {
                if n > 0
                    && data[..n].contains(&b'\n')
                    && let Some(tx) = settled_tx.lock().take()
                {
                    let _ = tx.send(());
                }
            })),
            ..Default::default()
        };
        let writer_fd =
            unix_stdout::PollableFdWriter::from_owned_fd_offloaded_with_hooks(pipe_w, false, hooks)
                .unwrap();
        let (handle, task) = StdioWriterHandle::spawn_sink(writer_fd);
        let (tasks, task_id, retired, hook, _work_tx) = arm_test_task();
        let resp = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":13,\"result\":{{\"task\":{{\"taskId\":\"{task_id}\"}}}}}}\n"
        );
        let resp_body_len = resp.len() - 1;
        let ack = handle.enqueue_with_ack(
            1,
            Some(RequestId::Number(13)),
            StdioWritePayload::Raw(axum::body::Bytes::from(resp)),
            hook,
        );

        before_entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("before_write gate did not engage");
        // Fill the pipe completely via `shared_w` (aligning past the body bytes already
        // in the pipe so Linux cannot coalesce `\n`), then let `mcp-stdio-write` enter
        // real blocking kernel `libc::write(2)` on `b"\n"`.
        fill_shared_pipe_until_not_writable(shared_w.as_raw_fd(), resp_body_len);
        drop(shared_w);
        drop(before_release_tx);

        // Wait until the worker enters `FINAL_COMMIT_IN_SYSCALL` (blocking in `write(2)`).
        let enter_deadline = Instant::now() + std::time::Duration::from_secs(5);
        while handle.active_final_commit_state() != Some(FINAL_COMMIT_IN_SYSCALL) {
            assert!(Instant::now() < enter_deadline);
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        // Give the worker thread a brief window to enter kernel `write(2)` on the full pipe.
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;

        task.abort();
        let join_err = tokio::time::timeout(std::time::Duration::from_secs(2), task)
            .await
            .unwrap()
            .expect_err("aborted task must report JoinError");
        assert!(join_err.is_cancelled());
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(2), ack)
                .await
                .unwrap()
                .is_err()
        );

        // While kernel `write(2)` remains blocked, the task stays unretired.
        assert!(
            !retired.load(Ordering::SeqCst),
            "close_reader={close_reader}: task must stay unretired while kernel write(2) is still blocked"
        );

        if close_reader {
            drop(pipe_r);
            let deadline = Instant::now() + std::time::Duration::from_secs(2);
            while !retired.load(Ordering::SeqCst) {
                assert!(
                    Instant::now() < deadline,
                    "closing pipe_r (EPIPE) on blocked newline write must retire task"
                );
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            assert_eq!(tasks.len(), 0);
        } else {
            // Drain the pipe so kernel `write(2)` delivers `\n`.
            let mut all = Vec::new();
            let reader = std::thread::spawn(move || {
                let _ = std::io::Read::read_to_end(&mut std::fs::File::from(pipe_r), &mut all);
                all
            });
            settled_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("draining pipe must let blocked kernel write(2) settle");
            let drained = reader.join().unwrap();
            assert!(
                drained.ends_with(b"\n"),
                "draining pipe must deliver the terminating newline"
            );
            assert!(
                !retired.load(Ordering::SeqCst),
                "delivered blocked newline write must disarm retirement hook"
            );
            assert_eq!(tasks.len(), 1);
            assert!(tasks.get_retained("owner-1", &task_id).is_ok());
        }
    }
}

/// Regression: `CreditedStdioTransport::receive` MUST be cancellation-safe across
/// `check_in_flight_request().await` so `rmcp`'s unbiased `tokio::select!` never drops a
/// valid reused request or resets its wait deadline when a competing branch wins.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn stdio_receive_cancellation_safe_across_offloaded_commit_wait() {
    use std::io::BufRead;

    // Part 1: Deterministic `tokio::select!` cancellation directly on `transport.receive()`
    // while parked in `FINAL_COMMIT_IN_SYSCALL` (`before_commit` gate).
    {
        let (pipe_r, pipe_w) = make_test_pipe();
        let (commit_entered_tx, commit_entered_rx) = std::sync::mpsc::channel::<()>();
        let (commit_release_tx, commit_release_rx) = std::sync::mpsc::channel::<()>();
        let commit_entered_tx = Arc::new(parking_lot::Mutex::new(Some(commit_entered_tx)));
        let commit_release_rx = Arc::new(parking_lot::Mutex::new(commit_release_rx));

        let hooks = unix_stdout::OffloadedWriteTestHooks {
            before_commit: Some(Arc::new(move |data, n| {
                if n > 0 && data[..n].contains(&b'\n') {
                    if let Some(tx) = commit_entered_tx.lock().take() {
                        let _ = tx.send(());
                    }
                    let _ = commit_release_rx.lock().recv();
                }
            })),
            ..Default::default()
        };
        let writer_fd =
            unix_stdout::PollableFdWriter::from_owned_fd_with_hooks(pipe_w, hooks).unwrap();
        let (handle, task) = StdioWriterHandle::spawn_sink(writer_fd);
        let mut guard = StdioWriterGuard {
            handle: handle.clone(),
            task: Some(task),
        };
        let (mut in_writer, in_reader) = tokio::io::duplex(4096);
        let mut transport = CreditedStdioTransport::new(
            1,
            Arc::new(tokio::sync::Mutex::new(BufReader::new(in_reader))),
            handle.clone(),
            30.0,
        );

        let ack1 = handle.enqueue_with_ack(
            1,
            Some(RequestId::Number(1)),
            StdioWritePayload::Raw(axum::body::Bytes::from_static(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n",
            )),
            None,
        );
        commit_entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("before_commit gate did not engage after newline write");

        // Client observes `\n` while `mcp-stdio-write` is still returning from `write(2)`.
        let mut pipe_reader = std::io::BufReader::new(std::fs::File::from(pipe_r));
        let mut first_line = String::new();
        pipe_reader.read_line(&mut first_line).unwrap();
        let v1: Value = serde_json::from_str(&first_line).unwrap();
        assert_eq!(v1["id"], 1);

        // Client immediately reuses id 1, followed by id 2.
        in_writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n",
            )
            .await
            .unwrap();
        in_writer.flush().await.unwrap();

        // Cancel `transport.receive()` via a competing `tokio::select!` branch after it
        // has consumed id 1 and parked in `check_in_flight_request().await`.
        let cancelled_first = tokio::select! {
            _ = transport.receive() => false,
            () = tokio::time::sleep(std::time::Duration::from_millis(30)) => true,
        };
        assert!(
            cancelled_first,
            "receive() should have parked on before_commit gate"
        );
        let saved_deadline = transport
            .pending_request
            .as_ref()
            .expect("cancelled receive() must preserve parsed request on self")
            .commit_wait_deadline
            .expect("cancelled receive() must preserve initialized commit wait deadline");

        // A second competing cancellation MUST NOT reset/extend `commit_wait_deadline`.
        let cancelled_second = tokio::select! {
            _ = transport.receive() => false,
            () = tokio::time::sleep(std::time::Duration::from_millis(30)) => true,
        };
        assert!(cancelled_second);
        assert_eq!(
            transport
                .pending_request
                .as_ref()
                .and_then(|p| p.commit_wait_deadline),
            Some(saved_deadline),
            "repeated select! cancellations must not reset commit_wait_deadline"
        );

        // Release `before_commit`; next poll MUST deliver the preserved id 1 exactly once,
        // followed by id 2.
        drop(commit_release_tx);
        let first_received =
            tokio::time::timeout(std::time::Duration::from_secs(5), transport.receive())
                .await
                .unwrap()
                .expect("preserved reused id 1 must be delivered after select! cancellation");
        match first_received {
            ClientJsonRpcMessage::Request(req) => assert_eq!(req.id, RequestId::Number(1)),
            other => panic!("expected preserved id 1, got {other:?}"),
        }
        let second_received =
            tokio::time::timeout(std::time::Duration::from_secs(5), transport.receive())
                .await
                .unwrap()
                .expect("subsequent id 2 request");
        match second_received {
            ClientJsonRpcMessage::Request(req) => assert_eq!(req.id, RequestId::Number(2)),
            other => panic!("expected id 2, got {other:?}"),
        }
        ack1.await.unwrap().unwrap();
        guard.drain(STDIO_EOF_DRAIN_TIMEOUT).await.unwrap();
        drop(guard);
    }

    // Part 2: End-to-end through `serve_sink` / `Adapter::serve` with delayed offloaded
    // commit reporting and competing `rmcp` `response_send_tasks` / `sink_proxy_rx` traffic.
    {
        let dir = tempfile::tempdir().unwrap();
        let cfg = super::super::McpConfig::default();
        let state = Arc::new(
            crate::state::AppState::new(
                dir.path(),
                sparkles::store::StoreOptions::default(),
                cfg.max_timeout,
            )
            .unwrap(),
        );
        let server = McpServer::new(state, cfg);

        let (pipe_r, pipe_w) = make_test_pipe();
        let delay_enabled = Arc::new(AtomicBool::new(false));
        let delay_flag = delay_enabled.clone();
        let hooks = unix_stdout::OffloadedWriteTestHooks {
            before_commit: Some(Arc::new(move |data, n| {
                if delay_flag.load(Ordering::SeqCst) && n > 0 && data[..n].contains(&b'\n') {
                    std::thread::sleep(std::time::Duration::from_millis(8));
                }
            })),
            ..Default::default()
        };
        let writer_fd =
            unix_stdout::PollableFdWriter::from_owned_fd_with_hooks(pipe_w, hooks).unwrap();
        let (mut in_writer, in_reader) = tokio::io::duplex(16 << 10);
        let serve_handle = tokio::spawn(serve_sink(Adapter::new(server), in_reader, writer_fd));

        let mut pipe_reader = std::io::BufReader::new(std::fs::File::from(pipe_r));
        let (line_tx, mut line_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let reader_thread = std::thread::spawn(move || {
            let mut line = String::new();
            loop {
                line.clear();
                match pipe_reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        if line_tx.send(line.clone()).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        // Initialize MCP session cleanly.
        in_writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-11-25\",\"capabilities\":{},\"clientInfo\":{\"name\":\"cancel-safe\",\"version\":\"1\"}}}\n",
            )
            .await
            .unwrap();
        in_writer.flush().await.unwrap();
        let init_line = tokio::time::timeout(std::time::Duration::from_secs(5), line_rx.recv())
            .await
            .unwrap()
            .expect("initialize response");
        let init_v: Value = serde_json::from_str(&init_line).unwrap();
        assert_eq!(init_v["id"], 0);
        assert!(init_v.get("result").is_some(), "{init_v}");

        in_writer
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .await
            .unwrap();
        in_writer.flush().await.unwrap();

        // Enable `before_commit` delay so every terminating `\n` pauses in
        // `FINAL_COMMIT_IN_SYSCALL` after becoming readable, forcing immediate sequential
        // reuses of `id=1` to park in `receive()` while competing `rmcp` branches
        // (`sink_proxy_rx` from concurrent pings and `response_send_tasks`) fire.
        delay_enabled.store(true, Ordering::SeqCst);

        in_writer
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
            .await
            .unwrap();
        in_writer.flush().await.unwrap();

        for round in 0..20usize {
            let competing_id = 1000 + round as i64;
            // Wait for `id=1` response (and drain any prior competing response).
            let mut saw_id_1 = false;
            while !saw_id_1 {
                let line = tokio::time::timeout(std::time::Duration::from_secs(5), line_rx.recv())
                    .await
                    .unwrap_or_else(|_| {
                        panic!("round {round}: reused id=1 request was dropped by rmcp")
                    })
                    .expect("response line from serve_sink");
                let v: Value = serde_json::from_str(&line).unwrap();
                assert!(
                    v.get("result").is_some(),
                    "round {round}: unexpected error response {v}"
                );
                if v["id"] == 1 {
                    saw_id_1 = true;
                }
            }
            // Immediately reuse `id=1` alongside a competing ping so `rmcp`'s unbiased
            // `tokio::select!` races `transport.receive()` against `sink_proxy_rx` and
            // `response_send_tasks`.
            let batch = format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}}\n{{\"jsonrpc\":\"2.0\",\"id\":{competing_id},\"method\":\"ping\"}}\n"
            );
            in_writer.write_all(batch.as_bytes()).await.unwrap();
            in_writer.flush().await.unwrap();
        }

        // Drain final `id=1` and competing responses.
        let mut saw_final_id_1 = false;
        let mut saw_final_competing = false;
        while !(saw_final_id_1 && saw_final_competing) {
            let line = tokio::time::timeout(std::time::Duration::from_secs(5), line_rx.recv())
                .await
                .expect("final reused id=1 or competing response dropped")
                .expect("final response line");
            let v: Value = serde_json::from_str(&line).unwrap();
            assert!(v.get("result").is_some(), "unexpected error {v}");
            if v["id"] == 1 {
                saw_final_id_1 = true;
            } else if v["id"] == 1019 {
                saw_final_competing = true;
            }
        }

        drop(in_writer);
        tokio::time::timeout(std::time::Duration::from_secs(5), serve_handle)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let _ = reader_thread.join();
    }
}

/// Run `op` (including its `Runtime` and `StdioWriterGuard` lifetimes and failure
/// unwinding) on a worker thread under a bounded outer watchdog while the test runner
/// thread owns only the separate blocker-release handle. If `op` or its unwind stalls
/// past `budget`, the watchdog releases the blocker, waits at most a bounded 500 ms grace
/// period, detaches any still-wedged worker thread, and panics cleanly on the runner
/// thread without touching `queue.lock()` or `Runtime::drop`.
#[cfg(unix)]
fn run_bounded_with_blocker_release<T: Send + 'static>(
    budget: std::time::Duration,
    label: &str,
    op: impl FnOnce() -> T + Send + 'static,
    release_blocker_on_timeout: impl FnOnce(),
) -> T {
    type WorkerResult<T> = Result<(T, std::time::Duration), Box<dyn std::any::Any + Send>>;
    let (done_tx, done_rx) = std::sync::mpsc::channel::<WorkerResult<T>>();
    let worker = std::thread::spawn(move || {
        let start = Instant::now();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(op))
            .map(|val| (val, start.elapsed()));
        let _ = done_tx.send(res);
    });
    match done_rx.recv_timeout(budget) {
        Ok(Ok((val, elapsed))) => {
            let _ = worker.join();
            assert!(
                elapsed < budget,
                "{label}: operation took {elapsed:?} (budget {budget:?})"
            );
            val
        }
        Ok(Err(payload)) => {
            release_blocker_on_timeout();
            let _ = worker.join();
            std::panic::resume_unwind(payload);
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            release_blocker_on_timeout();
            // Bounded cleanup wait: if a deadlock survives releasing the blocker, detach
            // the wedged thread and panic immediately instead of blocking in `join()`.
            if done_rx
                .recv_timeout(std::time::Duration::from_millis(500))
                .is_ok()
            {
                let _ = worker.join();
            }
            panic!("{label}: stalled past {budget:?} while offloaded write remained blocked");
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            release_blocker_on_timeout();
            let _ = worker.join();
            panic!("{label}: worker thread exited unexpectedly");
        }
    }
}

/// Regression: when a potentially blocking stdout descriptor blocks inside `write(2)`
/// (both at the terminating newline boundary and in a real unmocked kernel pipe stall),
/// `StdioQueue`'s mutex MUST NOT be held, EOF drain timeout completes cleanly, armed
/// task retirement hooks obey the single-owner cleanup contract, and dropping the Tokio
/// runtime MUST NOT hang even while the stalled write remains wedged past runtime shutdown.
#[cfg(unix)]
#[test]
fn stdio_blocked_offloaded_newline_write_allows_bounded_eof_teardown() {
    use std::os::fd::AsRawFd;

    // Subcase 1: Controlled blocking gate at the exact `\n` write boundary on a real OS
    // pipe, independent of platform pipe-resizing watermarks (such as XNU 16 KiB -> 64 KiB).
    // Keep `rt` and `StdioWriterGuard` strictly on the watched worker thread while the
    // test runner owns only the separate blocker-release handle.
    {
        let (pipe_r, pipe_w) = make_test_pipe();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = Arc::new(parking_lot::Mutex::new(release_rx));
        let entered_tx = Arc::new(parking_lot::Mutex::new(Some(entered_tx)));
        let blocker = Arc::new(parking_lot::Mutex::new(Some((release_tx, pipe_r))));
        let retired = Arc::new(AtomicBool::new(false));
        let hooks = unix_stdout::OffloadedWriteTestHooks {
            before_write: Some(Arc::new(move |data| {
                if data == b"\n" {
                    if let Some(tx) = entered_tx.lock().take() {
                        let _ = tx.send(());
                    }
                    let _ = release_rx.lock().recv();
                }
            })),
            ..Default::default()
        };

        let worker_blocker = blocker.clone();
        let worker_retired = retired.clone();
        let timeout_blocker = blocker.clone();
        run_bounded_with_blocker_release(
            std::time::Duration::from_secs(10),
            "controlled before_write newline gate fixture",
            move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .unwrap();

                rt.block_on(async {
                    let writer_fd =
                        unix_stdout::PollableFdWriter::from_owned_fd_offloaded_with_hooks(
                            pipe_w, false, hooks,
                        )
                        .unwrap();
                    assert!(!writer_fd.supports_sync_commit());
                    let (handle, task) = StdioWriterHandle::spawn_sink(writer_fd);
                    let mut guard = StdioWriterGuard {
                        handle: handle.clone(),
                        task: Some(task),
                    };

                    let mut frame = vec![b'b'; 64];
                    frame.push(b'\n');

                    let slot = ResponseSlot::open();
                    let flag = worker_retired.clone();
                    assert!(slot.arm_cancel_hook(move || flag.store(true, Ordering::SeqCst)));
                    let (_, hook) = slot.take_with_cancel_hook();
                    let ack = handle.enqueue_with_ack(
                        1,
                        Some(RequestId::Number(42)),
                        StdioWritePayload::Raw(axum::body::Bytes::from(frame)),
                        hook,
                    );

                    // Wait for the offloaded writer thread to enter the blocked `\n` write.
                    entered_rx
                        .recv_timeout(std::time::Duration::from_secs(5))
                        .expect("offloaded writer did not reach terminating newline boundary");
                    let readable = {
                        let guard_b = worker_blocker.lock();
                        let pipe_r_fd = guard_b.as_ref().expect("pipe_r still held").1.as_raw_fd();
                        let mut readable: libc::c_int = 0;
                        // SAFETY: `pipe_r_fd` is an open pipe fd and `&mut readable` is writable `c_int` storage for `FIONREAD`.
                        let rc = unsafe { libc::ioctl(pipe_r_fd, libc::FIONREAD, &mut readable) };
                        assert_eq!(rc, 0);
                        readable
                    };
                    assert_eq!(
                        readable, 64,
                        "all body bytes must be in the pipe while newline is blocked"
                    );

                    // `queue.lock()` MUST NOT be held while the offloaded newline write is
                    // stalled; both these probes and any unwind through `guard`/`rt` drop
                    // run under the outer watchdog.
                    let probe_start = Instant::now();
                    let in_flight = handle.has_in_flight_request(1, &RequestId::Number(42));
                    handle.cancel_request(1, &RequestId::Number(999));
                    assert!(
                        probe_start.elapsed() < std::time::Duration::from_secs(2),
                        "queue-lock probes stalled: {:?}",
                        probe_start.elapsed()
                    );
                    assert!(
                        in_flight,
                        "request ID must stay reserved while offloaded newline write is stalled"
                    );
                    assert!(
                        !worker_retired.load(Ordering::SeqCst),
                        "retirement hook must stay armed while stalled newline write is active"
                    );

                    let drain_start = Instant::now();
                    let drain_timeout = std::time::Duration::from_millis(80);
                    tokio::time::timeout(
                        std::time::Duration::from_secs(2),
                        guard.drain(drain_timeout),
                    )
                    .await
                    .expect(
                        "EOF drain must not deadlock on queue.lock() while stdout write is blocked",
                    )
                    .unwrap_err();
                    assert!(drain_start.elapsed() >= drain_timeout);
                    assert!(guard.task.is_some());

                    drop(guard);
                    let err = tokio::time::timeout(std::time::Duration::from_secs(2), ack)
                        .await
                        .unwrap();
                    assert!(
                        err.is_err() || matches!(err, Ok(Err(_))),
                        "aborted stalled write must not report Ok(()): {err:?}"
                    );
                    // Because ownership of `CancelHook` transferred to the submitted `\n`
                    // write job, retirement stays deferred until that pending write resolves.
                    assert!(
                        !worker_retired.load(Ordering::SeqCst),
                        "pending submitted final write must defer retirement until it resolves"
                    );
                });

                // Dropping the Tokio runtime MUST return promptly even while the offloaded
                // write remains blocked (gate NOT yet released).
                let drop_start = Instant::now();
                drop(rt);
                assert!(
                    drop_start.elapsed() < std::time::Duration::from_secs(2),
                    "controlled before_write runtime drop stalled: {:?}",
                    drop_start.elapsed()
                );
            },
            move || {
                drop(timeout_blocker.lock().take());
            },
        );

        // Release the blocker on the test runner thread: the unblocked worker observes the
        // closed ack receiver (without writing `\n`) and retires the task promptly.
        drop(blocker.lock().take());
        let retire_deadline = Instant::now() + std::time::Duration::from_secs(2);
        while !retired.load(Ordering::SeqCst) {
            assert!(
                Instant::now() < retire_deadline,
                "unblocking aborted submitted final write must settle and fire retirement hook"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    // Subcase 2: Unmocked kernel `libc::write(2)` stall on a real full OS pipe whose frame
    // (256 KiB) exceeds both Linux pipe capacities and XNU's 64 KiB `BIG_PIPE_SIZE`.
    // Because the stall happens during body bytes BEFORE `\n` is submitted, teardown MUST
    // retire the task immediately while `pipe_r` is still open and kernel `write(2)` is
    // still blocked, and dropping `rt` MUST complete within 2 s while `pipe_r` stays open.
    {
        let (pipe_r, pipe_w) = make_test_pipe();
        try_shrink_test_pipe(pipe_w.as_raw_fd());
        let pipe_r_blocker = Arc::new(parking_lot::Mutex::new(Some(pipe_r)));
        let worker_blocker = pipe_r_blocker.clone();
        let timeout_blocker = pipe_r_blocker.clone();

        run_bounded_with_blocker_release(
            std::time::Duration::from_secs(10),
            "unmocked full-pipe kernel write(2) fixture",
            move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .unwrap();

                rt.block_on(async {
                    let writer_fd =
                        unix_stdout::PollableFdWriter::from_owned_fd_offloaded(pipe_w, false)
                            .unwrap();
                    let (handle, task) = StdioWriterHandle::spawn_sink(writer_fd);
                    let mut guard = StdioWriterGuard {
                        handle: handle.clone(),
                        task: Some(task),
                    };

                    let frame_len = 256 << 10;
                    let mut frame = vec![b'b'; frame_len - 1];
                    frame.push(b'\n');

                    let retired = Arc::new(AtomicBool::new(false));
                    let slot = ResponseSlot::open();
                    let flag = retired.clone();
                    assert!(slot.arm_cancel_hook(move || flag.store(true, Ordering::SeqCst)));
                    let (_, hook) = slot.take_with_cancel_hook();
                    let ack = handle.enqueue_with_ack(
                        1,
                        Some(RequestId::Number(43)),
                        StdioWritePayload::Raw(axum::body::Bytes::from(frame)),
                        hook,
                    );

                    // Wait until the real OS pipe fills and stalls inside kernel `libc::write(2)`.
                    let deadline = Instant::now() + std::time::Duration::from_secs(5);
                    let mut last_readable = 0i32;
                    let mut stable_since: Option<Instant> = None;
                    loop {
                        let readable = {
                            let guard_b = worker_blocker.lock();
                            let pipe_r_fd =
                                guard_b.as_ref().expect("pipe_r still held").as_raw_fd();
                            let mut readable: libc::c_int = 0;
                            // SAFETY: `pipe_r_fd` is an open pipe fd and `&mut readable` is writable `c_int` storage for `FIONREAD`.
                            let rc =
                                unsafe { libc::ioctl(pipe_r_fd, libc::FIONREAD, &mut readable) };
                            assert_eq!(rc, 0);
                            readable
                        };
                        assert!(
                            (readable as usize) < frame_len,
                            "256 KiB frame unexpectedly fit in OS pipe without blocking"
                        );
                        if readable > 0 && readable == last_readable {
                            if stable_since.is_some_and(|t| {
                                t.elapsed() >= std::time::Duration::from_millis(40)
                            }) {
                                break;
                            }
                        } else {
                            last_readable = readable;
                            stable_since = (readable > 0).then(Instant::now);
                        }
                        assert!(
                            Instant::now() < deadline,
                            "OS pipe did not stall inside kernel write(2) (readable={readable})"
                        );
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    }

                    let probe_start = Instant::now();
                    let in_flight = handle.has_in_flight_request(1, &RequestId::Number(43));
                    handle.cancel_request(1, &RequestId::Number(999));
                    assert!(
                        probe_start.elapsed() < std::time::Duration::from_secs(2),
                        "unmocked full-pipe queue-lock probe stalled: {:?}",
                        probe_start.elapsed()
                    );
                    assert!(in_flight);

                    let drain_timeout = std::time::Duration::from_millis(80);
                    tokio::time::timeout(
                        std::time::Duration::from_secs(2),
                        guard.drain(drain_timeout),
                    )
                    .await
                    .expect("EOF drain must not deadlock while kernel write(2) is blocked")
                    .unwrap_err();
                    assert!(guard.task.is_some());

                    drop(guard);
                    let err = tokio::time::timeout(std::time::Duration::from_secs(2), ack)
                        .await
                        .unwrap();
                    assert!(err.is_err() || matches!(err, Ok(Err(_))), "{err:?}");
                    let retire_deadline = Instant::now() + std::time::Duration::from_secs(2);
                    while !retired.load(Ordering::SeqCst) {
                        assert!(Instant::now() < retire_deadline);
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    }
                });

                // Runtime drop MUST complete while `pipe_r` is STILL open and kernel
                // `write(2)` is STILL blocked.
                let drop_start = Instant::now();
                drop(rt);
                assert!(
                    drop_start.elapsed() < std::time::Duration::from_secs(2),
                    "unmocked full-pipe runtime drop stalled: {:?}",
                    drop_start.elapsed()
                );
            },
            move || {
                drop(timeout_blocker.lock().take());
            },
        );

        // Release `pipe_r` on the test runner thread only after verifying runtime shutdown.
        drop(pipe_r_blocker.lock().take());
    }
}

#[tokio::test]
async fn stdio_full_window_keeps_cancellation_available_and_counts_queued_replies() {
    use crate::mcp::admission::MIN_REQUEST_SLOTS;
    use std::fmt::Write;

    let mut input = String::new();
    for id in 0..=MIN_REQUEST_SLOTS {
        writeln!(input, r#"{{"jsonrpc":"2.0","id":{id},"method":"ping"}}"#).unwrap();
    }
    input.push_str(concat!(
        r#"{"jsonrpc":"2.0","id":"cancel","method":"tasks/cancel","params":{"taskId":"task"}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":"next","method":"ping"}"#,
    ));
    let (mut reader, writer) = tokio::io::duplex(1);
    let (handle, task) = StdioWriterHandle::spawn(writer);
    let mut transport = CreditedStdioTransport::new(
        1,
        Arc::new(tokio::sync::Mutex::new(BufReader::new(
            std::io::Cursor::new(input.into_bytes()),
        ))),
        handle.clone(),
        30.0,
    );
    for _ in 0..MIN_REQUEST_SLOTS {
        assert!(matches!(
            transport.receive().await,
            Some(ClientJsonRpcMessage::Request(_))
        ));
    }
    let reply = transport.send(ServerJsonRpcMessage::error(
        McpError::internal_error("test", None),
        Some(RequestId::Number(0)),
    ));
    let Some(ClientJsonRpcMessage::Request(cancel)) = transport.receive().await else {
        panic!()
    };
    assert_eq!(cancel.request.method(), "tasks/cancel");
    drop(cancel);
    assert!(matches!(
        transport.receive().await,
        Some(ClientJsonRpcMessage::Notification(_))
    ));
    assert!(!transport.pending.contains_key(&RequestId::Number(1)));
    let Some(ClientJsonRpcMessage::Request(next)) = transport.receive().await else {
        panic!()
    };
    assert_eq!(next.id.to_string(), "next");
    handle.begin_drain();
    let mut bytes = String::new();
    reader.read_to_string(&mut bytes).await.unwrap();
    reply.await.unwrap();
    task.await.unwrap();
    let messages: Vec<Value> = bytes
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1]["id"], MIN_REQUEST_SLOTS);
    assert_eq!(messages[1]["error"]["code"], -32000);
    assert_eq!(messages[1]["error"]["data"]["commitState"], "not_started");
}
