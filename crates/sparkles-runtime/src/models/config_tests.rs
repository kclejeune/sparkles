use super::*;

const EXAMPLE: &str = r#"{
      "models": {
        "providers": {
          "local": {
            "kind": "ollama", "endpoint": "http://127.0.0.1:11434", "keepAlive": "10m",
            "models": { "qwen3:14b": { "contextTokens": 32768 } }
          },
          "gateway": {
            "kind": "openai", "endpoint": "https://llm.internal.example/v1",
            "apiKey": { "secret": "gateway" }, "structuredOutput": "json-schema"
          },
          "anthropic": {
            "kind": "anthropic", "endpoint": "https://api.anthropic.com",
            "apiKey": { "secret": "anthropic" },
            "allowedModels": ["claude-haiku-5-5", "claude-sonnet-5-5"],
            "models": { "claude-haiku-5-5": { "pricing": { "inputPerMTok": 0.10, "outputPerMTok": 0.50 } } }
          }
        },
        "roles": {
          "draft": [ { "provider": "local", "model": "qwen3:14b" },
                     { "provider": "anthropic", "model": "claude-sonnet-5-5", "maxOutputTokens": 1024 } ]
        }
      }
    }"#;

#[test]
fn the_spec_example_parses() {
    let c = ModelsConfig::parse(EXAMPLE).unwrap();
    assert_eq!(c.providers.len(), 3);
    let local = &c.providers["local"];
    assert_eq!(local.model("qwen3:14b").context_tokens, 32768);
    assert_eq!(local.model("other").context_tokens, DEFAULT_CONTEXT_TOKENS);
    assert_eq!(local.model("other").temperature, Some(0.0));
    assert_eq!(
        c.providers["gateway"].model("m").structured_output,
        Level::JsonSchema
    );
    // never sent to Claude models unless configured
    assert_eq!(
        c.providers["anthropic"]
            .model("claude-haiku-5-5")
            .temperature,
        None
    );
    assert_eq!(c.pairs(Role::Draft).len(), 2);
    // repair falls back to draft; the other roles are off
    assert_eq!(c.pairs(Role::Repair), c.pairs(Role::Draft));
    assert!(c.pairs(Role::Summarize).is_empty());
    // the bare form parses too
    let v: serde_json::Value = serde_json::from_str(EXAMPLE).unwrap();
    assert_eq!(ModelsConfig::parse(&v["models"].to_string()).unwrap(), c);
}

/// A reasoning effort marks an openai model as a reasoning model, which sends a
/// temperature only when one is set, and the kinds without one refuse it.
#[test]
fn reasoning_effort_applies_to_openai_and_anthropic() {
    let c = ModelsConfig::parse(
        &serde_json::json!({ "providers": { "o": {
                "kind": "openai", "endpoint": "https://api.openai.com/v1",
                "models": { "r": { "reasoningEffort": "medium" }, "t": {},
                            "rt": { "reasoningEffort": "low", "temperature": 1.0 } }
            } } })
        .to_string(),
    )
    .unwrap();
    let o = &c.providers["o"];
    assert_eq!(o.model("r").reasoning_effort, Some(Effort::Medium));
    // a provider's effort is the default of its models
    let d = ModelsConfig::parse(
            r#"{"providers":{"o":{"kind":"openai","endpoint":"https://x","reasoningEffort":"high","models":{"m":{}}}}}"#,
        )
        .unwrap();
    assert_eq!(
        d.providers["o"].model("m").reasoning_effort,
        Some(Effort::High)
    );
    assert_eq!(o.model("r").temperature, None);
    assert_eq!(o.model("rt").temperature, Some(1.0));
    assert_eq!(o.model("t").temperature, Some(0.0));
    for kind in ["ollama", "local"] {
        let v = serde_json::json!({ "providers": { "p": {
                "kind": kind, "endpoint": if kind == "local" { "" } else { "http://127.0.0.1:1" },
                "reasoningEffort": "high"
            } } });
        let e = ModelsConfig::parse(&v.to_string()).unwrap_err();
        assert!(
            format!("{e:#}").contains("applies to the openai and anthropic kinds only"),
            "{kind}: {e:#}"
        );
    }
    assert!(
            ModelsConfig::parse(
                r#"{"providers":{"p":{"kind":"openai","endpoint":"https://x","reasoningEffort":"loud"}}}"#
            )
            .is_err()
        );
}

