use super::*;

/// A schema object's named order reaches the provider, the keyword does not, and a
/// property may carry the keyword's name.
#[test]
fn request_bodies_keep_the_named_property_order() {
    let body = json!({
        "model": "m",
        "schema": {
            "type": "object",
            "x-sparkles-order": ["text", "score", "findings"],
            "properties": {
                "findings": { "type": "array", "items": { "type": "object",
                    "x-sparkles-order": ["x-sparkles-order", "a"],
                    "properties": { "a": {}, "x-sparkles-order": {} } } },
                "score": { "type": "integer" },
                "text": { "type": "string" },
                "extra": { "type": "string" }
            },
            "required": ["text", "score", "findings"]
        }
    });
    let text = String::from_utf8(body_bytes(&body)).unwrap();
    assert_eq!(
        text,
        r#"{"model":"m","schema":{"properties":{"text":{"type":"string"},"score":{"type":"integer"},"findings":{"items":{"properties":{"x-sparkles-order":{},"a":{}},"type":"object"},"type":"array"},"extra":{"type":"string"}},"required":["text","score","findings"],"type":"object"}}"#
    );
    // without the keyword the text is serde_json's own
    let plain = json!({ "b": [1, "two", null, 2.5, { "d": true, "c": false }], "a": "\u{1}\"" });
    assert_eq!(body_bytes(&plain), serde_json::to_vec(&plain).unwrap());
}

#[test]
fn anthropic_schemas_leave_out_the_bounds_it_refuses() {
    let mut r = req(Level::JsonSchema);
    r.schema = Some((
        "Report".into(),
        json!({
            "type": "object",
            "properties": {
                "title": { "type": "string", "maxLength": 200 },
                "findings": { "type": "array", "maxItems": 12, "minItems": 2,
                              "items": { "type": "integer", "minimum": 0 } },
                "tags": { "type": "array", "minItems": 1, "items": { "type": "string" } },
                "rating": { "type": "integer", "minimum": 0, "maximum": 10 }
            },
            "required": ["title"],
            "additionalProperties": false
        }),
    ));
    let (_, b) = build(&provider(Kind::Anthropic), &r);
    assert_eq!(
        b["output_config"]["format"]["schema"],
        json!({
            "type": "object",
            "properties": {
                "title": { "type": "string" },
                "findings": { "type": "array", "items": { "type": "integer" } },
                "tags": { "type": "array", "minItems": 1, "items": { "type": "string" } },
                "rating": { "type": "integer" }
            },
            "required": ["title"],
            "additionalProperties": false
        })
    );
    // a member named after a bound is a member, not a bound
    r.schema = Some((
        "M".into(),
        json!({ "type": "object",
                "properties": { "maximum": { "type": "integer", "maximum": 3 } },
                "required": ["maximum"], "additionalProperties": false }),
    ));
    let (_, b) = build(&provider(Kind::Anthropic), &r);
    assert_eq!(
        b["output_config"]["format"]["schema"]["properties"],
        json!({ "maximum": { "type": "integer" } })
    );
    r.schema = Some((
        "Report".into(),
        json!({ "type": "object", "properties": { "rating": { "type": "integer", "maximum": 10 } } }),
    ));
    // other kinds keep the schema as written
    let (_, b) = build(&provider(Kind::Openai), &r);
    assert_eq!(
        b["response_format"]["json_schema"]["schema"]["properties"]["rating"]["maximum"],
        10
    );
}

fn provider(kind: Kind) -> ProviderConfig {
    serde_json::from_value(json!({ "kind": kind.as_str(), "endpoint": "http://h/v1/" })).unwrap()
}

fn req(level: Level) -> ChatRequest {
    ChatRequest {
        model: "m".into(),
        prompt_cache_key: None,
        role: Some(Role::Draft),
        system: vec![Part::cached("sys")],
        messages: vec![Message::user("q")],
        schema: Some(("Draft".into(), json!({"type": "object"}))),
        level,
        max_output_tokens: 100,
        temperature: Some(0.0),
        reasoning_effort: None,
        num_ctx: None,
        timeout: Duration::from_secs(1),
    }
}

