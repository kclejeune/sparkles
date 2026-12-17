//! Retries, deadlines, cancellation and token refresh against a mock server that answers
//! as scripted and counts the attempts it receives (spec P02 §4.8, A11).

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use sparkles_client::{
    CancellationToken, Client, ClientBuilder, Error, QueryOptions, RetryPolicy, TokenSource,
    UpdateOptions,
};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Default)]
struct Mock {
    hits: Arc<Mutex<HashMap<String, usize>>>,
}

impl Mock {
    fn hits(&self, k: &str) -> usize {
        self.hits.lock().unwrap().get(k).copied().unwrap_or(0)
    }
}

const ASK_TRUE: &str = r#"{"head":{},"boolean":true}"#;

fn reply(status: u16, headers: &[(&str, &str)], body: impl Into<Body>) -> Response {
    let mut b = Response::builder().status(status);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    b.body(body.into()).unwrap()
}

fn ok_json(body: &'static str) -> Response {
    reply(
        200,
        &[("content-type", "application/sparql-results+json")],
        body,
    )
}

/// `/{case}`: the n-th attempt (from 1) of each case answers as its script says.
async fn handle(State(m): State<Mock>, Path(case): Path<String>, headers: HeaderMap) -> Response {
    let n = {
        let mut h = m.hits.lock().unwrap();
        let e = h.entry(case.clone()).or_insert(0);
        *e += 1;
        *e
    };
    match case.as_str() {
        // twice "too many requests", then the answer
        "rate" if n <= 2 => reply(429, &[("retry-after", "1")], "{\"error\":\"slow down\"}"),
        "rate" => ok_json(ASK_TRUE),
        // an exhausted RateLimit field without Retry-After
        "ratelimit" if n == 1 => reply(429, &[("ratelimit", "\"query\";r=0;t=1")], ""),
        "ratelimit" => ok_json(ASK_TRUE),
        "cancelled" | "timeout" | "busy-typed" | "budget" | "indeterminate" => {
            let body = match case.as_str() {
                "indeterminate" => r#"{"writeOutcome":"unknown","retryable":true}"#,
                "busy-typed" => r#"{"code":"writer-busy","retryable":false}"#,
                "budget" => {
                    r#"{"budget":"memory","limit":9007199254740993,"requested":18446744073709551615,"retryable":false}"#
                }
                "timeout" => r#"{"code":"timeout"}"#,
                _ => r#"{"code":"cancelled"}"#,
            };
            reply(
                503,
                &[
                    ("content-type", "application/json"),
                    ("x-request-id", "test-id"),
                    ("retry-after", "0"),
                ],
                body,
            )
        }
        "huge" => {
            let data = bytes::Bytes::from(vec![b'x'; 65_537]);
            let body = futures_util::stream::once(async move { Ok::<_, std::io::Error>(data) })
                .chain(futures_util::stream::pending());
            reply(
                400,
                &[("x-request-id", "fallback")],
                Body::from_stream(body),
            )
        }
        "redirect-307" => reply(307, &[("location", "/redirected")], "moved"),
        "redirect-308" => reply(308, &[("location", "/redirected")], "moved"),
        "redirected" => reply(204, &[], ""),
        "array-write" => reply(
            503,
            &[("content-type", "application/json"), ("retry-after", "0")],
            r#"["not-committed",true,null]"#,
        ),
        "oversized-write" => reply(
            503,
            &[("content-type", "application/json"), ("retry-after", "0")],
            format!(
                r#"{{"retryable":true,"message":"{}","writeOutcome":"unknown"}}"#,
                "x".repeat(65537)
            ),
        ),
        "rate-write" => reply(429, &[("retry-after", "0")], ""),
        "plain-write" => reply(503, &[("retry-after", "0")], "upstream unavailable"),
        "conflicting-media-write" => reply(
            503,
            &[
                ("content-type", "text/plain, application/problem+json"),
                ("retry-after", "0"),
            ],
            r#"{"retryable":true,"writeOutcome":"not-committed"}"#,
        ),
        "wrong-media-write" => reply(
            503,
            &[("content-type", "text/plain"), ("retry-after", "0")],
            r#"{"retryable":true,"writeOutcome":"not-committed"}"#,
        ),
        "malformed-write" | "ambiguous-write" | "duplicate-write" | "cancelled-write" => {
            let json = match case.as_str() {
                "malformed-write" => "{",
                "ambiguous-write" => r#"{"retryable":true}"#,
                "duplicate-write" => {
                    r#"{"writeOutcome":"unknown","writeOutcome":"not-committed","retryable":true}"#
                }
                _ => r#"{"code":"cancelled","retryable":true,"writeOutcome":"not-committed"}"#,
            };
            reply(
                503,
                &[("content-type", "application/json"), ("retry-after", "0")],
                json,
            )
        }
        "bad-gateway" => reply(502, &[], "upstream down"),
        "busy" => reply(503, &[], "{\"error\":\"wal failed\"}"),
        "busy-retry" | "always-busy" if n == 1 || case == "always-busy" => reply(
            503,
            &[
                ("content-type", "application/json; charset=utf-8"),
                ("retry-after", "0"),
            ],
            r#"{"code":"writer-busy","retryable":true,"writeOutcome":"not-committed"}"#,
        ),
        "busy-retry" => reply(
            200,
            &[
                ("content-type", "application/json"),
                ("sparkles-commit", "7"),
            ],
            "{\"inserted\":1}",
        ),
        "long-wait" => reply(429, &[("retry-after", "3600")], ""),
        "two-seconds" => reply(429, &[("retry-after", "2")], ""),
        "auth" => {
            let a = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if a == "Bearer fresh" {
                ok_json(ASK_TRUE)
            } else {
                reply(
                    401,
                    &[("www-authenticate", "Bearer")],
                    "{\"error\":\"expired\"}",
                )
            }
        }
        // one solution, then a body that never ends
        "stalls" => {
            let first = bytes::Bytes::from_static(
                br#"{"head":{"vars":["x"]},"results":{"bindings":[{"x":{"type":"literal","value":"a"}},"#,
            );
            let s = futures_util::stream::once(async move { Ok::<_, std::io::Error>(first) })
                .chain(futures_util::stream::pending());
            reply(
                200,
                &[("content-type", "application/sparql-results+json")],
                Body::from_stream(s),
            )
        }
        _ => reply(404, &[], ""),
    }
}

