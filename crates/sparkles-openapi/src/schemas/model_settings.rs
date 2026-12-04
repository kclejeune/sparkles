//! The model configuration that `/$/server/settings/models` holds (spec C18 §3.4 and
//! spec C19 §11), member by member. The web UI builds the form of the Models section from
//! these schemas, so each member carries a `title` for its label and a `description`
//! for its help, with the bounds that the server checks. Five extensions say what JSON
//! Schema cannot:
//!
//! - `x-sparkles-order` lists an object's members in the order a form shows them.
//! - `x-sparkles-kinds` lists the provider kinds a member applies to, and the server
//!   refuses it for the others.
//! - `x-sparkles-secret` marks a string that names a secret, whose value is set apart.
//! - `x-sparkles-unset` says in words what an unset optional member means.
//! - `x-sparkles-section` names the heading a form shows the member under.
//!
//! A member can also carry `x-sparkles-https` (it applies to https endpoints only),
//! `x-sparkles-unit` (`seconds` or `tokens`), `x-sparkles-enum-kinds` (the kinds that
//! offer each value of an enum) and `x-sparkles-fallback` (the role list a role uses
//! while it is unset).

use super::*;

/// The kinds that call a remote endpoint.
const REMOTE: &[&str] = &["ollama", "openai", "anthropic"];

fn titled(v: J, title: &str, description: &str) -> J {
    v.title(title).desc(description)
}

fn kinds(v: J, kinds: &[&str]) -> J {
    v.extra("x-sparkles-kinds", json!(kinds))
}

fn unset(v: J, words: &str) -> J {
    v.extra("x-sparkles-unset", words)
}

fn unit(v: J, unit: &str) -> J {
    v.extra("x-sparkles-unit", unit)
}

/// A positive number of seconds.
fn seconds(title: &str, description: &str) -> J {
    unit(titled(num(), title, description), "seconds").excl_min(0)
}

/// An object of these members in this order, none required, nothing else allowed.
fn ordered(order: &[&str], props: J) -> J {
    closed(&[], props).extra("x-sparkles-order", json!(order))
}

/// A secret's name, as `--model-secret NAME=…` and `PUT /$/server/secrets/{name}` use it.
fn secret_name(title: &str, description: &str) -> J {
    titled(string(), title, description)
        .pattern("^[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}$")
        .extra("x-sparkles-secret", true)
}

