use super::*;
use crate::mcp::http::MAX_BODY_BYTES;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use std::fmt::Write as _;
use std::future::pending;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{
    AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, DuplexStream, Lines, ReadBuf, duplex,
};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

const TEST_LIMIT: Duration = Duration::from_secs(15);

struct Server {
    url: String,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    async fn start(app: Router) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, task }
    }
}

struct ObserveEof(DuplexStream, CancellationToken);

impl AsyncRead for ObserveEof {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.0).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &result
            && buf.filled().len() == before
        {
            self.1.cancel();
        }
        result
    }
}

struct Harness {
    input: DuplexStream,
    output: Lines<BufReader<DuplexStream>>,
    eof: CancellationToken,
    task: JoinHandle<Result<()>>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Harness {
    fn start(server: &Server, output_bytes: usize) -> Self {
        Self::with_writer(server, output_bytes, |stdout| stdout)
    }

    fn with_writer<W: AsyncWrite + Unpin + Send + 'static>(
        server: &Server,
        output_bytes: usize,
        wrap: impl FnOnce(DuplexStream) -> W,
    ) -> Self {
        let (input, stdin) = duplex(4096);
        let (stdout, output) = duplex(output_bytes);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let eof = CancellationToken::new();
        let task = tokio::spawn(serve(
            client,
            server.url.clone(),
            None,
            None,
            ObserveEof(stdin, eof.clone()),
            wrap(stdout),
        ));
        Self {
            input,
            output: BufReader::new(output).lines(),
            eof,
            task,
        }
    }

    async fn send(&mut self, value: &Value) {
        self.input
            .write_all(format!("{value}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn close_input(&mut self) {
        self.input.shutdown().await.unwrap();
        timeout(TEST_LIMIT, self.eof.cancelled()).await.unwrap();
    }

    async fn read(&mut self) -> Option<Value> {
        timeout(TEST_LIMIT, self.output.next_line())
            .await
            .expect("bridge reply deadline")
            .unwrap()
            .map(|line| serde_json::from_str(&line).unwrap())
    }

    async fn join(&mut self) -> Result<()> {
        timeout(TEST_LIMIT, &mut self.task)
            .await
            .expect("bridge shutdown deadline")
            .unwrap()
    }
}

#[test]
fn scoped_requests_select_one_dataset() {
    let mut request = json!({"method":"tools/call","params":{"name":"sparql_query","arguments":{"query":"ASK{}"}}});
    assert!(bind_dataset(&mut request, "books"));
    assert_eq!(request["params"]["arguments"]["dataset"], "books");
    assert!(!bind_dataset(&mut request, "other"));
    request["params"]["name"] = "other__stored".into();
    assert!(!bind_dataset(&mut request, "books"));
    let mut resource =
        json!({"method":"resources/read","params":{"uri":"sparkles://books/schema"}});
    assert!(bind_dataset(&mut resource, "books"));
    assert!(!bind_dataset(&mut resource, "other"));
}

fn ping(id: impl Into<Value>) -> Value {
    json!({"jsonrpc":"2.0", "method":"ping", "id":id.into()})
}

fn result(id: &Value) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "result":{}})
}

fn assert_error(reply: &Value, id: impl Into<Value>, message: &str, state: &str) {
    assert_eq!(reply["jsonrpc"], "2.0");
    assert_eq!(reply["id"], id.into());
    assert!(reply.get("result").is_none());
    assert!(
        reply["error"]["message"]
            .as_str()
            .is_some_and(|text| text.contains(message)),
        "{reply}"
    );
    let code = match state {
        "unknown" => -32603,
        "not_started" => -32000,
        _ => panic!("unexpected local error state {state}"),
    };
    assert_eq!(reply["error"]["code"], code, "{reply}");
    assert_eq!(reply["error"]["data"]["commitState"], state, "{reply}");
}

#[tokio::test]
async fn piped_eof_drains_calls_and_silent_acknowledgements() {
    let release = CancellationToken::new();
    let (seen, mut requests) = mpsc::unbounded_channel();
    let server = Server::start(Router::new().route(
        "/mcp",
        post({
            let release = release.clone();
            move |Json(msg): Json<Value>| {
                let release = release.clone();
                let seen = seen.clone();
                async move {
                    seen.send(msg.clone()).unwrap();
                    release.cancelled().await;
                    if msg["method"] == "ping" {
                        Json(result(&msg["id"])).into_response()
                    } else if msg.get("method").is_some() {
                        StatusCode::NO_CONTENT.into_response()
                    } else {
                        StatusCode::ACCEPTED.into_response()
                    }
                }
            }
        }),
    ))
    .await;
    let mut bridge = Harness::start(&server, 4096);
    let notification =
        json!({"jsonrpc":"2.0", "method":"notifications/progress", "params":{"progress":1}});
    let client_reply = json!({"jsonrpc":"2.0", "id":"server-request", "result":{}});
    bridge.send(&notification).await;
    bridge.send(&client_reply).await;
    // The final frame is complete JSON without its newline.
    bridge
        .input
        .write_all(ping("last").to_string().as_bytes())
        .await
        .unwrap();
    bridge.close_input().await;
    release.cancel();
    assert_eq!(bridge.read().await, Some(result(&json!("last"))));
    assert!(bridge.read().await.is_none());
    bridge.join().await.unwrap();
    let mut messages = Vec::new();
    while let Ok(message) = requests.try_recv() {
        messages.push(message);
    }
    assert_eq!(messages.len(), 3);
    assert!(messages.contains(&notification));
    assert!(messages.contains(&client_reply));
}

