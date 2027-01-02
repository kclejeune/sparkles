//! The model configuration of spec C18 §3.4 and §3.7: named providers with their
//! endpoint, key reference and limits, and the ordered provider and model pairs of each
//! role. The operator declares it with `--model-config FILE`, and server administrators
//! may change it through `/api/v1/server/settings/models` (spec C19 §11) unless the settings
//! file locks the fields. Users with `admin` on a dataset only choose among the providers
//! by name, so they cannot point a configured key at an endpoint of their choice.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The protocol a provider speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Ollama's native `POST /api/chat`
    Ollama,
    /// `POST {endpoint}/chat/completions` of the OpenAI protocol
    Openai,
    /// Anthropic's `POST {endpoint}/v1/messages`
    Anthropic,
    /// embedding models run in the server process (spec F12); no endpoint, no chat
    Local,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Ollama => "ollama",
            Kind::Openai => "openai",
            Kind::Anthropic => "anthropic",
            Kind::Local => "local",
        }
    }
}

/// How the server constrains a response to a JSON Schema (§3.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Level {
    /// try `json-schema`, then `json-object`, then `text`, and remember the first that
    /// works for the pair
    Auto,
    /// the provider's schema-constrained output
    JsonSchema,
    /// JSON mode, with the schema as text in the prompt
    JsonObject,
    /// a single forced tool whose input is the schema
    Tool,
    /// a fenced block in plain text
    Text,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Auto => "auto",
            Level::JsonSchema => "json-schema",
            Level::JsonObject => "json-object",
            Level::Tool => "tool",
            Level::Text => "text",
        }
    }
}

/// The steps that call a model (§3.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Draft,
    Repair,
    Summarize,
    Community,
    Extract,
    Explain,
    Optimize,
}

impl Role {
    pub const ALL: [Role; 7] = [
        Role::Draft,
        Role::Repair,
        Role::Summarize,
        Role::Community,
        Role::Extract,
        Role::Explain,
        Role::Optimize,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Draft => "draft",
            Role::Repair => "repair",
            Role::Summarize => "summarize",
            Role::Community => "community",
            Role::Extract => "extract",
            Role::Explain => "explain",
            Role::Optimize => "optimize",
        }
    }

    pub fn parse(s: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|r| r.as_str() == s)
    }

    /// A role's inherited list when neither layer configures it explicitly.
    pub fn fallback(self) -> Option<Role> {
        match self {
            Role::Repair => Some(Role::Draft),
            Role::Community => Some(Role::Summarize),
            _ => None,
        }
    }
}

/// A key, named and never given: `{"secret": NAME}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretRef {
    pub secret: String,
}

/// Where a provider's CA certificate comes from: `{"file": PATH}` or
/// `{"secret": NAME}`. A certificate is never written into the configuration itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct CaCertRef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
}

/// The TLS options of one provider (spec C19 §11.6): a CA certificate trusted in
/// addition to the system's roots, or no certificate check at all.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct TlsConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_cert: Option<CaCertRef>,
    /// accept any certificate from this provider
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub insecure_skip_verify: bool,
}

/// Prices per million tokens, for estimates only. Writes default to 1.25 times
/// the input price for the shorter TTL and 2 times for one hour. Reads default
/// to the model rate or 0.1 times input. Explicit prices take precedence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Pricing {
    #[serde(default)]
    pub input_per_m_tok: f64,
    #[serde(default)]
    pub output_per_m_tok: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_per_m_tok: Option<f64>,
    #[serde(
        default,
        rename = "cacheWrite1hPerMTok",
        skip_serializing_if = "Option::is_none"
    )]
    pub cache_write_1h_per_m_tok: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_per_m_tok: Option<f64>,
}

impl Pricing {
    /// The price of a million tokens written to the cache with the 5-minute TTL.
    pub fn cache_write_5m(&self) -> f64 {
        self.cache_write_per_m_tok
            .unwrap_or(self.input_per_m_tok * 1.25)
    }

    /// The price of a million tokens written to the cache with the 1-hour TTL.
    pub fn cache_write_1h(&self) -> f64 {
        self.cache_write_1h_per_m_tok
            .unwrap_or(self.input_per_m_tok * 2.0)
    }

    /// The price of a million tokens read from the cache.
    pub fn cache_read(&self) -> f64 {
        self.cache_read_per_m_tok
            .unwrap_or(self.input_per_m_tok * 0.1)
    }
}

/// How long a provider keeps a cached prompt prefix after its last use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CacheTtl {
    #[default]
    #[serde(rename = "5m")]
    FiveMinutes,
    #[serde(rename = "1h")]
    OneHour,
}

impl CacheTtl {
    pub fn as_str(self) -> &'static str {
        match self {
            CacheTtl::FiveMinutes => "5m",
            CacheTtl::OneHour => "1h",
        }
    }
}

/// Provider-specific prompt caching (spec C18 §3.6). Only Anthropic takes a TTL.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PromptCaching {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<CacheTtl>,
}