/// An `openai` provider takes `promptCaching.enabled`, which sends follow-up prompts,
/// and refuses a TTL. The ollama kind refuses `promptCaching`.
#[test]
fn openai_prompt_caching_takes_enabled_only() {
    let parse = |kind: &str, caching: serde_json::Value| {
        ModelsConfig::parse(
            &serde_json::json!({ "providers": { "p": {
                    "kind": kind, "endpoint": "http://127.0.0.1:1", "promptCaching": caching
                } } })
            .to_string(),
        )
    };
    let on = parse("openai", serde_json::json!({ "enabled": true })).unwrap();
    assert!(on.providers["p"].follows_up());
    assert_eq!(on.providers["p"].cache_ttl(), None);
    let off = parse("openai", serde_json::json!({ "enabled": false })).unwrap();
    assert!(!off.providers["p"].follows_up());
    let ttl = parse("openai", serde_json::json!({ "ttl": "1h" })).unwrap_err();
    assert!(format!("{ttl:#}").contains("promptCaching.ttl applies to the anthropic kind only"));
    let ollama = parse("ollama", serde_json::json!({ "enabled": true })).unwrap_err();
    assert!(format!("{ollama:#}").contains("anthropic and openai kinds only"));
    let anthropic = parse("anthropic", serde_json::json!({ "ttl": "1h" })).unwrap();
    assert!(!anthropic.providers["p"].follows_up());
}

#[test]
fn community_role_inherits_summary_unless_explicitly_configured() {
    let mut c = ModelsConfig::parse(EXAMPLE).unwrap();
    let summarize = vec![Pair::new("local", "small"), Pair::new("local", "large")];
    c.roles.insert(Role::Summarize, summarize.clone());
    assert_eq!(Role::parse("community"), Some(Role::Community));
    assert_eq!(serde_json::to_value(Role::Community).unwrap(), "community");
    assert_eq!(c.pairs(Role::Community), summarize.as_slice());

    let community = vec![Pair::new("local", "report")];
    c.roles.insert(Role::Community, community.clone());
    assert_eq!(c.pairs(Role::Community), community.as_slice());
    c.roles.insert(Role::Community, Vec::new());
    assert!(c.pairs(Role::Community).is_empty());
    c.roles.remove(&Role::Community);
    c.roles.insert(Role::Summarize, Vec::new());
    assert!(c.pairs(Role::Community).is_empty());
    c.roles.remove(&Role::Summarize);
    assert!(c.pairs(Role::Community).is_empty());
}

#[test]
fn community_role_configuration_validates_its_provider() {
    let mut value: serde_json::Value = serde_json::from_str(EXAMPLE).unwrap();
    value["models"]["roles"]["community"] =
        serde_json::json!([{ "provider": "local", "model": "report" }]);
    let c = ModelsConfig::parse(&value.to_string()).unwrap();
    assert_eq!(c.pairs(Role::Community), &[Pair::new("local", "report")]);
    value["models"]["roles"]["community"][0]["provider"] = "missing".into();
    let error = ModelsConfig::parse(&value.to_string())
        .unwrap_err()
        .to_string();
    assert!(error.contains("role community"), "{error}");
    assert!(error.contains("no provider"), "{error}");
}

