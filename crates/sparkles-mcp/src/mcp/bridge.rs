//! `sparkles mcp --url URL`: a stdio-to-HTTP bridge for MCP hosts that launch stdio
//! servers, to a running `sparkles serve --mcp`. Each accepted JSON-RPC line on stdin is sent as
//! one POST to `URL/mcp`, with the headers the Streamable HTTP transport requires, and
//! each message of the answer (a JSON body or an SSE stream) is written to stdout as one
//! line. The server does the work and its permissions apply: the bridge sends the bearer
//! token of `--token`, of `SPARKLES_TOKEN`, or of the saved `sparkles auth login`.
//!
//! Requests run concurrently within a fixed limit. Cancellation can interrupt an
//! outstanding HTTP request even when the ordinary slots are full. On clean stdin EOF
//! the bridge drains accepted POSTs before ending the legacy HTTP session.

mod framing;
mod output;
#[cfg(test)]
mod tests;

use super::input::{Frame, InputFrame};
use super::{DEFAULT_MAX_CONCURRENT, STDIO_EOF_DRAIN_TIMEOUT};
use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use framing::EventFrames;
use output::Output;
use parking_lot::Mutex;
use rmcp::model::SubscriptionFilter;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, BufReader};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout, timeout_at};
use tokio_util::sync::CancellationToken;

const PROTOCOL_VERSION: &str = "mcp-protocol-version";
const SESSION: &str = "mcp-session-id";
const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const WATCH_SLOTS: usize = 4;
/// The server caps incoming HTTP bodies at 4 MiB. Responses may include mirrored
/// structured content or an echoed near-limit ID and have their own wire ceiling.
const MAX_RESPONSE_BYTES: usize = 8 << 20;
const SUBSCRIPTION_ID: &str = "io.modelcontextprotocol/subscriptionId";

fn post_timeout() -> Duration {
    // Allow the server's default maximum even if the connection takes its full budget.
    crate::state::Limits::default()
        .max_timeout
        .unwrap_or(Duration::from_secs(1800))
        + CONNECT_TIMEOUT
}

/// The `Mcp-Name` of a request: its `name`, `uri` or `taskId`.
fn mcp_name(method: &str, params: Option<&Value>) -> Option<String> {
    let key = match method {
        "tools/call" | "prompts/get" => "name",
        "resources/read" | "resources/subscribe" | "resources/unsubscribe" => "uri",
        "tasks/get" | "tasks/update" | "tasks/cancel" => "taskId",
        _ => return None,
    };
    let v = params?.get(key)?.as_str()?;
    // a value that is not plain visible ASCII travels in base64
    let plain = !v.starts_with([' ', '\t'])
        && !v.ends_with([' ', '\t'])
        && v.chars().all(|c| (' '..='~').contains(&c))
        && !(v.starts_with("=?base64?") && v.ends_with("?="));
    Some(if plain {
        v.to_string()
    } else {
        format!("=?base64?{}?=", STANDARD.encode(v))
    })
}

#[derive(Default)]
struct Session {
    id: Option<String>,
    version: Option<String>,
}

struct InFlight {
    cancel: CancellationToken,
    /// A matched legacy cancellation can use its call's own slot if control is busy.
    legacy_cancel: Option<(Value, Vec<u8>)>,
}

#[derive(Debug)]
enum PostFailure {
    Cancelled,
    DrainExpired,
    OutputClosed,
    WatchAckExpired,
    Transport(String),
}

impl PostFailure {
    fn transport(message: impl Into<String>) -> Self {
        Self::Transport(message.into())
    }
}

/// The bridge's state shared by the bounded set of HTTP workers.
struct Bridge {
    client: reqwest::Client,
    endpoint: String,
    base: String,
    token: Option<String>,
    session: Mutex<Session>,
    output: Output,
    /// Stops network reads once the EOF grace expires.
    disconnect: CancellationToken,
    /// Pending terminal outcomes by JSON-RPC ID, including replies waiting for stdout.
    inflight: Mutex<HashMap<String, InFlight>>,
    post_timeout: Duration,
}