#[test]
fn prompt_cache_routing_requires_openai_as_the_upstream() {
    let mut r = req(Level::JsonSchema);
    r.model = "gpt-6.2-sol".into();
    r.prompt_cache_key = Some("sparkles-ask-test".into());
    let mut p = provider(Kind::Openai);
    p.endpoint = "https://api.openai.com/v1/".into();
    assert_eq!(build(&p, &r).1["prompt_cache_key"], "sparkles-ask-test");
    p.prompt_caching = Some(serde_json::from_value(json!({"enabled": false})).unwrap());
    assert!(build(&p, &r).1.get("prompt_cache_key").is_none());
    p.prompt_caching = None;
    for endpoint in [
        "https://api.openai.com.example.org/v1",
        "https://generativelanguage.googleapis.com/v1beta/openai",
        "http://127.0.0.1:11434/v1",
    ] {
        p.endpoint = endpoint.into();
        assert!(build(&p, &r).1.get("prompt_cache_key").is_none());
    }
    p.headers
        .insert("X-Sparkles-Upstream".into(), "api.openai.com".into());
    assert_eq!(build(&p, &r).1["prompt_cache_key"], "sparkles-ask-test");
    r.model = "gemini-helium".into();
    assert!(build(&p, &r).1.get("prompt_cache_key").is_none());
}

#[test]
fn gemini_cache_writes_depend_on_the_role() {
    let mut p = provider(Kind::Openai);
    p.endpoint = "https://generativelanguage.googleapis.com/v1beta/openai".into();
    let mut r = req(Level::JsonSchema);
    r.model = "gemini-helium".into();
    for (role, off) in [
        (None, true),
        (Some(Role::Summarize), true),
        (Some(Role::Explain), true),
        (Some(Role::Optimize), true),
        (Some(Role::Draft), false),
        (Some(Role::Repair), false),
        (Some(Role::Extract), false),
        (Some(Role::Community), false),
    ] {
        r.role = role;
        let body = build(&p, &r).1;
        assert_eq!(
            body.get("extra_body"),
            off.then(|| json!({"google":{"cache_control":{"mode":"off"}}}))
                .as_ref(),
            "{role:?}"
        );
    }
}

#[test]
fn only_gemini_on_google_or_its_eval_proxy_gets_the_write_opt_out() {
    let mut r = req(Level::JsonSchema);
    r.model = "gemini-4-neon".into();
    let mut p = provider(Kind::Openai);
    p.endpoint = "https://generativelanguage.googleapis.com/v1beta/openai".into();
    let off = json!({"google": {"cache_control": {"mode": "off"}}});
    assert!(build(&p, &r).1.get("extra_body").is_none());
    p.prompt_caching = Some(serde_json::from_value(json!({"enabled":false})).unwrap());
    assert_eq!(build(&p, &r).1["extra_body"], off);
    p.prompt_caching = None;
    r.role = None;
    assert_eq!(build(&p, &r).1["extra_body"], off);
    r.model = "gpt-6.2-sol".into();
    assert!(build(&p, &r).1.get("extra_body").is_none());
    r.model = "gemini-helium".into();
    for endpoint in [
        "https://api.openai.com/v1",
        "http://generativelanguage.googleapis.com/v1beta/openai",
        "https://generativelanguage.googleapis.com.example.org/v1",
        "http://localhost:8000/v1",
        "http://127.0.0.1:11434/v1",
    ] {
        p.endpoint = endpoint.into();
        assert!(build(&p, &r).1.get("extra_body").is_none(), "{endpoint}");
    }
    p.headers
        .insert("x-sparkles-upstream".into(), "api.openai.com".into());
    assert!(build(&p, &r).1.get("extra_body").is_none());
    p.headers.insert(
        "x-sparkles-upstream".into(),
        "generativelanguage.googleapis.com".into(),
    );
    assert_eq!(build(&p, &r).1["extra_body"], off);
    p.endpoint = "https://gateway.example.org/v1".into();
    assert!(build(&p, &r).1.get("extra_body").is_none());
    p.endpoint = "https://generativelanguage.googleapis.com/v1beta/openai".into();
    for kind in [Kind::Anthropic, Kind::Ollama] {
        p.kind = kind;
        assert!(build(&p, &r).1.get("extra_body").is_none());
    }
}

