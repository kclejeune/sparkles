//! The opt-in rate limit policy against a mock server that answers as scripted: retries
//! after a `429`, their caps, writes and proactive pacing.

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::response::Response;
use sparkles_client::{
    CancellationToken, Client, ClientBuilder, Error, Method, QueryOptions, RateLimitPolicy,
    RetryPolicy, UpdateOptions,
};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Fields = &'static [(&'static str, &'static str)];
/// A status, its extra header fields and the body.
type Reply = (u16, Fields, &'static str);

/// Replies in order, then success for every further request.
#[derive(Clone)]
struct Mock {
    replies: Arc<Mutex<VecDeque<Reply>>>,
    seen: Arc<Mutex<Vec<Instant>>>,
}

impl Mock {
    fn hits(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
    /// The time between the first two requests.
    fn gap(&self) -> Duration {
        let seen = self.seen.lock().unwrap();
        seen[1] - seen[0]
    }
}

async fn handle(State(mock): State<Mock>) -> Response {
    mock.seen.lock().unwrap().push(Instant::now());
    let reply = mock.replies.lock().unwrap().pop_front();
    let (status, fields, body) = reply.unwrap_or((200, &[], r#"{"head":{},"boolean":true}"#));
    let kind = if status == 200 {
        "application/sparql-results+json"
    } else {
        "application/json"
    };
    let mut response = Response::builder()
        .status(status)
        .header("content-type", kind);
    for (name, value) in fields {
        response = response.header(*name, *value);
    }
    response.body(Body::from(body)).unwrap()
}

async fn start(replies: Vec<Reply>) -> (String, Mock) {
    let mock = Mock {
        replies: Arc::new(Mutex::new(replies.into())),
        seen: Arc::default(),
    };
    let app = Router::new().fallback(handle).with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, mock)
}

/// A client whose ordinary retries are off, so only the rate limit policy repeats a call.
fn client(base: &str, policy: RateLimitPolicy) -> Client {
    ClientBuilder::new()
        .base_url(base)
        .retry(RetryPolicy::none())
        .rate_limit(policy)
        .build()
        .unwrap()
}

fn reactive() -> RateLimitPolicy {
    RateLimitPolicy {
        proactive: false,
        ..RateLimitPolicy::default()
    }
}

const ONE_SECOND: Fields = &[("retry-after", "1")];
const NONE: Fields = &[];
const NOW: Fields = &[("retry-after", "0")];
const LONG: Fields = &[("retry-after", "30")];
const LIMITER: &str = r#"{"error":"too many update requests: retry in 1 s","limitClass":"update","reason":"rate","retryAfterSeconds":1,"requestId":"r1"}"#;

#[tokio::test]
async fn a_429_waits_for_retry_after() {
    let (base, mock) = start(vec![(429, ONE_SECOND, "{}")]).await;
    let ds = client(&base, reactive()).dataset("ds");
    assert!(ds.ask("ASK {}").await.unwrap());
    assert_eq!(mock.hits(), 2);
    assert!(mock.gap() >= Duration::from_secs(1), "{:?}", mock.gap());
}

#[tokio::test]
async fn the_policy_is_opt_in() {
    let (base, mock) = start(vec![(429, NOW, "{}")]).await;
    let ds = ClientBuilder::new()
        .base_url(&base)
        .retry(RetryPolicy::none())
        .build()
        .unwrap()
        .dataset("ds");
    assert_eq!(ds.ask("ASK {}").await.unwrap_err().status(), Some(429));
    assert_eq!(mock.hits(), 1);
}

#[tokio::test]
async fn retries_and_total_wait_are_capped() {
    // the retry count
    let (base, mock) = start(vec![(429, NOW, "{}"); 5]).await;
    let policy = RateLimitPolicy {
        max_retries: 2,
        ..reactive()
    };
    let ds = client(&base, policy).dataset("ds");
    assert_eq!(ds.ask("ASK {}").await.unwrap_err().status(), Some(429));
    assert_eq!(mock.hits(), 3);

    // one delay over the cap returns the refusal without waiting
    let (base, mock) = start(vec![(429, LONG, "{}")]).await;
    let policy = RateLimitPolicy {
        max_wait: Duration::from_secs(5),
        ..reactive()
    };
    let ds = client(&base, policy).dataset("ds");
    let start_time = Instant::now();
    match ds.ask("ASK {}").await.unwrap_err() {
        Error::Status(status) => {
            assert_eq!(status.status, 429);
            assert_eq!(status.retry_after, Some(Duration::from_secs(30)));
        }
        error => panic!("{error:?}"),
    }
    assert!(start_time.elapsed() < Duration::from_secs(5));
    assert_eq!(mock.hits(), 1);

    // the cap is on the sum of the waits
    let (base, mock) = start(vec![(429, ONE_SECOND, "{}"); 5]).await;
    let policy = RateLimitPolicy {
        max_wait: Duration::from_millis(1500),
        ..reactive()
    };
    let ds = client(&base, policy).dataset("ds");
    assert_eq!(ds.ask("ASK {}").await.unwrap_err().status(), Some(429));
    assert_eq!(mock.hits(), 2);
}

#[tokio::test]
async fn deadlines_cancellation_and_no_retry_end_the_wait() {
    let (base, mock) = start(vec![(429, LONG, "{}"); 3]).await;
    let ds = client(&base, reactive()).dataset("ds");
    let begun = Instant::now();
    let limit = Duration::from_secs(2);
    let error = ds
        .query_with("ASK {}", &QueryOptions::new().deadline(limit))
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::Deadline(d) if d == limit),
        "{error:?}"
    );
    assert_eq!(mock.hits(), 1);

    let token = CancellationToken::new();
    let cancel = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        cancel.cancel();
    });
    let error = ds
        .query_with("ASK {}", &QueryOptions::new().cancel(token))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Cancelled), "{error:?}");
    assert_eq!(mock.hits(), 2);

    let error = ds
        .query_with("ASK {}", &QueryOptions::new().no_retry())
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(429));
    assert_eq!(mock.hits(), 3);
    assert!(begun.elapsed() < Duration::from_secs(20));
}