/// How much a reasoning model thinks before it answers. The provider decides which
/// values a model accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl Effort {
    pub fn as_str(self) -> &'static str {
        match self {
            Effort::None => "none",
            Effort::Minimal => "minimal",
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::Xhigh => "xhigh",
            Effort::Max => "max",
        }
    }
}

/// Token caps per day.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Budget {
    /// input and output tokens together, per day
    pub tokens_per_day: Option<u64>,
}

/// Members that describe one model; each can be set on the provider as the default of
/// its models, or in an entry of its `models`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ModelOptions {
    pub context_tokens: Option<u64>,
    pub max_output_tokens: Option<u32>,
    pub temperature: Option<f64>,
    pub structured_output: Option<Level>,
    pub pricing: Option<Pricing>,
    pub request_timeout_secs: Option<f64>,
    /// OpenAI and Anthropic: the reasoning effort the request asks for. An openai model
    /// with an effort is a reasoning model, so its requests limit the output with
    /// `max_completion_tokens` and send a temperature only when one is set.
    pub reasoning_effort: Option<Effort>,
    /// Ollama: the context option (`num_ctx`)
    pub num_ctx: Option<u64>,
    /// local (spec F12): the Hugging Face repository of the model's snapshot
    pub repo: Option<String>,
    /// local: the snapshot's full 40-character commit
    pub revision: Option<String>,
    /// local: a snapshot directory the operator provides, instead of repo and revision
    pub path: Option<String>,
    /// local: `f32` or `bf16`
    pub dtype: Option<String>,
    /// local: threads of the model's inference pool
    pub threads: Option<usize>,
    /// local: seconds without work before the weights are dropped (0 keeps them)
    pub idle_unload_secs: Option<u64>,
    /// local: Matryoshka truncation of the vectors to this many components
    pub dimensions: Option<usize>,
    /// local: tokens per text, at most the model's own limit
    pub max_tokens: Option<usize>,
    /// local: text put before queries, replacing the snapshot's query prompt
    pub query_prefix: Option<String>,
    /// local: text put before stored documents, replacing the snapshot's prompt
    pub document_prefix: Option<String>,
}

impl ModelOptions {
    /// `self` with the members it leaves out taken from `base`.
    fn over(&self, base: &ModelOptions) -> ModelOptions {
        ModelOptions {
            context_tokens: self.context_tokens.or(base.context_tokens),
            max_output_tokens: self.max_output_tokens.or(base.max_output_tokens),
            temperature: self.temperature.or(base.temperature),
            structured_output: self.structured_output.or(base.structured_output),
            pricing: self.pricing.or(base.pricing),
            request_timeout_secs: self.request_timeout_secs.or(base.request_timeout_secs),
            reasoning_effort: self.reasoning_effort.or(base.reasoning_effort),
            num_ctx: self.num_ctx.or(base.num_ctx),
            repo: self.repo.clone().or_else(|| base.repo.clone()),
            revision: self.revision.clone().or_else(|| base.revision.clone()),
            path: self.path.clone().or_else(|| base.path.clone()),
            dtype: self.dtype.clone().or_else(|| base.dtype.clone()),
            threads: self.threads.or(base.threads),
            idle_unload_secs: self.idle_unload_secs.or(base.idle_unload_secs),
            dimensions: self.dimensions.or(base.dimensions),
            max_tokens: self.max_tokens.or(base.max_tokens),
            query_prefix: self
                .query_prefix
                .clone()
                .or_else(|| base.query_prefix.clone()),
            document_prefix: self
                .document_prefix
                .clone()
                .or_else(|| base.document_prefix.clone()),
        }
    }
}

/// One provider: an endpoint with its key and limits. Unknown members reach the
/// flattened [`ModelOptions`], which refuses them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfig {
    pub kind: Kind,
    /// empty for the local kind
    #[serde(default)]
    pub endpoint: String,
    pub api_key: Option<SecretRef>,
    pub connect_timeout_secs: Option<f64>,
    pub concurrency: Option<usize>,
    pub requests_per_minute: Option<u32>,
    pub budget: Option<Budget>,
    pub allowed_models: Option<Vec<String>>,
    #[serde(default)]
    pub models: BTreeMap<String, ModelOptions>,
    /// Ollama: how long it keeps the model loaded
    pub keep_alive: Option<String>,
    /// OpenAI protocol: extra headers that are not secret
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Anthropic: the `anthropic-version` header value
    pub version: Option<String>,
    /// Controls Anthropic breakpoints, OpenAI routing, Gemini writes and
    /// follow-up message boundaries for the OpenAI protocol.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_caching: Option<PromptCaching>,
    /// how the provider's certificate is checked (https endpoints only)
    pub tls: Option<TlsConfig>,
    /// the defaults of this provider's models
    #[serde(flatten)]
    pub defaults: ModelOptions,
}

/// The defaults of §3.4.
pub const DEFAULT_CONTEXT_TOKENS: u64 = 8192;
pub const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 2048;
pub const DEFAULT_REQUEST_TIMEOUT_SECS: f64 = 60.0;
pub const DEFAULT_CONNECT_TIMEOUT_SECS: f64 = 10.0;
pub const DEFAULT_CONCURRENCY: usize = 4;
pub const DEFAULT_ANTHROPIC_VERSION: &str = "2023-06-01";