#[test]
fn redirects_cannot_replay_provider_specific_cache_fields() {
    use crate::models::mock::{self, MockModel};

    let target = MockModel::start(|_, _| (200, mock::openai("{}")));
    let location = target.url();
    let redirect = MockModel::start(move |_, _| (307, json!({"location": location})));
    let outbound = sparkles::outbound::OutboundPolicy {
        allow_private: true,
        ..Default::default()
    };
    let transport = Transport {
        outbound: &outbound,
        key: None,
    };
    let mut p = provider(Kind::Openai);
    p.endpoint = redirect.url();
    for (host, model, field) in [
        ("api.openai.com", "gpt-6.2-sol", "prompt_cache_key"),
        (
            "generativelanguage.googleapis.com",
            "gemini-helium",
            "extra_body",
        ),
    ] {
        p.headers.insert("X-Sparkles-Upstream".into(), host.into());
        let mut r = req(Level::JsonSchema);
        r.model = model.into();
        r.prompt_cache_key = Some("sparkles-ask-test".into());
        r.role = None;
        let result = send_admitted_cancellable(
            &transport,
            "test",
            &p,
            &r,
            Instant::now() + r.timeout,
            None,
            None,
            &mut None,
            Usage::default(),
            None,
            None,
        );
        assert!(result.is_err());
        assert!(
            redirect
                .requests()
                .last()
                .unwrap()
                .body
                .get(field)
                .is_some()
        );
        assert!(target.requests().is_empty());
    }
}

#[test]
fn bodies_by_kind() {
    let (u, b) = build(&provider(Kind::Ollama), &req(Level::JsonSchema));
    assert_eq!(u, "http://h/v1/api/chat");
    assert_eq!(b["format"], json!({"type": "object"}));
    assert_eq!(b["stream"], json!(false));
    let (_, b) = build(&provider(Kind::Ollama), &req(Level::JsonObject));
    assert_eq!(b["format"], json!("json"));
    let (_, b) = build(&provider(Kind::Ollama), &req(Level::Text));
    assert!(b.get("format").is_none());

    let (u, b) = build(&provider(Kind::Openai), &req(Level::JsonSchema));
    assert_eq!(u, "http://h/v1/chat/completions");
    assert_eq!(b["response_format"]["type"], "json_schema");
    assert_eq!(b["response_format"]["json_schema"]["strict"], true);
    assert_eq!(b["messages"][0]["role"], "system");
    let (_, b) = build(&provider(Kind::Openai), &req(Level::Tool));
    assert_eq!(b["tool_choice"]["function"]["name"], "Draft");

    let (u, b) = build(&provider(Kind::Anthropic), &req(Level::JsonSchema));
    assert_eq!(u, "http://h/v1/v1/messages");
    assert_eq!(b["output_config"]["format"]["type"], "json_schema");
    assert_eq!(
        b["system"],
        json!([{ "type": "text", "text": "sys", "cache_control": { "type": "ephemeral" } }])
    );
    let (_, b) = build(&provider(Kind::Anthropic), &req(Level::Tool));
    assert_eq!(b["tool_choice"], json!({ "type": "auto" }));
    assert_eq!(
        headers(&provider(Kind::Anthropic), Some("k"))[1].0,
        "anthropic-version"
    );
}

