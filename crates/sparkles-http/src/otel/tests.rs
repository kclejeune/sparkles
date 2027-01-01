use super::*;
use crate::{auth_test_support::*, router};
use axum::{body::Body, extract::ConnectInfo, http::Request};
use serde_json::json;
use sparkles_otel::{Message, proto::collector::logs::v1::ExportLogsServiceRequest};
use sparkles_runtime::state::DbType;
use tower::ServiceExt;

fn server(config: Config) -> (AuthServer, Router, Worker) {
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
        |dir, path, f| {
            open_state_with(
                dir,
                path,
                f,
                |d| default_app_state(d, Default::default()),
                |_, _| {},
                router,
            )
        },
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
    let req = Request::post(path)
        .extension(ConnectInfo(default_peer()))
        .header(header::AUTHORIZATION, b("collector"))
        .header(header::CONTENT_TYPE, media)
        .body(Body::from(data))
        .unwrap();
    app.clone().oneshot(req).await.unwrap()
}
fn log() -> serde_json::Value {
    json!({"resourceLogs":[{"scopeLogs":[{"logRecords":[{"severityNumber":13,"traceId":"00000000000000000000000000000001",
    "body":{"stringValue":"warning"},"attributes":[{"key":"authorization","value":{"stringValue":"Bearer test-secret"}}]}]}]}]})
}

#[tokio::test]
async fn otel_protocols_publish_one_durable_commit_and_isolate_graphs() {
    let (s, app, worker) = server(Config {
        interval: std::time::Duration::from_secs(5),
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
    let bytes = serde_json::from_value::<ExportLogsServiceRequest>(log())
        .unwrap()
        .encode_to_vec();
    let r = send(&app, "/v1/logs", "application/x-protobuf", bytes.clone()).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()[header::CONTENT_TYPE], "application/x-protobuf");
    let mut frame = vec![0];
    frame.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    frame.extend(bytes);
    let r = send(
        &app,
        "/opentelemetry.proto.collector.logs.v1.LogsService/Export",
        "application/grpc",
        frame,
    )
    .await;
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