/// The members of one model after the provider's defaults and the documented ones.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    pub context_tokens: u64,
    pub max_output_tokens: u32,
    /// `None`: the parameter is not sent
    pub temperature: Option<f64>,
    pub structured_output: Level,
    pub pricing: Option<Pricing>,
    pub request_timeout_secs: f64,
    pub reasoning_effort: Option<Effort>,
    pub num_ctx: Option<u64>,
}

impl ProviderConfig {
    /// The members of `model`, from its entry, the provider's defaults and §3.4.
    pub fn model(&self, model: &str) -> Resolved {
        let o = self
            .models
            .get(model)
            .cloned()
            .unwrap_or_default()
            .over(&self.defaults);
        Resolved {
            context_tokens: o.context_tokens.unwrap_or(DEFAULT_CONTEXT_TOKENS),
            max_output_tokens: o.max_output_tokens.unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS),
            // drafts run deterministic; current Claude models and OpenAI reasoning
            // models refuse the parameter, so they send it only when it is set
            temperature: match self.kind {
                Kind::Anthropic => o.temperature,
                Kind::Openai if o.reasoning_effort.is_some() => o.temperature,
                _ => Some(o.temperature.unwrap_or(0.0)),
            },
            structured_output: o.structured_output.unwrap_or(Level::Auto),
            pricing: o.pricing.map(|mut price| {
                // Match the evaluation rate tables. Explicit prices, including
                // zero, win. Compatible gateways retain the generic default.
                let factor = match (self.kind, model) {
                    (Kind::Anthropic, "claude-sonnet-5-5" | "claude-opus-5-5") => Some(0.05),
                    (Kind::Anthropic, "claude-fable-5-1") => Some(0.025),
                    (Kind::Openai, "gpt-6.1-terra" | "gpt-6.1-sol" | "gpt-6.2-sol")
                        if self.chat_upstream("api.openai.com") =>
                    {
                        Some(0.05)
                    }
                    (Kind::Openai, "gemini-4-hydrogen" | "gemini-4-neon" | "gemini-helium")
                        if self.chat_upstream("generativelanguage.googleapis.com") =>
                    {
                        Some(0.05)
                    }
                    _ => None,
                };
                if let Some(factor) = factor {
                    price
                        .cache_read_per_m_tok
                        .get_or_insert(price.input_per_m_tok * factor);
                }
                price
            }),
            request_timeout_secs: o
                .request_timeout_secs
                .unwrap_or(DEFAULT_REQUEST_TIMEOUT_SECS),
            reasoning_effort: o.reasoning_effort,
            num_ctx: o.num_ctx,
        }
    }

    /// The TTL of Anthropic cache breakpoints, or `None` for other providers and
    /// when the configuration disables caching.
    pub fn cache_ttl(&self) -> Option<CacheTtl> {
        if self.kind != Kind::Anthropic {
            return None;
        }
        let c = self.prompt_caching.unwrap_or_default();
        c.enabled.unwrap_or(true).then(|| c.ttl.unwrap_or_default())
    }

    /// The protocol alone does not identify the provider. The evaluation proxy
    /// names its upstream explicitly on the shared loopback route.
    pub(super) fn chat_upstream(&self, host: &str) -> bool {
        if self.kind != Kind::Openai {
            return false;
        }
        let Ok(url) = url::Url::parse(&self.endpoint) else {
            return false;
        };
        match (url.scheme(), url.host_str()) {
            ("https", Some(h)) => h == host,
            ("http", Some("127.0.0.1")) => self.headers.iter().any(|(name, value)| {
                name.eq_ignore_ascii_case("X-Sparkles-Upstream") && value == host
            }),
            _ => false,
        }
    }

    fn is_gemini_model(model: &str) -> bool {
        model.starts_with("gemini-")
    }

    /// Gemini turns require an explicit opt-in, including on compatible proxies.
    pub fn gemini_turns(&self, model: &str) -> bool {
        Self::is_gemini_model(model) && self.follows_up()
    }

    /// Only Google's endpoint and its evaluation proxy accept this extension.
    pub(super) fn gemini_cache_opt_out(
        &self,
        model: &str,
        role: Option<Role>,
        shared_prefix: bool,
    ) -> bool {
        // Probes and single answers have no reusable follow-up. Extraction and
        // community batches can share prefixes just like drafts and repairs.
        let one_off = matches!(role, None | Some(Role::Explain | Role::Optimize))
            || (role == Some(Role::Summarize) && !shared_prefix);
        (one_off || self.prompt_caching.and_then(|c| c.enabled) == Some(false))
            && Self::is_gemini_model(model)
            && self.chat_upstream("generativelanguage.googleapis.com")
    }

    /// Whether Ask should use OpenAI's shared system prefix and routing key.
    pub fn accepts_prompt_cache_key(&self, model: &str) -> bool {
        !Self::is_gemini_model(model)
            && self.prompt_caching.and_then(|c| c.enabled) != Some(false)
            && self.chat_upstream("api.openai.com")
    }

    /// Whether an `openai` provider receives a prompt's follow-up form, in which a repair
    /// repeats the first draft's user message unchanged and adds its own text as a second
    /// user message. This lets the repair reuse the question as well as the common
    /// dataset context. It is off unless `promptCaching.enabled` is true, since
    /// it changes the prompt's shape.
    pub fn follows_up(&self) -> bool {
        self.kind == Kind::Openai && self.prompt_caching.and_then(|c| c.enabled) == Some(true)
    }

    /// Whether certificate checks are off for this provider.
    pub fn insecure(&self) -> bool {
        self.tls.as_ref().is_some_and(|t| t.insecure_skip_verify)
    }

    /// The names of the secrets the provider reads: its key's and its CA certificate's.
    pub fn secret_names(&self) -> impl Iterator<Item = &str> {
        self.api_key.iter().map(|k| k.secret.as_str()).chain(
            self.tls
                .as_ref()
                .and_then(|t| t.ca_cert.as_ref())
                .and_then(|c| c.secret.as_deref()),
        )
    }

    /// Whether role lists may name `model` with this provider.
    pub fn allows(&self, model: &str) -> bool {
        self.allowed_models
            .as_ref()
            .is_none_or(|a| a.iter().any(|m| m == model))
    }
}

