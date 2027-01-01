use super::*;
use proto::collector::trace::v1::ExportTraceServiceRequest;
use serde_json::{Value, json};
use tokio::time::advance;

type Writes = Arc<Mutex<Vec<String>>>;

fn setup(config: Config) -> (Collector, Worker, Writes) {
    let writes = Writes::default();
    let out = writes.clone();
    let (collector, worker) = Collector::start(config, move |s| {
        out.lock().push(s);
        async { Ok(()) }
    })
    .unwrap();
    (collector, worker, writes)
}
fn span(n: u64, code: u32) -> Value {
    json!({"traceId":format!("{n:032x}"),"spanId":format!("{n:016x}"),"name":format!("call-{n}"),
        "status":{"code":code},"startTimeUnixNano":"1","endTimeUnixNano":"10000001",
        "attributes":[{"key":"peer.service","value":{"stringValue":"backend"}}]})
}
fn spans(v: Vec<Value>) -> Value {
    json!({"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"frontend"}}]},
        "scopeSpans":[{"spans":v}]}]})
}
fn logs(v: Vec<Value>) -> Value {
    json!({"resourceLogs":[{"scopeLogs":[{"logRecords":v}]}]})
}
fn send(c: &Collector, signal: Signal, v: Value) -> Result<Value, Error> {
    c.export(signal, true, &serde_json::to_vec(&v).unwrap())
        .map(|s| serde_json::from_slice(&s).unwrap())
}
async fn tick(seconds: u64) {
    tokio::task::yield_now().await;
    advance(Duration::from_secs(seconds)).await;
    tokio::task::yield_now().await;
}