#[tokio::test]
async fn a_write_is_repeated_only_after_the_limiter_refused_it() {
    // A fixed reply after the retry ends the call, so the receipt does not matter.
    const STOP: Reply = (400, &[], r#"{"error":"stop"}"#);
    let update = "INSERT DATA { <urn:a> <urn:p> 1 }";

    let (base, mock) = start(vec![(429, ONE_SECOND, LIMITER), STOP]).await;
    let ds = client(&base, reactive()).dataset("ds");
    assert_eq!(ds.update(update).await.unwrap_err().status(), Some(400));
    assert_eq!(mock.hits(), 2);

    const PROXY: &str = r#"{"error":"proxy"}"#;
    const CLASS: &str =
        r#"{"error":"slow","limitClass":"proxy","reason":"rate","retryAfterSeconds":1}"#;
    const QUERY: &str =
        r#"{"error":"slow","limitClass":"query","reason":"rate","retryAfterSeconds":1}"#;
    const ZERO: &str =
        r#"{"error":"slow","limitClass":"update","reason":"rate","retryAfterSeconds":0}"#;
    const NULL: &str = r#"{"error":"slow","limitClass":"update","reason":"rate","retryAfterSeconds":1,"writeOutcome":null}"#;
    for (fields, body) in [
        (ONE_SECOND, PROXY),
        (ONE_SECOND, CLASS),
        (ONE_SECOND, QUERY),
        (NOW, ZERO),
        (ONE_SECOND, NULL),
        (NOW, LIMITER),
        (NONE, LIMITER),
    ] {
        let (base, mock) = start(vec![(429, fields, body), STOP]).await;
        let ds = client(&base, reactive()).dataset("ds");
        let error = ds.update(update).await.unwrap_err();
        assert_eq!(error.status(), Some(429), "{fields:?} {body}");
        assert_eq!(mock.hits(), 1, "{fields:?} {body}");
    }

    // a plain endpoint has no Sparkles contract
    let (base, mock) = start(vec![(429, ONE_SECOND, LIMITER), STOP]).await;
    let endpoint = client(&base, reactive())
        .endpoint(format!("{base}/ds/sparql"))
        .unwrap()
        .with_update_url(format!("{base}/ds/update"))
        .unwrap();
    let error = endpoint.update(update).await.unwrap_err();
    assert_eq!(error.status(), Some(429));
    assert_eq!(mock.hits(), 1);

    // a client without the policy keeps the strict rule
    let (base, mock) = start(vec![(429, ONE_SECOND, LIMITER), STOP]).await;
    let ds = Client::new(&base).unwrap().dataset("ds");
    let error = ds
        .update_with(update, &UpdateOptions::new())
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(429));
    assert_eq!(mock.hits(), 1);
}