/// One entry of a role list.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Pair {
    pub provider: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_timeout_secs: Option<OrderedSecs>,
}

impl Pair {
    pub fn new(provider: &str, model: &str) -> Pair {
        Pair {
            provider: provider.into(),
            model: model.into(),
            max_output_tokens: None,
            request_timeout_secs: None,
        }
    }

    /// `PROVIDER/MODEL` (the model may hold `/` itself).
    pub fn parse(s: &str) -> Option<Pair> {
        let (p, m) = s.split_once('/')?;
        (!p.is_empty() && !m.is_empty()).then(|| Pair::new(p, m))
    }

    pub fn label(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }
}

/// Seconds as a JSON number that can be compared and hashed (whole milliseconds).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OrderedSecs(pub u64);

impl OrderedSecs {
    pub fn secs(self) -> f64 {
        self.0 as f64 / 1000.0
    }
}

impl Serialize for OrderedSecs {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_f64(self.secs())
    }
}

impl<'de> Deserialize<'de> for OrderedSecs {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<OrderedSecs, D::Error> {
        let f = f64::deserialize(d)?;
        if !(f.is_finite() && f > 0.0) {
            return Err(serde::de::Error::custom(
                "requestTimeoutSecs must be a positive number",
            ));
        }
        Ok(OrderedSecs((f * 1000.0).round() as u64))
    }
}

/// Routing settings of §5.5 (read by the escalation of Phase 2).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Routing {
    pub complexity_threshold: Option<u32>,
    pub example_score: Option<f64>,
}

/// The whole configuration.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ModelsConfig {
    /// `false` turns off every AI feature that calls a provider and refuses the requests
    /// to the providers; embedding models that run in the server process keep working
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderConfig>,
    #[serde(default)]
    pub roles: BTreeMap<Role, Vec<Pair>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<Routing>,
}

