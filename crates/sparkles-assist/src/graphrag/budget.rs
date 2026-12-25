//! Token budgets of a build (spec C22 §3.5): an upper bound on each HTTP attempt's input
//! from the first available source, a reservation of that bound plus the output limit
//! before the attempt is sent, and the settlement of the reservation with the usage the
//! provider reported.
//!
//! The sources, in order:
//!
//! 1. an exact local tokenizer registered for the pair's model;
//! 2. the provider's own counting endpoint, through the same transport, key and send
//!    policy as the attempt, unless `budget.providerCounting` is off;
//! 3. the byte bound of [`byte_bound`].
//!
//! An attempt whose body marks prefixes for the provider's cache reserves its input
//! bound at the price of a cache write, since every input token can be written, and is
//! settled with each class of input at its price ([`Usage::budget`]).
//!
//! The budget is strict as long as the bounds hold. A reported usage above its
//! reservation is an accounting anomaly: the ledger counts the reported figure and the
//! build admits no further attempt.

use super::configurations::default_id;
use super::settings::{Budget, ByteBound};
use crate::models::admission::{Admission, Attempt, Settle, Ticket, Usage};
use crate::models::{CacheTtl, CallError, Kind};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use uuid::Uuid;

/// OpenAI reports writes for keyed prompts in the same price class as
/// Anthropic's five-minute writes. This only selects a budget multiplier.
pub(super) fn cache_write_tier(ttl: Option<CacheTtl>, keyed: bool) -> Option<CacheTtl> {
    ttl.or(keyed.then_some(CacheTtl::FiveMinutes))
}

/// The byte bound of a request: its serialized length in bytes times the kind's
/// multiplier, plus the framing allowance for each message and the system text, and the
/// allowance per request for what a provider adds around a schema or a tool. The
/// serialized body holds the text with JSON escapes and member names around it, so it
/// is never shorter than the text the model reads. Every kind's models are taken to
/// tokenize with a byte-level BPE or a SentencePiece vocabulary with byte fallback,
/// where every token of text covers at least one byte, which is why the default
/// multiplier is 1. The allowances are settings with unmeasured defaults
/// ([`ByteBound`]).
pub fn byte_bound(b: &ByteBound, bytes: &[u8], messages: usize) -> u64 {
    checked_byte_bound(b, bytes.len(), messages).unwrap_or(u64::MAX)
}

pub(super) fn checked_byte_bound(b: &ByteBound, bytes: usize, messages: usize) -> Option<u64> {
    let framed = u64::try_from(messages).ok()?.checked_add(1)?;
    u64::try_from(bytes)
        .ok()?
        .checked_mul(b.multiplier)?
        .checked_add(b.per_message.checked_mul(framed)?)?
        .checked_add(b.per_request)
}

/// Where an input bound came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    ExactLocal,
    ProviderEndpoint,
    ByteBound,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::ExactLocal => "exact-local",
            Source::ProviderEndpoint => "provider-endpoint",
            Source::ByteBound => "byte-bound",
        }
    }

    /// Whether the count is exact rather than an upper bound.
    pub fn exact(self) -> bool {
        !matches!(self, Source::ByteBound)
    }
}

/// The input bound of one attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputBound {
    pub tokens: u64,
    pub source: Source,
    /// the local tokenizer and its version, when one counted
    pub counter: Option<String>,
    pub provider: String,
    pub model: String,
    /// SHA-256 of the URL and the serialized body, so the bound names its request
    pub request_digest: [u8; 32],
}

/// An exact local tokenizer for one model.
pub trait LocalTokenizer: Send + Sync {
    /// the tokenizer's name and version
    fn identity(&self) -> String;
    /// The exact input tokens of the request body as the provider of `kind` renders it,
    /// or `None` when it cannot count this request exactly.
    fn count(&self, kind: Kind, body: &Value) -> Option<u64>;
}

/// The local tokenizers known for (provider, model) pairs.
#[derive(Clone, Default)]
pub struct Tokenizers {
    by_pair: HashMap<(String, String), Arc<dyn LocalTokenizer>>,
}

