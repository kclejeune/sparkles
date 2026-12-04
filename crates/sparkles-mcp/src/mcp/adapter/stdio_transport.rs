//! Newline-delimited JSON-RPC stdio transport and server entry points.

use super::Adapter;
#[cfg(any(test, feature = "failpoints", not(unix)))]
use super::stdio_commit::GenericAsyncWrite;
use super::stdio_commit::{
    EnqueueRaw, InFlightCheck, ObservedCommitAttempt, STDIO_EOF_DRAIN_TIMEOUT, StdioWrite,
    StdioWritePayload,
};
use super::stdio_writer::{StdioWriterGuard, StdioWriterHandle};
#[cfg(unix)]
use super::unix_stdout;
use crate::mcp::McpServer;
use crate::mcp::retained::ResponseSlot;
use rmcp::model::{
    ClientJsonRpcMessage, ClientNotification, GetExtensions, RequestId, ServerJsonRpcMessage,
};
use rmcp::service::{RoleServer, ServerInitializeError};
use rmcp::transport::Transport as RmcpTransport;
use rmcp::{ErrorData as McpError, ServiceExt};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
#[cfg(any(test, feature = "failpoints", not(unix)))]
use tokio::io::AsyncWrite;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};

fn should_ignore_stdio_notification(json_value: &Value) -> bool {
    if json_value.get("id").is_some() {
        return false;
    }
    let Some(method) = json_value.get("method").and_then(Value::as_str) else {
        return false;
    };
    !matches!(
        method,
        "initialize"
            | "ping"
            | "server/discover"
            | "prompts/get"
            | "prompts/list"
            | "resources/list"
            | "resources/read"
            | "resources/subscribe"
            | "resources/unsubscribe"
            | "resources/templates/list"
            | "subscriptions/listen"
            | "tools/call"
            | "tools/list"
            | "completion/complete"
            | "elicitation/create"
            | "logging/setLevel"
            | "roots/list"
            | "sampling/createMessage"
            | "notifications/cancelled"
            | "notifications/initialized"
            | "notifications/message"
            | "notifications/progress"
            | "notifications/prompts/list_changed"
            | "notifications/resources/list_changed"
            | "notifications/resources/updated"
            | "notifications/roots/list_changed"
            | "notifications/subscriptions/acknowledged"
            | "notifications/tools/list_changed"
    )
}

/// Incoming parsed request preserved across `receive()` polls so `rmcp`'s
/// `tokio::select!` cancellation never drops a request, extends its commit-wait
/// deadline, or forgets which specific offloaded commit attempt it parked on.
pub(super) struct PendingIncomingRequest {
    msg: ClientJsonRpcMessage,
    pub(super) commit_wait_deadline: Option<Instant>,
    commit_wait_attempt: Option<ObservedCommitAttempt>,
}

/// Qualified newline-delimited JSON-RPC transport for `sparkles mcp` over stdio.
///
/// Attaches a [`ResponseSlot`] to each incoming request, rejects duplicate in-flight
/// request IDs (including responses still queued or active in the writer) without
/// overwriting active ownership, drops slots and unwritten queued frames immediately on
/// `notifications/cancelled` or transport close/drop, and encodes staged responses under
/// their originating query credit into `Bytes::from_owner(FrameOwner)`, holding that
/// credit across the dedicated writer task until the frame leaves the process.
pub(super) struct CreditedStdioTransport<R> {
    session_id: u64,
    input: Arc<tokio::sync::Mutex<BufReader<R>>>,
    writer: StdioWriterHandle,
    line_buf: Vec<u8>,
    pending_error: Option<axum::body::Bytes>,
    pub(super) pending_request: Option<PendingIncomingRequest>,
    pub(super) pending: HashMap<RequestId, ResponseSlot>,
    closed: Arc<AtomicBool>,
    max_timeout_secs: f64,
}

impl<R> Drop for CreditedStdioTransport<R> {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Relaxed);
        for (_, slot) in self.pending.drain() {
            slot.close();
        }
        self.writer.cancel_session_staged(self.session_id);
    }
}