fn is_reply(value: &Value, id: &Value) -> bool {
    if value["jsonrpc"] != "2.0" || value.get("id") != Some(id) || value.get("method").is_some() {
        return false;
    }
    match (value.get("result"), value.get("error")) {
        (Some(_), None) => true,
        (None, Some(error)) => error["code"].is_i64() && error["message"].is_string(),
        _ => false,
    }
}

fn is_server_message(value: &Value) -> bool {
    value["jsonrpc"] == "2.0"
        && value["method"].is_string()
        && value
            .get("id")
            .is_none_or(|id| id.is_string() || id.is_i64())
        && value.get("result").is_none()
        && value.get("error").is_none()
}

fn encode_remote(value: &Value) -> Result<Vec<u8>, PostFailure> {
    framing::encode(value)
        .map_err(|_| PostFailure::transport("upstream JSON-RPC frame exceeds the bridge limit"))
}

fn encode_error(
    id: &Value,
    code: i64,
    message: &str,
    commit_state: &str,
) -> std::io::Result<Vec<u8>> {
    framing::encode(&json!({
        "jsonrpc": "2.0", "id": id,
        "error": {"code": code, "message": message, "data": {"commitState": commit_state}}
    }))
}

impl Bridge {
    async fn emit(
        &self,
        bytes: Vec<u8>,
        cancel: &CancellationToken,
        stream_message: bool,
        watch_deadline: Option<Instant>,
    ) -> Result<(), PostFailure> {
        let disconnect = stream_message.then_some(&self.disconnect);
        let deliver = async {
            let written = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(PostFailure::Cancelled),
                written = self.output.enqueue(bytes, cancel, disconnect, watch_deadline) => written?,
            };
            // A terminal frame owns its ID through discard or flush. Its HTTP
            // body is already gone. A streaming worker must still be able to
            // release its live HTTP body while the writer finishes a line.
            written.await.map_err(|_| PostFailure::OutputClosed)?
        };
        tokio::select! {
            biased;
            () = cancel.cancelled(), if stream_message => Err(PostFailure::Cancelled),
            () = self.output.failed.cancelled() => Err(PostFailure::OutputClosed),
            () = self.disconnect.cancelled(), if stream_message => Err(PostFailure::DrainExpired),
            () = async { tokio::time::sleep_until(watch_deadline.unwrap()).await }, if watch_deadline.is_some() => {
                Err(PostFailure::WatchAckExpired)
            }
            delivered = deliver => delivered,
        }
    }

    fn request(&self, method: reqwest::Method) -> reqwest::RequestBuilder {
        let mut r = self.client.request(method, &self.endpoint).header(
            reqwest::header::ACCEPT,
            "application/json, text/event-stream",
        );
        if let Some(t) = &self.token {
            r = r.bearer_auth(t);
        }
        if let Some(s) = &self.session.lock().id {
            r = r.header(SESSION, s);
        }
        r
    }

    /// A subscription's deadline applies only until its acknowledgement arrives.
    async fn receive<T>(
        &self,
        cancel: &CancellationToken,
        operation: &str,
        deadline: Option<Instant>,
        work: impl Future<Output = reqwest::Result<T>>,
    ) -> Result<T, PostFailure> {
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(PostFailure::Cancelled),
            () = self.output.failed.cancelled() => Err(PostFailure::OutputClosed),
            () = self.disconnect.cancelled() => Err(PostFailure::DrainExpired),
            () = async { tokio::time::sleep_until(deadline.unwrap()).await }, if deadline.is_some() => {
                Err(PostFailure::WatchAckExpired)
            }
            result = work => result.map_err(|error| {
                PostFailure::transport(format!("{operation}: {}", error.without_url()))
            }),
        }
    }

    async fn forward(
        &self,
        msg: &Value,
        raw: Vec<u8>,
        id: Option<&Value>,
        cancel: &CancellationToken,
    ) -> Result<Option<Vec<u8>>, PostFailure> {
        let method = msg["method"].as_str().unwrap_or_default();
        let params = msg.get("params");
        let watch_deadline = (method == "subscriptions/listen" && id.is_some())
            .then(|| Instant::now() + CONNECT_TIMEOUT);
        let mut r = self
            .request(reqwest::Method::POST)
            .header(reqwest::header::CONTENT_TYPE, "application/json");
        if watch_deadline.is_none() {
            let request_timeout = if matches!(method, "notifications/cancelled" | "tasks/cancel") {
                STDIO_EOF_DRAIN_TIMEOUT
            } else {
                self.post_timeout
            };
            r = r.timeout(request_timeout);
        }
        // The request's version, the one initialize requests, or the session's.
        let version = params
            .and_then(|p| p.get("_meta"))
            .and_then(|m| m.get(META_VERSION))
            .or_else(|| {
                (method == "initialize")
                    .then(|| params.and_then(|p| p.get("protocolVersion")))
                    .flatten()
            })
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| self.session.lock().version.clone());
        if let Some(v) = &version {
            r = r.header(PROTOCOL_VERSION, v);
        }
        if !method.is_empty() {
            r = r.header("mcp-method", method);
        }
        if let Some(n) = mcp_name(method, params) {
            r = r.header("mcp-name", n);
        }
        let resp = self
            .receive(
                cancel,
                "cannot send MCP POST",
                watch_deadline,
                r.body(raw).send(),
            )
            .await?;
        if method == "initialize"
            && resp.status().is_success()
            && let Some(id) = resp.headers().get(SESSION).and_then(|v| v.to_str().ok())
        {
            // Keep the handle for DELETE even if the body fails after opening the session.
            self.session.lock().id = Some(id.to_string());
        }
        let event_stream = resp.status().is_success()
            && resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .and_then(|content_type| content_type.split(';').next())
                .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream"));
        let reply = if event_stream {
            self.events(resp, id, cancel, watch_deadline).await?
        } else {
            self.json_reply(resp, id, cancel, watch_deadline).await?
        };
        let Some(reply) = reply else { return Ok(None) };
        let encoded = encode_remote(&reply)?;
        if method == "initialize"
            && let Some(result) = reply.get("result")
        {
            self.session.lock().version = result["protocolVersion"].as_str().map(str::to_string);
        }
        Ok(Some(encoded))
    }

    async fn json_reply(
        &self,
        mut resp: reqwest::Response,
        id: Option<&Value>,
        cancel: &CancellationToken,
        deadline: Option<Instant>,
    ) -> Result<Option<Value>, PostFailure> {
        let status = resp.status();
        let mut body = Vec::new();
        while let Some(chunk) = self
            .receive(cancel, "cannot read MCP HTTP body", deadline, resp.chunk())
            .await?
        {
            if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err(PostFailure::transport(
                    "upstream HTTP body exceeds the bridge frame limit",
                ));
            }
            body.extend_from_slice(&chunk);
        }
        match serde_json::from_slice::<Value>(&body) {
            Ok(value)
                if id.is_some_and(|id| is_reply(&value, id))
                    || (id.is_none() && is_server_message(&value)) =>
            {
                Ok(Some(value))
            }
            value if !status.is_success() => Err(PostFailure::transport(self.explain(
                status,
                &body,
                value.ok().as_ref(),
            ))),
            _ if body.iter().all(u8::is_ascii_whitespace) => {
                if id.is_some() {
                    Err(PostFailure::transport(
                        "upstream returned no JSON-RPC reply",
                    ))
                } else {
                    Ok(None)
                }
            }
            Ok(_) => Err(PostFailure::transport(
                "upstream returned no valid JSON-RPC reply for this message",
            )),
            Err(_) => Err(PostFailure::transport("upstream returned malformed JSON")),
        }
    }

    /// Keep the login remedy while limiting how much upstream text enters a local error.
    fn explain(&self, status: reqwest::StatusCode, body: &[u8], value: Option<&Value>) -> String {
        let text = String::from_utf8_lossy(body.get(..1024).unwrap_or(body));
        let message: String = value
            .and_then(|v| {
                v["error"]
                    .as_str()
                    .or_else(|| v["error"]["message"].as_str())
            })
            .unwrap_or(&text)
            .trim()
            .chars()
            .take(256)
            .collect();
        let message = if message.is_empty() {
            status.to_string()
        } else {
            message
        };
        if status == reqwest::StatusCode::UNAUTHORIZED {
            format!(
                "{message}: not logged in to {base} (run: sparkles auth login --server {base}, or pass --token)",
                base = self.base
            )
        } else {
            format!("HTTP {}: {message}", status.as_u16())
        }
    }

    async fn events(
        &self,
        mut resp: reqwest::Response,
        id: Option<&Value>,
        cancel: &CancellationToken,
        mut watch_deadline: Option<Instant>,
    ) -> Result<Option<Value>, PostFailure> {
        let mut frames = EventFrames::default();
        while let Some(chunk) = self
            .receive(
                cancel,
                "cannot read MCP SSE stream",
                watch_deadline,
                resp.chunk(),
            )
            .await?
        {
            let mut bytes = chunk.as_ref();
            while let Some(value) = frames.next(&mut bytes).map_err(PostFailure::transport)? {
                if cancel.is_cancelled() {
                    return Err(PostFailure::Cancelled);
                }
                if self.disconnect.is_cancelled() {
                    return Err(PostFailure::DrainExpired);
                }
                if watch_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                    return Err(PostFailure::WatchAckExpired);
                }
                if id.is_some_and(|id| is_reply(&value, id)) {
                    return Ok(Some(value));
                }
                if is_server_message(&value) {
                    if watch_deadline.is_some()
                        && value["method"] == "notifications/subscriptions/acknowledged"
                        && value.get("id").is_none()
                        && value["params"]["_meta"].get(SUBSCRIPTION_ID) == id
                        && value["params"]["notifications"].is_object()
                        && SubscriptionFilter::deserialize(&value["params"]["notifications"])
                            .is_ok()
                    {
                        watch_deadline = None;
                    }
                    let bytes = encode_remote(&value)?;
                    drop(value);
                    self.emit(bytes, cancel, true, watch_deadline).await?;
                } else if id.is_some() {
                    return Err(PostFailure::transport(
                        "upstream SSE event did not match the request",
                    ));
                }
            }
        }
        if id.is_some() {
            return Err(PostFailure::transport(
                "upstream SSE stream closed before its JSON-RPC reply",
            ));
        }
        Ok(None)
    }

    async fn complete(
        &self,
        result: Result<Option<Vec<u8>>, PostFailure>,
        id: Option<&Value>,
        cancel: &CancellationToken,
    ) -> bool {
        if cancel.is_cancelled() {
            return true;
        }
        let message = match result {
            Ok(Some(reply)) => {
                return matches!(
                    self.emit(reply, cancel, false, None).await,
                    Ok(()) | Err(PostFailure::Cancelled)
                );
            }
            Ok(None) | Err(PostFailure::Cancelled) => return true,
            Err(PostFailure::OutputClosed) => return false,
            Err(PostFailure::DrainExpired) => {
                "MCP bridge disconnected before receiving a reply".into()
            }
            Err(PostFailure::WatchAckExpired) => {
                "upstream MCP subscription acknowledgement timed out".into()
            }
            Err(PostFailure::Transport(message)) => message,
        };
        let Some(id) = id else {
            tracing::warn!(target: "sparkles::mcp::bridge", %message, "MCP bridge notification failed");
            return true;
        };
        let bytes = encode_error(id, -32603, &message, "unknown")
            .or_else(|_| encode_error(id, -32603, "MCP bridge transport failed", "unknown"));
        let Ok(bytes) = bytes else {
            self.output.failed.cancel();
            return false;
        };
        matches!(
            self.emit(bytes, cancel, false, None).await,
            Ok(()) | Err(PostFailure::Cancelled)
        )
    }

    async fn post(
        self: Arc<Self>,
        msg: Value,
        raw: Vec<u8>,
        id: Option<Value>,
        cancel: CancellationToken,
    ) {
        let result = self.forward(&msg, raw, id.as_ref(), &cancel).await;
        drop(msg);
        let done = self.complete(result, id.as_ref(), &cancel).await;
        if done && let Some(id) = id {
            let call = self.inflight.lock().remove(&id.to_string());
            if let Some((msg, raw)) = call.and_then(|call| call.legacy_cancel) {
                let cancel = CancellationToken::new();
                let result = self.forward(&msg, raw, None, &cancel).await;
                self.complete(result, None, &cancel).await;
            }
        }
    }

    /// The notification stream of a legacy session, until it ends or the bridge closes.
    async fn session_stream(self: Arc<Self>) {
        let mut r = self.request(reqwest::Method::GET);
        if let Some(v) = self.session.lock().version.clone() {
            r = r.header(PROTOCOL_VERSION, v);
        }
        let cancel = CancellationToken::new();
        if let Ok(resp) = self
            .receive(&cancel, "cannot open MCP session stream", None, r.send())
            .await
            && resp.status().is_success()
            && let Err(PostFailure::Transport(message)) =
                self.events(resp, None, &cancel, None).await
        {
            tracing::warn!(target: "sparkles::mcp::bridge", %message, "MCP bridge session stream failed");
        }
    }
}