impl Tokenizers {
    pub fn insert(&mut self, provider: &str, model: &str, t: Arc<dyn LocalTokenizer>) {
        self.by_pair
            .insert((provider.to_string(), model.to_string()), t);
    }

    fn get(&self, provider: &str, model: &str) -> Option<&Arc<dyn LocalTokenizer>> {
        self.by_pair.get(&(provider.to_string(), model.to_string()))
    }
}

/// The daily ledger of a dataset, which all of its configurations share, kept with its GraphRAG state so that a restart does
/// not reset it. Days are UTC days since the epoch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DayLedger {
    pub day: u64,
    /// tokens settled or still reserved that day, over every configuration
    pub used: u64,
    /// how `used` divides over the report configurations (spec C22b), by UUID. What no
    /// entry holds belongs to the default identity, which the single form charges, so a
    /// migration during the day keeps every charge where it was.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub configurations: BTreeMap<Uuid, u64>,
}

/// The most configurations one day may hold charges of. A configuration's entry stays
/// for the day when the configuration is removed.
pub const MAX_DAY_CONFIGURATIONS: usize = 1_024;

impl DayLedger {
    /// The tokens charged to a configuration.
    pub fn used_by(&self, id: Uuid) -> u64 {
        if id == default_id() {
            let others = self
                .configurations
                .values()
                .fold(0u64, |n, x| n.saturating_add(*x));
            return self.used.saturating_sub(others);
        }
        self.configurations.get(&id).copied().unwrap_or(0)
    }

    /// Charge `tokens` to a configuration and so to the dataset. `None` on an overflow or
    /// when the day holds too many configurations.
    fn charge(&mut self, id: Uuid, tokens: u64) -> Option<()> {
        let used = self.used.checked_add(tokens)?;
        if id != default_id() {
            if !self.configurations.contains_key(&id)
                && self.configurations.len() >= MAX_DAY_CONFIGURATIONS
            {
                return None;
            }
            // at most `used`, which did not overflow
            *self.configurations.entry(id).or_default() += tokens;
        }
        self.used = used;
        Some(())
    }

    /// Return `tokens` of a configuration's reservation.
    fn credit(&mut self, id: Uuid, tokens: u64) {
        self.used = self.used.saturating_sub(tokens);
        if let Some(n) = self.configurations.get_mut(&id) {
            *n = n.saturating_sub(tokens);
        }
    }

    /// Whether the parts are part of the whole.
    pub fn check(&self) -> Result<(), String> {
        let sum = self
            .configurations
            .values()
            .try_fold(0u64, |n, x| n.checked_add(*x));
        if self.configurations.len() > MAX_DAY_CONFIGURATIONS
            || sum.is_none_or(|n| n > self.used)
            || self.configurations.contains_key(&default_id())
        {
            return Err("the token ledger divides the day into more than it holds".into());
        }
        Ok(())
    }
}

/// A reported usage above its reservation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Anomaly {
    pub provider: String,
    pub model: String,
    pub source: Source,
    pub reserved: u64,
    pub reported: u64,
    /// the named report configuration whose run it stopped (spec C22b)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configuration: Option<Uuid>,
}

/// Why an attempt was not admitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// the reservation does not fit in the build's or the day's budget
    Budget {
        needed: u64,
        left: u64,
        which: &'static str,
    },
    /// an earlier attempt of this build used more than its reservation
    Anomaly(Anomaly),
    /// the daily ledger could not be made durable, so nothing is reserved
    Ledger(String),
}

impl Refusal {
    fn into_call_error(self) -> CallError {
        match self {
            Refusal::Budget {
                needed,
                left,
                which,
            } => CallError::Admission(
                "budget-exceeded",
                format!(
                    "the request needs a reservation of {needed} tokens and {left} remain in {which}"
                ),
                false,
            ),
            Refusal::Anomaly(a) => CallError::Admission(
                "accounting-anomaly",
                format!(
                    "provider {} reported {} tokens for a request that reserved {}, so the build sends no further request",
                    a.provider, a.reported, a.reserved
                ),
                false,
            ),
            Refusal::Ledger(m) => CallError::Admission(
                "ledger-unavailable",
                format!("the daily token ledger cannot be written, so no request is sent: {m}"),
                false,
            ),
        }
    }
}