/// The members a provider may have: its own and the model defaults it flattens.
pub const PROVIDER_MEMBERS: &[&str] = &[
    "kind",
    "endpoint",
    "apiKey",
    "connectTimeoutSecs",
    "concurrency",
    "requestsPerMinute",
    "budget",
    "allowedModels",
    "models",
    "keepAlive",
    "headers",
    "version",
    "promptCaching",
    "tls",
    "contextTokens",
    "maxOutputTokens",
    "temperature",
    "structuredOutput",
    "pricing",
    "requestTimeoutSecs",
    "reasoningEffort",
    "numCtx",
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

/// A check that fails at one field of the configuration. Its message is the check's
/// own, and `path` names the field below the configuration's root, such as
/// `["providers", "claude", "models", "m", "temperature"]`, so a form can show the
/// message beside the field (spec C19 §11.3).
#[derive(Debug)]
pub struct FieldError {
    pub path: Vec<String>,
    msg: String,
}

impl std::fmt::Display for FieldError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for FieldError {}

fn field_err(path: &[&str], msg: String) -> anyhow::Error {
    FieldError {
        path: path.iter().map(|s| s.to_string()).collect(),
        msg,
    }
    .into()
}

/// Return a [`FieldError`] at the field the members name, with a formatted message.
macro_rules! fail {
    ([$($p:expr),* $(,)?], $($arg:tt)+) => {
        return Err(field_err(&[$(AsRef::<str>::as_ref(&$p)),*], format!($($arg)+)))
    };
    ($path:expr, $($arg:tt)+) => {{
        let path: Vec<String> = $path;
        let path: Vec<&str> = path.iter().map(String::as_str).collect();
        return Err(field_err(&path, format!($($arg)+)))
    }};
}

/// `e` as a [`FieldError`] below `base`: a field error's path is put after `base`, and
/// any other error names `base` itself. Call it before adding context, which a
/// downcast would drop.
fn under(e: anyhow::Error, base: &[&str]) -> anyhow::Error {
    let mut path: Vec<String> = base.iter().map(|s| s.to_string()).collect();
    match e.downcast::<FieldError>() {
        Ok(f) => {
            path.extend(f.path);
            FieldError { path, msg: f.msg }.into()
        }
        Err(e) => FieldError {
            path,
            msg: format!("{e:#}"),
        }
        .into(),
    }
}

/// The field that makes `v` an invalid model configuration, when the check that refuses
/// it names one.
pub fn invalid_field(v: &serde_json::Value) -> Option<Vec<String>> {
    let e = ModelsConfig::from_value(v).err()?;
    e.chain()
        .find_map(|c| c.downcast_ref::<FieldError>())
        .map(|f| f.path.clone())
}

/// Refuse unknown provider members, which serde's `flatten` would ignore.
fn known_members(cfg: &serde_json::Value) -> Result<()> {
    if let Some(ps) = cfg.get("providers").and_then(|p| p.as_object()) {
        for (name, p) in ps {
            if let Some(o) = p.as_object()
                && let Some(k) = o.keys().find(|k| !PROVIDER_MEMBERS.contains(&k.as_str()))
            {
                fail!(
                    ["providers", name, k],
                    "provider {name}: unknown field `{k}`, expected one of {}",
                    PROVIDER_MEMBERS.join(", ")
                );
            }
        }
    }
    Ok(())
}

/// Refuse an `apiKey` that is not `{"secret": NAME}` without quoting it, since a key's
/// value pasted there must not reach an error message.
fn key_references(cfg: &serde_json::Value) -> Result<()> {
    if let Some(ps) = cfg.get("providers").and_then(|p| p.as_object()) {
        for (name, p) in ps {
            let Some(k) = p.get("apiKey") else {
                continue;
            };
            let ok = k.is_null()
                || k.as_object().is_some_and(|o| {
                    o.len() == 1 && o.get("secret").is_some_and(serde_json::Value::is_string)
                });
            if !ok {
                fail!(
                    ["providers", name, "apiKey"],
                    "provider {name}: apiKey must be {{\"secret\": NAME}}; a key's value is stored with PUT /api/v1/server/secrets/{{name}} or --model-secret"
                );
            }
        }
    }
    Ok(())
}

/// The members of a provider's `tls`.
pub const TLS_MEMBERS: &[&str] = &["caCert", "insecureSkipVerify"];

/// Refuse a `tls.caCert` that is not a reference with a message that says what to write
/// instead, since a PEM text pasted there would otherwise meet serde's terse error.
fn ca_cert_references(cfg: &serde_json::Value) -> Result<()> {
    if let Some(ps) = cfg.get("providers").and_then(|p| p.as_object()) {
        for (name, p) in ps {
            let Some(c) = p.get("tls").and_then(|t| t.get("caCert")) else {
                continue;
            };
            let ok = c.is_null()
                || c.as_object().is_some_and(|o| {
                    !o.is_empty()
                        && o.iter()
                            .all(|(k, v)| matches!(k.as_str(), "file" | "secret") && v.is_string())
                });
            if !ok {
                fail!(
                    ["providers", name, "tls", "caCert"],
                    "provider {name}: tls.caCert must be {{\"file\": PATH}} or {{\"secret\": NAME}}; the certificate itself is never written into the configuration"
                );
            }
        }
    }
    Ok(())
}

/// Whether `name` may name a secret (`--model-secret NAME=…`, `apiKey.secret` and the
/// files of runtime secrets): 1 to 128 letters, digits, `_`, `-` and `.`, not starting
/// with `.` or `-`.
pub fn check_secret_name(name: &str) -> std::result::Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
        && !name.starts_with(['.', '-']);
    if ok {
        Ok(())
    } else {
        Err(format!(
            "secret name {name:?}: use 1 to 128 letters, digits, '_', '-' and '.', not starting with '.' or '-'"
        ))
    }
}

/// A configuration file: `{"models": {...}}`, as §3.4 writes it, or the inner object.
#[derive(Deserialize)]
#[serde(untagged)]
enum File {
    Wrapped { models: ModelsConfig },
    Bare(ModelsConfig),
}

impl ModelsConfig {
    /// Parse and check a configuration file's text.
    pub fn parse(text: &str) -> Result<ModelsConfig> {
        // untagged enums hide the reason of a failure: try the wrapped form first when
        // the object has a `models` member, and report that form's error
        let v: serde_json::Value = serde_json::from_str(text).context("not JSON")?;
        Self::parse_document(v)
    }

    fn parse_document(v: serde_json::Value) -> Result<ModelsConfig> {
        known_members(v.get("models").unwrap_or(&v))?;
        key_references(v.get("models").unwrap_or(&v))?;
        ca_cert_references(v.get("models").unwrap_or(&v))?;
        let cfg = if v.get("models").is_some() {
            match serde_json::from_value::<File>(v.clone()) {
                Ok(File::Wrapped { models }) | Ok(File::Bare(models)) => models,
                Err(_) => serde_json::from_value::<ModelsConfig>(v["models"].clone())?,
            }
        } else {
            serde_json::from_value::<ModelsConfig>(v)?
        };
        cfg.validate()?;
        Ok(cfg)
    }