/// A reasoning effort reaches each kind in its own member, and an openai request
/// with one limits its output with max_completion_tokens.
#[test]
fn reasoning_effort_by_kind() {
    let mut r = req(Level::JsonSchema);
    r.reasoning_effort = Some(super::super::config::Effort::Medium);
    let (_, b) = build(&provider(Kind::Openai), &r);
    assert_eq!(b["reasoning_effort"], "medium");
    assert_eq!(b["max_completion_tokens"], 100);
    assert!(b.get("max_tokens").is_none());
    let (_, b) = build(&provider(Kind::Anthropic), &r);
    assert_eq!(b["output_config"]["effort"], "medium");
    assert_eq!(b["output_config"]["format"]["type"], "json_schema");
    let (_, b) = build(&provider(Kind::Openai), &req(Level::JsonSchema));
    assert_eq!(b["max_tokens"], 100);
    assert!(b.get("reasoning_effort").is_none() && b.get("max_completion_tokens").is_none());
}

/// OpenAI counts cache reads and writes inside prompt_tokens.
#[test]
fn openai_cache_usage() {
    let usage = |details: &str| {
        let body = format!(
            r#"{{"choices":[{{"message":{{"content":"x"}},"finish_reason":"stop"}}],"usage":{{"prompt_tokens":1000,"completion_tokens":7{details}}}}}"#
        );
        usage_of(Kind::Openai, body.as_bytes(), None)
    };
    let u = usage(r#","prompt_tokens_details":{"cached_tokens":600,"cache_write_tokens":300,"audio_tokens":0}"#).unwrap();
    assert_eq!(
        (
            u.input,
            u.cache_read,
            u.cache_write_5m,
            u.cache_write_1h,
            u.output
        ),
        (100, 600, 300, 0, 7)
    );
    let u = usage(r#","prompt_tokens_details":{"cached_tokens":600}"#).unwrap();
    assert_eq!((u.input, u.cache_read, u.cache_write_5m), (400, 600, 0));
    let u = usage("").unwrap();
    assert_eq!((u.input, u.cache_read, u.cache_write_5m), (1000, 0, 0));
    let u = usage(r#","prompt_tokens_details":{"cached_tokens":null}"#).unwrap();
    assert_eq!(u.input, 1000);
    for bad in [
        r#","prompt_tokens_details":{"cached_tokens":900,"cache_write_tokens":200}"#,
        r#","prompt_tokens_details":{"cached_tokens":"5"}"#,
        r#","prompt_tokens_details":[]"#,
    ] {
        assert!(usage(bad).is_none(), "{bad}");
    }
}

#[test]
fn answers_by_kind() {
    let r = parse(
        Kind::Ollama,
        br#"{"message":{"content":"{}"},"prompt_eval_count":3,"eval_count":4}"#,
        None,
    )
    .unwrap();
    assert_eq!(
        (r.text.as_str(), r.usage.input, r.usage.output),
        ("{}", 3, 4)
    );
    let r = parse(
        Kind::Openai,
        br#"{"choices":[{"message":{"content":"x"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":2}}"#,
        None,
    )
    .unwrap();
    assert_eq!(r.text, "x");
    assert!(matches!(
        parse(
            Kind::Openai,
            br#"{"choices":[{"message":{"content":null,"refusal":"no"}}]}"#,
            None,
        ),
        Err(CallError::Refusal(_))
    ));
    assert!(matches!(
        parse(
            Kind::Openai,
            br#"{"choices":[{"message":{"content":""},"finish_reason":"content_filter"}]}"#,
            None,
        ),
        Err(CallError::Refusal(_))
    ));
    let r = parse(
        Kind::Openai,
        br#"{"choices":[{"message":{"tool_calls":[{"function":{"name":"D","arguments":"{\"a\":1}"}}]}}]}"#,
        None,
    )
    .unwrap();
    assert_eq!(r.tool_input, Some(json!({"a": 1})));
    let r = parse(
        Kind::Anthropic,
        br#"{"content":[{"type":"text","text":"hi"}],"stop_reason":"end_turn","usage":{"input_tokens":5,"output_tokens":6}}"#,
        None,
    )
    .unwrap();
    assert_eq!((r.text.as_str(), r.usage.input), ("hi", 5));
    assert!(matches!(
        parse(
            Kind::Anthropic,
            br#"{"content":[],"stop_reason":"refusal"}"#,
            None,
        ),
        Err(CallError::Refusal(_))
    ));
    assert!(matches!(
        parse(Kind::Anthropic, b"<html>", None),
        Err(CallError::Invalid(_))
    ));
}

fn anthropic(extra: Value) -> ProviderConfig {
    let mut v = json!({ "kind": "anthropic", "endpoint": "http://h/" });
    if let (Some(o), Some(e)) = (v.as_object_mut(), extra.as_object()) {
        o.extend(e.clone());
    }
    serde_json::from_value(v).unwrap()
}

/// A request whose user message has a dataset part, a question part and a tail.
fn layered(question: &str) -> ChatRequest {
    let mut r = req(Level::JsonSchema);
    r.messages = vec![Message::user_parts(vec![
        Part::cached("Context:\n<data>\nstable vocabulary\n"),
        Part::cached(format!(
            "question context\n</data>\n\nQuestion: {question}\n"
        )),
        Part::text("\nThe format."),
    ])];
    r
}

/// The breakpoints of a body, as the paths of the blocks that carry them.
fn breakpoints(body: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for (i, b) in body["system"].as_array().into_iter().flatten().enumerate() {
        if !b["cache_control"].is_null() {
            out.push(format!("system.{i}"));
        }
    }
    for (m, msg) in body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        for (i, b) in msg["content"].as_array().into_iter().flatten().enumerate() {
            if !b["cache_control"].is_null() {
                out.push(format!("messages.{m}.{i}"));
            }
        }
    }
    out
}

/// The text of a system or content member, a string or text blocks.
fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().filter_map(|b| b["text"].as_str()).collect(),
        _ => String::new(),
    }
}