#[tokio::test]
async fn json_requires_a_matching_terminal_reply() {
    let server = Server::start(Router::new().route(
        "/mcp",
        post(|Json(msg): Json<Value>| async move {
            match msg["id"].as_str().unwrap() {
                "empty" => StatusCode::ACCEPTED.into_response(),
                "broken" => (StatusCode::OK, "{broken").into_response(),
                "non-rpc" => Json(json!({"status":"ok"})).into_response(),
                "wrong-id" => Json(result(&json!("someone-else"))).into_response(),
                "wrong-version" => Json(json!({"jsonrpc":"1.0", "id":msg["id"], "result":{}})).into_response(),
                "bad-error" => Json(json!({"jsonrpc":"2.0", "id":msg["id"], "error":{"code":"invalid","message":"bad"}})).into_response(),
                "both" => Json(json!({"jsonrpc":"2.0", "id":msg["id"], "result":{}, "error":{"code":5,"message":"bad"}})).into_response(),
                "oversized" => vec![b' '; MAX_RESPONSE_BYTES + 1].into_response(),
                "login" => (StatusCode::UNAUTHORIZED, "Unauthorized").into_response(),
                "rpc-error" => (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"jsonrpc":"2.0", "id":msg["id"], "error":{"code":-32602,"message":"bad tool"}})),
                ).into_response(),
                _ => unreachable!(),
            }
        }),
    ))
    .await;
    let mut bridge = Harness::start(&server, 4096);
    for (id, expected) in [
        ("empty", "no JSON-RPC reply"),
        ("broken", "malformed JSON"),
        ("non-rpc", "no valid JSON-RPC"),
        ("wrong-id", "no valid JSON-RPC"),
        ("wrong-version", "no valid JSON-RPC"),
        ("both", "no valid JSON-RPC"),
        ("bad-error", "no valid JSON-RPC"),
        ("oversized", "frame limit"),
        ("login", "sparkles auth login"),
    ] {
        bridge.send(&ping(id)).await;
        let reply = bridge.read().await.unwrap();
        assert_error(&reply, id, expected, "unknown");
        assert_eq!(reply["error"]["code"], -32603);
    }
    bridge.send(&ping("rpc-error")).await;
    assert_eq!(
        bridge.read().await.unwrap(),
        json!({"jsonrpc":"2.0", "id":"rpc-error", "error":{"code":-32602,"message":"bad tool"}})
    );
    bridge.close_input().await;
    assert!(bridge.read().await.is_none());
    bridge.join().await.unwrap();
}

#[tokio::test]
async fn truncated_http_body_is_a_transport_failure() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = BufReader::new(&mut socket);
        let mut content_length = 0;
        loop {
            let mut line = String::new();
            assert_ne!(request.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some((key, value)) = line.split_once(':')
                && key.eq_ignore_ascii_case("content-length")
            {
                content_length = value.trim().parse().unwrap();
            }
        }
        assert_ne!(content_length, 0);
        request
            .read_exact(&mut vec![0; content_length])
            .await
            .unwrap();
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 1000\r\n\r\n{")
            .await
            .unwrap();
        socket.shutdown().await.unwrap();
    });
    let server = Server { url, task };
    let mut bridge = Harness::start(&server, 4096);
    bridge.send(&ping(17)).await;
    let reply = bridge.read().await.unwrap();
    assert_error(&reply, 17, "cannot read MCP HTTP body", "unknown");
    bridge.close_input().await;
    assert!(bridge.read().await.is_none());
    bridge.join().await.unwrap();
}

fn sse_response(body: Body) -> Response {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "Text/Event-Stream; charset=utf-8",
        )],
        body,
    )
        .into_response()
}

#[tokio::test]
async fn sse_forwards_messages_then_stops_after_its_own_terminal_reply() {
    let server = Server::start(Router::new().route(
        "/mcp",
        post(|Json(msg): Json<Value>| async move {
            let progress = b"data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\n";
            let final_reply = b"data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\n";
            match msg["id"].as_i64().unwrap() {
                1 => {
                    // Include a priming event, a duplicate terminal and a stream that
                    // never closes. The first matching reply completes its POST.
                    let chunks = [
                        b"data: \r\nid: 0\r\n\r\n".as_slice(),
                        progress,
                        final_reply,
                        final_reply,
                    ]
                    .map(|chunk| Ok::<_, io::Error>(Bytes::from_static(chunk)));
                    let stream = futures_util::StreamExt::chain(
                        futures_util::stream::iter(chunks),
                        futures_util::stream::pending(),
                    );
                    sse_response(Body::from_stream(stream))
                }
                2 => sse_response(Body::from(progress.as_slice())),
                3 => sse_response(Body::from("data: {broken\n\n")),
                4 => sse_response(Body::from(final_reply.as_slice())),
                _ => unreachable!(),
            }
        }),
    ))
    .await;
    let mut bridge = Harness::start(&server, 4096);
    for id in 1..=4 {
        bridge.send(&ping(id)).await;
        if id <= 2 {
            let progress = bridge.read().await.unwrap();
            assert_eq!(progress["method"], "notifications/progress");
            assert!(progress.get("id").is_none());
        }
        let reply = bridge.read().await.unwrap();
        match id {
            1 => assert_eq!(reply, result(&json!(id))),
            2 => assert_error(&reply, id, "closed before", "unknown"),
            3 => assert_error(&reply, id, "invalid JSON", "unknown"),
            4 => assert_error(&reply, id, "did not match", "unknown"),
            _ => unreachable!(),
        }
    }
    bridge.close_input().await;
    assert!(bridge.read().await.is_none());
    bridge.join().await.unwrap();
}

#[test]
fn sse_frames_preserve_split_utf8_and_bound_lines_and_events() {
    let mut frame = EventFrames::default();
    let data = "\u{feff}data: {\"name\":\r\ndata: \"é\"}\r\n\r\n";
    let mut replies = Vec::new();
    for byte in data.as_bytes() {
        if let Some(reply) = frame.next(&mut std::slice::from_ref(byte)).unwrap() {
            replies.push(reply);
        }
    }
    assert_eq!(replies, vec![json!({"name":"é"})]);

    let over = vec![b'x'; MAX_RESPONSE_BYTES + b"data: ".len() + 1];
    assert!(
        frame
            .next(&mut over.as_slice())
            .unwrap_err()
            .contains("line")
    );

    let mut frame = EventFrames::default();
    let mut line = b"data: ".to_vec();
    line.resize(MAX_RESPONSE_BYTES + b"data: ".len(), b'x');
    line.push(b'\n');
    assert!(frame.next(&mut line.as_slice()).unwrap().is_none());
    assert!(
        frame
            .next(&mut b"data: x\n".as_slice())
            .unwrap_err()
            .contains("event")
    );
}