#[tokio::test]
async fn a_preauth_refusal_counts_only_for_an_operation_under_the_policy() {
    const PREAUTH: &str = r#"{"error":"too many failed authentications: retry in 1 s","limitClass":"preauth","reason":"failures","retryAfterSeconds":1}"#;
    const STOP: Reply = (400, &[], r#"{"error":"stop"}"#);
    let update = "INSERT DATA { <urn:a> <urn:p> 1 }";

    let (base, mock) = start(vec![(429, ONE_SECOND, PREAUTH), STOP]).await;
    let ds = client(&base, reactive()).dataset("ds");
    assert_eq!(ds.update(update).await.unwrap_err().status(), Some(400));
    assert_eq!(mock.hits(), 2);

    // without the policy the strict rule holds, and a 503 is never a rate refusal
    for status in [429, 503] {
        let (base, mock) = start(vec![(status, ONE_SECOND, PREAUTH), STOP]).await;
        let ds = Client::new(&base).unwrap().dataset("ds");
        let error = ds.update(update).await.unwrap_err();
        assert_eq!(error.status(), Some(status));
        assert_eq!(mock.hits(), 1);
    }
    let retrying = |base: &str| {
        ClientBuilder::new()
            .base_url(base)
            .rate_limit(reactive())
            .build()
            .unwrap()
    };
    let (base, mock) = start(vec![(503, ONE_SECOND, PREAUTH), STOP]).await;
    let error = retrying(&base).dataset("ds").update(update).await;
    assert_eq!(error.unwrap_err().status(), Some(503));
    assert_eq!(mock.hits(), 1);

    // requests that are not a Sparkles operation, with the policy and without
    for limited in [true, false] {
        for status in [429, 503] {
            let connect = |base: &str| {
                if limited {
                    retrying(base)
                } else {
                    Client::new(base).unwrap()
                }
            };
            let (base, mock) = start(vec![(status, ONE_SECOND, PREAUTH), STOP]).await;
            let endpoint = connect(&base)
                .endpoint(format!("{base}/ds/sparql"))
                .unwrap()
                .with_update_url(format!("{base}/ds/update"))
                .unwrap();
            let error = endpoint.update(update).await.unwrap_err();
            assert_eq!(error.status(), Some(status));
            assert_eq!(mock.hits(), 1);

            let (base, mock) = start(vec![(status, ONE_SECOND, PREAUTH), STOP]).await;
            let error = connect(&base)
                .call_json(Method::POST, "/api/v1/datasets/ds/compact", &[], None)
                .await
                .unwrap_err();
            assert_eq!(error.status(), Some(status));
            assert_eq!(mock.hits(), 1);
        }
    }
}

/// The server runs stored updates through the same POST as stored queries.
#[tokio::test]
async fn a_stored_run_is_repeated_only_as_a_write() {
    const PROXY: &str = r#"{"error":"proxy"}"#;
    const QUERY: &str =
        r#"{"error":"slow","limitClass":"query","reason":"rate","retryAfterSeconds":1}"#;
    let params = serde_json::json!({ "min": 5 });
    for status in [429, 503] {
        for limited in [true, false] {
            let (base, mock) = start(vec![(status, NOW, PROXY)]).await;
            let client = if limited {
                client(&base, reactive())
            } else {
                Client::new(&base).unwrap()
            };
            let run = client.dataset("ds").run_stored("touch", &params).await;
            assert_eq!(run.map(|_| ()).unwrap_err().status(), Some(status));
            assert_eq!(mock.hits(), 1);
        }
    }

    // the limiter charges the run by the kind of the definition
    for body in [QUERY, LIMITER] {
        let (base, mock) = start(vec![(429, ONE_SECOND, body)]).await;
        let ds = client(&base, reactive()).dataset("ds");
        assert!(ds.run_stored("touch", &params).await.is_ok(), "{body}");
        assert_eq!(mock.hits(), 2);
    }
}

#[tokio::test]
async fn an_exhausted_limit_holds_the_next_request() {
    const BODY: &str = r#"{"head":{},"boolean":true}"#;
    const SPENT: Fields = &[
        ("ratelimit", "\"query\";r=0;t=1"),
        ("ratelimit-policy", "\"query\";q=1;w=1"),
    ];
    let (base, mock) = start(vec![(200, SPENT, BODY)]).await;
    let client_a = client(&base, RateLimitPolicy::default());
    assert!(client_a.dataset("ds").ask("ASK {}").await.unwrap());
    // a clone shares the state
    assert!(client_a.clone().dataset("ds").ask("ASK {}").await.unwrap());
    assert_eq!(mock.hits(), 2);
    assert!(mock.gap() >= Duration::from_millis(900), "{:?}", mock.gap());
}

#[tokio::test]
async fn a_hold_beyond_the_deadline_or_cap_is_an_error() {
    const BODY: &str = r#"{"head":{},"boolean":true}"#;
    const SPENT: Fields = &[("ratelimit", "\"query\";r=0;t=90")];
    let (base, mock) = start(vec![(200, SPENT, BODY)]).await;
    let ds = client(&base, RateLimitPolicy::default()).dataset("ds");
    assert!(ds.ask("ASK {}").await.unwrap());
    for options in [
        QueryOptions::new(),
        QueryOptions::new().deadline(Duration::from_secs(10)),
    ] {
        let begun = Instant::now();
        match ds.query_with("ASK {}", &options).await.map(|_| ()) {
            Err(Error::RateLimited {
                policy,
                retry_after,
            }) => {
                assert_eq!(policy, "query");
                assert!(retry_after > Duration::from_secs(60), "{retry_after:?}");
            }
            other => panic!("{other:?}"),
        }
        assert!(begun.elapsed() < Duration::from_secs(5));
    }
    assert_eq!(mock.hits(), 1);
}

#[tokio::test]
async fn a_429_waits_until_the_date_of_retry_after() {
    // An HTTP date has whole seconds, so this one is between one and two seconds away.
    let date = httpdate::fmt_http_date(std::time::SystemTime::now() + Duration::from_secs(2));
    let fields: Fields = Box::leak(Box::new([("retry-after", &*date.leak())]));
    let (base, mock) = start(vec![(429, fields, "{}")]).await;
    let ds = client(&base, reactive()).dataset("ds");
    assert!(ds.ask("ASK {}").await.unwrap());
    assert_eq!(mock.hits(), 2);
    let gap = mock.gap();
    assert!(
        gap >= Duration::from_millis(700) && gap < Duration::from_secs(10),
        "{gap:?}"
    );

    // a date in the past permits a retry at once
    const PAST: Fields = &[("retry-after", "Sun, 06 Nov 1994 08:49:37 GMT")];
    let (base, mock) = start(vec![(429, PAST, "{}")]).await;
    let ds = client(&base, reactive()).dataset("ds");
    assert!(ds.ask("ASK {}").await.unwrap());
    assert_eq!(mock.hits(), 2);
}

const ANSWER: &str = r#"{"head":{},"boolean":true}"#;

#[tokio::test]
async fn a_burst_spends_what_the_server_reported_and_then_waits() {
    // Two more requests are admitted at once, and the next one only after the two seconds
    // in which the server refills one.
    const LEFT: Fields = &[
        ("ratelimit", "\"query\";r=2;t=2"),
        ("ratelimit-policy", "\"query\";q=3;w=6"),
    ];
    let (base, mock) = start(vec![(200, LEFT, ANSWER)]).await;
    let ds = client(&base, RateLimitPolicy::default()).dataset("ds");
    assert!(ds.ask("ASK {}").await.unwrap());
    let calls = (0..3).map(|_| ds.ask("ASK {}"));
    for answer in futures_util::future::join_all(calls).await {
        assert!(answer.unwrap());
    }
    let seen = mock.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 4);
    assert!(seen[2] - seen[0] < Duration::from_millis(1900), "{seen:?}");
    assert!(seen[3] - seen[0] >= Duration::from_millis(1900), "{seen:?}");
    assert!(seen[3] - seen[2] >= Duration::from_millis(300), "{seen:?}");
}