    /// Read and check `path`.
    pub fn load(path: &std::path::Path) -> Result<ModelsConfig> {
        Ok(ModelsConfig::load_value(path)?.0)
    }

    /// Read and check `path`, and answer the configuration with its JSON object, the
    /// inner object of the wrapped form (the declared layer of spec C19 §11.1).
    pub fn load_value(path: &std::path::Path) -> Result<(ModelsConfig, serde_json::Value)> {
        let read = || -> Result<(ModelsConfig, serde_json::Value)> {
            let v = crate::config::read_value(path)?;
            let cfg = ModelsConfig::parse_document(v.clone())?;
            let inner = match v {
                serde_json::Value::Object(mut m) if m.contains_key("models") => {
                    m.remove("models").unwrap_or_default()
                }
                v => v,
            };
            Ok((cfg, inner))
        };
        read().with_context(|| format!("model configuration {}", path.display()))
    }

    /// Check the bare form of a configuration, as the `models` settings kind holds it:
    /// only `enabled`, `providers`, `roles` and `routing` at the top.
    pub fn from_value(v: &serde_json::Value) -> Result<ModelsConfig> {
        let Some(m) = v.as_object() else {
            bail!("the model configuration must be a JSON object");
        };
        if let Some(k) = m
            .keys()
            .find(|k| !matches!(k.as_str(), "enabled" | "providers" | "roles" | "routing"))
        {
            fail!(
                [k],
                "unknown field `{k}`, expected one of enabled, providers, roles, routing"
            );
        }
        known_members(v)?;
        key_references(v)?;
        ca_cert_references(v)?;
        let cfg: ModelsConfig = serde_json::from_value(v.clone())?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Whether features may use the providers.
    pub fn is_enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }

    /// The checks of §3.4 and §3.7.
    pub fn validate(&self) -> Result<()> {
        for (name, p) in &self.providers {
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
            {
                fail!(
                    ["providers", name],
                    "provider name {name:?}: use letters, digits, '_', '-' and '.'"
                );
            }
            if p.kind == Kind::Local {
                check_local(p)
                    .map_err(|e| under(e, &["providers", name]))
                    .with_context(|| format!("provider {name}"))?;
            } else {
                check_endpoint(&p.endpoint)
                    .map_err(|e| under(e, &["providers", name, "endpoint"]))
                    .with_context(|| format!("provider {name}"))?;
            }
            if let Some(k) = &p.api_key {
                if k.secret.is_empty() {
                    fail!(
                        ["providers", name, "apiKey", "secret"],
                        "provider {name}: apiKey names an empty secret"
                    );
                }
                if let Err(e) = check_secret_name(&k.secret) {
                    fail!(
                        ["providers", name, "apiKey", "secret"],
                        "provider {name}: apiKey: {e}"
                    );
                }
            }
            for (h, v) in &p.headers {
                let lower = h.to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "authorization" | "x-api-key" | "api-key" | "proxy-authorization"
                ) {
                    fail!(
                        ["providers", name, "headers", h],
                        "provider {name}: the header {h} carries a key; name the key with apiKey and a secret"
                    );
                }
                if axum::http::HeaderName::from_bytes(h.as_bytes()).is_err()
                    || axum::http::HeaderValue::from_str(v).is_err()
                {
                    fail!(
                        ["providers", name, "headers", h],
                        "provider {name}: invalid header {h}"
                    );
                }
            }
            if let Some(t) = &p.tls {
                check_tls(t, &p.endpoint)
                    .map_err(|e| under(e, &["providers", name]))
                    .with_context(|| format!("provider {name}"))?;
            }
            if p.keep_alive.is_some() && p.kind != Kind::Ollama {
                fail!(
                    ["providers", name, "keepAlive"],
                    "provider {name}: keepAlive applies to the ollama kind only"
                );
            }
            if !p.headers.is_empty() && p.kind != Kind::Openai {
                fail!(
                    ["providers", name, "headers"],
                    "provider {name}: headers apply to the openai kind only"
                );
            }
            if p.version.is_some() && p.kind != Kind::Anthropic {
                fail!(
                    ["providers", name, "version"],
                    "provider {name}: version applies to the anthropic kind only"
                );
            }
            if p.prompt_caching.is_some_and(|c| c.ttl.is_some()) && p.kind != Kind::Anthropic {
                fail!(
                    ["providers", name, "promptCaching", "ttl"],
                    "provider {name}: promptCaching.ttl applies to the anthropic kind only"
                );
            }
            if p.prompt_caching.is_some() && !matches!(p.kind, Kind::Anthropic | Kind::Openai) {
                fail!(
                    ["providers", name, "promptCaching"],
                    "provider {name}: promptCaching applies to the anthropic and openai kinds only"
                );
            }
            if p.concurrency == Some(0) {
                fail!(
                    ["providers", name, "concurrency"],
                    "provider {name}: concurrency must be at least 1"
                );
            }
            for (m, o) in std::iter::once(("(defaults)", &p.defaults))
                .chain(p.models.iter().map(|(m, o)| (m.as_str(), o)))
            {
                // the defaults are members of the provider itself
                let base: Vec<&str> = if m == "(defaults)" {
                    vec!["providers", name]
                } else {
                    vec!["providers", name, "models", m]
                };
                let at = |member: &str| {
                    let mut v: Vec<String> = base.iter().map(|s| s.to_string()).collect();
                    v.push(member.to_string());
                    v
                };
                check_options(o)
                    .map_err(|e| under(e, &base))
                    .with_context(|| format!("provider {name}, model {m}"))?;
                if p.kind != Kind::Local
                    && let Some(member) = local_member_elsewhere(o)
                {
                    fail!(
                        at(member),
                        "provider {name}, model {m}: repo, revision, path, dtype, threads, idleUnloadSecs, dimensions, maxTokens, queryPrefix and documentPrefix apply to the local kind only"
                    );
                }
                if o.reasoning_effort.is_some() && !matches!(p.kind, Kind::Openai | Kind::Anthropic)
                {
                    fail!(
                        at("reasoningEffort"),
                        "provider {name}, model {m}: reasoningEffort applies to the openai and anthropic kinds only"
                    );
                }
                if o.num_ctx.is_some() && p.kind != Kind::Ollama {
                    fail!(
                        at("numCtx"),
                        "provider {name}, model {m}: numCtx applies to the ollama kind only"
                    );
                }
                if o.structured_output == Some(Level::JsonObject) && p.kind == Kind::Anthropic {
                    fail!(
                        at("structuredOutput"),
                        "provider {name}, model {m}: the anthropic kind offers no json-object level"
                    );
                }
                if o.structured_output == Some(Level::Tool) && p.kind == Kind::Ollama {
                    fail!(
                        at("structuredOutput"),
                        "provider {name}, model {m}: the ollama kind offers no tool level"
                    );
                }
            }
            if let Some(t) = p.connect_timeout_secs
                && !(t.is_finite() && t > 0.0)
            {
                fail!(
                    ["providers", name, "connectTimeoutSecs"],
                    "provider {name}: timeouts must be positive numbers of seconds"
                );
            }
        }
        for (role, list) in &self.roles {
            for (i, pair) in list.iter().enumerate() {
                let i = i.to_string();
                let r = role.as_str();
                let Some(p) = self.providers.get(&pair.provider) else {
                    fail!(
                        ["roles", r, i, "provider"],
                        "role {}: no provider named {:?} is defined",
                        role.as_str(),
                        pair.provider
                    );
                };
                if pair.model.is_empty() {
                    fail!(
                        ["roles", r, i, "model"],
                        "role {}: an entry names no model",
                        role.as_str()
                    );
                }
                if p.kind == Kind::Local {
                    fail!(
                        ["roles", r, i, "provider"],
                        "role {}: provider {} is of the local kind, which computes embeddings and does not answer prompts",
                        role.as_str(),
                        pair.provider
                    );
                }
                if !p.allows(&pair.model) {
                    fail!(
                        ["roles", r, i, "model"],
                        "role {}: provider {} does not allow the model {:?} (allowedModels)",
                        role.as_str(),
                        pair.provider,
                        pair.model
                    );
                }
                if pair.max_output_tokens == Some(0) {
                    fail!(
                        ["roles", r, i, "maxOutputTokens"],
                        "role {}: maxOutputTokens must be at least 1",
                        role.as_str()
                    );
                }
            }
        }
        Ok(())
    }

    /// The pairs of `role`: its own list, or its fallback when absent. An explicit
    /// empty list turns the role off (C18 §3.7 and C22 §3.3).
    pub fn pairs(&self, role: Role) -> &[Pair] {
        self.roles
            .get(&role)
            .or_else(|| role.fallback().and_then(|r| self.roles.get(&r)))
            .map_or(&[], |l| l)
    }
}

fn check_options(o: &ModelOptions) -> Result<()> {
    if o.context_tokens == Some(0) {
        fail!(["contextTokens"], "contextTokens must be at least 1");
    }
    if o.max_output_tokens == Some(0) {
        fail!(["maxOutputTokens"], "maxOutputTokens must be at least 1");
    }
    if let Some(t) = o.temperature
        && !(t.is_finite() && (0.0..=2.0).contains(&t))
    {
        fail!(["temperature"], "temperature must be between 0 and 2");
    }
    if let Some(t) = o.request_timeout_secs
        && !(t.is_finite() && t > 0.0)
    {
        fail!(
            ["requestTimeoutSecs"],
            "requestTimeoutSecs must be a positive number of seconds"
        );
    }
    if let Some(p) = o.pricing
        && ![
            Some(p.input_per_m_tok),
            Some(p.output_per_m_tok),
            p.cache_write_per_m_tok,
            p.cache_write_1h_per_m_tok,
            p.cache_read_per_m_tok,
        ]
        .into_iter()
        .flatten()
        .all(|x| x.is_finite() && x >= 0.0)
    {
        fail!(["pricing"], "pricing must hold non-negative numbers");
    }
    Ok(())
}