async fn reap(tasks: &mut JoinSet<()>) -> Result<()> {
    while let Some(task) = tasks.join_next().await {
        task?;
    }
    Ok(())
}

/// Serve the bridge on `input` and `output` until the input closes or output fails.
pub async fn serve<R, W>(
    client: reqwest::Client,
    base: String,
    token: Option<String>,
    dataset: Option<String>,
    input: R,
    output: W,
) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (bridge, writer) = bridge_with_writer(client, base, token);
    let ((), result) = tokio::join!(writer.run(output), drive(bridge, input, dataset));
    result
}

fn bridge_with_writer(
    client: reqwest::Client,
    base: String,
    token: Option<String>,
) -> (Arc<Bridge>, output::Writer) {
    let (output_queue, writer) = output::channel();
    let bridge = Arc::new(Bridge {
        client,
        endpoint: format!("{base}/mcp"),
        base,
        token,
        session: Mutex::new(Session::default()),
        output: output_queue,
        disconnect: CancellationToken::new(),
        inflight: Mutex::new(HashMap::new()),
        post_timeout: post_timeout(),
    });
    (bridge, writer)
}

// Select a dataset for calls and prompts before forwarding any bytes. Stored
// tools are already bound by the server and their arguments are query
// parameters, so an exact dataset cannot be enforced for those tools here.
fn bind_dataset(msg: &mut Value, dataset: &str) -> bool {
    match msg["method"].as_str() {
        Some("tools/call" | "prompts/get") => {
            if msg
                .pointer("/params/name")
                .and_then(Value::as_str)
                .is_none_or(|name| name.contains("__") || name == "list_datasets")
            {
                return false;
            }
            let args = &mut msg["params"]["arguments"];
            if args.is_null() {
                *args = json!({});
            }
            let Some(args) = args.as_object_mut() else {
                return false;
            };
            args.entry("dataset")
                .or_insert_with(|| dataset.into())
                .as_str()
                == Some(dataset)
        }
        Some("resources/read" | "resources/subscribe" | "resources/unsubscribe") => msg
            .pointer("/params/uri")
            .and_then(Value::as_str)
            .and_then(|uri| uri.strip_prefix("sparkles://"))
            .and_then(|path| path.split_once('/'))
            .is_some_and(|(name, _)| name == dataset),
        Some("resources/list") => false,
        _ => true,
    }
}