#[tokio::test]
async fn a_held_request_ends_when_it_is_cancelled_or_dropped() {
    const SPENT: Fields = &[("ratelimit", "\"query\";r=0;t=20")];
    let (base, mock) = start(vec![(200, SPENT, ANSWER)]).await;
    let ds = client(&base, RateLimitPolicy::default()).dataset("ds");
    assert!(ds.ask("ASK {}").await.unwrap());

    let begun = Instant::now();
    let token = CancellationToken::new();
    let options = QueryOptions::new().cancel(token.clone());
    let (held, ()) = tokio::join!(ds.query_with("ASK {}", &options), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        token.cancel();
    });
    let error = held.map(|_| ()).unwrap_err();
    assert!(matches!(error, Error::Cancelled), "{error:?}");

    let dropped = tokio::time::timeout(Duration::from_millis(100), ds.ask("ASK {}")).await;
    assert!(dropped.is_err());
    assert!(begun.elapsed() < Duration::from_secs(10));
    // neither was sent
    assert_eq!(mock.hits(), 1);
}

#[tokio::test]
async fn nothing_is_held_without_the_policy() {
    const SPENT: Fields = &[
        ("ratelimit", "\"query\";r=0;t=90"),
        ("ratelimit-policy", "\"query\";q=1;w=90"),
    ];
    let reactive_only = |base: &str| client(base, reactive());
    for connect in [&reactive_only as &dyn Fn(&str) -> Client, &|base| {
        Client::new(base).unwrap()
    }] {
        let (base, mock) = start(vec![(200, SPENT, ANSWER); 3]).await;
        let ds = connect(&base).dataset("ds");
        for _ in 0..3 {
            assert!(ds.ask("ASK {}").await.unwrap());
        }
        assert_eq!(mock.hits(), 3);
    }
}

/// The typed administration methods go through the same pacing.
#[tokio::test]
async fn an_administration_call_is_paced_by_its_own_route() {
    use sparkles_client::AdminOptions;
    use sparkles_client::jobs::{JobClaim, JobsOptions};
    const SPENT: Fields = &[("ratelimit", "\"admin\";r=0;t=90")];
    let (base, mock) = start(vec![(204, SPENT, "")]).await;
    let ds = client(&base, RateLimitPolicy::default()).dataset("ds");
    let (claim, options) = (JobClaim::default(), AdminOptions::new());
    assert!(ds.claim_job(&claim, &options).await.unwrap().is_none());
    let error = ds.claim_job(&claim, &options).await.unwrap_err();
    assert!(
        matches!(&error, Error::RateLimited { policy, .. } if policy == "admin"),
        "{error:?}"
    );
    assert_eq!(mock.hits(), 1);
    // a read is not charged to the limit of the writes
    let listed = ds.jobs(&JobsOptions::new()).await.unwrap_err();
    assert!(!matches!(listed, Error::RateLimited { .. }), "{listed:?}");
    assert_eq!(mock.hits(), 2);
}