#[tokio::test]
async fn cancellation_keeps_control_capacity_when_ordinary_posts_are_full() {
    let (seen, mut requests) = mpsc::unbounded_channel();
    let (closed, close_count) = mpsc::unbounded_channel();
    let release = CancellationToken::new();
    let release_cancel = CancellationToken::new();
    let server = Server::start(Router::new().route(
        "/mcp",
        post({
            let release = release.clone();
            let release_cancel = release_cancel.clone();
            move |headers: HeaderMap, Json(msg): Json<Value>| {
                let release = release.clone();
                let release_cancel = release_cancel.clone();
                let seen = seen.clone();
                async move {
                    match msg["method"].as_str().unwrap_or_default() {
                        "initialize" => (
                            [(SESSION, "session-1")],
                            Json(json!({"jsonrpc":"2.0", "id":msg["id"], "result":{"protocolVersion":"2025-11-25"}})),
                        )
                            .into_response(),
                        method => {
                            assert_eq!(headers[SESSION], "session-1");
                            assert_eq!(headers[PROTOCOL_VERSION], "2025-11-25");
                            seen.send(msg.clone()).unwrap();
                            if method == "notifications/cancelled" || method.is_empty() {
                                if msg["params"]["requestId"] == 1 {
                                    release_cancel.cancelled().await;
                                }
                                return StatusCode::ACCEPTED.into_response();
                            }
                            if msg["id"] == 1 || msg["id"] == 2 {
                                pending::<()>().await;
                            }
                            release.cancelled().await;
                            Json(result(&msg["id"])).into_response()
                        }
                    }
                }
            }
        })
        .delete(move |headers: HeaderMap| {
            let closed = closed.clone();
            async move {
                assert_eq!(headers[SESSION], "session-1");
                closed.send(()).unwrap();
                StatusCode::NO_CONTENT
            }
        }),
    ))
    .await;
    let mut bridge = Harness::start(&server, 4096);
    bridge
        .send(&json!({"jsonrpc":"2.0", "id":"init", "method":"initialize"}))
        .await;
    assert_eq!(bridge.read().await.unwrap()["id"], "init");

    for id in 1..=DEFAULT_MAX_CONCURRENT {
        bridge.send(&ping(id)).await;
    }
    for _ in 0..DEFAULT_MAX_CONCURRENT {
        assert_eq!(
            timeout(TEST_LIMIT, requests.recv()).await.unwrap().unwrap()["method"],
            "ping"
        );
    }

    bridge.send(&ping("overload")).await;
    let rejected = bridge.read().await.unwrap();
    assert_error(
        &rejected,
        "overload",
        "no free request slots",
        "not_started",
    );

    let peer_reply = result(&json!("elicitation"));
    bridge.send(&peer_reply).await;
    assert_eq!(
        timeout(TEST_LIMIT, requests.recv()).await.unwrap(),
        Some(peer_reply)
    );

    bridge
        .send(
            &json!({"jsonrpc":"2.0", "method":"notifications/cancelled", "params":{"requestId":1}}),
        )
        .await;
    let cancel = timeout(TEST_LIMIT, requests.recv()).await.unwrap().unwrap();
    assert_eq!(cancel["method"], "notifications/cancelled");
    assert_eq!(cancel["params"]["requestId"], 1);
    // The first acknowledgement is held, so this cancellation needs its own call's slot.
    bridge
        .send(
            &json!({"jsonrpc":"2.0", "method":"notifications/cancelled", "params":{"requestId":2}}),
        )
        .await;
    let cancel = timeout(TEST_LIMIT, requests.recv()).await.unwrap().unwrap();
    assert_eq!(cancel["method"], "notifications/cancelled");
    assert_eq!(cancel["params"]["requestId"], 2);
    bridge.close_input().await;
    release.cancel();
    release_cancel.cancel();
    let mut ids = Vec::new();
    while let Some(reply) = bridge.read().await {
        assert_eq!(reply["result"], json!({}), "{reply}");
        ids.push(reply["id"].as_u64().unwrap() as usize);
    }
    ids.sort_unstable();
    assert_eq!(ids, (3..=DEFAULT_MAX_CONCURRENT).collect::<Vec<_>>());
    assert!(requests.try_recv().is_err());
    bridge.join().await.unwrap();
    assert_eq!(close_count.len(), 1);
}

#[tokio::test]
async fn eof_deadline_reports_a_hung_request_with_unknown_commit_state() {
    let started = CancellationToken::new();
    let server = Server::start(Router::new().route(
        "/mcp",
        post({
            let started = started.clone();
            move || async move {
                started.cancel();
                pending::<Response>().await
            }
        }),
    ))
    .await;
    let mut bridge = Harness::start(&server, 4096);
    bridge.send(&json!({"jsonrpc":"2.0", "id":"write", "method":"tools/call", "params":{"name":"sparql_update"}})).await;
    timeout(TEST_LIMIT, started.cancelled()).await.unwrap();
    tokio::time::pause();
    bridge.close_input().await;
    tokio::time::advance(STDIO_EOF_DRAIN_TIMEOUT).await;
    let reply = bridge.read().await.unwrap();
    assert_error(&reply, "write", "disconnected", "unknown");
    assert!(bridge.read().await.is_none());
    bridge.join().await.unwrap();
}

#[tokio::test]
async fn blocked_stdout_drain_never_appends_to_a_partial_line() {
    let server = Server::start(Router::new().route(
        "/mcp",
        post(|Json(msg): Json<Value>| async move { Json(result(&msg["id"])) }),
    ))
    .await;
    let mut bridge = Harness::start(&server, 1);
    bridge.send(&ping(1)).await;
    let first = timeout(TEST_LIMIT, bridge.output.get_mut().read_u8())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first, b'{');

    tokio::time::pause();
    bridge.send(&ping(2)).await;
    bridge.close_input().await;
    tokio::time::advance(STDIO_EOF_DRAIN_TIMEOUT).await;
    assert!(
        bridge
            .join()
            .await
            .unwrap_err()
            .to_string()
            .contains("stdout failed")
    );
    let mut remainder = Vec::new();
    bridge
        .output
        .get_mut()
        .read_to_end(&mut remainder)
        .await
        .unwrap();
    assert!(remainder.len() <= 1, "{remainder:?}");
    assert!(!remainder.contains(&b'\n'));
}