/// The members of one model, which a provider also takes as its models' defaults.
fn model_options() -> (Vec<&'static str>, J) {
    let level = titled(
        string_enum(&["auto", "json-schema", "json-object", "tool", "text"]),
        "Structured output",
        "How answers are constrained to a JSON Schema. `auto` tries json-schema, then json-object, then text, and keeps the first that works. The anthropic kind has no json-object level, and the ollama kind has no tool level.",
    )
    .extra(
        "x-sparkles-enum-kinds",
        json!({
            "json-object": ["ollama", "openai", "local"],
            "tool": ["openai", "anthropic", "local"],
        }),
    );
    let local = &["local"];
    let order = vec![
        "contextTokens",
        "maxOutputTokens",
        "temperature",
        "structuredOutput",
        "requestTimeoutSecs",
        "reasoningEffort",
        "numCtx",
        "pricing",
        "repo",
        "revision",
        "path",
        "dtype",
        "threads",
        "idleUnloadSecs",
        "dimensions",
        "maxTokens",
        "queryPrefix",
        "documentPrefix",
    ];
    let pricing = ordered(
        &["inputPerMTok", "outputPerMTok", "cacheWritePerMTok", "cacheWrite1hPerMTok", "cacheReadPerMTok"],
        props! {
            "inputPerMTok": titled(num(), "Input price", "The price of one million input tokens. A model's prices replace all of the provider's prices.").min(0.0).default_val(0),
            "outputPerMTok": titled(num(), "Output price", "The price of one million output tokens. A model's prices replace all of the provider's prices.").min(0.0).default_val(0),
            "cacheWritePerMTok": unset(titled(num(), "Cache write price", "The price of one million input tokens written to the prompt cache with the shorter TTL, five minutes for the anthropic kind and 30 minutes for OpenAI.").min(0.0), "1.25 times the input price"),
            "cacheWrite1hPerMTok": unset(titled(num(), "1-hour cache write price", "The price of one million input tokens written to the prompt cache with the 1-hour TTL.").min(0.0), "2 times the input price"),
            "cacheReadPerMTok": unset(titled(num(), "Cache read price", "The price of one million input tokens read from the prompt cache. Claude Opus 5.5 and Sonnet 5.5 read at 0.05 times the input price and Claude Fable 5.1 at 0.025 times.").min(0.0), "0.1 times the input price"),
        },
    )
    .title("Pricing")
    .desc("Prices per million tokens, for cost estimates only.");
    let props = props! {
        "contextTokens": unit(titled(int(), "Context tokens", "The most tokens the model handles in one call, prompt and answer combined.").min(1.0), "tokens").default_val(8192),
        "maxOutputTokens": unit(titled(int(), "Output tokens", "The most tokens in one answer.").min(1.0), "tokens").default_val(2048),
        "temperature": unset(titled(num(), "Temperature", "Sampling temperature from 0 to 2. When unset, the anthropic kind sends no temperature and the other kinds send 0.").min(0).max(2), "0, or none for anthropic"),
        "structuredOutput": level.default_val("auto"),
        "requestTimeoutSecs": seconds("Request timeout", "How long one call may take.").default_val(60),
        "reasoningEffort": kinds(titled(string_enum(&["none", "minimal", "low", "medium", "high", "xhigh", "max"]), "Reasoning effort", "How much a reasoning model thinks before it answers, sent as the openai kind's reasoning_effort and the anthropic kind's output_config.effort. The provider decides which values a model accepts. An openai model with an effort limits its output with max_completion_tokens and sends a temperature only when one is set."), &["openai", "anthropic"]),
        "numCtx": kinds(unit(titled(int(), "Context (num_ctx)", "Ollama's context option, sent with each call.").min(1.0), "tokens"), &["ollama"]),
        "pricing": pricing,
        "repo": kinds(titled(string(), "Repository", "The Hugging Face repository that holds the model snapshot."), local),
        "revision": kinds(titled(string(), "Revision", "The full 40-character commit hash of the snapshot.").pattern("^[0-9a-f]{40}$"), local),
        "path": kinds(titled(string(), "Snapshot path", "An absolute path to a snapshot directory on the server, used instead of repo and revision."), local),
        "dtype": kinds(titled(string_enum(&["f32", "bf16"]), "Weights type", "The numeric type used to compute with the weights."), local),
        "threads": kinds(titled(int_range(1, 256), "Threads", "Threads in the model's inference pool, from 1 to 256."), local),
        "idleUnloadSecs": kinds(unit(titled(int(), "Unload after", "Idle seconds before the weights are unloaded. 0 keeps them loaded.").min(0.0), "seconds"), local),
        "dimensions": kinds(titled(int(), "Dimensions", "Truncate the vectors to this many components.").min(1.0), local),
        "maxTokens": kinds(unit(titled(int(), "Tokens per text", "The most tokens in one text, up to the model's own limit.").min(2.0), "tokens"), local),
        "queryPrefix": kinds(titled(string(), "Query prefix", "Text added before each query, replacing the snapshot's query prompt.").max_len(4096), local),
        "documentPrefix": kinds(titled(string(), "Document prefix", "Text added before each stored document, replacing the snapshot's prompt.").max_len(4096), local),
    };
    (order, props)
}

