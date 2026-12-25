//! Admission of every HTTP attempt against local mock providers (C22 §3.5, A8, A11,
//! A12). No request leaves the loopback interface.

use super::*;
use crate::models::mock::{self, MockModel, Received};
use crate::models::{
    CallOptions, Models, ModelsConfig, OutputSchema, Pair, Prompt, Role, StepError, fenced,
};
use serde_json::json;
use std::time::{Duration, Instant};

const MAX_OUT: u32 = 100;

fn models(providers: Value) -> Models {
    let cfg = ModelsConfig::parse(&json!({ "providers": providers }).to_string()).unwrap();
    let policy = sparkles::outbound::OutboundPolicy {
        allow_private: true,
        ..Default::default()
    };
    Models::new(cfg, Default::default(), policy)
}

fn schema() -> OutputSchema {
    OutputSchema {
        name: "Draft",
        schema: json!({
            "type": "object",
            "properties": { "query": { "type": "string" } },
            "required": ["query"],
            "additionalProperties": false
        }),
        from_text: |t| fenced(t, &["sparql"]).map(|q| json!({ "query": q })),
        text_instruction: "Write the query in one fenced sparql block.",
    }
}

fn pair(provider: &str) -> Pair {
    let mut p = Pair::new(provider, "m1");
    p.max_output_tokens = Some(MAX_OUT);
    p
}

fn budget(provider_counting: bool) -> crate::graphrag::settings::Budget {
    crate::graphrag::settings::Budget {
        provider_counting,
        ..Default::default()
    }
}

fn ledger(build: u64, day: u64) -> Arc<Ledger> {
    Arc::new(Ledger::new(
        build,
        day,
        Arc::new(Mutex::new(DayLedger::default())),
        || 20_000,
    ))
}

fn call(
    m: &Models,
    provider: &str,
    a: &BuildAdmission,
) -> Result<crate::models::Answer, crate::models::Failure> {
    let pair = pair(provider);
    let prompt = Prompt::plain("system text", "user text");
    m.call_prompt(
        Some(Role::Community),
        &pair,
        &prompt,
        &schema(),
        Instant::now() + Duration::from_secs(10),
        CallOptions {
            admission: Some(a),
            prompt_cache_key: crate::ask::shared_cache_key(m, &pair, "org", &prompt),
            ..Default::default()
        },
    )
}

/// A tokenizer that counts characters of the user messages, standing in for an exact
/// tokenizer of a model.
struct CharCounter;

impl LocalTokenizer for CharCounter {
    fn identity(&self) -> String {
        "test-chars-1".into()
    }
    fn count(&self, _: Kind, body: &Value) -> Option<u64> {
        Some(
            body["messages"]
                .as_array()?
                .iter()
                .map(|m| m["content"].as_str().unwrap_or("").chars().count() as u64)
                .sum(),
        )
    }
}