use futures_util::StreamExt;

/// The mock on a free port in 5550–5559.
async fn start() -> (String, Mock) {
    let mock = Mock::default();
    let app = Router::new()
        .route("/{case}", axum::routing::any(handle))
        .with_state(mock.clone());
    for port in 5550..5560 {
        if let Ok(l) = tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
            tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
            return (format!("http://127.0.0.1:{port}"), mock);
        }
    }
    panic!("no free port in 5550-5559");
}

fn fast() -> RetryPolicy {
    RetryPolicy {
        initial_backoff: Duration::from_millis(10),
        ..RetryPolicy::default()
    }
}

struct Rotating;
impl TokenSource for Rotating {
    fn token(
        &self,
        refresh: bool,
    ) -> Pin<Box<dyn Future<Output = sparkles_client::Result<String>> + Send + '_>> {
        Box::pin(async move { Ok(if refresh { "fresh" } else { "stale" }.to_string()) })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retries_waits_and_cancellation() {
    let (base, mock) = start().await;
    let client = ClientBuilder::new().retry(fast()).build().unwrap();
    let ep = |case: &str| {
        client
            .endpoint(format!("{base}/{case}"))
            .unwrap()
            .with_update_url(format!("{base}/{case}"))
            .unwrap()
    };

    // A11: 429 with Retry-After: 1, twice, then the answer
    let t0 = Instant::now();
    assert!(ep("rate").ask("ASK {}").await.unwrap());
    assert_eq!(mock.hits("rate"), 3);
    assert!(
        t0.elapsed() >= Duration::from_millis(1900),
        "{:?}",
        t0.elapsed()
    );

    // the reset time of an exhausted RateLimit field
    let t0 = Instant::now();
    assert!(ep("ratelimit").ask("ASK {}").await.unwrap());
    assert_eq!(mock.hits("ratelimit"), 2);
    assert!(
        t0.elapsed() >= Duration::from_millis(900),
        "{:?}",
        t0.elapsed()
    );

    // a write is never retried after a 502, whose outcome is unknown; a query is
    let e = ep("bad-gateway")
        .update("INSERT DATA {}")
        .await
        .unwrap_err();
    assert_eq!(e.status(), Some(502));
    assert_eq!(mock.hits("bad-gateway"), 1);
    let e = ep("bad-gateway").ask("ASK {}").await.unwrap_err();
    assert_eq!(e.status(), Some(502));
    assert_eq!(mock.hits("bad-gateway"), 1 + 4);

    // 503 without Retry-After: the write may have run, so it is not retried
    let e = ep("busy").update("INSERT DATA {}").await.unwrap_err();
    assert_eq!(e.status(), Some(503));
    assert!(e.to_string().contains("wal failed"), "{e}");
    assert_eq!(mock.hits("busy"), 1);

    let Error::Status(status) = ep("indeterminate")
        .update("INSERT DATA {}")
        .await
        .unwrap_err()
    else {
        panic!("expected the refusal");
    };
    assert_eq!(status.write_outcome.as_deref(), Some("unknown"));
    assert!(!status.retryable);
    assert_eq!(mock.hits("indeterminate"), 1);

    // An explicit refusal and Retry-After permit a safe replay.
    let r = ep("busy-retry").update("INSERT DATA {}").await.unwrap();
    assert_eq!(r.commit_seq, Some(7));
    assert_eq!(r.body["inserted"], 1);
    assert_eq!(mock.hits("busy-retry"), 2);

    // a Retry-After beyond max_retry_after ends the retries at once
    let t0 = Instant::now();
    let e = ep("long-wait").ask("ASK {}").await.unwrap_err();
    assert_eq!(e.status(), Some(429));
    let Error::Status(s) = &e else { unreachable!() };
    assert_eq!(s.retry_after, Some(Duration::from_secs(3600)));
    assert_eq!(mock.hits("long-wait"), 1);
    assert!(t0.elapsed() < Duration::from_secs(5));

    // a wait that would pass the deadline is not taken
    let e = ep("two-seconds")
        .query_with(
            "ASK {}",
            &QueryOptions::new().deadline(Duration::from_millis(500)),
        )
        .await
        .unwrap_err();
    assert!(matches!(e, Error::Deadline(_)), "{e}");
    assert_eq!(mock.hits("two-seconds"), 1);

    // no_retry, and the policy's retry count
    let e = ep("always-busy")
        .update_with("INSERT DATA {}", &UpdateOptions::new().no_retry())
        .await
        .unwrap_err();
    assert_eq!(e.status(), Some(503));
    assert_eq!(mock.hits("always-busy"), 1);
    ep("always-busy")
        .update("INSERT DATA {}")
        .await
        .unwrap_err();
    assert_eq!(mock.hits("always-busy"), 1 + 4);

    // a token source is asked again after a 401
    let authed = ClientBuilder::new()
        .token_source(Rotating)
        .build()
        .unwrap()
        .endpoint(format!("{base}/auth"))
        .unwrap()
        .with_update_url(format!("{base}/auth"))
        .unwrap();
    assert!(authed.ask("ASK {}").await.unwrap());
    assert_eq!(mock.hits("auth"), 2);
    // Refreshing a token cannot authorize a second submission of a write.
    let failure = authed.update("INSERT DATA {}").await.unwrap_err();
    assert_eq!(failure.status(), Some(401));
    assert_eq!(mock.hits("auth"), 3);
    let e = ClientBuilder::new()
        .bearer_token("wrong")
        .build()
        .unwrap()
        .endpoint(format!("{base}/auth"))
        .unwrap()
        .ask("ASK {}")
        .await
        .unwrap_err();
    assert_eq!(e.status(), Some(401));
    assert_eq!(
        e.to_string(),
        format!("401 {base}/auth?query=ASK+%7B%7D: expired")
    );

    // cancelling the token ends a stream that is waiting for data
    let token = CancellationToken::new();
    let mut sols = ep("stalls")
        .query_with("SELECT * {}", &QueryOptions::new().cancel(token.clone()))
        .await
        .unwrap()
        .into_solutions()
        .unwrap();
    assert!(sols.next().await.unwrap().is_ok());
    let t = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        t.cancel();
    });
    let e = sols.next().await.unwrap().unwrap_err();
    assert!(matches!(e, Error::Cancelled), "{e}");

    // and a deadline ends one too
    let mut sols = ep("stalls")
        .query_with(
            "SELECT * {}",
            &QueryOptions::new().deadline(Duration::from_millis(300)),
        )
        .await
        .unwrap()
        .into_solutions()
        .unwrap();
    assert!(sols.next().await.unwrap().is_ok());
    let e = sols.next().await.unwrap().unwrap_err();
    assert!(matches!(e, Error::Deadline(_)), "{e}");

    // a client without a server URL reports it
    let e = ClientBuilder::new()
        .build()
        .unwrap()
        .dataset("ds")
        .ask("ASK {}")
        .await
        .unwrap_err();
    assert!(e.to_string().contains("no server URL"), "{e}");
    let _ = Client::new(&base).unwrap();
}