/// Where a ledger keeps its daily ledger and its anomalies across restarts.
pub trait Persist: Send + Sync {
    /// Make the daily ledger durable. A reservation is refused when this fails.
    fn day(&self, d: &DayLedger) -> Result<(), String>;
    /// Record an anomaly, and raise its notice and metric.
    fn anomaly(&self, a: &Anomaly);
}

struct Inner {
    build_cap: u64,
    build_used: u64,
    day_cap: u64,
    /// the configuration's own share of the day, in the named form
    share: Option<u64>,
    anomaly: Option<Anomaly>,
}

/// The ledger of one build, with the dataset's daily ledger that concurrent builds and
/// refreshes share.
pub struct Ledger {
    inner: Mutex<Inner>,
    day: Arc<Mutex<DayLedger>>,
    today: Box<dyn Fn() -> u64 + Send + Sync>,
    persist: Option<Arc<dyn Persist>>,
    /// the configuration the run's tokens are charged to
    configuration: Uuid,
}

impl Ledger {
    /// Keep the daily ledger and the anomalies through `p`.
    pub fn persisted(mut self, p: Arc<dyn Persist>) -> Ledger {
        self.persist = Some(p);
        self
    }

    /// Charge the run to a named configuration, whose own daily cap is `share`. The
    /// dataset's cap holds over all of them (spec C22b).
    pub fn for_configuration(mut self, id: Uuid, share: u64) -> Ledger {
        self.configuration = id;
        self.inner.get_mut().share = Some(share);
        self
    }

    pub fn new(
        tokens_per_build: u64,
        tokens_per_day: u64,
        day: Arc<Mutex<DayLedger>>,
        today: impl Fn() -> u64 + Send + Sync + 'static,
    ) -> Ledger {
        Ledger {
            inner: Mutex::new(Inner {
                build_cap: tokens_per_build,
                build_used: 0,
                day_cap: tokens_per_day,
                share: None,
                anomaly: None,
            }),
            day,
            today: Box::new(today),
            persist: None,
            configuration: default_id(),
        }
    }

    /// Tokens settled or reserved by this build.
    pub fn build_used(&self) -> u64 {
        self.inner.lock().build_used
    }

    pub fn anomaly(&self) -> Option<Anomaly> {
        self.inner.lock().anomaly.clone()
    }

    /// Compute both balances without publishing a debit or rolling the day early.
    fn balances(
        &self,
        inner: &Inner,
        mut day: DayLedger,
        tokens: u64,
    ) -> Result<(u64, DayLedger), Refusal> {
        if let Some(a) = &inner.anomaly {
            return Err(Refusal::Anomaly(a.clone()));
        }
        let today = (self.today)();
        // A clock adjustment must not open a second budget for an earlier day.
        if day.day > today {
            return Err(Refusal::Ledger(
                "the recorded UTC day is in the future".into(),
            ));
        }
        if day.day < today {
            day = DayLedger {
                day: today,
                ..Default::default()
            };
        }
        let Some(build_used) = inner
            .build_used
            .checked_add(tokens)
            .filter(|&n| n <= inner.build_cap)
        else {
            return Err(Refusal::Budget {
                needed: tokens,
                left: inner.build_cap.saturating_sub(inner.build_used),
                which: "budget.tokensPerBuild",
            });
        };
        if day
            .used
            .checked_add(tokens)
            .is_none_or(|n| n > inner.day_cap)
        {
            return Err(Refusal::Budget {
                needed: tokens,
                left: inner.day_cap.saturating_sub(day.used),
                which: "budget.tokensPerDay",
            });
        }
        if let Some(share) = inner.share {
            let used = day.used_by(self.configuration);
            if used.checked_add(tokens).is_none_or(|n| n > share) {
                return Err(Refusal::Budget {
                    needed: tokens,
                    left: share.saturating_sub(used),
                    which: "the configuration's budget.tokensPerDay",
                });
            }
        }
        if day.charge(self.configuration, tokens).is_none() {
            return Err(Refusal::Ledger(
                "the day holds the charges of too many configurations".into(),
            ));
        }
        Ok((build_used, day))
    }