#[tokio::test]
async fn post_deadline_reports_an_absent_reply_while_input_is_open() {
    let started = CancellationToken::new();
    let server = Server::start(Router::new().route(
        "/mcp",
        post({
            let started = started.clone();
            move || async move {
                started.cancel();
                pending::<Response>().await
            }
        }),
    ))
    .await;
    let mut bridge = Harness::start(&server, 4096);
    bridge.send(&ping("absent")).await;
    timeout(TEST_LIMIT, started.cancelled()).await.unwrap();
    tokio::time::pause();
    tokio::time::advance(post_timeout()).await;
    assert_error(
        &bridge.read().await.unwrap(),
        "absent",
        "cannot send MCP POST",
        "unknown",
    );
    bridge.close_input().await;
    assert!(bridge.read().await.is_none());
    bridge.join().await.unwrap();
}

fn cancellation(id: impl Into<Value>) -> Value {
    json!({"jsonrpc":"2.0", "method":"notifications/cancelled", "params":{"requestId":id.into()}})
}

fn event(message: &Value) -> Bytes {
    Bytes::from(format!("data: {message}\n\n"))
}

fn pending_sse(prefix: Option<Bytes>, dropped: CancellationToken) -> Response {
    let guard = dropped.drop_guard();
    let prefix = futures_util::stream::iter(prefix.map(Ok::<_, io::Error>));
    let tail = futures_util::stream::poll_fn(move |_| {
        let _guard = &guard;
        Poll::Pending
    });
    sse_response(Body::from_stream(futures_util::StreamExt::chain(
        prefix, tail,
    )))
}

async fn gate_after_first_byte(bridge: &mut Harness) {
    let byte = timeout(TEST_LIMIT, bridge.output.get_mut().read_u8())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(byte, b'{');
}

async fn finish_started_frame(bridge: &mut Harness) -> Value {
    let rest = timeout(TEST_LIMIT, bridge.output.next_line())
        .await
        .unwrap()
        .unwrap()
        .expect("the started frame must finish");
    serde_json::from_str(&format!("{{{rest}")).unwrap()
}

async fn observe_drop(dropped: &CancellationToken) {
    timeout(Duration::from_secs(2), dropped.cancelled())
        .await
        .expect("the upstream body must drop while stdout is gated");
}

#[tokio::test]
async fn cancellation_passes_an_overload_reply_while_stdout_is_gated() {
    let dropped = CancellationToken::new();
    let release = CancellationToken::new();
    let (seen, mut requests) = mpsc::unbounded_channel();
    let server = Server::start(Router::new().route(
        "/mcp",
        post({
            let dropped = dropped.clone();
            let release = release.clone();
            move |Json(msg): Json<Value>| {
                let (dropped, release, seen) = (dropped.clone(), release.clone(), seen.clone());
                async move {
                    let id = msg["id"].as_u64().unwrap();
                    seen.send(id).unwrap();
                    match id {
                        1 => Json(result(&msg["id"])).into_response(),
                        2 => pending_sse(None, dropped),
                        _ => {
                            release.cancelled().await;
                            Json(result(&msg["id"])).into_response()
                        }
                    }
                }
            }
        }),
    ))
    .await;
    let mut bridge = Harness::start(&server, 1);
    for id in 1..=DEFAULT_MAX_CONCURRENT {
        bridge.send(&ping(id)).await;
    }
    for _ in 0..DEFAULT_MAX_CONCURRENT {
        assert!(
            timeout(TEST_LIMIT, requests.recv())
                .await
                .unwrap()
                .is_some()
        );
    }
    gate_after_first_byte(&mut bridge).await;

    bridge.send(&ping("rejected")).await;
    bridge.send(&ping("rejected")).await;
    bridge.send(&cancellation(2)).await;
    observe_drop(&dropped).await;
    assert_eq!(finish_started_frame(&mut bridge).await, result(&json!(1)));
    assert_error(
        &bridge.read().await.unwrap(),
        "rejected",
        "no free request slots",
        "not_started",
    );
    release.cancel();
    bridge.close_input().await;
    let mut ids = Vec::new();
    while let Some(reply) = bridge.read().await {
        ids.push(reply["id"].as_u64().unwrap());
    }
    ids.sort_unstable();
    assert_eq!(ids, vec![3, 4]);
    bridge.join().await.unwrap();
}

struct GateFirstFlush {
    inner: DuplexStream,
    gate: Option<tokio::sync::oneshot::Receiver<()>>,
    flushing: CancellationToken,
}