#[tokio::test]
async fn multipart_preflight_and_unknown_receipts_do_not_replay_writes() {
    use sparkles_client::{UploadOptions, UploadPart};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        // Consume the tiny upload before answering. An early response can
        // interrupt the file stream before the client receives the receipt.
        .route("/ds/upload", axum::routing::post(|State(hits): State<Arc<AtomicUsize>>, _: axum::body::Bytes| async move {
            let response = r#"{"dataset":"ds","datasetId":"12345678-1234-1234-1234-123456789012","committed":true,"commit":{"seq":7,"ref":"commit:7","kind":"upload","generation":"gen-1","bulk":true}}"#;
            match hits.fetch_add(1, Ordering::Relaxed) {
                0 => reply(200, &[("content-type", "application/json")], "not json"),
                1 => reply(200, &[("content-type", "application/json"), ("sparkles-commit", "8")], response),
                _ => reply(200, &[("content-type", "application/json")], response),
            }
        }))
        .with_state(hits.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = Client::new(format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let ds = client.dataset("ds");
    let opts = UploadOptions::new().graph("urn:g");
    let first = UploadPart::bytes("a.nt", "_:x <urn:p> <urn:a> .");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("b.nt");
    std::fs::create_dir(&path).unwrap();
    let second = UploadPart::file(&path).unwrap();
    let error = ds
        .upload(vec![first.clone(), second.clone()], &opts)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("b.nt"));
    assert_eq!(hits.load(Ordering::Relaxed), 0);
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, "_:x <urn:p> <urn:b> .").unwrap();
    for attempt in 1..=2 {
        let error = ds
            .upload(vec![first.clone(), second.clone()], &opts)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("receipt unknown"), "{error}");
        assert_eq!(hits.load(Ordering::Relaxed), attempt);
    }
    let receipt = ds.upload(vec![first, second], &opts).await.unwrap();
    assert_eq!(receipt.commit_seq, Some(7));
    assert_eq!(
        receipt.dataset_id.as_deref(),
        Some("12345678-1234-1234-1234-123456789012")
    );
    assert_eq!(receipt.commit.unwrap().inserted, None);
    assert_eq!(hits.load(Ordering::Relaxed), 3);
    server.abort();
}

