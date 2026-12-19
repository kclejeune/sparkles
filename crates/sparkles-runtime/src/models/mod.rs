//! Model providers and role lists (spec C18 §3.4 to §3.7).
//!
//! The operator defines named providers of three kinds (Ollama, the OpenAI protocol,
//! Anthropic) in `--model-config FILE`, names their keys as secrets with
//! `--model-secret NAME=env:VAR|file:PATH`, and gives each role (`draft`, `repair`,
//! `summarize`, `extract`, `explain`, `optimize`) an ordered list of provider and model
//! pairs. [`Models`] holds that configuration with the state of each provider: its
//! concurrency slots, its request spacing, its daily token count, and the
//! structured-output level detected for each pair.
//!
//! The entry point for a step that needs a model is [`Models::call`]: one answer from
//! one pair, matching an [`OutputSchema`], with the degradation of §3.6 and a
//! [`StepRecord`] of what it cost. The pipeline of §4 (`crate::ask`) chooses the pair
//! from [`Models::pairs`]. Nothing here chooses between pairs: escalation is the
//! caller's (§5.5).
//!
//! Keys are read from their secrets for each request. They never appear in a response,
//! a log line or an error message. The configuration is the `models` settings kind of
//! spec C19 §11: the operator's `--model-config` with the changes that server
//! administrators make through `/$/server/settings/models`, and a secret's runtime value
//! stored through `/$/server/secrets/{name}` overrides its `--model-secret` source
//! (`crate::settings::server`).

pub mod admission;
#[doc(hidden)]
pub mod client;
mod config;
pub mod http;
#[cfg(any(test, feature = "failpoints"))]
pub mod mock;
#[cfg(any(feature = "auth", test))]
pub mod presets;
mod structured;

#[doc(hidden)]
pub use client::body_bytes;
#[cfg(any(test, feature = "failpoints"))]
pub use client::test_hooks::OnAbandonedWorkerHook;
pub use client::{CallError, ChatRequest, Message, Part};
pub use config::{
    CacheTtl, DEFAULT_CONTEXT_TOKENS, Kind, Level, ModelsConfig, PROVIDER_MEMBERS, Pair,
    ProviderConfig, Role, Routing, TLS_MEMBERS, check_secret_name, invalid_field,
};
#[doc(hidden)]
pub use structured::validate;
pub use structured::{OutputSchema, fenced};

use anyhow::{Context, Result};
use parking_lot::{Condvar, Mutex};
use serde_json::{Value, json};
use sparkles::vector::embed::SecretSource;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

/// `--model-config` and `--model-secret`, shared by `serve` and `ask`.
#[derive(clap::Args, Clone, Debug, Default)]
pub struct ModelArgs {
    /// The model providers and role lists, as JSON (spec C18 §3.4): `{"models":
    /// {"providers": {...}, "roles": {...}}}`. For serve, this is the declared layer,
    /// which server administrators may change at runtime (spec C19 §11)
    #[arg(long, value_name = "FILE")]
    pub model_config: Option<std::path::PathBuf>,
    /// A secret a provider may name as its API key (`"apiKey": {"secret": NAME}`), read
    /// from an environment variable or a file at each request: NAME=env:VARIABLE or
    /// NAME=file:PATH (repeatable)
    #[arg(long, value_name = "NAME=SOURCE")]
    pub model_secret: Vec<String>,
}

impl ModelArgs {
    /// The providers, or `None` without `--model-config`. Requests go through
    /// `outbound`.
    pub fn load(
        &self,
        outbound: sparkles::outbound::OutboundPolicy,
    ) -> Result<Option<Arc<Models>>> {
        let secrets = parse_secrets(&self.model_secret)?;
        let Some(path) = &self.model_config else {
            if !secrets.is_empty() {
                tracing::warn!(target: "sparkles::models", "--model-secret has no effect without --model-config");
            }
            return Ok(None);
        };
        let cfg = ModelsConfig::load(path)?;
        Ok(Some(Arc::new(Models::new(cfg, secrets, outbound))))
    }
}

/// `--model-secret NAME=env:VAR|file:PATH` flags.
pub fn parse_secrets(flags: &[String]) -> Result<BTreeMap<String, SecretSource>> {
    let mut out = BTreeMap::new();
    for f in flags {
        let (name, src) = f.split_once('=').with_context(|| {
            format!("--model-secret {f}: expected NAME=env:VAR or NAME=file:PATH")
        })?;
        if name.is_empty() {
            anyhow::bail!("--model-secret {f}: the name is empty");
        }
        check_secret_name(name).map_err(|e| anyhow::anyhow!("--model-secret: {e}"))?;
        let src = src
            .parse()
            .map_err(|e: String| anyhow::anyhow!("--model-secret {e}"))?;
        out.insert(name.to_string(), src);
    }
    Ok(out)
}

/// The record of one step: which pair answered, at what level, at what cost.
#[derive(Clone, Debug, Default)]
pub struct StepRecord {
    pub role: Option<Role>,
    pub provider: String,
    pub model: String,
    /// the level of the last request
    pub level: Option<Level>,
    /// requests sent, retries included
    pub requests: u32,
    /// the input the provider read without its cache
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// input written to the provider's cache with the 5-minute TTL
    pub cache_write_5m_tokens: u64,
    /// input written to the provider's cache with the 1-hour TTL
    pub cache_write_1h_tokens: u64,
    /// input read from the provider's cache
    pub cache_read_tokens: u64,
    pub latency: Duration,
    /// `ok`, or the code of the failure
    pub outcome: String,
    /// at the pair's `pricing`, when it has one
    pub estimated_cost: Option<f64>,
    /// the provider's reason for stopping its last answer, as it gave it
    pub stop: Option<String>,
}

impl StepRecord {
    /// The tokens of every request of the step.
    pub fn usage(&self) -> admission::Usage {
        admission::Usage {
            input: self.input_tokens,
            output: self.output_tokens,
            cache_write_5m: self.cache_write_5m_tokens,
            cache_write_1h: self.cache_write_1h_tokens,
            cache_read: self.cache_read_tokens,
        }
    }

    fn add(&mut self, u: admission::Usage) {
        let t = self.usage().plus(u);
        self.input_tokens = t.input;
        self.output_tokens = t.output;
        self.cache_write_5m_tokens = t.cache_write_5m;
        self.cache_write_1h_tokens = t.cache_write_1h;
        self.cache_read_tokens = t.cache_read;
    }