    /// Even a free provider count is unnecessary if the output alone cannot fit.
    /// Release both locks before counting and recheck the full price at reservation.
    fn preflight(&self, output: u64) -> Result<(), Refusal> {
        let inner = self.inner.lock();
        self.balances(&inner, self.day.lock().clone(), output)
            .map(drop)
    }

    /// Reserve `tokens` in both budgets at once, or neither.
    fn reserve(&self, tokens: u64) -> Result<u64, Refusal> {
        let mut inner = self.inner.lock();
        let mut day = self.day.lock();
        let (build_used, next_day) = self.balances(&inner, day.clone(), tokens)?;
        if let Some(p) = &self.persist {
            p.day(&next_day).map_err(Refusal::Ledger)?;
        }
        let reserved_on = next_day.day;
        *day = next_day;
        inner.build_used = build_used;
        Ok(reserved_on)
    }

    /// [`Ledger::reserve`] for other modules' tests.
    #[cfg(test)]
    pub fn reserve_for_test(&self, tokens: u64) -> Result<u64, String> {
        self.reserve(tokens)
            .map_err(|r| r.into_call_error().to_string())
    }

    /// [`Ledger::settle`] of a reservation made today, for other modules' tests.
    #[cfg(test)]
    pub fn settle_for_test(&self, reserved: u64, day: u64, used: u64) {
        let bound = InputBound {
            tokens: reserved,
            source: Source::ByteBound,
            counter: None,
            provider: "p".into(),
            model: "m".into(),
            request_digest: [0; 32],
        };
        self.settle(
            &bound,
            reserved,
            day,
            Usage {
                input: used,
                ..Default::default()
            },
        );
    }

    fn persist_day(&self, d: &DayLedger) {
        if let Some(p) = &self.persist
            && let Err(m) = p.day(d)
        {
            tracing::warn!(target: "sparkles::graphrag", "the daily token ledger cannot be written: {m}");
        }
    }

    /// Replace a reservation made on `day` by the reported usage, priced as
    /// [`Usage::budget`] prices it.
    fn settle(&self, bound: &InputBound, reserved: u64, day: u64, usage: Usage) {
        let actual = usage.budget();
        let mut inner = self.inner.lock();
        let mut d = self.day.lock();
        let same_day = d.day == day;
        if actual <= reserved {
            let credit = reserved - actual;
            inner.build_used -= credit;
            // a reservation of a day that has ended stays with that day
            if same_day && credit > 0 {
                d.credit(self.configuration, credit);
                self.persist_day(&d);
            }
            return;
        }
        let excess = actual - reserved;
        inner.build_used = inner.build_used.saturating_add(excess);
        if same_day || d.day == (self.today)() {
            // reported usage counts even where the ledger has no room to divide it
            if d.charge(self.configuration, excess).is_none() {
                d.used = d.used.saturating_add(excess);
            }
            self.persist_day(&d);
        }
        tracing::warn!(
            target: "sparkles::graphrag",
            "accounting anomaly: provider {} reported {actual} tokens for a request that reserved {reserved} ({})",
            bound.provider,
            bound.source.as_str()
        );
        let a = Anomaly {
            provider: bound.provider.clone(),
            model: bound.model.clone(),
            source: bound.source,
            reserved,
            reported: actual,
            configuration: inner.share.map(|_| self.configuration),
        };
        if let Some(p) = &self.persist {
            p.anomaly(&a);
        }
        inner.anomaly.get_or_insert(a);
    }
}

/// The admission of a build's model attempts.
pub struct BuildAdmission {
    pub ledger: Arc<Ledger>,
    tokenizers: Tokenizers,
    provider_counting: bool,
    budget: Budget,
    /// the bound of every admitted attempt, in order
    bounds: Mutex<Vec<InputBound>>,
    /// a check that what the run was admitted with still holds, made before each
    /// attempt and before any request that counts its tokens
    check: Option<Arc<LiveCheck>>,
}