impl AsyncWrite for GateFirstFlush {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.flushing.cancel();
        if let Some(gate) = &mut self.gate {
            std::task::ready!(Pin::new(gate).poll(cx)).unwrap();
            self.gate = None;
        }
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[tokio::test]
async fn a_buffered_overload_burst_waits_for_stdout_then_processes_cancellation() {
    let release = CancellationToken::new();
    let dropped = CancellationToken::new();
    let (seen, mut requests) = mpsc::unbounded_channel();
    let server = Server::start(Router::new().route(
        "/mcp",
        post({
            let (release, dropped) = (release.clone(), dropped.clone());
            move |Json(msg): Json<Value>| {
                let (release, dropped, seen) = (release.clone(), dropped.clone(), seen.clone());
                async move {
                    let id = msg["id"].as_u64().unwrap();
                    seen.send(id).unwrap();
                    if id == 1 {
                        pending_sse(None, dropped)
                    } else {
                        release.cancelled().await;
                        Json(result(&msg["id"])).into_response()
                    }
                }
            }
        }),
    ))
    .await;
    let flushing = CancellationToken::new();
    let (release_flush, gate) = tokio::sync::oneshot::channel();
    let mut bridge = Harness::with_writer(&server, 4096, |inner| GateFirstFlush {
        inner,
        gate: Some(gate),
        flushing: flushing.clone(),
    });
    for id in 1..=DEFAULT_MAX_CONCURRENT {
        bridge.send(&ping(id)).await;
    }
    for _ in 0..DEFAULT_MAX_CONCURRENT {
        assert!(
            timeout(TEST_LIMIT, requests.recv())
                .await
                .unwrap()
                .is_some()
        );
    }

    let rejected = DEFAULT_MAX_CONCURRENT + 1..=DEFAULT_MAX_CONCURRENT + 13;
    let mut burst = String::new();
    for id in rejected.clone() {
        writeln!(burst, "{}", ping(id)).unwrap();
    }
    writeln!(burst, "{}", cancellation(1)).unwrap();
    bridge.input.write_all(burst.as_bytes()).await.unwrap();
    timeout(TEST_LIMIT, flushing.cancelled()).await.unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::time::resume();
    release_flush.send(()).unwrap();
    for id in rejected {
        assert_error(
            &bridge.read().await.unwrap(),
            id,
            "no free request slots",
            "not_started",
        );
    }
    // The remaining POSTs stay gated until after cancellation was processed.
    observe_drop(&dropped).await;
    assert!(requests.try_recv().is_err());
    release.cancel();
    bridge.close_input().await;
    let mut ids = Vec::new();
    while let Some(reply) = bridge.read().await {
        assert!(reply.get("result").is_some(), "{reply}");
        ids.push(reply["id"].as_u64().unwrap() as usize);
    }
    ids.sort_unstable();
    assert_eq!(ids, (2..=DEFAULT_MAX_CONCURRENT).collect::<Vec<_>>());
    bridge.join().await.unwrap();
}

#[tokio::test]
async fn cancellation_releases_sse_with_a_started_frame_and_keeps_that_frame_whole() {
    let dropped = CancellationToken::new();
    let progress =
        json!({"jsonrpc":"2.0", "method":"notifications/progress", "params":{"progress":1}});
    let server = Server::start(Router::new().route(
        "/mcp",
        post({
            let dropped = dropped.clone();
            let progress = event(&progress);
            move |Json(msg): Json<Value>| {
                let (dropped, progress) = (dropped.clone(), progress.clone());
                async move {
                    match msg["id"].as_u64().unwrap() {
                        1 => pending_sse(Some(progress), dropped),
                        _ => Json(result(&msg["id"])).into_response(),
                    }
                }
            }
        }),
    ))
    .await;
    let mut bridge = Harness::start(&server, 1);
    bridge.send(&ping(1)).await;
    gate_after_first_byte(&mut bridge).await;
    bridge.send(&cancellation(1)).await;
    observe_drop(&dropped).await;
    bridge.send(&ping(2)).await;
    assert_eq!(finish_started_frame(&mut bridge).await, progress);
    assert_eq!(bridge.read().await.unwrap(), result(&json!(2)));
    bridge.close_input().await;
    assert!(bridge.read().await.is_none());
    bridge.join().await.unwrap();
}

#[tokio::test]
async fn cancellation_does_not_release_an_id_with_a_started_terminal_line() {
    let (seen, mut requests) = mpsc::unbounded_channel();
    let server = Server::start(Router::new().route(
        "/mcp",
        post(move |Json(msg): Json<Value>| {
            let seen = seen.clone();
            async move {
                seen.send(msg["id"].clone()).unwrap();
                Json(result(&msg["id"]))
            }
        }),
    ))
    .await;
    let mut bridge = Harness::start(&server, 1);
    bridge.send(&ping(1)).await;
    assert_eq!(
        timeout(TEST_LIMIT, requests.recv()).await.unwrap(),
        Some(json!(1))
    );
    gate_after_first_byte(&mut bridge).await;
    bridge.send(&cancellation(1)).await;
    // Wait for a separate POST to reach HTTP after cancellation, then reuse the
    // first ID while its original terminal reply is still only partially visible.
    bridge.send(&ping(2)).await;
    assert_eq!(
        timeout(TEST_LIMIT, requests.recv()).await.unwrap(),
        Some(json!(2))
    );
    bridge.send(&ping(1)).await;
    bridge.close_input().await;
    assert_eq!(finish_started_frame(&mut bridge).await, result(&json!(1)));
    assert_eq!(bridge.read().await.unwrap(), result(&json!(2)));
    assert!(bridge.read().await.is_none());
    bridge.join().await.unwrap();
    assert!(requests.try_recv().is_err());
}

#[tokio::test]
async fn legacy_sse_cancels_when_the_control_slot_and_stdout_are_both_gated() {
    let dropped = CancellationToken::new();
    let release = CancellationToken::new();
    let (seen, mut notices) = mpsc::unbounded_channel();
    let server = Server::start(
        Router::new().route(
            "/mcp",
            post({
                let (dropped, release) = (dropped.clone(), release.clone());
                move |headers: HeaderMap, Json(msg): Json<Value>| {
                    let (dropped, release, seen) = (dropped.clone(), release.clone(), seen.clone());
                    async move {
                        match msg["method"].as_str().unwrap() {
                            "initialize" => {
                                ([(SESSION, "session-1")], Json(result(&msg["id"]))).into_response()
                            }
                            "notifications/cancelled" => {
                                assert_eq!(headers[SESSION], "session-1");
                                let id = msg["params"]["requestId"].as_u64().unwrap();
                                seen.send(id).unwrap();
                                if id == 0 {
                                    release.cancelled().await;
                                }
                                StatusCode::ACCEPTED.into_response()
                            }
                            _ => pending_sse(
                                Some(event(
                                    &json!({"jsonrpc":"2.0", "method":"notifications/progress"}),
                                )),
                                dropped,
                            ),
                        }
                    }
                }
            })
            .delete(|| async { StatusCode::NO_CONTENT }),
        ),
    )
    .await;
    let mut bridge = Harness::start(&server, 1);
    bridge
        .send(&json!({"jsonrpc":"2.0", "id":"init", "method":"initialize"}))
        .await;
    assert_eq!(bridge.read().await.unwrap()["id"], "init");
    bridge.send(&ping(1)).await;
    gate_after_first_byte(&mut bridge).await;
    bridge.send(&cancellation(0)).await;
    assert_eq!(timeout(TEST_LIMIT, notices.recv()).await.unwrap(), Some(0));
    bridge.send(&cancellation(1)).await;
    observe_drop(&dropped).await;
    assert_eq!(
        timeout(Duration::from_secs(2), notices.recv())
            .await
            .unwrap(),
        Some(1)
    );
    release.cancel();
    assert_eq!(
        finish_started_frame(&mut bridge).await["method"],
        "notifications/progress"
    );
    bridge.close_input().await;
    assert!(bridge.read().await.is_none());
    bridge.join().await.unwrap();
}

fn watch(id: impl Into<Value>) -> Value {
    json!({"jsonrpc":"2.0", "id":id.into(), "method":"subscriptions/listen"})
}

fn watch_ack(id: &Value) -> Value {
    json!({"jsonrpc":"2.0", "method":"notifications/subscriptions/acknowledged",
        "params":{"_meta":{(SUBSCRIPTION_ID):id},"notifications":{"toolsListChanged":true}}})
}

fn watch_change() -> Value {
    json!({"jsonrpc":"2.0", "method":"notifications/tools/list_changed"})
}

#[tokio::test]
async fn watches_outlive_the_finite_deadline_and_leave_slots_for_calls() {
    let (open, mut watches) = mpsc::unbounded_channel();
    let server = Server::start(Router::new().route(
        "/mcp",
        post(move |Json(msg): Json<Value>| {
            let open = open.clone();
            async move {
                if msg["method"] != "subscriptions/listen" {
                    return Json(result(&msg["id"])).into_response();
                }
                let (tx, mut events) = mpsc::channel(2);
                let dropped = CancellationToken::new();
                let guard = dropped.clone().drop_guard();
                let mut ack = watch_ack(&msg["id"]);
                if msg["id"] == 0 {
                    ack["params"]["notifications"] = json!({});
                }
                tx.try_send(event(&ack)).unwrap();
                open.send((tx, dropped)).unwrap();
                let stream = futures_util::stream::poll_fn(move |cx| {
                    let _guard = &guard;
                    events
                        .poll_recv(cx)
                        .map(|item| item.map(Ok::<_, io::Error>))
                });
                sse_response(Body::from_stream(stream))
            }
        }),
    ))
    .await;
    let mut bridge = Harness::start(&server, 4096);
    let mut streams = Vec::new();
    for id in 0..WATCH_SLOTS {
        bridge.send(&watch(id)).await;
        let mut expected = watch_ack(&json!(id));
        if id == 0 {
            expected["params"]["notifications"] = json!({});
        }
        assert_eq!(bridge.read().await.unwrap(), expected);
        streams.push(timeout(TEST_LIMIT, watches.recv()).await.unwrap().unwrap());
    }
    bridge.send(&watch("over-capacity")).await;
    assert_error(
        &bridge.read().await.unwrap(),
        "over-capacity",
        "no free request slots",
        "not_started",
    );
    bridge.send(&ping("finite")).await;
    assert_eq!(bridge.read().await.unwrap(), result(&json!("finite")));
    tokio::time::pause();
    tokio::time::advance(post_timeout() + Duration::from_secs(1)).await;
    tokio::time::resume();
    for (tx, _) in &streams {
        tx.send(event(&watch_change())).await.unwrap();
        assert_eq!(bridge.read().await.unwrap(), watch_change());
    }
    for (id, (_, dropped)) in streams.iter().enumerate() {
        bridge.send(&cancellation(id)).await;
        observe_drop(dropped).await;
    }
    bridge.send(&watch("replacement")).await;
    assert_eq!(
        bridge.read().await.unwrap(),
        watch_ack(&json!("replacement"))
    );
    let (_, dropped) = timeout(TEST_LIMIT, watches.recv()).await.unwrap().unwrap();
    observe_drop(&dropped).await;
    let reply = bridge.read().await.unwrap();
    assert_error(&reply, "replacement", "closed before", "unknown");
    bridge.close_input().await;
    assert!(bridge.read().await.is_none());
    bridge.join().await.unwrap();
}

#[tokio::test]
async fn watch_acknowledgement_deadline_requires_a_matching_notification() {
    let dropped = CancellationToken::new();
    let wrong_id = watch_ack(&json!("wrong"));
    let mut request = watch_ack(&json!(1));
    request["id"] = json!("server-request");
    let mut invalid_filter = watch_ack(&json!(1));
    invalid_filter["params"]["notifications"]["toolsListChanged"] = json!("yes");
    let mut prefix = event(&invalid_filter).to_vec();
    prefix.extend_from_slice(&event(&wrong_id));
    prefix.extend_from_slice(&event(&request));
    let prefix = Bytes::from(prefix);
    let server = Server::start(Router::new().route(
        "/mcp",
        post({
            let dropped = dropped.clone();
            move || {
                let (dropped, prefix) = (dropped.clone(), prefix.clone());
                async move { pending_sse(Some(prefix), dropped) }
            }
        }),
    ))
    .await;
    let mut bridge = Harness::start(&server, 4096);
    bridge.send(&watch(1)).await;
    assert_eq!(bridge.read().await.unwrap(), invalid_filter);
    assert_eq!(bridge.read().await.unwrap(), wrong_id);
    assert_eq!(bridge.read().await.unwrap(), request);
    tokio::time::pause();
    tokio::time::advance(CONNECT_TIMEOUT).await;
    tokio::time::resume();
    assert_error(
        &timeout(Duration::from_secs(2), bridge.read())
            .await
            .expect("only a valid matching acknowledgement can clear the timer")
            .unwrap(),
        1,
        "acknowledgement timed out",
        "unknown",
    );
    observe_drop(&dropped).await;
    bridge.close_input().await;
    assert!(bridge.read().await.is_none());
    bridge.join().await.unwrap();
}

async fn gated_sse(
    prefix: Bytes,
    opened: &CancellationToken,
    release: &CancellationToken,
    dropped: &CancellationToken,
) -> Server {
    Server::start(Router::new().route(
        "/mcp",
        post({
            let (opened, release, dropped) = (opened.clone(), release.clone(), dropped.clone());
            move |Json(msg): Json<Value>| {
                let prefix = prefix.clone();
                let (opened, release, dropped) = (opened.clone(), release.clone(), dropped.clone());
                async move {
                    if msg["method"] == "ping" && msg["id"] == "reuse" {
                        return Json(result(&msg["id"])).into_response();
                    }
                    let guard = dropped.drop_guard();
                    let prefix = futures_util::stream::once(async move {
                        release.cancelled().await;
                        Ok::<_, io::Error>(prefix)
                    });
                    let tail = futures_util::stream::poll_fn(move |_| {
                        let _guard = &guard;
                        Poll::Pending
                    });
                    opened.cancel();
                    sse_response(Body::from_stream(futures_util::StreamExt::chain(
                        prefix, tail,
                    )))
                }
            }
        }),
    ))
    .await
}

#[tokio::test]
async fn buffered_watch_ack_expires_behind_an_earlier_event() {
    let opened = CancellationToken::new();
    let release = CancellationToken::new();
    let dropped = CancellationToken::new();
    let mut prefix = event(&watch_change()).to_vec();
    prefix.extend_from_slice(&event(&watch_ack(&json!("reuse"))));
    let server = gated_sse(prefix.into(), &opened, &release, &dropped).await;
    let mut bridge = Harness::start(&server, 1);
    bridge.send(&watch("reuse")).await;
    timeout(TEST_LIMIT, opened.cancelled()).await.unwrap();
    let remaining = Duration::from_secs(2);
    tokio::time::pause();
    tokio::time::advance(CONNECT_TIMEOUT - remaining).await;
    tokio::time::resume();
    release.cancel();
    gate_after_first_byte(&mut bridge).await;

    tokio::time::pause();
    tokio::time::advance(remaining).await;
    tokio::time::resume();
    observe_drop(&dropped).await;
    assert_eq!(finish_started_frame(&mut bridge).await, watch_change());
    assert_error(
        &bridge.read().await.unwrap(),
        "reuse",
        "acknowledgement timed out",
        "unknown",
    );
    bridge.send(&ping("reuse")).await;
    assert_eq!(bridge.read().await.unwrap(), result(&json!("reuse")));
    bridge.close_input().await;
    assert!(bridge.read().await.is_none());
    bridge.join().await.unwrap();
}

#[tokio::test]
async fn recognized_ack_can_finish_writing_after_the_watch_deadline() {
    let opened = CancellationToken::new();
    let release = CancellationToken::new();
    let dropped = CancellationToken::new();
    let ack = watch_ack(&json!(1));
    let server = gated_sse(event(&ack), &opened, &release, &dropped).await;
    let mut bridge = Harness::start(&server, 1);
    bridge.send(&watch(1)).await;
    timeout(TEST_LIMIT, opened.cancelled()).await.unwrap();
    tokio::time::pause();
    tokio::time::advance(CONNECT_TIMEOUT - Duration::from_secs(2)).await;
    tokio::time::resume();
    release.cancel();
    gate_after_first_byte(&mut bridge).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3)).await;
    tokio::time::resume();
    assert_eq!(finish_started_frame(&mut bridge).await, ack);
    assert!(!dropped.is_cancelled());
    bridge.send(&cancellation(1)).await;
    observe_drop(&dropped).await;
    bridge.close_input().await;
    assert!(bridge.read().await.is_none());
    bridge.join().await.unwrap();
}