/// Prompt caching marks the end of each stable prefix and leaves the text as it was:
/// the blocks join to the text the other kinds send in one string.
#[test]
fn anthropic_bodies_mark_the_cached_prefixes() {
    let r = layered("Who leads payments?");
    let (_, b) = build(&anthropic(json!({})), &r);
    assert_eq!(
        breakpoints(&b),
        ["system.0", "messages.0.0", "messages.0.1"]
    );
    let content = &b["messages"][0]["content"];
    assert_eq!(content.as_array().unwrap().len(), 3);
    assert!(content[2]["cache_control"].is_null());
    assert_eq!(content[0]["cache_control"], json!({ "type": "ephemeral" }));
    let (_, o) = build(&provider(Kind::Openai), &r);
    assert_eq!(
        text_of(content),
        o["messages"][1]["content"].as_str().unwrap()
    );
    assert_eq!(
        text_of(&b["system"]),
        o["messages"][0]["content"].as_str().unwrap()
    );
    // the other kinds never see a mark
    for kind in [Kind::Openai, Kind::Ollama] {
        let (_, o) = build(&provider(kind), &r);
        assert!(
            !String::from_utf8(body_bytes(&o))
                .unwrap()
                .contains("cache_control")
        );
    }
}

/// Two questions on the same dataset share every byte of the body up to the end of
/// the dataset's part, the second breakpoint.
#[test]
fn two_questions_share_the_prefix_to_the_dataset_breakpoint() {
    let p = anthropic(json!({}));
    let prefix = |q: &str| {
        let (_, mut b) = build(&p, &layered(q));
        // the cacheable prefix in render order: the system, then the first block
        let content = b["messages"][0]["content"].as_array().unwrap()[0].clone();
        b["messages"][0]["content"] = json!([content]);
        body_bytes(&json!({ "system": b["system"], "messages": b["messages"],
            "output_config": b["output_config"], "model": b["model"] }))
    };
    assert_eq!(
        prefix("Who leads payments?"),
        prefix("How many teams are there?")
    );
    let (_, a) = build(&p, &layered("Who leads payments?"));
    let (_, c) = build(&p, &layered("How many teams are there?"));
    assert_ne!(
        a["messages"][0]["content"][1],
        c["messages"][0]["content"][1]
    );
}