    /// The tokens the step counts against a token budget ([`admission::Usage::budget`]).
    pub fn budget_tokens(&self) -> u64 {
        self.usage().budget()
    }

    pub fn json(&self) -> Value {
        let mut j = json!({
            "provider": self.provider,
            "model": self.model,
            "requests": self.requests,
            "inputTokens": self.input_tokens,
            "outputTokens": self.output_tokens,
            "latencyMs": self.latency.as_millis() as u64,
            "outcome": self.outcome,
        });
        cache_json(&mut j, &self.usage(), self.budget_tokens());
        if let Some(r) = self.role {
            j["role"] = r.as_str().into();
        }
        if let Some(l) = self.level {
            j["level"] = l.as_str().into();
        }
        if let Some(c) = self.estimated_cost {
            j["estimatedCost"] = number(c);
        }
        if let Some(s) = &self.stop {
            j["stopReason"] = s.clone().into();
        }
        j
    }
}

/// Add the cache members of `u` to a usage object `j` that has `inputTokens` and
/// `outputTokens`, when the provider used its cache: `cacheWriteInputTokens` (of which
/// `cacheWrite1hInputTokens` at the 1-hour TTL), `cacheReadInputTokens`, and
/// `budgetTokens`, the tokens the usage counts against a token budget, which is
/// `budget`. A usage without them used no cache, and its budget tokens are its input
/// and output tokens.
pub fn cache_json(j: &mut Value, u: &admission::Usage, budget: u64) {
    let written = u.cache_write_5m.saturating_add(u.cache_write_1h);
    if written == 0 && u.cache_read == 0 {
        return;
    }
    j["cacheWriteInputTokens"] = written.into();
    if u.cache_write_1h > 0 {
        j["cacheWrite1hInputTokens"] = u.cache_write_1h.into();
    }
    j["cacheReadInputTokens"] = u.cache_read.into();
    j["budgetTokens"] = budget.into();
}

/// [`cache_json`] for the usage of `steps` together. Its budget tokens are the sum of
/// the steps' own, since each step's cache classes are rounded up on their own.
pub fn steps_json<'a>(j: &mut Value, steps: impl IntoIterator<Item = &'a StepRecord> + Clone) {
    let budget = steps
        .clone()
        .into_iter()
        .map(StepRecord::budget_tokens)
        .sum();
    cache_json(j, &usage_total(steps), budget);
}

/// The tokens a usage object or a step record in JSON counts against a token budget:
/// its `budgetTokens`, or its input and output tokens when it used no cache.
pub fn budget_of(j: &Value) -> u64 {
    j["budgetTokens"].as_u64().unwrap_or_else(|| {
        let n = |k: &str| j[k].as_u64().unwrap_or(0);
        n("inputTokens").saturating_add(n("outputTokens"))
    })
}

/// The usage of a usage object or a step record in JSON, as [`cache_json`] writes it.
pub fn usage_json(j: &Value) -> admission::Usage {
    let n = |k: &str| j[k].as_u64().unwrap_or(0);
    let written = n("cacheWriteInputTokens");
    let hour = n("cacheWrite1hInputTokens").min(written);
    admission::Usage {
        input: n("inputTokens"),
        output: n("outputTokens"),
        cache_write_5m: written - hour,
        cache_write_1h: hour,
        cache_read: n("cacheReadInputTokens"),
    }
}

/// The sum of the usage of `steps`.
pub fn usage_total<'a>(steps: impl IntoIterator<Item = &'a StepRecord>) -> admission::Usage {
    steps
        .into_iter()
        .fold(admission::Usage::default(), |t, s| t.plus(s.usage()))
}

/// A prompt in parts: the system text and the user message (spec C18 §3.6). A part
/// marked [`Part::cached`] ends a prefix that a provider with prompt caching keeps, so
/// the parts that stay the same across calls come first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Prompt {
    pub system: Vec<Part>,
    pub user: Vec<Part>,
    /// The same request as two user messages, for a provider that caches a prefix only
    /// where the latest user message ends ([`ProviderConfig::follows_up`]): an earlier
    /// call's message unchanged, then what this call adds. Every other provider gets
    /// `user`.
    pub follow: Option<(Vec<Part>, Vec<Part>)>,
}

impl Prompt {
    /// A fixed system text, cached on its own, and a user message.
    pub fn plain(system: &str, user: &str) -> Prompt {
        Prompt {
            system: vec![Part::cached(system)],
            user: vec![Part::text(user)],
            follow: None,
        }
    }
}

/// A step's answer.
#[derive(Debug)]
pub struct Answer {
    pub value: Value,
    pub level: Level,
    pub record: StepRecord,
}

/// Why a step has no answer.
#[derive(Debug)]
pub struct Failure {
    pub error: StepError,
    /// boxed, so that a `Result` with a failure stays small
    pub record: Box<StepRecord>,
}

/// The cause of a [`Failure`].
#[derive(Debug, Clone, PartialEq)]
pub enum StepError {
    /// the provider or the network failed (`provider-failure` of §5.5 when it is a
    /// timeout, a refusal or an outage)
    Call(CallError),
    /// the answer still did not match the schema after its retry
    InvalidOutput(Vec<String>),
    /// the provider's daily token budget is spent
    Budget(String),
    /// no provider of that name, or the role list names one that is gone
    UnknownPair(String),
    /// the deadline passed before the step could start
    Deadline,
    /// the request was cancelled before it finished
    Cancelled,
}

impl StepError {
    pub fn code(&self) -> &'static str {
        match self {
            StepError::Call(e) => e.code(),
            StepError::InvalidOutput(_) => "invalid-output",
            StepError::Budget(_) => "budget-exceeded",
            StepError::UnknownPair(_) => "unknown-pair",
            StepError::Deadline => "deadline",
            StepError::Cancelled => "cancelled",
        }
    }

    pub fn message(&self) -> String {
        match self {
            StepError::Call(e) => e.to_string(),
            StepError::InvalidOutput(e) => {
                format!("the answer does not match the schema: {}", e.join("; "))
            }
            StepError::Budget(m) | StepError::UnknownPair(m) => m.clone(),
            StepError::Deadline => "the deadline passed".into(),
            StepError::Cancelled => "the request was cancelled".into(),
        }
    }
}