pub(super) fn put_all(put: &mut dyn FnMut(&str, J)) {
    let (option_order, options) = model_options();
    put(
        "ModelOptions",
        ordered(&option_order, options.clone()).doc(
            "The options of one model of a provider. A member left out takes the provider's value, then the built-in default.",
            "server-settings",
        ),
    );

    let tls = ordered(
        &["caCert", "insecureSkipVerify"],
        props! {
            "caCert": ordered(
                &["file", "secret"],
                props! {
                    "file": titled(string(), "CA certificate file", "An absolute path on the server to a PEM CA certificate or bundle. Use it for an internal CA or a self-signed certificate."),
                    "secret": secret_name("CA certificate secret", "A secret that holds the PEM CA certificate, in place of a file."),
                },
            )
            .title("CA certificate")
            .desc("A PEM CA certificate or bundle to trust for this provider in addition to the system roots, given as a file or a secret. Set only one of the two."),
            "insecureSkipVerify": titled(boolean(), "Skip certificate verification", "Unsafe. Anyone on the network path can read and change the API key and the prompts sent to this provider. Use a CA certificate instead.").default_val(false),
        },
    )
    .title("TLS")
    .desc("How the provider's certificate is checked.")
    .extra("x-sparkles-https", true)
    .extra("x-sparkles-kinds", json!(REMOTE));

    let mut order = vec![
        "kind",
        "endpoint",
        "apiKey",
        "connectTimeoutSecs",
        "concurrency",
        "requestsPerMinute",
        "budget",
        "headers",
        "keepAlive",
        "version",
        "promptCaching",
        "tls",
    ];
    order.extend(option_order.iter().copied());
    order.extend(["allowedModels", "models"]);
    let mut props = props! {
        "kind": titled(string_enum(&["ollama", "openai", "anthropic", "local"]), "Protocol", "The API protocol the provider uses. The local kind runs embedding models inside the server and needs no endpoint or key."),
        "endpoint": kinds(titled(uri(), "Endpoint", "The http or https base URL, without credentials, a query or a fragment. A private address requires --outbound-allow-private."), REMOTE),
        "apiKey": kinds(
            unset(
                closed_schema! {
                    *"secret": secret_name("API key", "The secret that holds the key. The key itself is stored with Set key or under API keys and is never shown."),
                }
                .title("API key")
                .desc("The name of the secret that holds the key. The key itself is never stored here."),
                "no key",
            ),
            REMOTE,
        ),
        "connectTimeoutSecs": kinds(seconds("Connect timeout", "How long opening a connection may take.").default_val(10), REMOTE),
        "concurrency": titled(int(), "Concurrent calls", "How many calls to this provider can run at once.").min(1.0).default_val(4),
        "requestsPerMinute": unset(titled(int(), "Requests per minute", "The most calls per minute. 0 means no limit.").min(0.0), "no limit"),
        "budget": ordered(
            &["tokensPerDay"],
            props! {
                "tokensPerDay": unset(unit(titled(int(), "Tokens per day", "The most input and output tokens per day. 0 blocks every call.").min(0.0), "tokens"), "no cap"),
            },
        )
        .title("Budget")
        .desc("Token limits for this provider."),
        "allowedModels": kinds(unset(titled(array(string().min_len(1)), "Allowed models", "The models role lists can use with this provider. When unset, any model is allowed.").extra("uniqueItems", true), "any model"), REMOTE),
        "headers": kinds(
            titled(map_of(string()), "Headers", "Extra request headers that are not secret. Headers that carry a key, such as Authorization, are rejected.")
                .extra("propertyNames", json!({ "pattern": "^[!#$%&'*+.^_`|~0-9A-Za-z-]+$" })),
            &["openai"],
        ),
        "keepAlive": kinds(unset(titled(string(), "Keep alive", "How long Ollama keeps the model loaded, as a duration such as 10m or 1h, or -1 to keep it loaded.").pattern("^(-1|-?[0-9]+|-?([0-9]+(\\.[0-9]+)?(ns|us|µs|ms|s|m|h))+)$"), "Ollama's default"), &["ollama"]),
        "version": kinds(titled(string(), "API version", "The anthropic-version header.").default_val("2023-06-01"), &["anthropic"]),
        "promptCaching": kinds(
            ordered(
                &["enabled", "ttl"],
                props! {
                    "enabled": titled(boolean(), "Prompt caching", "Mark the stable start of each prompt so that the provider caches it. A cached prefix is read at a tenth of the input price and written at 1.25 times it, or 2 times with the 1-hour TTL. An openai provider also takes `enabled`, false by default, in its JSON configuration: true sends an Ask repair as the first draft's user message unchanged followed by a second user message, so that OpenAI's own caching serves the repair.").default_val(true),
                    "ttl": kinds(titled(string_enum(&["5m", "1h"]), "Cache lifetime", "How long the provider keeps a cached prefix after its last use. The 1-hour TTL doubles the write price and pays when calls sharing a prefix come more than 5 minutes apart.").default_val("5m"), &["anthropic"]),
                },
            )
            .title("Prompt caching")
            .desc("Prompt caching of the Anthropic API. Each call's stable prefix (its system text, and a dataset's shared grounding) is marked for the provider's cache. The TTL applies to the anthropic kind only."),
            &["anthropic"],
        ),
        "tls": tls,
        "models": map_of(sref("ModelOptions"))
            .title("Per-model options")
            .desc("Options for each model by name. A model's entry overrides the provider defaults above."),
    };
    for m in ["allowedModels", "models"] {
        props[m]["x-sparkles-section"] = "Models".into();
    }
    for (k, v) in options.as_object().unwrap() {
        props[k] = v.clone().extra("x-sparkles-section", "Model defaults");
    }
    put(
        "ModelProviderSettings",
        closed(&["kind"], props)
            .extra("x-sparkles-order", json!(order))
            .doc("One provider of the model configuration: its protocol, endpoint, key and limits, the defaults of its models (the members in the `Model defaults` section) and the options of each model.", "server-settings"),
    );

    put(
        "ModelRolePair",
        closed_schema! {
            *"provider": titled(string(), "Provider", "A configured provider whose kind is not local."),
            *"model": titled(string().min_len(1), "Model", "A model of this provider that its allowed models permit."),
            "maxOutputTokens": unit(titled(int(), "Output tokens", "Limits answers from this entry to fewer tokens than the model's own limit.").min(1.0), "tokens"),
            "requestTimeoutSecs": seconds("Request timeout", "The timeout of this entry, in place of the model's."),
        }
        .extra("x-sparkles-order", json!(["provider", "model", "maxOutputTokens", "requestTimeoutSecs"]))
        .doc("One entry of a role list: a provider and model, with optional caps.", "server-settings"),
    );

    let roles: [(&str, &str, Option<&str>); 7] = [
        (
            "draft",
            "Drafts the first query for a question. The first entry is used, and the server moves to the next only on signals it verifies. Off when unset.",
            None,
        ),
        (
            "repair",
            "Drafts a new query after a diagnosis. Uses the draft list when unset. An empty list turns it off.",
            Some("draft"),
        ),
        (
            "summarize",
            "Writes the answer from the result rows. Off when unset.",
            None,
        ),
        (
            "community",
            "Writes GraphRAG community reports. Uses the summarize list when unset. An empty list turns it off.",
            Some("summarize"),
        ),
        (
            "extract",
            "Extracts facts from document chunks and drafts CSV mappings. Off when unset.",
            None,
        ),
        (
            "explain",
            "Writes the text of a query explanation. Off when unset.",
            None,
        ),
        ("optimize", "Proposes query rewrites. Off when unset.", None),
    ];
    let mut role_props = Map::new();
    for (r, d, fallback) in roles {
        let mut v = titled(sref_array("ModelRolePair"), r, d);
        if let Some(f) = fallback {
            v = v.extra("x-sparkles-fallback", f);
        }
        role_props.insert(r.into(), v);
    }
    let role_obj = closed(&[], J::Object(role_props))
        .title("Roles")
        .desc(
            "The provider and model pairs each step calls, in order. Each role list is one field.",
        )
        .extra("x-sparkles-order", json!(roles.map(|(r, _, _)| r)));

    let routing = ordered(
        &["complexityThreshold", "exampleScore"],
        props! {
            "complexityThreshold": titled(int(), "Complexity threshold", "Queries whose complexity score reaches this value start repair, or the next draft, at the second entry of the list. A dataset's assistant settings can override it.").min(0.0).default_val(8),
            "exampleScore": titled(num().min(0).max(1), "Example score", "The score from 0 to 1 the best stored example needs before its complexity counts.").default_val(0.8),
        },
    )
    .title("Routing")
    .desc("When a question starts at the second entry of a role list instead of the first.");

    let settings = ordered(
        &["providers", "roles", "routing"],
        props! {
            "providers": map_of(sref("ModelProviderSettings"))
                .title("Providers")
                .desc("Providers by name. Names can contain only letters, digits and the characters _ - .")
                .extra("propertyNames", json!({ "pattern": "^[A-Za-z0-9_.-]+$" })),
            "roles": role_obj,
            "routing": routing,
        },
    )
    .title("Model configuration");
    put(
        "ModelsSettings",
        settings.doc("The model configuration of `--model-config` and of the `models` kind of `/$/server/settings/models`: providers, role lists and routing. The web UI builds its form from this schema.", "server-settings"),
    );
}