struct PendingToken;
impl TokenSource for PendingToken {
    fn token(
        &self,
        _: bool,
    ) -> Pin<Box<dyn Future<Output = sparkles_client::Result<String>> + Send + '_>> {
        Box::pin(std::future::pending())
    }
}

#[tokio::test]
async fn deadline_includes_authentication_and_rejects_overflow() {
    let client = ClientBuilder::new()
        .token_source(PendingToken)
        .build()
        .unwrap();
    let ep = client.endpoint("http://localhost:3030/sparql").unwrap();
    for d in [Duration::ZERO, Duration::from_millis(10), Duration::MAX] {
        let error = tokio::time::timeout(
            Duration::from_secs(2),
            ep.query_with("ASK {}", &QueryOptions::new().deadline(d)),
        )
        .await
        .unwrap()
        .unwrap_err();
        if d == Duration::MAX {
            assert!(matches!(error, Error::Config(_)));
        } else {
            assert!(matches!(error, Error::Deadline(t) if t == d));
        }
    }
}

#[tokio::test]
async fn response_idle_limit_is_separate_from_the_overall_deadline() {
    let (base, _) = start().await;
    let idle = Duration::from_millis(100);
    let mut stream = Client::new(&base)
        .unwrap()
        .endpoint(format!("{base}/stalls"))
        .unwrap()
        .query_with(
            "SELECT * {}",
            &QueryOptions::new()
                .deadline(Duration::from_secs(3))
                .transfer_idle_timeout(idle),
        )
        .await
        .unwrap()
        .into_solutions()
        .unwrap();
    assert!(stream.next().await.unwrap().is_ok());
    assert!(matches!(stream.next().await, Some(Err(Error::TransferIdle(d))) if d == idle));
}