#[tokio::test]
async fn finite_post_forwards_a_buffered_terminal_after_its_http_timeout() {
    let opened = CancellationToken::new();
    let release = CancellationToken::new();
    let dropped = CancellationToken::new();
    let mut prefix = event(&watch_change()).to_vec();
    prefix.extend_from_slice(&event(&result(&json!(1))));
    let server = gated_sse(prefix.into(), &opened, &release, &dropped).await;
    let mut bridge = Harness::start(&server, 1);
    bridge.send(&ping(1)).await;
    timeout(TEST_LIMIT, opened.cancelled()).await.unwrap();
    tokio::time::pause();
    tokio::time::advance(post_timeout() - Duration::from_secs(2)).await;
    tokio::time::resume();
    release.cancel();
    gate_after_first_byte(&mut bridge).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3)).await;
    tokio::time::resume();
    assert_eq!(finish_started_frame(&mut bridge).await, watch_change());
    assert_eq!(bridge.read().await.unwrap(), result(&json!(1)));
    observe_drop(&dropped).await;
    bridge.close_input().await;
    assert!(bridge.read().await.is_none());
    bridge.join().await.unwrap();
}

#[tokio::test]
async fn eof_releases_a_watch_before_its_started_frame_finishes() {
    let dropped = CancellationToken::new();
    let server = Server::start(Router::new().route(
        "/mcp",
        post({
            let dropped = dropped.clone();
            move |Json(msg): Json<Value>| {
                let dropped = dropped.clone();
                async move { pending_sse(Some(event(&watch_ack(&msg["id"]))), dropped) }
            }
        }),
    ))
    .await;
    let mut bridge = Harness::start(&server, 1);
    bridge.send(&watch(1)).await;
    gate_after_first_byte(&mut bridge).await;
    bridge.close_input().await;
    observe_drop(&dropped).await;
    assert_eq!(
        finish_started_frame(&mut bridge).await,
        watch_ack(&json!(1))
    );
    assert_error(&bridge.read().await.unwrap(), 1, "disconnected", "unknown");
    assert!(bridge.read().await.is_none());
    bridge.join().await.unwrap();
}