/// A provider's `tls`: options for an `https` endpoint only, and a CA certificate named
/// by an absolute file path or a secret.
fn check_tls(t: &TlsConfig, endpoint: &str) -> Result<()> {
    let https = endpoint
        .get(..8)
        .is_some_and(|s| s.eq_ignore_ascii_case("https://"));
    if (t.ca_cert.is_some() || t.insecure_skip_verify) && !https {
        fail!(
            ["tls"],
            "tls applies to https endpoints only, and {endpoint:?} is not one"
        );
    }
    if let Some(c) = &t.ca_cert {
        match (&c.file, &c.secret) {
            (Some(f), None) => {
                if !std::path::Path::new(f).is_absolute() {
                    fail!(
                        ["tls", "caCert", "file"],
                        "tls.caCert.file {f:?}: use an absolute path"
                    );
                }
            }
            (None, Some(s)) => {
                if let Err(e) = check_secret_name(s) {
                    fail!(["tls", "caCert", "secret"], "tls.caCert: {e}");
                }
            }
            _ => fail!(
                ["tls", "caCert"],
                "tls.caCert names either a file or a secret"
            ),
        }
    }
    Ok(())
}

/// The local kind (spec F12): no endpoint or key, and each model names a snapshot by
/// `repo` and a pinned `revision`, or by `path`. The other kinds take none of the local
/// members.
fn check_local(p: &ProviderConfig) -> Result<()> {
    if !p.endpoint.is_empty() {
        fail!(["endpoint"], "the local kind takes no endpoint");
    }
    if p.api_key.is_some() {
        fail!(["apiKey"], "the local kind takes no apiKey");
    }
    for (m, o) in &p.models {
        let o = o.over(&p.defaults);
        let what = format!("model {m}");
        match (&o.repo, &o.revision, &o.path) {
            (Some(r), Some(v), None) => {
                if let Err(e) = sparkles_modelstore::check_repo(r) {
                    fail!(["models", m, "repo"], "{what}: {e}");
                }
                if !sparkles_modelstore::is_pinned(v) {
                    fail!(
                        ["models", m, "revision"],
                        "{what}: revision must be a full 40-character commit id, not {v:?}"
                    );
                }
            }
            (None, None, Some(path)) => {
                if !std::path::Path::new(path).is_absolute() {
                    fail!(["models", m, "path"], "{what}: path must be absolute");
                }
            }
            _ => fail!(["models", m], "{what}: give repo and revision, or path"),
        }
        if let Some(d) = &o.dtype
            && !matches!(d.as_str(), "f32" | "bf16")
        {
            fail!(["models", m, "dtype"], "{what}: dtype must be f32 or bf16");
        }
        if o.threads.is_some_and(|t| t == 0 || t > 256) {
            fail!(["models", m, "threads"], "{what}: threads must be 1 to 256");
        }
        if o.dimensions == Some(0) || o.max_tokens.is_some_and(|t| t < 2) {
            let member = if o.dimensions == Some(0) {
                "dimensions"
            } else {
                "maxTokens"
            };
            fail!(
                ["models", m, member],
                "{what}: dimensions must be at least 1 and maxTokens at least 2"
            );
        }
        for (member, t) in [
            ("queryPrefix", &o.query_prefix),
            ("documentPrefix", &o.document_prefix),
        ] {
            if t.as_ref().is_some_and(|t| t.len() > 4096) {
                fail!(
                    ["models", m, member],
                    "{what}: queryPrefix and documentPrefix take at most 4096 bytes"
                );
            }
        }
    }
    Ok(())
}

/// The first member of the local kind that a provider of another kind sets.
fn local_member_elsewhere(o: &ModelOptions) -> Option<&'static str> {
    [
        ("repo", o.repo.is_some()),
        ("revision", o.revision.is_some()),
        ("path", o.path.is_some()),
        ("dtype", o.dtype.is_some()),
        ("threads", o.threads.is_some()),
        ("idleUnloadSecs", o.idle_unload_secs.is_some()),
        ("dimensions", o.dimensions.is_some()),
        ("maxTokens", o.max_tokens.is_some()),
        ("queryPrefix", o.query_prefix.is_some()),
        ("documentPrefix", o.document_prefix.is_some()),
    ]
    .into_iter()
    .find_map(|(m, set)| set.then_some(m))
}

/// An endpoint is an absolute `http` or `https` URL without credentials, a query or a
/// fragment.
fn check_endpoint(e: &str) -> Result<()> {
    let iri = oxiri::Iri::parse(e).map_err(|err| anyhow::anyhow!("endpoint {e:?}: {err}"))?;
    if !matches!(iri.scheme(), "http" | "https") {
        bail!("endpoint {e:?}: use an http or https URL");
    }
    match iri.authority() {
        None | Some("") => bail!("endpoint {e:?}: the URL names no host"),
        Some(a) if a.contains('@') => {
            bail!(
                "endpoint {e:?}: the URL holds credentials; name the key with apiKey and a secret"
            )
        }
        _ => {}
    }
    if iri.query().is_some() || iri.fragment().is_some() {
        bail!("endpoint {e:?}: the URL must have no query or fragment");
    }
    Ok(())
}

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