#[tokio::test]
async fn typed_diagnostics_veto_replay_and_preserve_budget_precision() {
    use sparkles_client::StatusCause;
    let (base, mock) = start().await;
    let client = Client::new(&base).unwrap();
    for (case, expected) in [
        ("cancelled", StatusCause::Cancelled),
        ("busy-typed", StatusCause::Busy),
        ("timeout", StatusCause::Timeout),
        (
            "budget",
            StatusCause::Budget {
                kind: "memory".into(),
                limit: 9_007_199_254_740_993,
                requested: u64::MAX,
            },
        ),
    ] {
        let failure = client
            .endpoint(format!("{base}/{case}"))
            .unwrap()
            .ask("ASK {}")
            .await
            .unwrap_err();
        assert_eq!(failure.request_id(), Some("test-id"));
        let Error::Status(status) = failure else {
            panic!("expected a status")
        };
        assert_eq!(status.cause, expected);
        assert!(!status.retryable);
        assert_eq!(mock.hits(case), 1);
    }
    let failure = tokio::time::timeout(
        Duration::from_secs(2),
        client
            .endpoint(format!("{base}/huge"))
            .unwrap()
            .ask("ASK {}"),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(failure.request_id(), Some("fallback"));
    let Error::Status(status) = failure else {
        panic!("expected a status")
    };
    assert!(status.truncated && status.body.is_null());
    assert!(status.message.len() <= 500);
}

#[tokio::test]
async fn unverifiable_diagnostics_never_authorize_write_replay() {
    use reqwest::Method;
    let (base, mock) = start().await;
    let client = Client::new(&base).unwrap();
    for case in [
        "array-write",
        "oversized-write",
        "rate-write",
        "plain-write",
        "wrong-media-write",
        "conflicting-media-write",
        "malformed-write",
        "ambiguous-write",
        "duplicate-write",
        "cancelled-write",
    ] {
        for (i, method) in [Method::POST, Method::PUT, Method::DELETE]
            .into_iter()
            .enumerate()
        {
            let failure = client.call_json(method, case, &[], None).await.unwrap_err();
            assert_eq!(mock.hits(case), i + 1, "{case}");
            let Error::Status(status) = failure else {
                panic!("expected an HTTP refusal for {case}");
            };
            assert_eq!(status.status, if case == "rate-write" { 429 } else { 503 });
            assert!(!status.retryable, "{case}");
            assert_eq!(status.truncated, case == "oversized-write");
        }
    }
}

#[tokio::test]
async fn write_redirects_never_resubmit_a_request() {
    use reqwest::Method;

    let (base, mock) = start().await;
    let client = Client::new(&base).unwrap();
    for status in [307, 308] {
        let path = format!("redirect-{status}");
        for (index, method) in [Method::POST, Method::PUT, Method::DELETE]
            .into_iter()
            .enumerate()
        {
            let body = serde_json::json!({"update": "INSERT DATA {}"});
            let payload = (method != Method::DELETE).then_some(&body);
            let result = client.call_json(method, &path, &[], payload).await;
            assert_eq!(mock.hits(&path), index + 1);
            assert_eq!(mock.hits("redirected"), 0);
            let Error::Status(failure) = result.unwrap_err() else {
                panic!("expected a redirect status");
            };
            assert_eq!(failure.status, status);
            assert!(failure.message.contains("redirect"));
            assert!(!failure.retryable);
        }
    }
}

#[tokio::test]
async fn custom_http_settings_cannot_bypass_write_redirect_protection() {
    use reqwest::Method;
    let (base, mock) = start().await;
    let client = Client::builder(&base)
        .http_client(reqwest::Client::new())
        .build()
        .unwrap();
    client
        .call_json(Method::GET, "redirect-307", &[], None)
        .await
        .unwrap();
    assert_eq!(mock.hits("redirected"), 1);
    let error = client
        .call_json(Method::DELETE, "redirect-308", &[], None)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Config(_)));
    assert_eq!(mock.hits("redirect-308"), 0);

    let client = Client::builder(&base)
        .http_client_builder(
            reqwest::Client::builder().redirect(reqwest::redirect::Policy::limited(2)),
        )
        .build()
        .unwrap();
    let error = client
        .call_json(Method::DELETE, "redirect-308", &[], None)
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(308));
    assert_eq!(mock.hits("redirect-308"), 1);
    assert_eq!(mock.hits("redirected"), 1);
}