impl<R> CreditedStdioTransport<R>
where
    R: AsyncRead + Send + Unpin + 'static,
{
    pub(super) fn new(
        session_id: u64,
        input: Arc<tokio::sync::Mutex<BufReader<R>>>,
        writer: StdioWriterHandle,
        max_timeout_secs: f64,
    ) -> Self {
        Self {
            session_id,
            input,
            writer,
            line_buf: Vec::new(),
            pending_error: None,
            pending_request: None,
            pending: HashMap::new(),
            closed: Arc::new(AtomicBool::new(false)),
            max_timeout_secs,
        }
    }
}

impl<R> RmcpTransport<RoleServer> for CreditedStdioTransport<R>
where
    R: AsyncRead + Send + Unpin + 'static,
{
    type Error = std::io::Error;

    fn send(
        &mut self,
        item: ServerJsonRpcMessage,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        let request_id = match &item {
            ServerJsonRpcMessage::Response(resp) => Some(resp.id.clone()),
            ServerJsonRpcMessage::Error(err) => err.id.clone(),
            _ => None,
        };
        let (staged, cancel_hook) = request_id
            .as_ref()
            .and_then(|id| self.pending.remove(id))
            .map_or((None, None), |slot| slot.take_with_cancel_hook());
        let closed = self.closed.load(Ordering::Relaxed);
        if closed {
            drop(staged);
            drop(cancel_hook);
            return futures_util::future::Either::Left(std::future::ready(Err(
                std::io::Error::new(std::io::ErrorKind::NotConnected, "Transport is closed"),
            )));
        }
        let payload = match staged {
            Some(staged) => StdioWritePayload::Staged {
                staged: Box::new(staged),
                max_timeout_secs: self.max_timeout_secs,
            },
            None => match serde_json::to_vec(&item) {
                Ok(mut buf) => {
                    buf.push(b'\n');
                    StdioWritePayload::Raw(axum::body::Bytes::from(buf))
                }
                Err(e) => {
                    drop(cancel_hook);
                    return futures_util::future::Either::Left(std::future::ready(Err(
                        std::io::Error::new(std::io::ErrorKind::InvalidData, e),
                    )));
                }
            },
        };
        let rx = self
            .writer
            .enqueue_with_ack(self.session_id, request_id, payload, cancel_hook);
        futures_util::future::Either::Right(async move {
            rx.await.unwrap_or_else(|_| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::NotConnected,
                    "Transport is closed",
                ))
            })
        })
    }

    async fn receive(&mut self) -> Option<ClientJsonRpcMessage> {
        loop {
            if let Some(err_bytes) = self.pending_error.take() {
                match self
                    .writer
                    .try_enqueue_raw_error(self.session_id, err_bytes)
                {
                    EnqueueRaw::Queued => {}
                    EnqueueRaw::Closed => return None,
                    EnqueueRaw::Full(err_bytes) => {
                        let needed = err_bytes.len();
                        self.pending_error = Some(err_bytes);
                        if !self.writer.wait_for_raw_error_space(needed).await {
                            return None;
                        }
                        continue;
                    }
                }
            }
            if self.pending_request.is_some() {
                let req_id = match &self
                    .pending_request
                    .as_ref()
                    .expect("pending_request checked above")
                    .msg
                {
                    ClientJsonRpcMessage::Request(req) => req.id.clone(),
                    _ => unreachable!("only ClientJsonRpcMessage::Request is buffered"),
                };
                let duplicate = if self.pending.contains_key(&req_id) {
                    true
                } else {
                    let pending_req = self
                        .pending_request
                        .as_mut()
                        .expect("pending_request checked above");
                    match self
                        .writer
                        .check_in_flight_request(
                            self.session_id,
                            &req_id,
                            &mut pending_req.commit_wait_deadline,
                            &mut pending_req.commit_wait_attempt,
                        )
                        .await
                    {
                        InFlightCheck::Free => false,
                        InFlightCheck::Duplicate => true,
                        InFlightCheck::Closed => {
                            self.pending_request = None;
                            return None;
                        }
                    }
                };
                let mut msg = self
                    .pending_request
                    .take()
                    .expect("pending_request preserved across await")
                    .msg;
                if duplicate {
                    let err_msg = ServerJsonRpcMessage::error(
                        McpError::invalid_request("duplicate in-flight request id", None),
                        Some(req_id),
                    );
                    if let Ok(mut buf) = serde_json::to_vec(&err_msg) {
                        buf.push(b'\n');
                        self.pending_error = Some(axum::body::Bytes::from(buf));
                    }
                    continue;
                }
                if let ClientJsonRpcMessage::Request(req) = &mut msg {
                    let slot = ResponseSlot::open();
                    req.request.extensions_mut().insert(slot.clone());
                    self.pending.insert(req.id.clone(), slot);
                }
                return Some(msg);
            }
            {
                let mut reader = self.input.lock().await;
                match reader.read_until(b'\n', &mut self.line_buf).await {
                    Ok(0) => return None,
                    Ok(_) => {}
                    Err(e) => {
                        tracing::error!(target: "sparkles::mcp::adapter", "Error reading from MCP stdio stream: {e}");
                        return None;
                    }
                }
            }
            let parsed = {
                let raw = self.line_buf.strip_suffix(b"\n").unwrap_or(&self.line_buf);
                let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
                let raw = raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(raw);
                if raw.is_empty() {
                    self.line_buf.clear();
                    continue;
                }
                match serde_json::from_slice::<ClientJsonRpcMessage>(raw) {
                    Ok(msg) => Ok(Some(msg)),
                    Err(e) => {
                        if let Ok(v) = serde_json::from_slice::<Value>(raw)
                            && should_ignore_stdio_notification(&v)
                        {
                            Ok(None)
                        } else {
                            Err(e)
                        }
                    }
                }
            };
            self.line_buf.clear();
            match parsed {
                Ok(Some(msg)) => {
                    match &msg {
                        ClientJsonRpcMessage::Request(_) => {
                            self.pending_request = Some(PendingIncomingRequest {
                                msg,
                                commit_wait_deadline: None,
                                commit_wait_attempt: None,
                            });
                            continue;
                        }
                        ClientJsonRpcMessage::Notification(n) => {
                            if let ClientNotification::CancelledNotification(cn) = &n.notification
                                && let Some(req_id) = &cn.params.request_id
                            {
                                if let Some(slot) = self.pending.remove(req_id) {
                                    slot.close();
                                }
                                self.writer.cancel_request(self.session_id, req_id);
                            }
                        }
                        _ => {}
                    }
                    return Some(msg);
                }
                Ok(None) => continue,
                Err(e) => match e.classify() {
                    serde_json::error::Category::Syntax | serde_json::error::Category::Eof => {
                        tracing::debug!(target: "sparkles::mcp::adapter", "Ignoring unparsable incoming MCP message: {e}");
                    }
                    serde_json::error::Category::Data | serde_json::error::Category::Io => {
                        tracing::debug!(target: "sparkles::mcp::adapter", "Protocol error on incoming MCP message: {e}");
                        let err_msg = ServerJsonRpcMessage::error(
                            McpError::invalid_request("Invalid request", None),
                            None,
                        );
                        if let Ok(mut buf) = serde_json::to_vec(&err_msg) {
                            buf.push(b'\n');
                            self.pending_error = Some(axum::body::Bytes::from(buf));
                        }
                    }
                },
            }
        }
    }

    async fn close(&mut self) -> Result<(), Self::Error> {
        self.closed.store(true, Ordering::Relaxed);
        self.pending_request = None;
        for (_, slot) in self.pending.drain() {
            slot.close();
        }
        self.writer.cancel_session_staged(self.session_id);
        Ok(())
    }
}