/// Counting slots with a deadline and optional cancellation.
pub(super) struct Slots {
    max: usize,
    used: Mutex<usize>,
    #[cfg(any(test, feature = "failpoints"))]
    waiters: std::sync::atomic::AtomicUsize,
    cv: Condvar,
}

#[doc(hidden)]
pub struct SlotGuard(Arc<Slots>);

impl Drop for SlotGuard {
    fn drop(&mut self) {
        *self.0.used.lock() -= 1;
        self.0.cv.notify_one();
    }
}

impl Slots {
    /// Wait until a slot is free, returning `Err(true)` on cancellation or `Err(false)`
    /// on deadline expiry.
    fn acquire(
        self: &Arc<Self>,
        deadline: Instant,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Result<SlotGuard, bool> {
        let mut used = self.used.lock();
        #[cfg(any(test, feature = "failpoints"))]
        struct WaiterGuard<'a>(&'a std::sync::atomic::AtomicUsize, bool);
        #[cfg(any(test, feature = "failpoints"))]
        impl Drop for WaiterGuard<'_> {
            fn drop(&mut self) {
                if self.1 {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }
        }
        #[cfg(any(test, feature = "failpoints"))]
        let mut waiter = WaiterGuard(&self.waiters, false);
        while *used >= self.max {
            #[cfg(any(test, feature = "failpoints"))]
            if !waiter.1 {
                waiter.0.fetch_add(1, Ordering::SeqCst);
                waiter.1 = true;
            }
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err(true);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(false);
            }
            let wait_until = if cancel.is_some() {
                deadline.min(now + Duration::from_millis(20))
            } else {
                deadline
            };
            let _ = self.cv.wait_until(&mut used, wait_until);
        }
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(true);
        }
        *used += 1;
        Ok(SlotGuard(Arc::clone(self)))
    }
}

/// The state of one provider.
struct Runtime {
    slots: Arc<Slots>,
    /// the earliest time of the next request (`requestsPerMinute`)
    next: Mutex<Instant>,
    /// (day number, tokens counted that day), shared with the configurations that
    /// replace this one so requests still running on an old one keep counting
    tokens: Arc<Mutex<(u64, u64)>>,
}

/// The last outcome of a pair, for `GET /$/models`.
#[derive(Clone, Debug)]
struct PairStatus {
    ok: bool,
    message: Option<String>,
    at: SystemTime,
}

/// The providers, the role lists and their state.
pub struct Models {
    pub config: ModelsConfig,
    /// An opaque identity for this installed model configuration.
    pub revision: uuid::Uuid,
    secrets: BTreeMap<String, SecretSource>,
    outbound: sparkles::outbound::OutboundPolicy,
    /// shared with the views that [`Models::with_secrets`] makes
    runtime: Arc<BTreeMap<String, Runtime>>,
    /// the level detected for each (provider, model) pair under `auto`
    levels: Arc<Mutex<HashMap<(String, String), Level>>>,
    status: Arc<Mutex<HashMap<(String, String), PairStatus>>>,
    /// the secrets whose source is a value stored through the API (spec C19 §11.2)
    runtime_secrets: std::collections::BTreeSet<String>,
    /// how those runtime values are kept (`serve --secrets-key`)
    sealing: crate::settings::secrets::Sealing,
}

/// A JSON number without a trailing `.0` for whole values.
fn number(x: f64) -> Value {
    if x.fract() == 0.0 && (0.0..9e15).contains(&x) {
        Value::from(x as u64)
    } else {
        Value::from(x)
    }
}

fn today() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 86_400)
}

impl Models {
    pub fn new(
        config: ModelsConfig,
        secrets: BTreeMap<String, SecretSource>,
        outbound: sparkles::outbound::OutboundPolicy,
    ) -> Models {
        let runtime = config
            .providers
            .iter()
            .map(|(n, p)| {
                (
                    n.clone(),
                    Runtime {
                        slots: Arc::new(Slots {
                            max: p.concurrency.unwrap_or(config::DEFAULT_CONCURRENCY),
                            used: Mutex::new(0),
                            #[cfg(any(test, feature = "failpoints"))]
                            waiters: std::sync::atomic::AtomicUsize::new(0),
                            cv: Condvar::new(),
                        }),
                        next: Mutex::new(Instant::now()),
                        tokens: Arc::new(Mutex::new((today(), 0))),
                    },
                )
            })
            .collect();
        for (name, p) in &config.providers {
            if p.insecure() {
                tracing::warn!(
                    target: "sparkles::models",
                    "provider {name}: tls.insecureSkipVerify is on, so its certificate is not checked and anyone on the network path to {} can read the API key and the prompts sent to it",
                    p.endpoint
                );
            }
        }
        Models {
            config,
            revision: uuid::Uuid::new_v4(),
            secrets,
            outbound,
            runtime: Arc::new(runtime),
            levels: Default::default(),
            status: Default::default(),
            runtime_secrets: Default::default(),
            sealing: Default::default(),
        }
    }

    /// Note the secrets whose source is a runtime value, for `GET /$/models`, and how
    /// their values are kept.
    pub fn set_runtime_secrets(
        &mut self,
        names: std::collections::BTreeSet<String>,
        sealing: crate::settings::secrets::Sealing,
    ) {
        self.runtime_secrets = names;
        self.sealing = sealing;
    }