/// `promptCaching.enabled: false` sends the body of a provider without caching, and
/// `ttl: "1h"` puts the 1-hour TTL on every breakpoint.
#[test]
fn the_off_switch_and_the_hour_ttl() {
    let r = layered("q");
    let (_, off) = build(
        &anthropic(json!({ "promptCaching": { "enabled": false } })),
        &r,
    );
    assert_eq!(off["system"], "sys");
    assert_eq!(
        off["messages"][0]["content"],
        text_of(&build(&anthropic(json!({})), &r).1["messages"][0]["content"]).as_str()
    );
    assert!(
        !String::from_utf8(body_bytes(&off))
            .unwrap()
            .contains("cache_control")
    );
    assert_eq!(
        cache_ttl(
            &anthropic(json!({ "promptCaching": { "enabled": false } })),
            &r
        ),
        None
    );
    let p = anthropic(json!({ "promptCaching": { "ttl": "1h" } }));
    let (_, hour) = build(&p, &r);
    assert_eq!(breakpoints(&hour).len(), 3);
    for b in [&hour["system"][0], &hour["messages"][0]["content"][0]] {
        assert_eq!(
            b["cache_control"],
            json!({ "type": "ephemeral", "ttl": "1h" })
        );
    }
    assert_eq!(cache_ttl(&p, &r), Some(CacheTtl::OneHour));
    // a request that marks nothing is sent as without caching
    let mut plain = r.clone();
    plain.system = vec![Part::text("sys")];
    plain.messages = vec![Message::user("q")];
    let (_, b) = build(&anthropic(json!({})), &plain);
    assert_eq!(
        (b["system"].clone(), b["messages"][0]["content"].clone()),
        (json!("sys"), json!("q"))
    );
    assert_eq!(cache_ttl(&anthropic(json!({})), &plain), None);
}

/// A request may carry at most four breakpoints. The earliest marks are dropped,
/// their text kept, and a mark on an empty run is dropped too.
#[test]
fn at_most_four_breakpoints() {
    let mut r = req(Level::JsonSchema);
    r.system = vec![Part::cached("a"), Part::cached("b")];
    r.messages = vec![
        Message::user_parts(vec![Part::cached("c"), Part::cached("d")]),
        Message::assistant("e"),
        Message::user_parts(vec![Part::cached("f"), Part::text("g")]),
    ];
    let (_, b) = build(&anthropic(json!({})), &r);
    assert_eq!(
        breakpoints(&b),
        ["system.0", "messages.0.0", "messages.0.1", "messages.2.0"]
    );
    // the dropped mark's text is kept in the block of the next kept mark
    assert_eq!(b["system"][0]["text"], "ab");
    assert_eq!(b["messages"][1]["content"], "e");
    assert_eq!(text_of(&b["messages"][2]["content"]), "fg");
    let n = String::from_utf8(body_bytes(&b))
        .unwrap()
        .matches("cache_control")
        .count();
    assert_eq!(n, MAX_BREAKPOINTS);
    r.system = vec![Part::cached(""), Part::text("a")];
    r.messages = vec![Message::user("q")];
    let (_, b) = build(&anthropic(json!({})), &r);
    assert_eq!(b["system"], json!([{ "type": "text", "text": "a" }]));
    // a mark on an empty part ends the text before it
    r.system = vec![Part::text("a"), Part::cached("")];
    let (_, b) = build(&anthropic(json!({})), &r);
    assert_eq!(breakpoints(&b), ["system.0"]);
}

/// The tool level lets the model choose the strict tool, because current models
/// refuse a forced tool choice, and sends the schema without the bounds the strict
/// grammar refuses.
#[test]
fn anthropic_tool_level_is_not_forced() {
    let mut r = req(Level::Tool);
    r.schema = Some((
        "Draft".into(),
        json!({ "type": "object", "properties": { "q": { "type": "string", "maxLength": 9 } },
                "required": ["q"], "additionalProperties": false }),
    ));
    let (_, b) = build(&anthropic(json!({})), &r);
    assert_eq!(b["tool_choice"], json!({ "type": "auto" }));
    assert_eq!(b["tools"][0]["strict"], true);
    assert_eq!(
        b["tools"][0]["input_schema"]["properties"]["q"],
        json!({ "type": "string" })
    );
    let (_, c) = count_request(&anthropic(json!({})), &r).unwrap();
    assert_eq!(c["tool_choice"], json!({ "type": "auto" }));
    // the OpenAI protocol keeps its forced function call
    let (_, o) = build(&provider(Kind::Openai), &r);
    assert_eq!(o["tool_choice"]["function"]["name"], "Draft");
}