#[cfg(test)]
#[derive(Clone)]
pub(in crate::mcp) struct StdioWriterProbe(StdioWriterHandle);

#[cfg(test)]
impl StdioWriterProbe {
    pub(in crate::mcp) fn is_queued(&self, request_id: &RequestId) -> bool {
        let q = self.0.queue.lock();
        q.jobs
            .iter()
            .any(|j| j.request_id.as_ref() == Some(request_id))
    }
}

async fn serve_with_writer<R>(
    adapter: Adapter,
    input: R,
    writer: StdioWriterHandle,
    mut writer_guard: StdioWriterGuard,
) -> anyhow::Result<()>
where
    R: AsyncRead + Send + Unpin + 'static,
{
    let input = Arc::new(tokio::sync::Mutex::new(BufReader::new(input)));
    let max_timeout_secs = adapter.server.cfg().max_timeout.as_secs_f64();
    let mut session_id = 0u64;
    loop {
        session_id = session_id.wrapping_add(1);
        let transport = CreditedStdioTransport::new(
            session_id,
            input.clone(),
            writer.clone(),
            max_timeout_secs,
        );
        match adapter.clone().serve(transport).await {
            Ok(running) => {
                let reason = running.waiting().await?;
                tracing::debug!(target: "sparkles::mcp::adapter", "MCP session ended: {reason:?}");
                writer_guard.drain(STDIO_EOF_DRAIN_TIMEOUT).await;
                return Ok(());
            }
            Err(ServerInitializeError::ConnectionClosed(_)) => {
                writer_guard.drain(STDIO_EOF_DRAIN_TIMEOUT).await;
                return Ok(());
            }
            Err(e) => tracing::warn!(target: "sparkles::mcp::adapter", "MCP: {e}"),
        }
    }
}