#[tokio::test]
async fn oversize_stdin_closes_before_waiting_for_a_newline_or_forwarding_a_prefix() {
    let seen = CancellationToken::new();
    let server = Server::start(Router::new().route(
        "/mcp",
        post({
            let seen = seen.clone();
            move || {
                let seen = seen.clone();
                async move {
                    seen.cancel();
                    StatusCode::PAYLOAD_TOO_LARGE
                }
            }
        }),
    ))
    .await;
    let mut bridge = Harness::start(&server, 4096);
    let mut frame = br#"{"id":1,"jsonrpc":"2.0","method":"ping","params":{"value":""#.to_vec();
    frame.resize(MAX_BODY_BYTES - 2, b'x');
    frame.extend_from_slice(b"\"}}");
    assert_eq!(frame.len(), MAX_BODY_BYTES + 1);
    timeout(TEST_LIMIT, bridge.input.write_all(&frame))
        .await
        .unwrap()
        .unwrap();
    assert!(bridge.read().await.is_none());
    assert!(
        bridge
            .join()
            .await
            .unwrap_err()
            .to_string()
            .contains("stdin frame exceeds")
    );
    assert!(!seen.is_cancelled());
}

#[tokio::test]
async fn oversize_stdin_reports_an_undelivered_call_and_discards_following_input() {
    let dropped = CancellationToken::new();
    let (seen, mut requests) = mpsc::unbounded_channel();
    let server = Server::start(Router::new().route(
        "/mcp",
        post({
            let dropped = dropped.clone();
            move |Json(msg): Json<Value>| {
                let (dropped, seen) = (dropped.clone(), seen.clone());
                async move {
                    seen.send(msg["id"].clone()).unwrap();
                    pending_sse(None, dropped)
                }
            }
        }),
    ))
    .await;
    let mut bridge = Harness::start(&server, 4096);
    bridge
        .send(&json!({"jsonrpc":"2.0","id":"write","method":"tools/call",
            "params":{"name":"sparql_update"}}))
        .await;
    assert_eq!(
        timeout(TEST_LIMIT, requests.recv()).await.unwrap(),
        Some(json!("write"))
    );

    let mut frame =
        br#"{"id":"oversize","jsonrpc":"2.0","method":"ping","params":{"value":""#.to_vec();
    frame.resize(MAX_BODY_BYTES - 2, b'x');
    frame.extend_from_slice(b"\"}");
    assert_eq!(frame.len(), MAX_BODY_BYTES);
    timeout(TEST_LIMIT, bridge.input.write_all(&frame))
        .await
        .unwrap()
        .unwrap();
    let suffix = format!("}}\n{}\n", ping("following"));
    timeout(TEST_LIMIT, bridge.input.write_all(suffix.as_bytes()))
        .await
        .unwrap()
        .unwrap();

    assert_error(
        &bridge.read().await.unwrap(),
        "write",
        "disconnected",
        "unknown",
    );
    observe_drop(&dropped).await;
    assert!(bridge.read().await.is_none());
    assert!(
        bridge
            .join()
            .await
            .unwrap_err()
            .to_string()
            .contains("stdin frame exceeds")
    );
    assert!(requests.try_recv().is_err());
}