    /// Where the key of secret `name` comes from: `runtime`, `declared` or `missing`.
    pub fn secret_source(&self, name: &str) -> &'static str {
        if self.runtime_secrets.contains(name) {
            "runtime"
        } else if self.secrets.contains_key(name) {
            "declared"
        } else {
            "missing"
        }
    }

    /// Take over the state of `old`, the configuration this one replaces: the token
    /// counter of each provider, shared so that requests still running on `old` count
    /// against the same budget, and for a provider whose kind and endpoint did not change, the
    /// detected levels and the last outcome of its pairs. Concurrency slots start
    /// empty, so requests that run on `old` do not count against the new slots.
    ///
    /// It runs on a configuration that no view shares yet, as a new one is.
    pub fn inherit(&mut self, old: &Models) {
        let runtime = Arc::get_mut(&mut self.runtime)
            .expect("a configuration inherits state before any view shares it");
        for (name, rt) in runtime.iter_mut() {
            if let Some(o) = old.runtime.get(name) {
                rt.tokens = o.tokens.clone();
            }
        }
        let same = |provider: &str| match (self.provider(provider), old.provider(provider)) {
            (Some(a), Some(b)) => a.kind == b.kind && a.endpoint == b.endpoint && a.tls == b.tls,
            _ => false,
        };
        let mut levels = self.levels.lock();
        for (k, v) in old.levels.lock().iter() {
            if same(&k.0) {
                levels.insert(k.clone(), *v);
            }
        }
        let mut status = self.status.lock();
        for (k, v) in old.status.lock().iter() {
            if same(&k.0) {
                status.insert(k.clone(), v.clone());
            }
        }
    }

    /// This configuration with `secrets` as its secret sources, sharing the state of
    /// its providers: their concurrency slots, request spacing and daily token counts,
    /// and the detected levels and last outcome of each pair. Requests made through
    /// the view count against the same provider limits as requests made through this
    /// configuration, so a batch line with its own keys cannot bypass them.
    pub fn with_secrets(&self, secrets: BTreeMap<String, SecretSource>) -> Models {
        Models {
            config: self.config.clone(),
            revision: self.revision,
            secrets,
            outbound: self.outbound.clone(),
            runtime: self.runtime.clone(),
            levels: self.levels.clone(),
            status: self.status.clone(),
            runtime_secrets: self.runtime_secrets.clone(),
            sealing: self.sealing.clone(),
        }
    }

    /// The pairs of `role`, in order (§3.7).
    pub fn pairs(&self, role: Role) -> Vec<Pair> {
        self.config.pairs(role).to_vec()
    }

    /// The provider `name`.
    pub fn provider(&self, name: &str) -> Option<&ProviderConfig> {
        self.config.providers.get(name)
    }

    /// Whether `pair` names a configured chat provider whose active allowlist permits
    /// its model.
    pub fn allows_chat(&self, pair: &Pair) -> bool {
        self.provider(&pair.provider).is_some_and(|p| {
            p.kind != Kind::Local && !pair.model.is_empty() && p.allows(&pair.model)
        })
    }

    /// The members of a pair's model after the provider's defaults.
    pub fn resolved(&self, pair: &Pair) -> Option<config::Resolved> {
        self.provider(&pair.provider).map(|p| p.model(&pair.model))
    }

    /// The embeddings endpoint and key of a remote provider for vector indexes that
    /// name it (spec F12 §6): OpenAI's `{endpoint}/embeddings` for the openai kind and
    /// Ollama's `{endpoint}/v1/embeddings` for the ollama kind. The key is read now.
    pub fn embedding_endpoint(
        &self,
        provider: &str,
        model: &str,
    ) -> Result<(Kind, String, Option<String>), String> {
        let p = self
            .provider(provider)
            .ok_or_else(|| format!("no provider named {provider:?} in the model configuration"))?;
        if !p.allows(model) {
            return Err(format!(
                "provider {provider} does not allow the model {model:?}"
            ));
        }
        let base = p.endpoint.trim_end_matches('/');
        let url = match p.kind {
            Kind::Openai => format!("{base}/embeddings"),
            Kind::Ollama => format!("{base}/v1/embeddings"),
            Kind::Local => String::new(),
            Kind::Anthropic => {
                return Err(format!(
                    "provider {provider} is of the anthropic kind, which offers no embeddings"
                ));
            }
        };
        let key = if p.kind == Kind::Local {
            None
        } else {
            self.key(p)?
        };
        Ok((p.kind, url, key))
    }

    /// The value of secret `name`, read now and trimmed.
    fn read_secret(&self, name: &str) -> Result<String, String> {
        let read = match self.secrets.get(name) {
            None => return Err(format!("no model secret named {name:?} is defined")),
            Some(SecretSource::Env(v)) => std::env::var(v)
                .map_err(|_| format!("the environment variable of secret {name:?} is not set")),
            Some(SecretSource::File(path)) if self.runtime_secrets.contains(name) => {
                self.sealing.read(path, name)
            }
            Some(SecretSource::File(path)) => std::fs::read_to_string(path)
                .map_err(|_| format!("the file of secret {name:?} cannot be read")),
        }?;
        let k = read.trim().to_string();
        if k.is_empty() {
            return Err(format!("secret {name:?} is empty"));
        }
        Ok(k)
    }

    /// The values of all readable secrets configured on these models, for exact-value
    /// redaction before text leaves the server (C18 item 77). Values are never logged
    /// or returned in responses.
    pub fn known_secret_values(&self) -> Vec<String> {
        let mut out = Vec::new();
        for name in self.secrets.keys() {
            if let Ok(v) = self.read_secret(name) {
                out.push(v);
            }
        }
        out
    }

    /// The key of provider `name`, read now: `Ok(None)` when it names none.
    fn key(&self, p: &ProviderConfig) -> Result<Option<String>, String> {
        match &p.api_key {
            None => Ok(None),
            Some(r) => self.read_secret(&r.secret).map(Some),
        }
    }

    /// The TLS options of a provider's requests, its CA certificate read now from its
    /// file or secret and checked to hold a certificate.
    fn tls(&self, p: &ProviderConfig) -> Result<sparkles::outbound::TlsOptions, String> {
        let Some(t) = &p.tls else {
            return Ok(Default::default());
        };
        let extra_roots_pem = match &t.ca_cert {
            None => None,
            Some(c) => {
                let (pem, what) = match (&c.file, &c.secret) {
                    (Some(f), _) => (
                        std::fs::read(f)
                            .map_err(|_| format!("tls.caCert: the file {f:?} cannot be read"))?,
                        format!("the file {f:?}"),
                    ),
                    (None, Some(s)) => (
                        self.read_secret(s)
                            .map_err(|e| format!("tls.caCert: {e}"))?
                            .into_bytes(),
                        format!("secret {s:?}"),
                    ),
                    (None, None) => return Err("tls.caCert names no source".into()),
                };
                sparkles::outbound::check_pem_bundle(&pem)
                    .map_err(|e| format!("tls.caCert: {what}: {e}"))?;
                Some(pem)
            }
        };
        Ok(sparkles::outbound::TlsOptions {
            extra_roots_pem,
            insecure_skip_verify: t.insecure_skip_verify,
        })
    }

    /// The level a pair is called at first, and the levels to try after it when the
    /// provider refuses a level (detection under `auto`).
    fn levels(&self, p: &ProviderConfig, pair: &Pair) -> (Vec<Level>, bool) {
        let configured = p.model(&pair.model).structured_output;
        if configured != Level::Auto {
            return (vec![configured], false);
        }
        if let Some(l) = self
            .levels
            .lock()
            .get(&(pair.provider.clone(), pair.model.clone()))
        {
            return (vec![*l], false);
        }
        let seq = match p.kind {
            Kind::Anthropic => vec![Level::JsonSchema, Level::Text],
            _ => vec![Level::JsonSchema, Level::JsonObject, Level::Text],
        };
        (seq, true)
    }

    /// The level detected or configured for a pair, if known.
    pub fn level_of(&self, pair: &Pair) -> Option<Level> {
        let p = self.provider(&pair.provider)?;
        match p.model(&pair.model).structured_output {
            Level::Auto => self
                .levels
                .lock()
                .get(&(pair.provider.clone(), pair.model.clone()))
                .copied(),
            l => Some(l),
        }
    }

    /// One answer from `pair` that matches `out`, by `deadline`. `role` names the step
    /// in the record. The answer is retried once with the validation errors, and under
    /// `auto` a level the provider refuses moves to the next (§3.6).
    pub fn call(
        &self,
        role: Option<Role>,
        pair: &Pair,
        system: &str,
        user: &str,
        out: &OutputSchema,
        deadline: Instant,
    ) -> Result<Answer, Failure> {
        self.call_prompt(
            role,
            pair,
            &Prompt::plain(system, user),
            out,
            deadline,
            None,
        )
    }

    /// [`Models::call`] with an admission asked before every HTTP attempt it makes:
    /// the client's retries, the retry with validation errors and the requests at other
    /// structured-output levels (spec C22 §3.5). A refusal for the budget ends the step
    /// with [`StepError::Budget`].
    #[allow(clippy::too_many_arguments)]
    pub fn call_admitted(
        &self,
        role: Option<Role>,
        pair: &Pair,
        system: &str,
        user: &str,
        out: &OutputSchema,
        deadline: Instant,
        admission: Option<&dyn admission::Admission>,
    ) -> Result<Answer, Failure> {
        let prompt = Prompt::plain(system, user);
        self.call_prompt(role, pair, &prompt, out, deadline, admission)
    }

    /// [`Models::call_admitted`] with a prompt in parts, whose marked parts end the
    /// prefixes a provider with prompt caching keeps.
    pub fn call_prompt(
        &self,
        role: Option<Role>,
        pair: &Pair,
        prompt: &Prompt,
        out: &OutputSchema,
        deadline: Instant,
        admission: Option<&dyn admission::Admission>,
    ) -> Result<Answer, Failure> {
        self.call_prompt_with_cancel(role, pair, prompt, out, deadline, admission, None)
    }

    /// [`Models::call_prompt`] with an optional cancellation flag observed during slot
    /// waits, RPM pacing, retry backoff, and HTTP I/O.
    #[allow(clippy::too_many_arguments)]
    pub fn call_prompt_with_cancel(
        &self,
        role: Option<Role>,
        pair: &Pair,
        prompt: &Prompt,
        out: &OutputSchema,
        deadline: Instant,
        admission: Option<&dyn admission::Admission>,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Result<Answer, Failure> {
        self.call_prompt_with_cancel_and_abandoned(
            role, pair, prompt, out, deadline, admission, cancel, None,
        )
    }

    /// Number of callers currently parked waiting for a concurrency slot on `provider`.
    #[cfg(any(test, feature = "failpoints"))]
    pub fn slot_waiters(&self, provider: &str) -> usize {
        self.runtime
            .get(provider)
            .map_or(0, |rt| rt.slots.waiters.load(Ordering::SeqCst))
    }

    /// [`Models::call_prompt_with_cancel`] with an optional callback that receives late
    /// provider-reported usage, incremental rounded budget tokens for this step, and
    /// estimated cost if an in-flight HTTP request completes after cancellation or
    /// deadline expiry.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    pub fn call_prompt_with_cancel_and_abandoned(
        &self,
        role: Option<Role>,
        pair: &Pair,
        prompt: &Prompt,
        out: &OutputSchema,
        deadline: Instant,
        admission: Option<&dyn admission::Admission>,
        cancel: Option<&Arc<AtomicBool>>,
        on_abandoned: Option<Arc<dyn Fn(admission::Usage, u64, Option<f64>) + Send + Sync>>,
    ) -> Result<Answer, Failure> {
        self.call_prompt_with_turns(
            role,
            pair,
            prompt,
            None,
            out,
            deadline,
            admission,
            cancel,
            on_abandoned,
        )
    }

    /// Like [`Self::call_prompt_with_cancel_and_abandoned`], with an optional sequence
    /// of complete user turns for a provider that opted into follow-ups. Only a strict
    /// schema needs no extra instructions appended to the final turn. At lower levels
    /// use the ordinary prompt so the format instructions remain part of every draft.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    pub fn call_prompt_with_turns(
        &self,
        role: Option<Role>,
        pair: &Pair,
        prompt: &Prompt,
        turns: Option<&[String]>,
        out: &OutputSchema,
        deadline: Instant,
        admission: Option<&dyn admission::Admission>,
        cancel: Option<&Arc<AtomicBool>>,
        on_abandoned: Option<Arc<dyn Fn(admission::Usage, u64, Option<f64>) + Send + Sync>>,
    ) -> Result<Answer, Failure> {
        self.call_prompt_with_routing(
            role,
            pair,
            prompt,
            turns,
            None,
            out,
            deadline,
            admission,
            cancel,
            on_abandoned,
        )
    }

    /// Like [`Self::call_prompt_with_turns`], with an opaque cache routing key
    /// shared by all attempts for the same prompt prefix.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    pub fn call_prompt_with_routing(
        &self,
        role: Option<Role>,
        pair: &Pair,
        prompt: &Prompt,
        turns: Option<&[String]>,
        prompt_cache_key: Option<String>,
        out: &OutputSchema,
        deadline: Instant,
        admission: Option<&dyn admission::Admission>,
        cancel: Option<&Arc<AtomicBool>>,
        on_abandoned: Option<Arc<dyn Fn(admission::Usage, u64, Option<f64>) + Send + Sync>>,
    ) -> Result<Answer, Failure> {
        let mut rec = StepRecord {
            role,
            provider: pair.provider.clone(),
            model: pair.model.clone(),
            ..Default::default()
        };
        let fail = |error: StepError, mut rec: StepRecord| {
            rec.outcome = error.code().to_string();
            Err(Failure {
                error,
                record: Box::new(rec),
            })
        };
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return fail(StepError::Cancelled, rec);
        }
        let (Some(p), Some(rt)) = (
            self.provider(&pair.provider),
            self.runtime.get(&pair.provider),
        ) else {
            return fail(
                StepError::UnknownPair(format!("no provider named {:?}", pair.provider)),
                rec,
            );
        };
        if !p.allows(&pair.model) {
            return fail(
                StepError::UnknownPair(format!(
                    "provider {} does not allow model {:?}",
                    pair.provider, pair.model
                )),
                rec,
            );
        }
        if p.kind == Kind::Local {
            return fail(
                StepError::UnknownPair(format!(
                    "provider {} is of the local kind, which computes embeddings and does not answer prompts",
                    pair.provider
                )),
                rec,
            );
        }
        if pair.model.is_empty() || !p.allows(&pair.model) {
            return fail(
                StepError::UnknownPair(format!(
                    "provider {} does not allow the model {:?}",
                    pair.provider, pair.model
                )),
                rec,
            );
        }
        let key = match self.key(p) {
            Ok(k) => k,
            Err(m) => {
                self.note(pair, false, Some(m.clone()));
                return fail(StepError::Call(CallError::Secret(m)), rec);
            }
        };
        let tls = match self.tls(p) {
            Ok(t) => t,
            Err(m) => {
                let m = format!("provider {}: {m}", pair.provider);
                self.note(pair, false, Some(m.clone()));
                return fail(StepError::Call(CallError::Tls(m)), rec);
            }
        };
        let m = p.model(&pair.model);
        let pricing = m.pricing;
        let check_budget = || -> Option<StepError> {
            let cap = p.budget.and_then(|b| b.tokens_per_day)?;
            let mut t = rt.tokens.lock();
            if t.0 != today() {
                *t = (today(), 0);
            }
            (t.1 >= cap).then(|| {
                StepError::Budget(format!(
                    "provider {}'s daily budget of {cap} tokens is used up",
                    pair.provider
                ))
            })
        };
        let publish_provider_budget = |delta: u64| {
            if delta == 0 {
                return;
            }
            let mut t = rt.tokens.lock();
            if t.0 != today() {
                *t = (today(), 0);
            }
            t.1 = t.1.saturating_add(delta);
        };
        let record_usage = |rec: &mut StepRecord, usage: admission::Usage| {
            if usage == admission::Usage::default() {
                return;
            }
            rec.add(usage);
            rec.estimated_cost = pricing.map(|pr| rec.usage().cost(&pr));
        };
        // the provider's own connect timeout and certificate checks; the destination
        // checks of the policy stay as they are
        let outbound = sparkles::outbound::OutboundPolicy {
            connect_timeout: Duration::from_secs_f64(
                p.connect_timeout_secs
                    .unwrap_or(config::DEFAULT_CONNECT_TIMEOUT_SECS),
            ),
            tls,
            ..self.outbound.clone()
        };
        let started = Instant::now();
        let (levels, detecting) = self.levels(p, pair);
        let mut last: Option<StepError> = None;
        for (i, &level) in levels.iter().enumerate() {
            let has_next = detecting && i + 1 < levels.len();
            let mut messages = match (turns, &prompt.follow) {
                (Some(turns), _)
                    if !turns.is_empty() && p.follows_up() && level == Level::JsonSchema =>
                {
                    turns.iter().map(Message::user).collect()
                }
                (_, Some((first, then))) if p.follows_up() => {
                    let mut m = structured::messages(first, out, level);
                    m.extend(structured::messages(then, out, level));
                    m
                }
                _ => structured::messages(&prompt.user, out, level),
            };
            for attempt in 0..2 {
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    rec.latency = started.elapsed();
                    return fail(StepError::Cancelled, rec);
                }
                if let Some(err) = check_budget() {
                    rec.latency = started.elapsed();
                    return fail(err, rec);
                }
                let timeout = pair
                    .request_timeout_secs
                    .map_or(m.request_timeout_secs, |s| s.secs());
                if deadline.saturating_duration_since(Instant::now()).is_zero() {
                    rec.latency = started.elapsed();
                    return fail(StepError::Deadline, rec);
                }
                let slot = match rt.slots.acquire(deadline, cancel) {
                    Ok(slot) => slot,
                    Err(true) => {
                        rec.latency = started.elapsed();
                        return fail(StepError::Cancelled, rec);
                    }
                    Err(false) => {
                        rec.latency = started.elapsed();
                        return fail(StepError::Deadline, rec);
                    }
                };
                // Re-check the daily cap after acquiring the slot so a queued waiter
                // observes usage settled by the call that just released the slot.
                if let Some(err) = check_budget() {
                    rec.latency = started.elapsed();
                    return fail(err, rec);
                }
                if let Some(rpm) = p.requests_per_minute.filter(|r| *r > 0) {
                    let target = {
                        let mut next = rt.next.lock();
                        let now = Instant::now();
                        let at = (*next).max(now);
                        if at >= deadline {
                            rec.latency = started.elapsed();
                            return fail(StepError::Deadline, rec);
                        }
                        *next = at + Duration::from_secs_f64(60.0 / rpm as f64);
                        at
                    };
                    match client::sleep_until(target, deadline, cancel) {
                        Ok(()) => {}
                        Err(true) => {
                            rec.latency = started.elapsed();
                            return fail(StepError::Cancelled, rec);
                        }
                        Err(false) => {
                            rec.latency = started.elapsed();
                            return fail(StepError::Deadline, rec);
                        }
                    }
                    // Re-check once more after any RPM wait, close to dispatch.
                    if let Some(err) = check_budget() {
                        rec.latency = started.elapsed();
                        return fail(err, rec);
                    }
                }
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    rec.latency = started.elapsed();
                    return fail(StepError::Cancelled, rec);
                }
                // Recompute the per-step deadline against the caller's absolute deadline
                // after waiting on slots and rate limits, clamping the duration BEFORE
                // adding it to `now` so huge configured timeouts never overflow `Instant`.
                let now = Instant::now();
                let remaining = deadline.saturating_duration_since(now);
                if remaining.is_zero() {
                    rec.latency = started.elapsed();
                    return fail(StepError::Deadline, rec);
                }
                let step_timeout = Duration::try_from_secs_f64(timeout).unwrap_or(Duration::MAX);
                let left = step_timeout.min(remaining);
                let call_deadline = now + left;
                let req = ChatRequest {
                    model: pair.model.clone(),
                    prompt_cache_key: prompt_cache_key.clone(),
                    // Probes and single-answer tasks have no reusable follow-up.
                    // Extraction and community batches can share prefixes.
                    cache_write_opt_out: matches!(
                        role,
                        None | Some(Role::Summarize | Role::Explain | Role::Optimize)
                    ),
                    system: prompt.system.clone(),
                    messages: messages.clone(),
                    schema: Some((out.name.to_string(), out.schema.clone())),
                    level,
                    max_output_tokens: pair.max_output_tokens.unwrap_or(m.max_output_tokens),
                    temperature: m.temperature,
                    reasoning_effort: m.reasoning_effort,
                    num_ctx: m.num_ctx,
                    timeout: left,
                };
                rec.requests += 1;
                rec.level = Some(level);
                let t = client::Transport {
                    outbound: &outbound,
                    key: key.clone(),
                };
                let abandoned_cb: client::AbandonedUsageFn = {
                    let rt_tokens = rt.tokens.clone();
                    let extra = on_abandoned.clone();
                    Arc::new(move |usage: admission::Usage, budget: u64| {
                        if usage == admission::Usage::default() {
                            return;
                        }
                        if budget > 0 {
                            let mut t = rt_tokens.lock();
                            if t.0 != today() {
                                *t = (today(), 0);
                            }
                            t.1 = t.1.saturating_add(budget);
                        }
                        if let Some(cb) = &extra {
                            cb(usage, budget, pricing.map(|pr| usage.cost(&pr)));
                        }
                    })
                };
                let mut slot = Some(slot);
                let resp = client::send_admitted_cancellable(
                    &t,
                    &pair.provider,
                    p,
                    &req,
                    call_deadline,
                    admission,
                    cancel,
                    &mut slot,
                    rec.usage(),
                    Some(&publish_provider_budget),
                    Some(abandoned_cb),
                );
                let resp = match resp {
                    Ok(r) => {
                        record_usage(&mut rec, r.usage);
                        drop(slot);
                        r
                    }
                    Err((e, usage)) => {
                        record_usage(&mut rec, usage);
                        drop(slot);
                        match e {
                            CallError::Cancelled => {
                                rec.latency = started.elapsed();
                                return fail(StepError::Cancelled, rec);
                            }
                            CallError::Unavailable(_) if Instant::now() >= deadline => {
                                rec.latency = started.elapsed();
                                return fail(StepError::Deadline, rec);
                            }
                            e if has_next && structured::unsupported(&e) => {
                                tracing::info!(target: "sparkles::models", "{}: level {} refused, trying the next: {e}", pair.label(), level.as_str());
                                last = Some(StepError::Call(e));
                                break;
                            }
                            CallError::Admission(code, m, sent_before) => {
                                // a refusal before sending says nothing about the pair's health;
                                // the request counts when an earlier attempt of it was sent
                                if !sent_before {
                                    rec.requests -= 1;
                                }
                                rec.latency = started.elapsed();
                                let error = if code == "budget-exceeded" {
                                    StepError::Budget(m)
                                } else {
                                    StepError::Call(CallError::Admission(code, m, sent_before))
                                };
                                return fail(error, rec);
                            }
                            e => {
                                rec.latency = started.elapsed();
                                self.note(pair, false, Some(e.to_string()));
                                return fail(StepError::Call(e), rec);
                            }
                        }
                    }
                };
                rec.stop = resp.stop.clone();
                match structured::value_of(&resp, out, level) {
                    Ok(value) => {
                        if detecting {
                            self.levels
                                .lock()
                                .insert((pair.provider.clone(), pair.model.clone()), level);
                        }
                        rec.latency = started.elapsed();
                        rec.outcome = "ok".into();
                        rec.estimated_cost = pricing.map(|pr| rec.usage().cost(&pr));
                        self.note(pair, true, None);
                        return Ok(Answer {
                            value,
                            level,
                            record: rec,
                        });
                    }
                    Err(errors) => {
                        last = Some(StepError::InvalidOutput(errors.clone()));
                        if attempt == 0 {
                            // the retry shows the answer that was validated: a tool
                            // answer's input, after any text the model wrote first,
                            // since Anthropic refuses an empty assistant message
                            let said = match &resp.tool_input {
                                Some(v) if resp.text.trim().is_empty() => v.to_string(),
                                Some(v) => format!("{}\n{v}", resp.text.trim_end()),
                                None => resp.text.clone(),
                            };
                            messages.push(Message::assistant(said));
                            messages.push(structured::retry_message(&errors));
                        }
                    }
                }
            }
            if !has_next {
                break;
            }
        }
        rec.latency = started.elapsed();
        rec.estimated_cost = pricing.map(|pr| rec.usage().cost(&pr));
        let error = last.unwrap_or(StepError::InvalidOutput(vec!["no answer".into()]));
        self.note(pair, false, Some(error.message()));
        fail(error, rec)
    }

    fn note(&self, pair: &Pair, ok: bool, message: Option<String>) {
        self.status.lock().insert(
            (pair.provider.clone(), pair.model.clone()),
            PairStatus {
                ok,
                message,
                at: SystemTime::now(),
            },
        );
    }

    /// The test call of `POST /$/models/{name}/test`: a short prompt to the pair, after
    /// forgetting its detected level so that detection runs again.
    pub fn test(
        &self,
        provider: &str,
        model: Option<&str>,
        timeout: Duration,
    ) -> Result<Value, String> {
        let p = self
            .provider(provider)
            .ok_or_else(|| format!("no provider named {provider:?}"))?;
        let model = match model {
            Some(m) => {
                if !p.allows(m) {
                    return Err(format!(
                        "provider {provider} does not allow the model {m:?}"
                    ));
                }
                m.to_string()
            }
            None => self.models_of(provider).into_iter().next().ok_or_else(|| {
                format!(
                    "provider {provider} has no model in a role list or in its models; give model"
                )
            })?,
        };
        let pair = Pair::new(provider, &model);
        self.levels
            .lock()
            .remove(&(provider.to_string(), model.clone()));
        let out = structured::ping();
        let r = self.call(
            None,
            &pair,
            "You are a connectivity test. Follow the format you are asked for.",
            "Say that the test works.",
            &out,
            Instant::now() + timeout,
        );
        let (mut j, usage) = match r {
            Ok(a) => (
                json!({
                    "provider": provider,
                    "model": model,
                    "ok": true,
                    "level": a.level.as_str(),
                    "structuredOutput": a.level != Level::Text,
                    "latencyMs": a.record.latency.as_millis() as u64,
                    "inputTokens": a.record.input_tokens,
                    "outputTokens": a.record.output_tokens,
                    "requests": a.record.requests,
                }),
                a.record.usage(),
            ),
            Err(f) => (
                json!({
                    "provider": provider,
                    "model": model,
                    "ok": false,
                    "level": f.record.level.map(Level::as_str),
                    "structuredOutput": false,
                    "latencyMs": f.record.latency.as_millis() as u64,
                    "inputTokens": f.record.input_tokens,
                    "outputTokens": f.record.output_tokens,
                    "requests": f.record.requests,
                    "error": { "code": f.error.code(), "message": f.error.message() },
                }),
                f.record.usage(),
            ),
        };
        cache_json(&mut j, &usage, usage.budget());
        Ok(j)
    }

    /// The models of a provider: those the role lists name, then its `models` entries.
    fn models_of(&self, provider: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for role in Role::ALL {
            for pair in self.config.pairs(role) {
                if pair.provider == provider && !out.contains(&pair.model) {
                    out.push(pair.model.clone());
                }
            }
        }
        if let Some(p) = self.provider(provider) {
            for m in p.models.keys() {
                if !out.contains(m) {
                    out.push(m.clone());
                }
            }
        }
        out
    }

    /// `GET /$/models`: the providers with their kind, endpoint, status and models, and
    /// the role lists. No key and no secret's source is included.
    pub fn describe(&self) -> Value {
        let status = self.status.lock().clone();
        let providers: Vec<Value> = self
            .config
            .providers
            .iter()
            .map(|(name, p)| {
                let key_status = match self.key(p) {
                    Ok(_) => "ok",
                    Err(_) => "secret-missing",
                };
                let models: Vec<Value> = self
                    .models_of(name)
                    .into_iter()
                    .map(|m| {
                        let r = p.model(&m);
                        let pair = Pair::new(name, &m);
                        let mut j = json!({
                            "name": m,
                            "contextTokens": r.context_tokens,
                            "maxOutputTokens": r.max_output_tokens,
                            "structuredOutput": r.structured_output.as_str(),
                            "requestTimeoutSecs": number(r.request_timeout_secs),
                            "detected": self.level_of(&pair).map(Level::as_str),
                        });
                        if let Some(pr) = r.pricing {
                            j["pricing"] = json!({
                                "inputPerMTok": number(pr.input_per_m_tok),
                                "outputPerMTok": number(pr.output_per_m_tok),
                            });
                            if p.cache_ttl().is_some() {
                                j["pricing"]["cacheWritePerMTok"] = number(pr.cache_write_5m());
                                j["pricing"]["cacheWrite1hPerMTok"] = number(pr.cache_write_1h());
                                j["pricing"]["cacheReadPerMTok"] = number(pr.cache_read());
                            }
                        }
                        j["status"] = match status.get(&(name.clone(), m.clone())) {
                            None => json!({ "state": "untested" }),
                            Some(s) => {
                                let mut x = json!({
                                    "state": if s.ok { "ok" } else { "failing" },
                                    "at": chrono::DateTime::<chrono::Utc>::from(s.at)
                                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                                });
                                if let Some(msg) = &s.message {
                                    x["message"] = msg.clone().into();
                                }
                                x
                            }
                        };
                        j
                    })
                    .collect();
                let mut j = json!({
                    "name": name,
                    "kind": p.kind.as_str(),
                    "endpoint": p.endpoint,
                    "status": key_status,
                    "concurrency": p.concurrency.unwrap_or(config::DEFAULT_CONCURRENCY),
                    "models": models,
                });
                if let Some(k) = &p.api_key {
                    j["apiKey"] = json!({
                        "secret": k.secret,
                        "source": self.secret_source(&k.secret),
                    });
                }
                if let Some(a) = &p.allowed_models {
                    j["allowedModels"] = json!(a);
                }
                j["unverified"] = p.insecure().into();
                if let Some(t) = &p.tls {
                    let mut x = json!({
                        "verification": if t.insecure_skip_verify {
                            "off"
                        } else if t.ca_cert.is_some() {
                            "custom-ca"
                        } else {
                            "system"
                        },
                    });
                    if let Some(c) = &t.ca_cert {
                        let mut cj = serde_json::to_value(c).unwrap_or_default();
                        if let Some(s) = &c.secret {
                            cj["source"] = self.secret_source(s).into();
                        }
                        match self.tls(p) {
                            Ok(_) => cj["status"] = "ok".into(),
                            Err(m) => {
                                cj["status"] = "unreadable".into();
                                cj["message"] = m.into();
                            }
                        }
                        x["caCert"] = cj;
                    }
                    j["tls"] = x;
                }
                if let Some(r) = p.requests_per_minute {
                    j["requestsPerMinute"] = r.into();
                }
                if p.kind == Kind::Anthropic {
                    j["promptCaching"] = match p.cache_ttl() {
                        Some(t) => json!({ "enabled": true, "ttl": t.as_str() }),
                        None => json!({ "enabled": false }),
                    };
                }
                if let Some(t) = p.budget.and_then(|b| b.tokens_per_day) {
                    let used = self.runtime.get(name).map_or(0, |rt| {
                        let t = rt.tokens.lock();
                        if t.0 == today() { t.1 } else { 0 }
                    });
                    j["budget"] = json!({ "tokensPerDay": t, "usedToday": used });
                }
                j
            })
            .collect();
        let roles: serde_json::Map<String, Value> = Role::ALL
            .into_iter()
            .map(|r| {
                (
                    r.as_str().to_string(),
                    serde_json::to_value(self.config.pairs(r)).unwrap_or_default(),
                )
            })
            .collect();
        let mut out = json!({ "providers": providers, "roles": roles });
        if let Some(r) = &self.config.routing {
            out["routing"] = serde_json::to_value(r).unwrap_or_default();
        }
        out
    }
}