async fn drive(
    bridge: Arc<Bridge>,
    input: impl AsyncRead + Unpin,
    dataset: Option<String>,
) -> Result<()> {
    let mut input = BufReader::new(input);
    let mut frame = InputFrame::default();
    let mut ordinary = JoinSet::new();
    let mut control = JoinSet::new();
    let mut peer_replies = JoinSet::new();
    let mut watches = JoinSet::new();
    let mut session = JoinSet::new();
    let mut result = loop {
        let raw = tokio::select! {
            biased;
            () = bridge.output.failed.cancelled() => break Err(anyhow::anyhow!("MCP bridge stdout failed")),
            Some(done) = ordinary.join_next(), if !ordinary.is_empty() => {
                if let Err(error) = done { break Err(error.into()); }
                continue;
            }
            Some(done) = control.join_next(), if !control.is_empty() => {
                if let Err(error) = done { break Err(error.into()); }
                continue;
            }
            Some(done) = peer_replies.join_next(), if !peer_replies.is_empty() => {
                if let Err(error) = done { break Err(error.into()); }
                continue;
            }
            Some(done) = watches.join_next(), if !watches.is_empty() => {
                if let Err(error) = done { break Err(error.into()); }
                continue;
            }
            Some(done) = session.join_next(), if !session.is_empty() => {
                if let Err(error) = done { break Err(error.into()); }
                continue;
            }
            incoming = frame.read(&mut input) => match incoming {
                Ok(Some(Frame::Message(raw))) => raw,
                Ok(Some(Frame::Oversize)) => {
                    // The discarded suffix may contain another ID or invalidate the
                    // frame. Close the transport rather than echoing a partial parse.
                    break Err(anyhow::anyhow!("MCP bridge stdin frame exceeds the limit"));
                }
                Ok(None) => break Ok(()),
                Err(error) => break Err(error.into()),
            },
        };
        if raw.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(mut msg) = serde_json::from_slice::<Value>(&raw) else {
            tracing::warn!(target: "sparkles::mcp::bridge", "discarding invalid JSON from MCP stdin");
            continue;
        };
        let outside = dataset
            .as_deref()
            .is_some_and(|name| !bind_dataset(&mut msg, name));
        let method = msg["method"].as_str().unwrap_or_default();
        let raw = if dataset.is_some() && matches!(method, "tools/call" | "prompts/get") {
            serde_json::to_vec(&msg)?
        } else {
            raw
        };
        let id = msg
            .get("id")
            .filter(|_| msg.get("method").is_some())
            .cloned();
        if id
            .as_ref()
            .is_some_and(|id| !(id.is_string() || id.is_i64()))
        {
            tracing::warn!(target: "sparkles::mcp::bridge", "discarding invalid MCP request id");
            continue;
        }
        let key = id.as_ref().map(Value::to_string);
        if let Some(key) = &key
            && (bridge.inflight.lock().contains_key(key) || bridge.output.has_rejection(key))
        {
            tracing::warn!(target: "sparkles::mcp::bridge", "ignoring duplicate in-flight MCP id");
            continue;
        }
        if method == "notifications/cancelled"
            && id.is_none()
            && let Some(request_id) = msg["params"].get("requestId")
        {
            let legacy = bridge.session.lock().id.is_some();
            let mut inflight = bridge.inflight.lock();
            if let Some(call) = inflight.get_mut(&request_id.to_string()) {
                call.cancel.cancel();
                if !legacy {
                    continue;
                }
                if !control.is_empty() {
                    call.legacy_cancel.get_or_insert((msg, raw));
                    continue;
                }
            }
        }
        let (tasks, limit) = match method {
            "notifications/cancelled" | "tasks/cancel" => (&mut control, 1),
            // These messages can unblock an outstanding legacy conversation.
            "subscriptions/listen" if id.is_some() => (&mut watches, WATCH_SLOTS),
            "notifications/initialized" if id.is_none() => (&mut peer_replies, 1),
            _ if msg.get("id").is_some_and(|id| is_reply(&msg, id)) => (&mut peer_replies, 1),
            _ => (&mut ordinary, DEFAULT_MAX_CONCURRENT),
        };
        if outside || tasks.len() >= limit {
            if let (Some(id), Some(key)) = (&id, key) {
                let bytes = match encode_error(
                    id,
                    -32000,
                    if outside {
                        "MCP request is outside the selected dataset"
                    } else {
                        "MCP bridge has no free request slots"
                    },
                    "not_started",
                ) {
                    Ok(bytes) => bytes,
                    Err(error) => break Err(error.into()),
                };
                let label: String = key.chars().take(256).collect();
                if !bridge.output.reject(key, bytes).await {
                    tracing::warn!(target: "sparkles::mcp::bridge", id = %label, "MCP bridge could not deliver a local rejection");
                    break Err(anyhow::anyhow!(
                        "MCP bridge rejection could not enter the stdout queue"
                    ));
                }
            } else {
                tracing::warn!(target: "sparkles::mcp::bridge", "MCP bridge has no free request slots for a notification or reply");
            }
            continue;
        }
        if method == "notifications/initialized"
            && id.is_none()
            && session.is_empty()
            && bridge.session.lock().id.is_some()
        {
            session.spawn(bridge.clone().session_stream());
        }
        let cancel = CancellationToken::new();
        if let Some(key) = key {
            bridge.inflight.lock().insert(
                key,
                InFlight {
                    cancel: cancel.clone(),
                    legacy_cancel: None,
                },
            );
        }
        tasks.spawn(bridge.clone().post(msg, raw, id, cancel));
    };
    // EOF closes the request stream while a process that piped its requests in
    // can still be reading stdout.
    if result.is_ok()
        && let Ok(drained) = timeout(STDIO_EOF_DRAIN_TIMEOUT, async {
            tokio::try_join!(
                reap(&mut ordinary),
                reap(&mut control),
                reap(&mut peer_replies)
            )
        })
        .await
    {
        result = drained.map(|_| ());
    }

    bridge.disconnect.cancel();
    let deadline = Instant::now() + STDIO_EOF_DRAIN_TIMEOUT;
    let stopped = timeout_at(deadline, async {
        tokio::try_join!(
            reap(&mut ordinary),
            reap(&mut control),
            reap(&mut peer_replies),
            reap(&mut watches),
            reap(&mut session)
        )
    })
    .await;
    if result.is_ok() {
        result = match stopped {
            Ok(done) => done.map(|_| ()),
            Err(_) => Err(anyhow::anyhow!("MCP bridge shutdown drain timed out")),
        };
    }
    ordinary.shutdown().await;
    control.shutdown().await;
    peer_replies.shutdown().await;
    watches.shutdown().await;
    session.shutdown().await;
    let output_finished = bridge.output.finish(deadline).await;
    let pending: Vec<String> = bridge
        .inflight
        .lock()
        .keys()
        .map(|key| key.chars().take(256).collect())
        .collect();
    if !pending.is_empty() {
        tracing::warn!(target: "sparkles::mcp::bridge", ?pending, "MCP bridge disconnected with undelivered replies and unknown remote outcomes");
    }
    if bridge.session.lock().id.is_some() {
        let _ = timeout(
            STDIO_EOF_DRAIN_TIMEOUT,
            bridge.request(reqwest::Method::DELETE).send(),
        )
        .await;
    }
    if result.is_ok() && !output_finished {
        anyhow::bail!("MCP bridge stdout failed");
    }
    result
}

/// `sparkles mcp --url URL`.
pub fn run(
    url: &str,
    token: Option<String>,
    insecure: bool,
    dataset: Option<String>,
) -> Result<()> {
    let remote = crate::remote::Remote::open(Some(url), insecure)?;
    let token = token.filter(|t| !t.is_empty()).or(remote.token);
    let client = reqwest::Client::builder()
        .tls_backend_preconfigured(sparkles_runtime::client_tls()?)
        .connect_timeout(CONNECT_TIMEOUT)
        .user_agent(concat!("sparkles/", env!("CARGO_PKG_VERSION")))
        .build()
        .context("HTTP client")?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = rt.block_on(serve(
        client,
        remote.base,
        token,
        dataset,
        tokio::io::stdin(),
        tokio::io::stdout(),
    ));
    // Tokio's stdin and stdout use blocking threads. A disconnected peer can
    // leave one blocked in the OS after the async bridge has shut down.
    rt.shutdown_background();
    result
}
