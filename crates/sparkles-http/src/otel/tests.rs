use super::*;
use crate::{auth_test_support::*, router};
use axum::{
    body::{Body, Bytes},
    extract::ConnectInfo,
    http::Request,
};
use futures_util::{StreamExt, stream};
use http_body_util::BodyExt;
use serde_json::json;
use sparkles_otel::{Message, proto::collector::logs::v1::ExportLogsServiceRequest};
use sparkles_runtime::state::DbType;
use std::{
    io::Write,
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use tower::ServiceExt;

/// The default server limit on decompressed bodies.
const DECODED: u64 = 64 << 30;
/// Open a server with a query pool, so that the update layers read bodies ahead, with
/// a body transfer limit of `IDLE` milliseconds and a decompressed limit of `MAX` bytes.
fn open<const IDLE: u64, const MAX: u64>(
    dir: &Path,
    path: &Path,
    f: &Fixture,
) -> (Arc<AppState>, Router) {
    open_state_with(
        dir,
        path,
        f,
        |d| {
            let timeout = Duration::from_secs(30);
            AppState::with_memory(d, Default::default(), timeout, Some(1 << 30)).unwrap()
        },
        |st, _| {
            st.stream_idle_timeout = Duration::from_millis(IDLE);
            st.limits.max_decompressed_bytes = Some(MAX);
        },
        router,
    )
}
fn server(config: Config) -> (AuthServer, Router, Worker) {
    server_with(config, open::<60_000, DECODED>)
}
fn server_with(config: Config, reopen: OpenStateFn) -> (AuthServer, Router, Worker) {
    let s = build_with_dataset_and(
        format!(
            r#"
[[users]]
name = "collector"
password = "{}"
[[users.grants]]
dataset = "signals"
level = "write"
graphs = ["{TELEMETRY}"]
endpoints = ["update"]
"#,
            user_pw("collector")
        ),
        "signals",
        DbType::Persistent,
        "",
        oxrdfio::RdfFormat::TriG,
        reopen,
    );
    let (routes, worker) = routes(
        s.state.clone(),
        Otlp {
            enabled: true,
            grpc: true,
            dataset: "signals".into(),
            principal: "user:collector".into(),
            source: "otel.test".into(),
            config,
        },
    )
    .unwrap();
    let app = s.app.clone().merge(routes);
    (s, app, worker.unwrap())
}

async fn send(app: &Router, path: &str, media: &str, data: Vec<u8>) -> Response {
    send_as(app, "collector", path, media, Body::from(data)).await
}
async fn send_as(app: &Router, user: &str, path: &str, media: &str, body: Body) -> Response {
    send_with(app, user, path, media, &[], body).await
}
async fn send_with(
    app: &Router,
    user: &str,
    path: &str,
    media: &str,
    headers: &[(header::HeaderName, &str)],
    body: Body,
) -> Response {
    let mut req = Request::post(path)
        .extension(ConnectInfo(default_peer()))
        .header(header::AUTHORIZATION, b(user))
        .header(header::CONTENT_TYPE, media);
    for (name, value) in headers {
        req = req.header(name, *value);
    }
    let req = req.body(body).unwrap();
    app.clone().oneshot(req).await.unwrap()
}
fn gzip(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(vec![], flate2::Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}
const GRPC: &str = "/opentelemetry.proto.collector.logs.v1.LogsService/Export";
fn encoded() -> Vec<u8> {
    serde_json::from_value::<ExportLogsServiceRequest>(log())
        .unwrap()
        .encode_to_vec()
}
fn framed(bytes: &[u8]) -> Vec<u8> {
    let mut frame = vec![0];
    frame.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    frame.extend_from_slice(bytes);
    frame
}
/// A body of `data` in 512-byte chunks, and the number of bytes read from it.
fn chunked(data: Vec<u8>) -> (Body, Arc<AtomicUsize>) {
    let read = Arc::new(AtomicUsize::new(0));
    let count = read.clone();
    let chunks: Vec<_> = data.chunks(512).map(Bytes::copy_from_slice).collect();
    let body = Body::from_stream(stream::iter(chunks).map(move |c| {
        count.fetch_add(c.len(), Ordering::Relaxed);
        Ok::<_, std::io::Error>(c)
    }));
    (body, read)
}
/// A body that declares its length, as a request with `Content-Length` does.
fn declared(data: Vec<u8>) -> (Body, Arc<AtomicUsize>) {
    let read = Arc::new(AtomicUsize::new(0));
    let count = read.clone();
    let body = Body::from(data).inspect_frame(move |f| {
        let n = f.data_ref().map_or(0, |d| d.len());
        count.fetch_add(n, Ordering::Relaxed);
    });
    (Body::new(body), read)
}
fn log() -> serde_json::Value {
    json!({"resourceLogs":[{"scopeLogs":[{"logRecords":[{"severityNumber":13,"traceId":"00000000000000000000000000000001",
    "body":{"stringValue":"warning"},"attributes":[{"key":"authorization","value":{"stringValue":"Bearer test-secret"}}]}]}]}]})
}

#[tokio::test]
async fn otel_protocols_publish_one_durable_commit_and_isolate_graphs() {
    let (s, app, worker) = server(Config {
        interval: Duration::from_secs(5),
        ..Config::default()
    });
    let start = head(&s.state, "signals");
    let spans = json!({"resourceSpans":[{"scopeSpans":[{"spans":[{
        "traceId":"00000000000000000000000000000001","spanId":"0000000000000001","name":"work",
        "attributes":[{"key":"peer.service","value":{"stringValue":"db"}}]
    }]}]}]});
    let points = json!({"resourceMetrics":[{"scopeMetrics":[{"metrics":[{"name":"requests","gauge":{"dataPoints":[{"asDouble":42.0}]}}]}]}]});
    for (path, body) in [("/v1/traces", spans), ("/v1/metrics", points)] {
        let r = send(
            &app,
            path,
            "application/json",
            body.to_string().into_bytes(),
        )
        .await;
        assert_eq!(r.status(), StatusCode::OK, "{path}");
        assert_eq!(to_bytes(r.into_body(), 1024).await.unwrap(), "{}");
    }
    let bytes = encoded();
    let r = send(&app, "/v1/logs", "application/x-protobuf", bytes.clone()).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()[header::CONTENT_TYPE], "application/x-protobuf");
    let r = send(&app, GRPC, "application/grpc", framed(&bytes)).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(&to_bytes(r.into_body(), 1024).await.unwrap()[..], &[0; 5]);
    assert_eq!(head(&s.state, "signals"), start);
    worker.shutdown().await.unwrap();
    assert_eq!(head(&s.state, "signals"), start + 1);
    let rows = sparql_csv_rows(
        &app,
        "signals",
        "alice",
        &format!("SELECT ?t {{ GRAPH <{TELEMETRY}> {{ ?s a ?t }} }}"),
    )
    .await
    .unwrap();
    assert_eq!(rows.len(), 4, "{rows:?}");
    for kind in ["Span", "LogEvent", "Metric"] {
        assert!(rows.iter().any(|s| s.ends_with(kind)))
    }
    let attrs = sparql_csv_rows(
        &app,
        "signals",
        "alice",
        &format!(
            "SELECT ?v {{ GRAPH <{TELEMETRY}> {{ ?s <urn:x-sparkles:security:attributes> ?v }} }}"
        ),
    )
    .await
    .unwrap()
    .join("");
    assert!(attrs.contains("REDACTED") && !attrs.contains("test-secret"));
    for graph in ["analytics", "triage", "view:example"] {
        let r = sparql_post_json(
            &app,
            "/signals/sparql",
            "collector",
            &format!("ASK {{ GRAPH <urn:x-sparkles:sec:{graph}> {{?s ?p ?o}} }}"),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
    }
}

#[tokio::test]
async fn otel_refuses_bad_payloads_untrusted_writers_and_full_priority_buffer() {
    let (s, app, worker) = server(Config {
        payload: 1024,
        capacity: 6000,
        priority_reserve: 3000,
        ..Config::default()
    });
    assert!(
        routes(s.state.clone(), Otlp::default())
            .unwrap()
            .1
            .is_none()
    );
    for (media, body, status) in [
        ("text/plain", vec![], StatusCode::UNSUPPORTED_MEDIA_TYPE),
        (
            "application/json",
            vec![0; 1025],
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
        ("application/json", vec![0], StatusCode::BAD_REQUEST),
        ("application/x-protobuf", vec![255], StatusCode::BAD_REQUEST),
    ] {
        assert_eq!(send(&app, "/v1/logs", media, body).await.status(), status);
    }
    let r = call(
        &app,
        "POST",
        "/v1/logs",
        &[
            ("authorization", &b("alice")),
            ("content-type", "application/json"),
        ],
        "{}",
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = call(
        &app,
        "POST",
        "/v1/logs",
        &[("content-type", "application/json")],
        "{}",
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let mut accepted = 0;
    loop {
        let r = send(
            &app,
            "/v1/logs",
            "application/json",
            log().to_string().into_bytes(),
        )
        .await;
        if r.status() == StatusCode::SERVICE_UNAVAILABLE {
            assert_eq!(r.headers()[header::RETRY_AFTER], "1");
            break;
        }
        assert_eq!(r.status(), StatusCode::OK);
        accepted += 1;
        assert!(accepted < 10);
    }
    assert!(accepted > 0);
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn otel_refuses_oversized_bodies_before_reading_ahead() {
    const PAYLOAD: usize = 4096;
    let (_s, app, worker) = server(Config {
        payload: PAYLOAD,
        ..Config::default()
    });
    // Each message fits the limit, but the whole gRPC body does not.
    let messages = framed(&encoded()).repeat(400);
    for (path, media, data) in [
        ("/v1/logs", "application/json", vec![b' '; 100_000]),
        ("/v1/traces", "application/x-protobuf", vec![0; 100_000]),
        (GRPC, "application/grpc", messages),
        (GRPC, "application/grpc", framed(&[0; 100_000])),
    ] {
        let refused = |r: &Response| {
            if path == GRPC {
                r.status() == StatusCode::OK && r.headers()["grpc-status"] == "8"
            } else {
                r.status() == StatusCode::PAYLOAD_TOO_LARGE
            }
        };
        let (body, read) = declared(data.clone());
        let r = send_as(&app, "collector", path, media, body).await;
        assert!(refused(&r), "{path} {r:?}");
        assert_eq!(read.load(Ordering::Relaxed), 0, "{path}");

        let (body, read) = chunked(data.clone());
        let r = send_as(&app, "collector", path, media, body).await;
        assert!(refused(&r), "{path} {r:?}");
        let n = read.load(Ordering::Relaxed);
        if path == GRPC && data[1..5] == 100_000_u32.to_be_bytes() {
            // The message length in the first chunk is already past the limit.
            assert_eq!(n, 512);
        } else {
            assert!((PAYLOAD..=PAYLOAD + 1024).contains(&n), "{path} {n}");
        }

        // A declared length refuses a body of unknown size before its first chunk.
        let (body, read) = chunked(data.clone());
        let length = data.len().to_string();
        let headers = [(header::CONTENT_LENGTH, length.as_str())];
        let r = send_with(&app, "collector", path, media, &headers, body).await;
        assert!(refused(&r), "{path} {r:?}");
        assert_eq!(read.load(Ordering::Relaxed), 0, "{path}");

        // A caller without the collector identity costs no body at all.
        let (body, read) = chunked(data);
        let r = send_as(&app, "alice", path, media, body).await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        assert_eq!(read.load(Ordering::Relaxed), 0, "{path}");
    }
    // A message that fills the limit still has room for its prefix.
    let mut fits = encoded();
    // An unknown length-delimited field pads the message.
    let pad = PAYLOAD - fits.len() - 3;
    fits.extend([0x7a, (pad & 0x7f) as u8 | 0x80, (pad >> 7) as u8]);
    fits.resize(PAYLOAD, 0);
    let (body, _) = chunked(framed(&fits));
    let length = (PAYLOAD + 5).to_string();
    let headers = [(header::CONTENT_LENGTH, length.as_str())];
    let r = send_with(&app, "collector", GRPC, "application/grpc", &headers, body).await;
    assert!(r.headers().get("grpc-status").is_none_or(|s| s == "0"));
    assert_eq!(to_bytes(r.into_body(), 64).await.unwrap()[..], [0; 5]);
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn otel_bounds_compressed_payloads_after_decoding() {
    let (s, app, worker) = server(Config {
        payload: 4096,
        ..Config::default()
    });
    let start = head(&s.state, "signals");
    for (encoding, body, status) in [
        ("gzip", gzip(log().to_string().as_bytes()), StatusCode::OK),
        (
            "gzip",
            gzip(&vec![b' '; 1 << 20]),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
        ("gzip", vec![1, 2, 3], StatusCode::BAD_REQUEST),
        ("unknown", vec![], StatusCode::UNSUPPORTED_MEDIA_TYPE),
    ] {
        let length = body.len().to_string();
        let headers = [
            (header::CONTENT_ENCODING, encoding),
            (header::CONTENT_LENGTH, length.as_str()),
        ];
        let json = "application/json";
        let r = send_with(&app, "collector", "/v1/logs", json, &headers, body.into()).await;
        assert_eq!(r.status(), status, "{encoding}");
    }
    worker.shutdown().await.unwrap();
    assert_eq!(head(&s.state, "signals"), start + 1);
}

#[tokio::test]
async fn otel_holds_compressed_payloads_to_a_lower_server_limit() {
    const MAX: usize = 1024;
    let config = Config {
        payload: 4096,
        ..Config::default()
    };
    let (_s, app, worker) = server_with(config, open::<60_000, { MAX as u64 }>);
    let padded = |len: usize| {
        let mut data = log().to_string().into_bytes();
        assert!(data.len() <= len);
        data.resize(len, b' ');
        data
    };
    for (encoding, body, status) in [
        ("gzip", gzip(&padded(MAX)), StatusCode::OK),
        (
            "gzip",
            gzip(&padded(MAX + 1)),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
        // The server limit covers compressed bodies only.
        ("identity", padded(MAX + 1), StatusCode::OK),
    ] {
        let headers = [(header::CONTENT_ENCODING, encoding)];
        let json = "application/json";
        let r = send_with(&app, "collector", "/v1/logs", json, &headers, body.into()).await;
        assert_eq!(r.status(), status, "{encoding}");
    }
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn otel_slot_refuses_a_second_body_unread_and_times_out_a_stalled_one() {
    let (_s, app, worker) = server(Config::default());
    let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(1);
    let (started, polled) = tokio::sync::oneshot::channel();
    let body = Body::from_stream(stream::unfold(
        (rx, Some(started)),
        |(mut rx, mut started)| async move {
            if let Some(started) = started.take() {
                started.send(()).unwrap();
            }
            let chunk = rx.recv().await?;
            Some((Ok::<_, std::io::Error>(chunk), (rx, started)))
        },
    ));
    let held = app.clone();
    let first = tokio::spawn(async move {
        send_as(
            &held,
            "collector",
            "/v1/logs",
            "application/x-protobuf",
            body,
        )
        .await
    });
    polled.await.unwrap();
    for (path, media) in [
        ("/v1/logs", "application/x-protobuf"),
        (GRPC, "application/grpc"),
    ] {
        let (body, read) = chunked(vec![0; 100_000]);
        let r = send_as(&app, "collector", path, media, body).await;
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(r.headers()[header::RETRY_AFTER], "1");
        assert_eq!(read.load(Ordering::Relaxed), 0);
    }
    tx.send(encoded().into()).await.unwrap();
    drop(tx);
    assert_eq!(first.await.unwrap().status(), StatusCode::OK);

    // The writer has gone, so a further body is refused unread.
    worker.shutdown().await.unwrap();
    let (body, read) = chunked(encoded());
    let r = send_as(
        &app,
        "collector",
        "/v1/logs",
        "application/x-protobuf",
        body,
    )
    .await;
    assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(read.load(Ordering::Relaxed), 0);

    let (_s, app, worker) = server_with(Config::default(), open::<50, DECODED>);
    let stalled = || Body::from_stream(stream::pending::<Result<Bytes, std::io::Error>>());
    let r = send_as(&app, "collector", "/v1/logs", "application/json", stalled()).await;
    assert_eq!(r.status(), StatusCode::REQUEST_TIMEOUT);
    let r = send_as(&app, "collector", GRPC, "application/grpc", stalled()).await;
    assert_eq!(r.headers()["grpc-status"], "4");
    // An oversized message is refused from its prefix, which may arrive in parts and
    // may follow a complete message, without waiting for the rest of the body.
    let mut prefix = vec![0];
    prefix.extend((2_u32 << 20).to_be_bytes());
    for chunks in [
        [prefix[..2].to_vec(), prefix[2..].to_vec()],
        [framed(&encoded()), prefix.clone()],
    ] {
        let chunks = chunks.map(|c| Ok::<_, std::io::Error>(Bytes::from(c)));
        let body = Body::from_stream(stream::iter(chunks).chain(stream::pending()));
        let r = send_as(&app, "collector", GRPC, "application/grpc", body).await;
        assert_eq!(r.headers()["grpc-status"], "8");
    }
    let r = send(&app, "/v1/logs", "application/x-protobuf", encoded()).await;
    assert_eq!(r.status(), StatusCode::OK);
    worker.shutdown().await.unwrap();
}