#[test]
fn refusals() {
    let bad = |patch: &str| {
        let mut v: serde_json::Value = serde_json::from_str(EXAMPLE).unwrap();
        let p: serde_json::Value = serde_json::from_str(patch).unwrap();
        for (k, val) in p.as_object().unwrap() {
            let mut at = &mut v["models"];
            let parts: Vec<&str> = k.split('.').collect();
            for part in &parts[..parts.len() - 1] {
                at = &mut at[*part];
            }
            at[parts[parts.len() - 1]] = val.clone();
        }
        format!("{:#}", ModelsConfig::parse(&v.to_string()).unwrap_err())
    };
    assert!(
        bad(r#"{"roles.draft": [{"provider": "nope", "model": "m"}]}"#).contains("no provider")
    );
    assert!(
        bad(r#"{"roles.draft": [{"provider": "anthropic", "model": "claude-opus-5-5"}]}"#)
            .contains("allowedModels")
    );
    assert!(bad(r#"{"roles.drafts": []}"#).contains("unknown variant"));
    assert!(
        bad(r#"{"providers.gateway.endpoint": "https://user:pw@x.example/v1"}"#)
            .contains("credentials")
    );
    // a key's value pasted as apiKey is refused without being quoted
    let e = bad(r#"{"providers.gateway.apiKey": "sk-123"}"#);
    assert!(e.contains("apiKey must be"), "{e}");
    assert!(!e.contains("sk-123"), "{e}");
    let e = bad(r#"{"providers.gateway.apiKey": {"secret": "gw", "value": "sk-123"}}"#);
    assert!(!e.contains("sk-123"), "{e}");
    assert!(bad(r#"{"providers.gateway.apiKey": {"secret": "../x"}}"#).contains("secret name"));
    assert!(
        bad(r#"{"providers.gateway.headers": {"Authorization": "Bearer x"}}"#)
            .contains("carries a key")
    );
    assert!(bad(r#"{"providers.local.version": "1"}"#).contains("anthropic kind"));
    assert!(
        bad(r#"{"providers.anthropic.structuredOutput": "json-object"}"#).contains("json-object")
    );
    assert!(bad(r#"{"providers.local.endpoint": "ftp://x"}"#).contains("http"));
    assert!(bad(r#"{"providers.local.apiKeys": {"secret": "x"}}"#).contains("unknown field"));
}

/// `tls`: https endpoints only, known members, and a CA certificate named by an
/// absolute file or a secret, never written in.
#[test]
fn tls_options() {
    let with = |endpoint: &str, tls: serde_json::Value| {
        let cfg = serde_json::json!({ "providers": { "p": {
                "kind": "openai", "endpoint": endpoint, "tls": tls
            } } });
        ModelsConfig::from_value(&cfg).map_err(|e| format!("{e:#}"))
    };
    let https = "https://llm.internal.example/v1";
    let c = with(
        https,
        serde_json::json!({ "caCert": { "file": "/etc/ssl/ca.pem" } }),
    )
    .unwrap();
    let p = &c.providers["p"];
    assert!(!p.insecure());
    assert_eq!(p.secret_names().count(), 0);
    let c = with(
        https,
        serde_json::json!({ "caCert": { "secret": "internal-ca" } }),
    )
    .unwrap();
    assert_eq!(
        c.providers["p"].secret_names().collect::<Vec<_>>(),
        ["internal-ca"]
    );
    let c = with(https, serde_json::json!({ "insecureSkipVerify": true })).unwrap();
    assert!(c.providers["p"].insecure());
    // nothing to check on plain http
    for tls in [
        serde_json::json!({ "insecureSkipVerify": true }),
        serde_json::json!({ "caCert": { "file": "/etc/ssl/ca.pem" } }),
    ] {
        let e = with("http://127.0.0.1:11434", tls).unwrap_err();
        assert!(e.contains("https endpoints only"), "{e}");
    }
    // an empty or switched-off tls on http is harmless
    with("http://127.0.0.1:11434", serde_json::json!({})).unwrap();
    with(
        "http://127.0.0.1:11434",
        serde_json::json!({ "insecureSkipVerify": false }),
    )
    .unwrap();
    // unknown members
    let e = with(https, serde_json::json!({ "verify": false })).unwrap_err();
    assert!(e.contains("unknown field"), "{e}");
    // a PEM text, both sources, an unknown source, a relative path, a bad name
    let pem = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----";
    for (ca, want) in [
        (serde_json::json!(pem), "never written"),
        (serde_json::json!({ "pem": pem }), "never written"),
        (
            serde_json::json!({ "file": "/a.pem", "secret": "x" }),
            "either a file or a secret",
        ),
        (serde_json::json!({ "file": "ca.pem" }), "absolute path"),
        (serde_json::json!({ "secret": "../x" }), "secret name"),
    ] {
        let e = with(https, serde_json::json!({ "caCert": ca })).unwrap_err();
        assert!(e.contains(want), "{ca}: {e}");
        assert!(!e.contains("MIIB"), "{e}");
    }
}

#[test]
fn pairs_parse() {
    assert_eq!(
        Pair::parse("local/qwen3:8b"),
        Some(Pair::new("local", "qwen3:8b"))
    );
    assert_eq!(
        Pair::parse("gw/org/model"),
        Some(Pair::new("gw", "org/model"))
    );
    assert_eq!(Pair::parse("x"), None);
    assert_eq!(Pair::parse("/m"), None);
}

#[test]
fn the_local_kind() {
    let rev = "1110a243fdf4706b3f48f1d95db1a4f5529b4d41";
    let parse = |models: serde_json::Value| {
        let v =
            serde_json::json!({ "providers": { "emb": { "kind": "local", "models": models } } });
        ModelsConfig::parse(&v.to_string()).map_err(|e| format!("{e:#}"))
    };
    let c = parse(serde_json::json!({
        "minilm": { "repo": "sentence-transformers/all-MiniLM-L6-v2", "revision": rev,
                    "threads": 2, "idleUnloadSecs": 60 },
        "qwen": { "path": "/models/qwen3", "dtype": "bf16", "dimensions": 256,
                  "queryPrefix": "Query: ", "documentPrefix": "" }
    }))
    .unwrap();
    let p = &c.providers["emb"];
    assert_eq!(p.kind, Kind::Local);
    assert!(p.endpoint.is_empty());
    let e = |m: serde_json::Value| parse(m).unwrap_err();
    assert!(
        e(serde_json::json!({ "m": { "repo": "a/b", "revision": "main" } }))
            .contains("40-character")
    );
    assert!(e(serde_json::json!({ "m": { "repo": "a/b" } })).contains("repo and revision"));
    assert!(
        e(serde_json::json!({ "m": { "repo": "a/b", "revision": rev, "path": "/x" } }))
            .contains("repo and revision")
    );
    assert!(e(serde_json::json!({ "m": { "path": "rel/x" } })).contains("absolute"));
    assert!(e(serde_json::json!({ "m": { "path": "/x", "dtype": "f16" } })).contains("dtype"));
    assert!(e(serde_json::json!({ "m": { "path": "/x", "threads": 0 } })).contains("threads"));
    assert!(
        e(serde_json::json!({ "m": { "path": "/x", "dimensions": 0 } })).contains("dimensions")
    );
    // the local kind takes no endpoint or key
    let v = serde_json::json!({ "providers": { "emb": { "kind": "local",
            "endpoint": "http://127.0.0.1:1", "models": {} } } });
    assert!(
        format!("{:#}", ModelsConfig::parse(&v.to_string()).unwrap_err()).contains("no endpoint")
    );
    // local members on another kind are refused
    let v = serde_json::json!({ "providers": { "gw": { "kind": "openai",
            "endpoint": "https://x.example/v1", "models": { "m": { "dtype": "f32" } } } } });
    assert!(
        format!("{:#}", ModelsConfig::parse(&v.to_string()).unwrap_err())
            .contains("local kind only")
    );
    // a role cannot name a local provider
    let v = serde_json::json!({ "providers": { "emb": { "kind": "local",
            "models": { "m": { "path": "/x" } } } },
            "roles": { "draft": [ { "provider": "emb", "model": "m" } ] } });
    assert!(
        format!("{:#}", ModelsConfig::parse(&v.to_string()).unwrap_err())
            .contains("does not answer prompts")
    );
}

#[test]
fn cache_rates_resolve_per_model_and_preserve_explicit_prices() {
    let cfg = ModelsConfig::from_value(&serde_json::json!({"providers":{
        "claude":{"kind":"anthropic","endpoint":"https://api.anthropic.com","pricing":{"inputPerMTok":4}},
        "openai":{"kind":"openai","endpoint":"https://api.openai.com/v1","pricing":{"inputPerMTok":4},
            "models":{"gpt-6.1-sol":{"pricing":{"inputPerMTok":10,"cacheReadPerMTok":0}}}},
        "gateway":{"kind":"openai","endpoint":"https://example.org/v1","pricing":{"inputPerMTok":4}}
    }})).unwrap();
    let read = |p: &str, m: &str| cfg.providers[p].model(m).pricing.unwrap().cache_read();
    assert_eq!(read("claude", "claude-sonnet-5-5"), 0.2);
    assert_eq!(read("claude", "claude-opus-5-5"), 0.2);
    assert_eq!(read("claude", "claude-haiku-5-5"), 0.4);
    assert_eq!(read("openai", "gpt-6.1-sol"), 0.0);
    assert_eq!(read("openai", "gpt-6.2-sol"), 0.2);
    assert_eq!(read("openai", "gpt-6-luna"), 0.4);
    assert_eq!(read("gateway", "gpt-6.2-sol"), 0.4);
}