#[tokio::test]
async fn near_limit_request_id_fits_a_local_error_and_larger_server_replies_fit() {
    let server = Server::start(
        Router::new()
            .route(
                "/mcp",
                post(|Json(msg): Json<Value>| async move {
                    if msg["id"] == "large-result" {
                        Json(json!({"jsonrpc":"2.0", "id":"large-result", "result":"x".repeat(MAX_BODY_BYTES)}))
                            .into_response()
                    } else {
                        StatusCode::INTERNAL_SERVER_ERROR.into_response()
                    }
                }),
            )
            .layer(axum::extract::DefaultBodyLimit::max(MAX_BODY_BYTES)),
    )
    .await;
    let mut bridge = Harness::start(&server, 4096);
    let id = "\\".repeat((MAX_BODY_BYTES - ping("").to_string().len()) / 2);
    let request = ping(id.as_str()).to_string();
    let mut raw = request.into_bytes();
    raw.resize(MAX_BODY_BYTES, b' ');
    raw.extend_from_slice(b"\r\n");
    timeout(TEST_LIMIT, bridge.input.write_all(&raw))
        .await
        .unwrap()
        .unwrap();
    let reply = bridge.read().await.unwrap();
    assert_error(&reply, id.as_str(), "HTTP 500", "unknown");
    let size = reply.to_string().len();
    assert!(
        size > MAX_BODY_BYTES && size <= MAX_RESPONSE_BYTES,
        "{size}"
    );

    bridge.send(&ping("large-result")).await;
    let reply = bridge.read().await.unwrap();
    assert_eq!(reply["id"], "large-result");
    assert_eq!(reply["result"].as_str().unwrap().len(), MAX_BODY_BYTES);
    bridge.close_input().await;
    assert!(bridge.read().await.is_none());
    bridge.join().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn queued_watch_expiry_before_the_timer_tick_releases_the_id() {
    // Keep the listen's deadline between Tokio timer ticks. The test drives
    // the receiver first at the exact deadline, while Sleep is still pending.
    tokio::time::advance(Duration::from_micros(250)).await;
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let dropped = CancellationToken::new();
    let server = Server::start(Router::new().route(
        "/mcp",
        post({
            let dropped = dropped.clone();
            move |Json(msg): Json<Value>| {
                let dropped = dropped.clone();
                async move {
                    if msg["method"] == "subscriptions/listen" {
                        pending_sse(Some(event(&watch_change())), dropped)
                    } else {
                        Json(result(&msg["id"])).into_response()
                    }
                }
            }
        }),
    ))
    .await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let (bridge, writer) = bridge_with_writer(client, server.url.clone(), None);
    let unrelated = ping("unrelated");
    assert!(
        bridge
            .output
            .reject("unrelated".into(), unrelated.to_string().into_bytes())
            .await
    );
    let (mut input, stdin) = duplex(4096);
    let intake = tokio::spawn(drive(bridge, stdin, None));
    input
        .write_all(format!("{}\n", watch(7)).as_bytes())
        .await
        .unwrap();

    // Keep paused time fixed during loopback I/O. Both events must already be
    // queued before moving the clock or letting the writer take either one.
    let limit = std::time::Instant::now() + TEST_LIMIT;
    while writer.queued() != 2 {
        assert!(
            std::time::Instant::now() < limit,
            "watch frame did not enter the queue"
        );
        tokio::task::yield_now().await;
    }
    assert_eq!(Instant::now() + CONNECT_TIMEOUT, deadline);
    tokio::time::advance(CONNECT_TIMEOUT).await;
    tokio::select! {
        biased;
        () = tokio::time::sleep_until(deadline) => panic!("expected a sub-tick deadline"),
        () = std::future::ready(()) => {}
    }
    let (sink, read) = duplex(4096);
    let mut lines = BufReader::new(read).lines();
    let writing = tokio::spawn(writer.run(sink));
    assert_eq!(
        lines.next_line().await.unwrap().unwrap(),
        unrelated.to_string()
    );
    // Observe the terminal outcome before resuming time. Otherwise the worker's
    // own timer could mask a writer reporting an expired frame as stdout failure.
    let timeout_reply = timeout(Duration::from_secs(1), lines.next_line())
        .await
        .expect("writer discarded the frame without a terminal outcome")
        .unwrap()
        .unwrap();
    assert_eq!(Instant::now(), deadline);
    assert_error(
        &serde_json::from_str(&timeout_reply).unwrap(),
        7,
        "acknowledgement timed out",
        "unknown",
    );
    tokio::time::resume();
    observe_drop(&dropped).await;
    input
        .write_all(format!("{}\n", ping(7)).as_bytes())
        .await
        .unwrap();
    input.shutdown().await.unwrap();
    let next = timeout(TEST_LIMIT, lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&next).unwrap(),
        result(&json!(7))
    );
    timeout(TEST_LIMIT, intake).await.unwrap().unwrap().unwrap();
    writing.await.unwrap();
    assert!(lines.next_line().await.unwrap().is_none());
}
