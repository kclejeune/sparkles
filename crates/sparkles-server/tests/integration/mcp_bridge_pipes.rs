//! Exercise the bridge process with operating-system pipes for stdin and stdout.
use axum::body::{Body, Bytes};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::timeout;

async fn spawn_bridge(app: Router) -> (Child, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let child = Command::new(env!("CARGO_BIN_EXE_sparkles"))
        .args(["ai", "mcp", "--url", &url])
        .env("NO_PROXY", "*")
        .env("no_proxy", "*")
        .env_remove("SPARKLES_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    (child, server)
}

fn ping(id: u32) -> String {
    format!("{}\n", json!({"jsonrpc":"2.0", "id":id, "method":"ping"}))
}

#[tokio::test]
async fn overload_burst_through_pipes_preserves_cancellation_and_all_replies() {
    timeout(Duration::from_secs(20), async {
        let (seen, mut requests) = mpsc::unbounded_channel();
        let app = Router::new().route(
            "/mcp",
            post(move |Json(msg): Json<Value>| {
                let seen = seen.clone();
                async move {
                    let id = msg["id"].as_u64().unwrap();
                    let (release, gate) = oneshot::channel::<()>();
                    seen.send((id, release)).unwrap();
                    let body = futures_util::stream::once(async move {
                        gate.await.unwrap();
                        let result = json!({"jsonrpc":"2.0", "id":id, "result":{}});
                        Ok::<_, std::io::Error>(Bytes::from(format!("data: {result}\n\n")))
                    });
                    (
                        [("content-type", "text/event-stream")],
                        Body::from_stream(body),
                    )
                }
            }),
        );
        let (mut child, server) = spawn_bridge(app).await;
        let mut stdin = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let reader = tokio::spawn(async move {
            let mut replies = BTreeMap::new();
            while let Some(line) = lines.next_line().await.unwrap() {
                let value: Value = serde_json::from_str(&line).unwrap();
                assert!(
                    replies
                        .insert(value["id"].as_u64().unwrap(), value)
                        .is_none()
                );
            }
            replies
        });
        let mut admitted = BTreeMap::new();
        for id in 1..=4 {
            stdin.write_all(ping(id).as_bytes()).await.unwrap();
            let (seen_id, release) = requests.recv().await.unwrap();
            assert_eq!(seen_id, u64::from(id));
            admitted.insert(seen_id, release);
        }

        let mut burst: String = (5..=17).map(ping).collect();
        writeln!(
            burst,
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}})
        )
        .unwrap();
        stdin.write_all(burst.as_bytes()).await.unwrap();
        admitted.remove(&1).unwrap().closed().await;
        for (_, release) in admitted {
            release.send(()).unwrap();
        }
        drop(stdin);
        assert!(child.wait().await.unwrap().success());
        let mut replies = reader.await.unwrap();
        for id in 2..=4 {
            assert_eq!(replies.remove(&id).unwrap()["result"], json!({}));
        }
        for id in 5..=17 {
            let reply = replies.remove(&id).unwrap();
            assert_eq!(reply["error"]["code"], -32000);
            assert_eq!(reply["error"]["data"]["commitState"], "not_started");
        }
        assert!(replies.is_empty());
        assert!(requests.try_recv().is_err());
        server.abort();
    })
    .await
    .expect("bridge did not process the burst and exit");
}

#[tokio::test]
async fn stalled_stdout_pipe_exits_with_stdin_open_and_no_second_line() {
    timeout(Duration::from_secs(20), async {
        let (seen, mut requests) = mpsc::unbounded_channel();
        let app = Router::new().route(
            "/mcp",
            post(move |Json(msg): Json<Value>| {
                let seen = seen.clone();
                async move {
                    let id = msg["id"].as_u64().unwrap();
                    seen.send(id).unwrap();
                    let result = if id == 1 {
                        "x".repeat(4 << 20)
                    } else {
                        String::new()
                    };
                    Json(json!({"jsonrpc":"2.0", "id":id, "result":result}))
                }
            }),
        );
        let (mut child, server) = spawn_bridge(app).await;
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        stdin.write_all(ping(1).as_bytes()).await.unwrap();
        assert_eq!(requests.recv().await.unwrap(), 1);
        assert_eq!(stdout.read_u8().await.unwrap(), b'{');
        stdin.write_all(ping(2).as_bytes()).await.unwrap();
        assert_eq!(requests.recv().await.unwrap(), 2);
        let exited = child.wait_with_output().await.unwrap();
        assert!(!exited.status.success());
        assert!(String::from_utf8_lossy(&exited.stderr).contains("stdout failed"));
        let mut remainder = Vec::new();
        stdout.read_to_end(&mut remainder).await.unwrap();
        assert!(!remainder.contains(&b'\n'));
        drop(stdin);
        server.abort();
    })
    .await
    .expect("a blocked OS write kept the bridge process alive");
}