/// A check of a run's live state before an attempt; `Err` refuses the attempt.
pub type LiveCheck = dyn Fn() -> Result<(), String> + Send + Sync;

impl BuildAdmission {
    pub fn new(ledger: Arc<Ledger>, tokenizers: Tokenizers, budget: &Budget) -> Self {
        BuildAdmission {
            ledger,
            tokenizers,
            provider_counting: budget.provider_counting,
            budget: budget.clone(),
            bounds: Mutex::new(Vec::new()),
            check: None,
        }
    }

    /// Refuse every attempt for which `check` fails, before it is counted or sent.
    pub fn with_check(mut self, check: Arc<LiveCheck>) -> Self {
        self.check = Some(check);
        self
    }

    pub fn bounds(&self) -> Vec<InputBound> {
        self.bounds.lock().clone()
    }

    /// The input bound of an attempt, from the first available source.
    pub fn bound(&self, a: &Attempt<'_>) -> InputBound {
        let mut h = Sha256::new();
        h.update(a.url.as_bytes());
        h.update([0u8]);
        h.update(a.bytes);
        let digest: [u8; 32] = h.finalize().into();
        let make = |tokens, source, counter| InputBound {
            tokens,
            source,
            counter,
            provider: a.provider.to_string(),
            model: a.request.model.clone(),
            request_digest: digest,
        };
        if let Some(t) = self.tokenizers.get(a.provider, &a.request.model)
            && let Some(n) = t.count(a.config.kind, a.body)
        {
            return make(n, Source::ExactLocal, Some(t.identity()));
        }
        if self.provider_counting
            && let Some(count) = a.provider_count
        {
            match count() {
                Ok(n) => return make(n, Source::ProviderEndpoint, None),
                Err(e) => tracing::info!(
                    target: "sparkles::graphrag",
                    "provider {}: token count failed, using the byte bound: {e}",
                    a.provider
                ),
            }
        }
        make(
            byte_bound(
                &self.budget.byte_bound_of(a.config.kind.as_str()),
                a.bytes,
                a.request.messages.len(),
            ),
            Source::ByteBound,
            None,
        )
    }
}

struct Reserved {
    ledger: Arc<Ledger>,
    bound: InputBound,
    tokens: u64,
    day: u64,
}

impl Settle for Reserved {
    fn reported(self: Box<Self>, usage: Usage) {
        self.ledger
            .settle(&self.bound, self.tokens, self.day, usage);
    }

    fn unknown(self: Box<Self>) {
        // the whole reservation stays counted
    }
}

impl Admission for BuildAdmission {
    fn follows_redirects(&self) -> bool {
        false
    }

    fn admit(&self, a: &Attempt<'_>) -> Result<Ticket, CallError> {
        let live = || match &self.check {
            Some(check) => check().map_err(|m| CallError::Admission("run-changed", m, false)),
            None => Ok(()),
        };
        live()?;
        let output = u64::from(a.request.max_output_tokens);
        self.ledger
            .preflight(output)
            .map_err(Refusal::into_call_error)?;
        let bound = self.bound(a);
        // a provider's counting endpoint is a request that can take a while, and the
        // configuration may change while it runs, whether the count succeeds or not
        if self.provider_counting && a.provider_count.is_some() {
            live()?;
        }
        // a cached prefix can be charged a cache write for every input token
        let tier = cache_write_tier(a.cache_ttl, a.body.get("prompt_cache_key").is_some());
        let tokens = crate::models::admission::input_budget_bound(bound.tokens, tier)
            .checked_add(output)
            .ok_or_else(|| {
                CallError::Admission(
                    "budget-exceeded",
                    "the attempt token reservation overflows".into(),
                    false,
                )
            })?;
        let day = self
            .ledger
            .reserve(tokens)
            .map_err(Refusal::into_call_error)?;
        self.bounds.lock().push(bound.clone());
        Ok(Ticket::new(Box::new(Reserved {
            ledger: self.ledger.clone(),
            bound,
            tokens,
            day,
        })))
    }
}

#[cfg(test)]
mod tests;