/// Anthropic reports cache writes, by TTL, and cache reads apart from the uncached
/// input. An unsplit write is taken at the request's TTL, and a split that does not
/// add up, or a write without a known TTL, at the 1-hour rate.
#[test]
fn anthropic_usage_reads_the_cache_classes() {
    let body =
        |u: Value| json!({ "content": [], "stop_reason": "end_turn", "usage": u }).to_string();
    let split = body(json!({ "input_tokens": 7, "output_tokens": 3,
        "cache_creation_input_tokens": 30, "cache_read_input_tokens": 500,
        "cache_creation": { "ephemeral_5m_input_tokens": 20, "ephemeral_1h_input_tokens": 10 } }));
    let u = usage_of(
        Kind::Anthropic,
        split.as_bytes(),
        Some(CacheTtl::FiveMinutes),
    )
    .unwrap();
    assert_eq!(
        u,
        Usage {
            input: 7,
            output: 3,
            cache_write_5m: 20,
            cache_write_1h: 10,
            cache_read: 500
        }
    );
    assert_eq!(
        parse(Kind::Anthropic, split.as_bytes(), None)
            .unwrap()
            .usage,
        u
    );
    let unsplit = body(json!({ "input_tokens": 1, "output_tokens": 1,
        "cache_creation_input_tokens": 40 }));
    let at = |ttl| usage_of(Kind::Anthropic, unsplit.as_bytes(), ttl).unwrap();
    assert_eq!(
        (
            at(Some(CacheTtl::FiveMinutes)).cache_write_5m,
            at(Some(CacheTtl::FiveMinutes)).cache_write_1h
        ),
        (40, 0)
    );
    assert_eq!(
        (
            at(Some(CacheTtl::OneHour)).cache_write_5m,
            at(Some(CacheTtl::OneHour)).cache_write_1h
        ),
        (0, 40)
    );
    assert_eq!(at(None).cache_write_1h, 40);
    let wrong = body(json!({ "input_tokens": 1, "output_tokens": 1,
        "cache_creation_input_tokens": 40, "cache_creation": { "ephemeral_5m_input_tokens": 50 } }));
    let u = usage_of(
        Kind::Anthropic,
        wrong.as_bytes(),
        Some(CacheTtl::FiveMinutes),
    )
    .unwrap();
    assert_eq!((u.cache_write_5m, u.cache_write_1h), (0, 50));
    // the usage is unknown without input or output
    assert_eq!(
        usage_of(
            Kind::Anthropic,
            body(json!({ "input_tokens": 1 })).as_bytes(),
            None
        ),
        None
    );
    // or with a cache member that is not a count
    for bad in [
        json!({ "cache_read_input_tokens": "9000" }),
        json!({ "cache_creation_input_tokens": -1 }),
        json!({ "cache_creation_input_tokens": 5, "cache_creation": { "ephemeral_1h_input_tokens": 5.5 } }),
        json!({ "cache_creation": [5] }),
        json!({ "cache_read_input_tokens": null }),
        json!({ "cache_creation": { "ephemeral_5m_input_tokens": null } }),
        json!({ "cache_creation_input_tokens": 1,
            "cache_creation": { "ephemeral_5m_input_tokens": u64::MAX, "ephemeral_1h_input_tokens": 1 } }),
    ] {
        let mut u = json!({ "input_tokens": 1, "output_tokens": 1 });
        u.as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        assert_eq!(
            usage_of(Kind::Anthropic, body(u.clone()).as_bytes(), None),
            None,
            "{u}"
        );
    }
}

#[test]
fn keys_are_scrubbed() {
    assert_eq!(
        scrub("bad key sk-secret-123".into(), Some("sk-secret-123")),
        "bad key [redacted]"
    );
}