#[tokio::test(start_paused = true)]
async fn ten_thousand_normal_traces_wait_for_tail_and_all_contribute_to_topology() {
    let (c, w, out) = setup(Config {
        tail: Duration::from_secs(10),
        ..Config::default()
    });
    for i in 0..10 {
        let export: ExportTraceServiceRequest = serde_json::from_value(spans(
            (1..=1000)
                .map(|j| span(i * 1000 + j, (j % 2) as u32))
                .collect(),
        ))
        .unwrap();
        assert!(
            c.export(Signal::Traces, false, &export.encode_to_vec())
                .unwrap()
                .is_empty()
        );
    }
    tick(8).await;
    let early = out.lock().concat();
    assert!(!early.contains("sec:Span"));
    assert!(early.contains("sec:count 10000"));
    assert!(early.contains("[0, 10000, 0, 0, 0, 0]"));
    assert!(early.contains("frontend> sec:calls <urn:sec:service:backend"));
    tick(2).await;
    let count = out.lock().concat().matches("a sec:Span").count();
    assert!((100..=500).contains(&count), "{count}");
    w.shutdown().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn correlated_traces_in_both_orders_and_all_priority_classes() {
    let (c, w, out) = setup(Config::default());
    send(
        &c,
        Signal::Traces,
        spans(vec![span(1, 0), span(2, 1), span(3, 0)]),
    )
    .unwrap();
    tick(8).await;
    assert!(!out.lock().concat().contains("sec:Span"));
    send(&c,Signal::Logs,logs(vec![
        json!({"traceId":format!("{:032x}",1),"severityNumber":13,"body":{"stringValue":"Bearer secret"}}),
        json!({"traceId":format!("{:032x}",4),"severityNumber":17}),
        json!({"severityNumber":21}),
        json!({"traceId":format!("{:032x}",2),"eventName":"ebpf.connect","severityNumber":9}),
        json!({"eventName":"auditd"}),
        json!({"attributes":[{"key":"event.category","value":{"stringValue":"security"}}]}),
        json!({"severityNumber":9,"body":{"stringValue":"ordinary"}})
    ])).unwrap();
    let mut anomaly = span(5, 0);
    anomaly["attributes"] = json!([{"key":"anomaly","value":{"boolValue":true}}]);
    let mut slow = span(6, 1);
    slow["endTimeUnixNano"] = json!("6000000000");
    send(
        &c,
        Signal::Traces,
        spans(vec![span(3, 2), span(4, 1), anomaly, slow]),
    )
    .unwrap();
    tick(2).await;
    let data = out.lock().concat();
    assert_eq!(data.matches("a sec:LogEvent").count(), 6);
    assert_eq!(data.matches("a sec:Span").count(), 7);
    assert!(data.contains("[REDACTED]") && !data.contains("secret") && !data.contains("ordinary"));
    w.shutdown().await.unwrap();
    assert_eq!(
        send(&c, Signal::Logs, logs(vec![json!({"severityNumber":13})])),
        Err(Error::Busy)
    );
}

#[tokio::test(start_paused = true)]
async fn priority_reserve_partial_acceptance_and_atomic_rejection() {
    let (c, w, out) = setup(Config {
        capacity: 32000,
        priority_reserve: 31000,
        ..Config::default()
    });
    let response = send(&c, Signal::Traces, spans(vec![span(1, 0), span(2, 2)])).unwrap();
    assert_eq!(response["partialSuccess"]["rejectedSpans"], "1");
    let high = logs(vec![
        json!({"severityNumber":13,"body":{"stringValue":"important"}}),
    ]);
    let mut n = 0;
    while send(&c, Signal::Logs, high.clone()).is_ok() {
        n += 1;
        assert!(n < 100)
    }
    assert!(n > 0);
    assert!(
        c.prometheus()
            .contains("rejected_events_total{signal=\"logs\",reason=\"capacity\"} 1")
    );
    w.shutdown().await.unwrap();
    let data = out.lock().concat();
    assert_eq!(data.matches("important").count(), n);
    assert!(data.contains("sec:count 2") && data.contains("call-2") && !data.contains("call-1"));
}

#[tokio::test(start_paused = true)]
async fn quad_ceiling_drains_and_failed_writer_backpressures() {
    let (c, w, out) = setup(Config {
        max_quads: 1,
        ..Config::default()
    });
    let high = logs(vec![json!({"severityNumber":13}); 3]);
    send(&c, Signal::Logs, high.clone()).unwrap();
    tokio::task::yield_now().await;
    assert!(!out.lock().is_empty());
    w.shutdown().await.unwrap();
    assert_eq!(out.lock().len(), 3);
    let (c, w) = Collector::start(Config::default(), |_| async { Err(Error::Commit) }).unwrap();
    send(&c, Signal::Logs, high.clone()).unwrap();
    tick(2).await;
    assert_eq!(send(&c, Signal::Logs, high), Err(Error::Busy));
    assert_eq!(w.shutdown().await, Err(Error::Commit));
}

#[tokio::test]
async fn rejects_bad_configuration_and_bad_requests() {
    for cfg in [
        Config {
            tail: Duration::from_secs(9),
            ..Config::default()
        },
        Config {
            interval: Duration::from_secs(6),
            ..Config::default()
        },
        Config {
            normal_percent: 0,
            ..Config::default()
        },
        Config {
            normal_percent: 6,
            ..Config::default()
        },
    ] {
        assert!(matches!(
            Collector::start(cfg, |_| async { Ok(()) }),
            Err(Error::Invalid)
        ));
    }
    let (c, w, out) = setup(Config::default());
    assert_eq!(
        send(&c, Signal::Traces, spans(vec![span(1, 2), span(0, 1)])),
        Err(Error::Invalid)
    );
    assert_eq!(c.export(Signal::Logs, false, &[0xff]), Err(Error::Invalid));
    w.shutdown().await.unwrap();
    assert!(out.lock().is_empty());
}

#[tokio::test(start_paused = true)]
async fn security_socket_reifies_the_assertion_and_redacts_nested_values() {
    let (c, w, out) = setup(Config::default());
    let data = logs(vec![json!({
        "eventName":"ebpf.connect",
        "attributes":[
            {"key":"process.entity_id","value":{"stringValue":"9f2a"}},
            {"key":"destination.address","value":{"stringValue":"203.0.113.42"}},
            {"key":"process.command_line","value":{"stringValue":"Bearer\ttest-secret"}},
            {"key":"deployment.name","value":{"stringValue":"edge-api"}}
        ]
    })]);
    send(&c, Signal::Logs, data).unwrap();
    w.shutdown().await.unwrap();
    let data = out.lock().concat();
    let edge = "<urn:sec:proc:9f2a> sec:connectedTo <urn:sec:ip:203.0.113.42>";
    assert_eq!(data.matches(edge).count(), 2);
    assert!(data.contains("sec:runsInDeployment") && data.contains("REDACTED"));
    assert!(!data.contains("test-secret"));
}

#[tokio::test(start_paused = true)]
async fn metric_point_pressure_and_grpc_unavailable() {
    use proto::collector::logs::v1::{ExportLogsServiceRequest, logs_service_server::LogsService};
    let (c, w, out) = setup(Config {
        capacity: 16000,
        priority_reserve: 15999,
        ..Config::default()
    });
    let points = json!({"resourceMetrics":[{"scopeMetrics":[{"metrics":[
        {"name":"counter","sum":{"dataPoints":[{"asInt":"12"},{"asInt":"13"}]}},
        {"name":"security.findings","gauge":{"dataPoints":[{"asDouble":2.0}]}}
    ]}]}]});
    let r = send(&c, Signal::Metrics, points).unwrap();
    assert_eq!(r["partialSuccess"]["rejectedDataPoints"], "2");
    w.shutdown().await.unwrap();
    assert!(out.lock().concat().contains("security.findings"));
    let req: ExportLogsServiceRequest =
        serde_json::from_value(logs(vec![json!({"severityNumber":21})])).unwrap();
    let err = LogsService::export(&c, tonic::Request::new(req))
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::Unavailable);
}

#[tokio::test(start_paused = true)]
async fn commit_retry_replays_the_same_batch_and_linked_info_never_persists_raw() {
    let out = Writes::default();
    let attempts = out.clone();
    let (c, w) = Collector::start(Config::default(), move |update| {
        let mut log = attempts.lock();
        log.push(update);
        let failed = log.len() == 1;
        async move { if failed { Err(Error::Commit) } else { Ok(()) } }
    })
    .unwrap();
    let info = logs(vec![
        json!({"traceId":format!("{:032x}",1),"severityNumber":9,"body":{"stringValue":"raw info"}}),
    ]);
    send(&c, Signal::Logs, info).unwrap();
    send(&c, Signal::Traces, spans(vec![span(1, 2)])).unwrap();
    tick(2).await;
    tick(2).await;
    w.shutdown().await.unwrap();
    let log = out.lock();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0], log[1]);
    assert!(log[0].contains("LogReference") && !log[0].contains("raw info"));
}