fn ok(kind: Kind) -> impl Fn(&Received, usize) -> (u16, Value) + Send + Sync + 'static {
    move |_, _| (200, mock::answer(kind, r#"{"query":"ASK {}"}"#))
}

#[test]
fn an_exact_local_tokenizer_comes_first() {
    let mock = MockModel::start(ok(Kind::Anthropic));
    let m = models(json!({ "p": { "kind": "anthropic", "endpoint": mock.url() } }));
    let mut t = Tokenizers::default();
    t.insert("p", "m1", Arc::new(CharCounter));
    let l = ledger(1_000_000, 1_000_000);
    let a = BuildAdmission::new(l.clone(), t, &budget(true));
    call(&m, "p", &a).unwrap();
    let b = a.bounds();
    assert_eq!(b.len(), 1);
    assert_eq!(b[0].source, Source::ExactLocal);
    assert_eq!(b[0].counter.as_deref(), Some("test-chars-1"));
    assert!(b[0].source.exact());
    // the user text, counted by the stand-in
    assert!(b[0].tokens >= "user text".len() as u64);
    // no counting request: only the message call
    assert_eq!(mock.requests().len(), 1);
    // settled to the mock's reported 10 + 5
    assert_eq!(l.build_used(), 15);
}

#[test]
fn the_provider_endpoint_counts_when_allowed() {
    let mock = MockModel::start(|r: &Received, _| {
        if r.path.ends_with("/count_tokens") {
            (200, json!({ "input_tokens": 42 }))
        } else {
            (200, mock::anthropic(r#"{"query":"ASK {}"}"#))
        }
    });
    let m = models(json!({ "p": { "kind": "anthropic", "endpoint": mock.url() } }));
    let l = ledger(1_000_000, 1_000_000);
    let a = BuildAdmission::new(l.clone(), Tokenizers::default(), &budget(true));
    call(&m, "p", &a).unwrap();
    let b = a.bounds();
    assert_eq!(b[0].source, Source::ProviderEndpoint);
    assert_eq!(b[0].tokens, 42);
    let reqs = mock.requests();
    assert_eq!(reqs[0].path, "/v1/messages/count_tokens");
    // the count carries the request without its output limit, to the same provider
    assert!(reqs[0].body.get("max_tokens").is_none());
    assert_eq!(reqs[0].body["messages"], reqs[1].body["messages"]);
    assert_eq!(reqs[1].path, "/v1/messages");

    // turned off: no counting request, the byte bound instead
    let mock2 = MockModel::start(ok(Kind::Anthropic));
    let m2 = models(json!({ "p": { "kind": "anthropic", "endpoint": mock2.url() } }));
    let a2 = BuildAdmission::new(
        ledger(1_000_000, 1_000_000),
        Tokenizers::default(),
        &budget(false),
    );
    call(&m2, "p", &a2).unwrap();
    assert_eq!(a2.bounds()[0].source, Source::ByteBound);
    assert!(
        mock2
            .requests()
            .iter()
            .all(|r| !r.path.ends_with("/count_tokens"))
    );
}

/// The live check runs again after the provider's counting request, so a change made
/// while the count runs stops the inference request (round 8).
#[test]
fn a_change_during_the_count_stops_the_request() {
    change_during_the_count(200);
    // a failed count falls back to the byte bound, and the change still stops the request
    change_during_the_count(500);
}

fn change_during_the_count(status: u16) {
    let changed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let c2 = changed.clone();
    let mock = MockModel::start(move |r: &Received, _| {
        if r.path.ends_with("/count_tokens") {
            c2.store(true, std::sync::atomic::Ordering::SeqCst);
            (status, json!({ "input_tokens": 42 }))
        } else {
            (200, mock::anthropic(r#"{"query":"ASK {}"}"#))
        }
    });
    let m = models(json!({ "p": { "kind": "anthropic", "endpoint": mock.url() } }));
    let c3 = changed.clone();
    let a = BuildAdmission::new(
        ledger(1_000_000, 1_000_000),
        Tokenizers::default(),
        &budget(true),
    )
    .with_check(Arc::new(move || {
        if c3.load(std::sync::atomic::Ordering::SeqCst) {
            Err("the settings changed".into())
        } else {
            Ok(())
        }
    }));
    let e = call(&m, "p", &a).unwrap_err();
    assert!(
        matches!(
            e.error,
            StepError::Call(CallError::Admission("run-changed", ..))
        ),
        "{e:?}"
    );
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].path.ends_with("/count_tokens"));
}

#[test]
fn a_failed_count_falls_back_to_the_byte_bound() {
    let mock = MockModel::start(|r: &Received, _| {
        if r.path.ends_with("/count_tokens") {
            (404, json!({ "error": { "message": "no such route" } }))
        } else {
            (200, mock::anthropic(r#"{"query":"ASK {}"}"#))
        }
    });
    let m = models(json!({ "p": { "kind": "anthropic", "endpoint": mock.url() } }));
    let a = BuildAdmission::new(
        ledger(1_000_000, 1_000_000),
        Tokenizers::default(),
        &budget(true),
    );
    call(&m, "p", &a).unwrap();
    assert_eq!(a.bounds()[0].source, Source::ByteBound);
}

#[test]
fn the_byte_bound_covers_the_serialized_request() {
    let mock = MockModel::start(ok(Kind::Openai));
    let m = models(json!({ "p": { "kind": "openai", "endpoint": mock.url() } }));
    let a = BuildAdmission::new(
        ledger(1_000_000, 1_000_000),
        Tokenizers::default(),
        &budget(true),
    );
    call(&m, "p", &a).unwrap();
    let b = &a.bounds()[0];
    assert_eq!(b.source, Source::ByteBound);
    assert!(!b.source.exact());
    let sent = serde_json::to_vec(&mock.requests()[0].body).unwrap();
    // one user message plus the system text
    // the unmeasured defaults: 16 per message and the system text, 1024 per request
    assert_eq!(b.tokens, sent.len() as u64 + 2 * 16 + 1024);
    // a kind's allowances are settings
    let mock = MockModel::start(ok(Kind::Openai));
    let m = models(json!({ "p": { "kind": "openai", "endpoint": mock.url() } }));
    let mut bud = budget(true);
    bud.byte_bound.insert(
        "openai".into(),
        crate::graphrag::settings::ByteBound {
            per_message: 0,
            per_request: 0,
            multiplier: 2,
        },
    );
    let a = BuildAdmission::new(ledger(1_000_000, 1_000_000), Tokenizers::default(), &bud);
    call(&m, "p", &a).unwrap();
    let sent = serde_json::to_vec(&mock.requests()[0].body).unwrap();
    assert_eq!(a.bounds()[0].tokens, 2 * sent.len() as u64);
}

/// A `503` then a `200`: two reservations, the first kept whole (A12).
#[test]
fn transport_retries_are_admitted_and_unknown_usage_stays_reserved() {
    let mock = MockModel::start(|_, n| {
        if n == 0 {
            (503, json!({ "error": { "message": "busy" } }))
        } else {
            (200, mock::openai(r#"{"query":"ASK {}"}"#))
        }
    });
    let m = models(json!({ "p": { "kind": "openai", "endpoint": mock.url() } }));
    let l = ledger(1_000_000, 1_000_000);
    let a = BuildAdmission::new(l.clone(), Tokenizers::default(), &budget(true));
    call(&m, "p", &a).unwrap();
    let b = a.bounds();
    assert_eq!(b.len(), 2);
    assert_eq!(mock.requests().len(), 2);
    let first = b[0].tokens + u64::from(MAX_OUT);
    assert_eq!(l.build_used(), first + 15);
}

#[test]
fn schema_retries_and_level_fallback_are_admitted() {
    // an invalid answer, then a valid one: the correction retry is a second attempt
    let mock = MockModel::start(|_, n| {
        let text = if n == 0 {
            r#"{"nope":1}"#
        } else {
            r#"{"query":"ASK {}"}"#
        };
        (200, mock::openai(text))
    });
    let m = models(json!({ "p": { "kind": "openai", "endpoint": mock.url() } }));
    let a = BuildAdmission::new(
        ledger(1_000_000, 1_000_000),
        Tokenizers::default(),
        &budget(true),
    );
    call(&m, "p", &a).unwrap();
    assert_eq!(a.bounds().len(), 2);
    assert_ne!(a.bounds()[0].request_digest, a.bounds()[1].request_digest);

    // a refused level moves to the next, which is admitted again
    let mock = MockModel::start(|r: &Received, _| {
        if r.body["response_format"]["type"] == "json_schema" {
            (400, json!({ "error": { "message": "unsupported" } }))
        } else {
            (200, mock::openai(r#"{"query":"ASK {}"}"#))
        }
    });
    let m = models(json!({ "p": { "kind": "openai", "endpoint": mock.url() } }));
    let a = BuildAdmission::new(
        ledger(1_000_000, 1_000_000),
        Tokenizers::default(),
        &budget(true),
    );
    call(&m, "p", &a).unwrap();
    assert_eq!(a.bounds().len(), 2);
    assert_eq!(mock.requests().len(), 2);
}

/// A reservation that does not fit sends nothing (A8).
#[test]
fn an_exhausted_budget_sends_no_request() {
    let mock = MockModel::start(ok(Kind::Openai));
    let m = models(json!({ "p": { "kind": "openai", "endpoint": mock.url() } }));
    let a = BuildAdmission::new(ledger(50, 1_000_000), Tokenizers::default(), &budget(true));
    let f = call(&m, "p", &a).unwrap_err();
    assert!(matches!(f.error, StepError::Budget(_)), "{:?}", f.error);
    assert_eq!(f.record.requests, 0);
    assert!(mock.requests().is_empty());

    // the day's budget is checked as well
    let a = BuildAdmission::new(ledger(1_000_000, 50), Tokenizers::default(), &budget(true));
    let f = call(&m, "p", &a).unwrap_err();
    assert!(
        f.error.message().contains("tokensPerDay"),
        "{}",
        f.error.message()
    );
    assert!(mock.requests().is_empty());
}

#[test]
fn usage_above_the_reservation_stops_the_build() {
    let mock = MockModel::start(|_, _| {
        (
            200,
            json!({ "choices": [{ "message": { "content": r#"{"query":"ASK {}"}"# }, "finish_reason": "stop" }],
                    "usage": { "prompt_tokens": 1_000_000, "completion_tokens": 5 } }),
        )
    });
    let m = models(json!({ "p": { "kind": "openai", "endpoint": mock.url() } }));
    let mut t = Tokenizers::default();
    t.insert("p", "m1", Arc::new(CharCounter));
    let l = ledger(10_000_000, 10_000_000);
    let a = BuildAdmission::new(l.clone(), t, &budget(true));
    call(&m, "p", &a).unwrap();
    let an = l.anomaly().expect("an anomaly");
    assert_eq!(an.reported, 1_000_005);
    assert_eq!(an.source, Source::ExactLocal);
    assert_eq!(
        l.build_used(),
        1_000_005,
        "the ledger counts the reported usage"
    );
    let f = call(&m, "p", &a).unwrap_err();
    assert_eq!(f.error.code(), "accounting-anomaly");
    assert_eq!(mock.requests().len(), 1, "no further request");
}

#[test]
fn an_answer_without_usage_keeps_its_reservation() {
    let mock = MockModel::start(|_, _| {
        (
            200,
            json!({ "choices": [{ "message": { "content": r#"{"query":"ASK {}"}"# }, "finish_reason": "stop" }] }),
        )
    });
    let m = models(json!({ "p": { "kind": "openai", "endpoint": mock.url() } }));
    let l = ledger(1_000_000, 1_000_000);
    let a = BuildAdmission::new(l.clone(), Tokenizers::default(), &budget(true));
    call(&m, "p", &a).unwrap();
    assert_eq!(l.build_used(), a.bounds()[0].tokens + u64::from(MAX_OUT));
}

#[test]
fn concurrent_reservations_never_pass_the_cap() {
    let day = Arc::new(Mutex::new(DayLedger::default()));
    // two builds share the day's ledger
    let a = Arc::new(Ledger::new(1_000, 1_500, day.clone(), || 7));
    let b = Arc::new(Ledger::new(1_000, 1_500, day.clone(), || 7));
    let granted = std::sync::atomic::AtomicU64::new(0);
    std::thread::scope(|s| {
        for i in 0..16 {
            let l = if i % 2 == 0 { a.clone() } else { b.clone() };
            let granted = &granted;
            s.spawn(move || {
                for _ in 0..50 {
                    if l.reserve(7).is_ok() {
                        granted.fetch_add(7, std::sync::atomic::Ordering::SeqCst);
                    }
                }
            });
        }
    });
    let g = granted.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(g, 1_500 / 7 * 7);
    assert!(a.build_used() <= 1_000 && b.build_used() <= 1_000);
    assert_eq!(day.lock().used, g);
}

#[test]
fn a_new_utc_day_starts_an_empty_day_ledger() {
    let day = Arc::new(Mutex::new(DayLedger {
        day: 1,
        used: 90,
        ..Default::default()
    }));
    let clock = Arc::new(std::sync::atomic::AtomicU64::new(1));
    let c = clock.clone();
    let l = Ledger::new(1_000, 100, day.clone(), move || {
        c.load(std::sync::atomic::Ordering::SeqCst)
    });
    assert!(l.reserve(20).is_err());
    clock.store(2, std::sync::atomic::Ordering::SeqCst);
    assert!(l.reserve(20).is_ok());
    assert_eq!(
        *day.lock(),
        DayLedger {
            day: 2,
            used: 20,
            ..Default::default()
        }
    );
}

/// A tokenizer that counts every request as 100 tokens.
struct Fixed;

impl LocalTokenizer for Fixed {
    fn identity(&self) -> String {
        "test-fixed-1".into()
    }
    fn count(&self, _: Kind, _: &Value) -> Option<u64> {
        Some(100)
    }
}

/// A refusal that reports usage settles it, so an overrun is still an anomaly
/// (review finding 1).
#[test]
fn usage_of_a_refused_answer_is_settled() {
    let mock = MockModel::start(|_, _| {
        (
            200,
            json!({ "choices": [{ "message": { "content": null, "refusal": "no" }, "finish_reason": "stop" }],
                    "usage": { "prompt_tokens": 1_000_000, "completion_tokens": 5 } }),
        )
    });
    let m = models(json!({ "p": { "kind": "openai", "endpoint": mock.url() } }));
    let mut t = Tokenizers::default();
    t.insert("p", "m1", Arc::new(Fixed));
    let l = ledger(10_000_000, 10_000_000);
    let a = BuildAdmission::new(l.clone(), t, &budget(true));
    let f = call(&m, "p", &a).unwrap_err();
    assert_eq!(f.error.code(), "refusal");
    assert_eq!(l.build_used(), 1_000_005);
    assert!(l.anomaly().is_some());
}

/// Counting spends the request's remaining time, and an attempt whose time ran out
/// while counting is not sent (review finding 2).
#[test]
fn counting_stays_within_the_deadline() {
    let mock = MockModel::start(|r: &Received, _| {
        if r.path.ends_with("/count_tokens") {
            std::thread::sleep(Duration::from_millis(600));
            (200, json!({ "input_tokens": 42 }))
        } else {
            (200, mock::anthropic(r#"{"query":"ASK {}"}"#))
        }
    });
    let m = models(json!({ "p": { "kind": "anthropic", "endpoint": mock.url() } }));
    let l = ledger(1_000_000, 1_000_000);
    let a = BuildAdmission::new(l.clone(), Tokenizers::default(), &budget(true));
    let started = Instant::now();
    let r = m.call_prompt(
        Some(Role::Community),
        &pair("p"),
        &Prompt::plain("system text", "user text"),
        &schema(),
        Instant::now() + Duration::from_millis(300),
        CallOptions {
            admission: Some(&a),
            ..Default::default()
        },
    );
    assert!(r.is_err(), "the deadline passed while counting");
    assert!(
        started.elapsed() < Duration::from_millis(550),
        "{:?}",
        started.elapsed()
    );
    assert!(
        mock.requests()
            .iter()
            .all(|r| r.path.ends_with("/count_tokens")),
        "no inference request after the deadline"
    );
    // nothing was sent, so nothing stays reserved
    assert_eq!(l.build_used(), 0);
}

/// A retry refused after a sent attempt keeps that attempt in the record (review
/// finding 5).
#[test]
fn a_refused_retry_keeps_the_sent_attempt_in_the_record() {
    let mock = MockModel::start(|_, _| (503, json!({ "error": { "message": "busy" } })));
    let m = models(json!({ "p": { "kind": "openai", "endpoint": mock.url() } }));
    let mut t = Tokenizers::default();
    t.insert("p", "m1", Arc::new(Fixed));
    // room for exactly one reservation of 100 + MAX_OUT
    let a = BuildAdmission::new(
        ledger(100 + u64::from(MAX_OUT), 1_000_000),
        t,
        &budget(true),
    );
    let f = call(&m, "p", &a).unwrap_err();
    assert!(matches!(f.error, StepError::Budget(_)), "{:?}", f.error);
    assert_eq!(mock.requests().len(), 1);
    assert_eq!(f.record.requests, 1);
}

/// An outbound refusal keeps the reservation, since a refused redirect comes after the
/// request was sent and the client cannot tell the two apart (round-2 review finding).
#[test]
fn an_outbound_refusal_keeps_the_reservation() {
    let mock = MockModel::start(ok(Kind::Openai));
    let cfg = ModelsConfig::parse(
        &json!({ "providers": { "p": { "kind": "openai", "endpoint": mock.url() } } }).to_string(),
    )
    .unwrap();
    // loopback is refused by the default policy
    let m = Models::new(cfg, Default::default(), Default::default());
    let mut t = Tokenizers::default();
    t.insert("p", "m1", Arc::new(Fixed));
    let l = ledger(1_000_000, 1_000_000);
    let a = BuildAdmission::new(l.clone(), t, &budget(true));
    let f = call(&m, "p", &a).unwrap_err();
    assert_eq!(f.error.code(), "outbound-refused", "{:?}", f.error);
    assert_eq!(l.build_used(), 100 + u64::from(MAX_OUT));
}

#[test]
fn openai_cache_writes_fit_the_exact_reservation() {
    let mock = MockModel::start(|_, _| {
        let mut reply = mock::openai(r#"{"query":"ASK {}"}"#);
        reply["usage"] = json!({
            "prompt_tokens": 100, "completion_tokens": MAX_OUT,
            "prompt_tokens_details": {"cache_write_tokens": 100}
        });
        (200, reply)
    });
    let m = models(json!({ "p": { "kind": "openai", "endpoint": mock.url(),
        "headers": { "X-Sparkles-Upstream": "api.openai.com" } } }));
    let mut tokenizers = Tokenizers::default();
    tokenizers.insert("p", "m1", Arc::new(Fixed));
    let price = 125 + u64::from(MAX_OUT);
    let l = ledger(price, price);
    let a = BuildAdmission::new(l.clone(), tokenizers.clone(), &budget(false));
    call(&m, "p", &a).unwrap();
    assert_eq!(a.bounds()[0].source, Source::ExactLocal);
    assert!(mock.requests()[0].body["prompt_cache_key"].is_string());
    assert_eq!(l.anomaly(), None);
    assert_eq!(l.build_used(), price);

    let tight = BuildAdmission::new(ledger(price - 1, price), tokenizers, &budget(false));
    let refused = call(&m, "p", &tight).unwrap_err();
    assert_eq!(refused.error.code(), "budget-exceeded");
    assert_eq!(mock.requests().len(), 1);
}

/// A prompt whose prefixes go to the provider's cache reserves its bound at the price of
/// a cache write and settles each class of input at its price, so a write of the whole
/// prompt is no anomaly, a read costs a tenth, and the cap holds before any request is
/// sent. Counting only `input_tokens` would settle a 1000-token prompt at 10 tokens.
#[test]
fn cached_prompts_reserve_and_settle_at_cache_prices() {
    let mock = MockModel::start(|r: &Received, n| {
        if r.path.ends_with("/count_tokens") {
            return (200, json!({ "input_tokens": 1000 }));
        }
        let (written, read) = if n <= 1 { (990, 0) } else { (0, 990) };
        (
            200,
            json!({
                "content": [{ "type": "text", "text": r#"{"query":"ASK {}"}"# }],
                "stop_reason": "end_turn",
                "usage": { "input_tokens": 10, "output_tokens": 5,
                    "cache_creation_input_tokens": written, "cache_read_input_tokens": read,
                    "cache_creation": { "ephemeral_5m_input_tokens": written } }
            }),
        )
    });
    let m = models(json!({ "p": { "kind": "anthropic", "endpoint": mock.url() } }));
    // the first write, the read, and less than one more reservation of 1250 + 100
    let first = 10 + 1238 + 5;
    let second = 10 + 99 + 5;
    let l = ledger(first + second + 1349, 1_000_000);
    let a = BuildAdmission::new(l.clone(), Tokenizers::default(), &budget(true));
    call(&m, "p", &a).unwrap();
    assert_eq!(
        l.anomaly(),
        None,
        "a whole-prompt cache write is within the reservation"
    );
    assert_eq!(l.build_used(), first);
    call(&m, "p", &a).unwrap();
    assert_eq!(l.build_used(), first + second);
    let e = call(&m, "p", &a).unwrap_err();
    assert_eq!(e.error.code(), "budget-exceeded");
    assert!(e.error.message().contains("1350"), "{}", e.error.message());
    // two counts and two calls; the refused attempt was counted but never sent
    let sent = mock
        .requests()
        .iter()
        .filter(|r| r.path == "/v1/messages")
        .count();
    assert_eq!(sent, 2);
    // without caching the reservation is the bound and the output limit
    let mock = MockModel::start(|r: &Received, _| {
        if r.path.ends_with("/count_tokens") {
            (200, json!({ "input_tokens": 1000 }))
        } else {
            (200, mock::anthropic(r#"{"query":"ASK {}"}"#))
        }
    });
    let m = models(json!({ "p": { "kind": "anthropic", "endpoint": mock.url(),
        "promptCaching": { "enabled": false } } }));
    let l = ledger(1100, 1_000_000);
    let a = BuildAdmission::new(l.clone(), Tokenizers::default(), &budget(true));
    call(&m, "p", &a).unwrap();
    assert_eq!(l.build_used(), 15);
}

#[test]
fn overflow_cannot_authorize_an_unpriced_request_even_with_maximum_caps() {
    let mock = MockModel::start(ok(Kind::Openai));
    let m = models(json!({ "p": { "kind": "openai", "endpoint": mock.url() } }));
    let mut b = budget(false);
    let bound = ByteBound {
        multiplier: u64::MAX,
        ..Default::default()
    };
    assert!(checked_byte_bound(&bound, 2, 1).is_none());
    assert!(checked_byte_bound(&bound, 1, usize::MAX).is_none());
    b.byte_bound.insert("openai".into(), bound);
    let a = BuildAdmission::new(ledger(u64::MAX, u64::MAX), Tokenizers::default(), &b);
    assert!(!a.follows_redirects());
    assert!(matches!(
        call(&m, "p", &a).unwrap_err().error,
        StepError::Budget(_)
    ));
    assert!(mock.requests().is_empty());
    assert_eq!(a.ledger.build_used(), 0);
    assert!(a.bounds().is_empty());
}

#[test]
fn clock_rollback_does_not_reset_the_shared_daily_cap() {
    let day = Arc::new(Mutex::new(DayLedger {
        day: 8,
        used: 100,
        ..Default::default()
    }));
    let l = Ledger::new(100, 100, day.clone(), || 7);
    assert!(l.reserve(1).is_err());
    assert_eq!(
        *day.lock(),
        DayLedger {
            day: 8,
            used: 100,
            ..Default::default()
        }
    );
    assert_eq!(l.build_used(), 0);
}

#[test]
fn an_unaffordable_output_skips_the_counting_endpoint() {
    let mock = MockModel::start(ok(Kind::Anthropic));
    let m = models(json!({ "p": { "kind": "anthropic", "endpoint": mock.url() } }));
    let a = BuildAdmission::new(ledger(1000, 99), Tokenizers::default(), &budget(true));
    assert!(matches!(
        call(&m, "p", &a).unwrap_err().error,
        StepError::Budget(_)
    ));
    assert_eq!(a.ledger.build_used(), 0);
    assert!(mock.requests().is_empty());
}