#[cfg(test)]
pub(in crate::mcp) fn spawn_serve_with_probe<R, W>(
    adapter: Adapter,
    input: R,
    output: W,
) -> (
    StdioWriterProbe,
    tokio::task::JoinHandle<anyhow::Result<()>>,
)
where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    let (writer, writer_task) = StdioWriterHandle::spawn(output);
    let probe = StdioWriterProbe(writer.clone());
    let writer_guard = StdioWriterGuard {
        handle: writer.clone(),
        task: Some(writer_task),
    };
    let handle = tokio::spawn(serve_with_writer(adapter, input, writer, writer_guard));
    (probe, handle)
}

pub(super) async fn serve_sink<R, W>(adapter: Adapter, input: R, output: W) -> anyhow::Result<()>
where
    R: AsyncRead + Send + Unpin + 'static,
    W: StdioWrite,
{
    let (writer, writer_task) = StdioWriterHandle::spawn_sink(output);
    let writer_guard = StdioWriterGuard {
        handle: writer.clone(),
        task: Some(writer_task),
    };
    serve_with_writer(adapter, input, writer, writer_guard).await
}

/// Serve newline-delimited JSON-RPC on `input`/`output` until the input closes.
///
/// rmcp ends a session whose first message is not a valid opening request (a stray
/// notification, a request without the per-request `_meta` of the stateless era),
/// after answering it where there is something to answer. The session is then started
/// again on the same streams, so one bad message never ends the process and no later
/// message is lost.
#[cfg(any(test, feature = "failpoints", not(unix)))]
pub async fn serve<R, W>(adapter: Adapter, input: R, output: W) -> anyhow::Result<()>
where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    serve_sink(adapter, input, GenericAsyncWrite(output)).await
}

/// `sparkles mcp`: JSON-RPC on stdin/stdout. Nothing else is written to stdout.
pub async fn serve_stdio(server: McpServer) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        let output = unix_stdout::PollableFdWriter::stdout()?;
        serve_sink(Adapter::new(server), tokio::io::stdin(), output).await
    }
    #[cfg(not(unix))]
    {
        serve(
            Adapter::new(server),
            tokio::io::stdin(),
            tokio::io::stdout(),
        )
        .await
    }
}
