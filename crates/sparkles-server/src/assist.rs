//! Per-dataset files of spec C18 Phase 1: the memory settings of §8.8 in
//! `<db>/memory.json` (`GET`, `PUT /$/memory/{ds}`), and the suggested examples in
//! `<db>/query-suggestions.json` (`GET`, `POST`, `DELETE /$/queries/{ds}/suggestions`).
//!
//! An in-memory dataset keeps both in the process ([`Volatile`]). Both files are small
//! JSON documents written atomically, and both are changed only through these routes.

use crate::auth::Principal;
use crate::http::{AdminBody, ApiResult, blocking, dataset, err, err_code};
use crate::state::{AppState, Dataset};
use anyhow::{Context, Result};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

pub const MEMORY_FILE: &str = "memory.json";
pub const SUGGESTIONS_FILE: &str = "query-suggestions.json";
/// The most suggestions a dataset keeps.
pub const MAX_SUGGESTIONS: usize = 500;
/// The most agent graph patterns.
const MAX_AGENT_GRAPHS: usize = 50;

type St = State<Arc<AppState>>;

/// The files of in-memory datasets, by canonical dataset UUID and file name so
/// in-memory renames carry files atomically and delayed delete cleanup never touches a
/// replacement dataset created under the same name.
#[derive(Default)]
pub struct Volatile(Mutex<HashMap<(uuid::Uuid, &'static str), Value>>);

/// How an agent's conversation facts or SPARQL updates are written (C18 §8.8, C33).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConversationFacts {
    #[default]
    Immediate,
    Review,
}

impl ConversationFacts {
    pub(crate) fn is_immediate(&self) -> bool {
        matches!(self, ConversationFacts::Immediate)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AgentPolicy {
    #[serde(default)]
    pub conversation_facts: ConversationFacts,
    /// When `review`, `sparql_update` calls on `main` are redirected to a review branch
    /// (`proposals.{agent}.updates`) instead of committing to `main` (C33 approval queue).
    #[serde(default, skip_serializing_if = "ConversationFacts::is_immediate")]
    pub sparql_updates: ConversationFacts,
}

/// `memory.json` (§8.8).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct MemorySettings {
    /// graph IRIs or `*` patterns of agent memory: facts asserted only there are
    /// unreviewed
    #[serde(default)]
    pub agent_graphs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consolidated_graph: Option<String>,
    #[serde(default)]
    pub agents: BTreeMap<String, AgentPolicy>,
    /// the imports of harness memory (§8.10.2)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imports: Option<Imports>,
    /// the consolidation pass of §8.3, on request or on a schedule
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consolidation: Option<Consolidation>,
    /// the retention of session graphs of §8.4, off without it
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<Retention>,
    /// notifications about review branches that wait (spec C21 §5.4)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ReviewNotice>,
    /// the expiry of idle scratch branches that MCP agents leave behind (spec C17 §5.7)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scratch_branches: Option<ScratchBranches>,
    /// unified redaction policy for imports, `register_source` and server ingestion
    /// (spec C18 item 77)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redaction: Option<RedactionSettings>,
}

/// The shortest idle time after which a scratch branch may expire.
pub const MIN_SCRATCH_TTL: Duration = Duration::from_secs(60);
/// The longest `scratchBranches.ttl`, ten years.
pub const MAX_SCRATCH_TTL: Duration = Duration::from_secs(3650 * 86_400);
/// The `ttl` that turns expiry off for a dataset whatever the server flag says.
pub const SCRATCH_TTL_OFF: &str = "off";
/// Held while the server creates, renames or deletes a branch, changes a scratch mark, or
/// deletes an expired scratch branch, so the expiry never deletes a branch whose mark was
/// cleared, or another branch that took its name, after it chose the branch.
pub static SCRATCH_MARKS: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
/// The largest `scratchBranches.maxPerPrincipal`, the number of branch ordinals.
pub const MAX_SCRATCH_PER_PRINCIPAL: u32 = 65_535;

/// `scratchBranches` of `memory.json` (spec C17 §5.7): when idle scratch branches
/// expire. The setting is the dataset's value of what `--mcp-scratch-branch-ttl` sets for
/// the whole server.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ScratchBranches {
    /// how long a scratch branch may sit idle before the server deletes it, from `1m`
    /// to `3650d`, such as `24h`; `off` keeps the dataset's branches even when the
    /// server flag sets a duration; without it the flag decides
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
    /// the most scratch branches one principal may have in the dataset, kept ones
    /// included, from 1 to 65535; without it, only the dataset's branch limit applies
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_per_principal: Option<u32>,
    /// how long before a scratch branch expires the brief, the branches resource and
    /// `memory.review.pending` name it, from `1m` to `3650d`; without it, nothing warns
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_before: Option<String>,
}

impl ScratchBranches {
    /// The warning window of `notifyBefore`, or `None` without one that validates.
    #[cfg_attr(not(feature = "mcp"), allow(dead_code))]
    pub fn window(&self) -> Option<Duration> {
        self.notify_before.as_deref().and_then(scratch_ttl)
    }

    /// The dataset's choice: `None` leaves the decision to the server flag, `Some(None)`
    /// turns expiry off and `Some(Some(d))` expires after `d`.
    #[cfg_attr(not(feature = "mcp"), allow(dead_code))]
    pub fn choice(&self) -> Option<Option<Duration>> {
        match self.ttl.as_deref()? {
            SCRATCH_TTL_OFF => Some(None),
            // a value that does not validate leaves the decision to the flag
            t => scratch_ttl(t).map(Some),
        }
    }
}

/// A `scratchBranches.ttl` duration, or `None` when it is not one in range.
pub fn scratch_ttl(s: &str) -> Option<Duration> {
    let secs = duration_days(s)? * 86_400.0;
    let d = Duration::try_from_secs_f64(secs.round()).ok()?;
    (MIN_SCRATCH_TTL..=MAX_SCRATCH_TTL)
        .contains(&d)
        .then_some(d)
}

/// `review` of `memory.json` (spec C21 §5.4): when the server tells the operator's
/// channels that review branches wait.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ReviewNotice {
    /// the age of the oldest open review branch at which `memory.review.pending` fires,
    /// such as `2d`; without it the dataset sends none
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_after: Option<String>,
    /// the shortest time between two notifications about the dataset (default: the
    /// `repeatEvery` of the server's `notifications` settings)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_every: Option<String>,
}

/// How a consolidation pass writes its proposals (§8.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConsolidationMode {
    /// on a review branch that a person merges from the inbox
    #[default]
    Branch,
    /// merged into `main` when every fact passes its checks, else left on the branch
    Auto,
}

/// `consolidation` of `memory.json` (§8.3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Consolidation {
    /// how often the server runs a pass, such as `1d`; without it a pass runs only on
    /// request
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every: Option<String>,
    #[serde(default)]
    pub mode: ConsolidationMode,
    /// the distinct sources that must assert a fact before it is consolidated
    #[serde(default = "default_min_sources")]
    pub min_sources: u32,
}

fn default_min_sources() -> u32 {
    2
}

fn default_true() -> bool {
    true
}

/// `retention` of `memory.json` (§8.4): session graphs older than `after` are deleted.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Retention {
    /// the age of a graph's newest fact after which it is deleted, such as `365d`
    pub after: String,
    /// IRI patterns with `*` of the session graphs (default: the graphs that
    /// `agentGraphs` matches and whose IRI holds `/sessions/`)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub graphs: Vec<String>,
    /// delete only graphs whose facts are all asserted in a reviewed graph too
    #[serde(default = "default_true")]
    pub require_consolidated: bool,
    /// how often the server applies it, `1d` by default
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every: Option<String>,
}

impl Retention {
    /// Whether `graph`, an agent graph, is a session graph that retention may delete.
    #[cfg_attr(not(feature = "mcp"), allow(dead_code))]
    pub fn covers(&self, graph: &str) -> bool {
        if self.graphs.is_empty() {
            graph.contains("/sessions/")
        } else {
            self.graphs.iter().any(|p| crate::auth::glob(p, graph))
        }
    }
}

/// The shortest schedule of a maintenance task.
const MIN_EVERY_DAYS: f64 = 1.0 / 24.0;

fn check_every(what: &str, every: Option<&str>) -> Result<(), String> {
    if let Some(e) = every {
        match duration_days(e) {
            Some(d) if d >= MIN_EVERY_DAYS => {}
            _ => {
                return Err(format!(
                    "{what}.every: {e:?} is not a duration of at least 1h, such as 1d or 12h"
                ));
            }
        }
    }
    Ok(())
}

/// A duration such as `90d`, `12h`, `2w` or `1y` in days: a positive number and one of
/// the units `s`, `m`, `h`, `d`, `w` or `y` (365 days). `None` when it does not parse.
pub fn duration_days(s: &str) -> Option<f64> {
    let s = s.trim();
    let unit = s.chars().last()?;
    let n: f64 = s[..s.len() - unit.len_utf8()].trim().parse().ok()?;
    let per_day = match unit {
        's' => 86_400.0,
        'm' => 1_440.0,
        'h' => 24.0,
        'd' => 1.0,
        'w' => 1.0 / 7.0,
        'y' => 1.0 / 365.0,
        _ => return None,
    };
    let days = n / per_day;
    (days.is_finite() && days > 0.0).then_some(days)
}

/// Who extracts facts from imported prose (§8.10.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Extract {
    #[default]
    Agent,
    Server,
    None,
}

/// A redaction pattern of the dataset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretPattern {
    pub name: String,
    pub regex: String,
}

/// How server-side document ingestion handles a redaction match (spec C18 item 77).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServerIngestRedaction {
    /// replace matches before chunking, storage and extraction
    #[default]
    Redact,
    /// fail the ingestion task with `secret-detected` before writing or calling a model
    Refuse,
    /// skip redaction during server-side document ingestion
    Off,
}

fn default_entropy_min_length() -> usize {
    20
}

fn default_entropy_min_bits() -> f64 {
    4.0
}

/// High-entropy token detector thresholds (`memory.redaction.entropy`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct EntropySettings {
    #[serde(default = "default_entropy_min_length")]
    pub min_length: usize,
    #[serde(default = "default_entropy_min_bits")]
    pub min_bits_per_char: f64,
}

impl Default for EntropySettings {
    fn default() -> EntropySettings {
        EntropySettings {
            min_length: default_entropy_min_length(),
            min_bits_per_char: default_entropy_min_bits(),
        }
    }
}

/// Unified redaction settings (`memory.redaction`, spec C18 item 77).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RedactionSettings {
    /// extra named regex patterns, merged with `imports.secretPatterns`
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub patterns: Vec<SecretPattern>,
    /// high-entropy token detection (off when omitted)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entropy: Option<EntropySettings>,
    /// opt-in personal data categories: `email`, `phone`, `payment-card`, `iban`, `ip`
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub personal: Vec<String>,
    /// regex patterns whose matched spans are never redacted
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    /// redact exact known secret values (server secrets on the server, sensitive env vars
    /// in the CLI); enabled by default
    #[serde(default = "default_true")]
    pub known_values: bool,
    /// run the `register_source` check on every graph rather than only under `imports.base`
    #[serde(default)]
    pub everywhere: bool,
    /// how server-side document ingestion handles matches (`redact`, `refuse` or `off`)
    #[serde(default)]
    pub server_ingest: ServerIngestRedaction,
}

impl Default for RedactionSettings {
    fn default() -> RedactionSettings {
        RedactionSettings {
            patterns: Vec::new(),
            entropy: None,
            personal: Vec::new(),
            allow: Vec::new(),
            known_values: true,
            everywhere: false,
            server_ingest: ServerIngestRedaction::Redact,
        }
    }
}

const PERSONAL_CATEGORIES: &[&str] = &["email", "phone", "payment-card", "iban", "ip"];

fn validate_secret_patterns(field: &str, patterns: &[SecretPattern]) -> Result<(), String> {
    if patterns.len() > 100 {
        return Err(format!("{field}: at most 100 patterns"));
    }
    for p in patterns {
        if p.name.is_empty()
            || p.name.len() > 64
            || !p
                .name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        {
            return Err(format!(
                "{field}: invalid name {:?}: use 1 to 64 letters, digits, - or _",
                p.name
            ));
        }
        if let Err(e) = regex::Regex::new(&p.regex) {
            return Err(format!("{field}: {}: {e}", p.name));
        }
    }
    Ok(())
}

impl RedactionSettings {
    pub fn validate(&self) -> Result<(), String> {
        validate_secret_patterns("redaction.patterns", &self.patterns)?;
        if let Some(e) = &self.entropy {
            if !(8..=1024).contains(&e.min_length) {
                return Err("redaction.entropy.minLength: must be from 8 to 1024".into());
            }
            if !e.min_bits_per_char.is_finite() || !(0.0..=8.0).contains(&e.min_bits_per_char) {
                return Err(
                    "redaction.entropy.minBitsPerChar: must be a number from 0 to 8".into(),
                );
            }
        }
        if self.personal.len() > 16 {
            return Err("redaction.personal: too many categories".into());
        }
        for c in &self.personal {
            if !PERSONAL_CATEGORIES.contains(&c.as_str()) {
                return Err(format!(
                    "redaction.personal: unknown category {c:?}; use email, phone, payment-card, iban or ip"
                ));
            }
        }
        if self.allow.len() > 100 {
            return Err("redaction.allow: at most 100 patterns".into());
        }
        for (i, expr) in self.allow.iter().enumerate() {
            if expr.is_empty() {
                return Err(format!("redaction.allow[{i}]: pattern must not be empty"));
            }
            if let Err(e) = regex::Regex::new(expr) {
                return Err(format!("redaction.allow[{i}]: {e}"));
            }
        }
        Ok(())
    }
}

/// `imports` of `memory.json` (§8.10.2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Imports {
    /// the prefix of every import graph
    pub base: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_patterns: Vec<SecretPattern>,
    #[serde(default)]
    pub transcripts: bool,
    #[serde(default)]
    pub extract: Extract,
}

impl MemorySettings {
    /// Whether facts of `graph` are agent memory.
    pub fn is_agent_graph(&self, graph: &str) -> bool {
        self.agent_graphs
            .iter()
            .any(|p| crate::auth::glob(p, graph))
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.agent_graphs.len() > MAX_AGENT_GRAPHS {
            return Err(format!("agentGraphs: at most {MAX_AGENT_GRAPHS} patterns"));
        }
        let iri_like = |s: &str| {
            let t = s.replace('*', "x");
            oxrdf::NamedNode::new(&t).is_ok()
        };
        for g in &self.agent_graphs {
            if g.is_empty() || !iri_like(g) {
                return Err(format!(
                    "agentGraphs: {g:?} is not a graph IRI or an IRI pattern with *"
                ));
            }
        }
        if let Some(c) = &self.consolidated_graph {
            if oxrdf::NamedNode::new(c).is_err() {
                return Err(format!("consolidatedGraph: {c:?} is not an IRI"));
            }
            if self.is_agent_graph(c) {
                return Err("consolidatedGraph must not match agentGraphs".into());
            }
        }
        if let Some(im) = &self.imports {
            im.validate(self)?;
        }
        if let Some(c) = &self.consolidation {
            check_every("consolidation", c.every.as_deref())?;
            if !(2..=100).contains(&c.min_sources) {
                return Err("consolidation.minSources: a number from 2 to 100".into());
            }
            if self.consolidated_graph.is_none() || self.agent_graphs.is_empty() {
                return Err(
                    "consolidation needs agentGraphs and a consolidatedGraph to write to".into(),
                );
            }
        }
        if let Some(r) = &self.retention {
            check_every("retention", r.every.as_deref())?;
            if duration_days(&r.after).is_none_or(|d| d < 1.0) {
                return Err(format!(
                    "retention.after: {:?} is not a duration of at least 1d, such as 365d",
                    r.after
                ));
            }
            if r.graphs.len() > MAX_AGENT_GRAPHS {
                return Err(format!(
                    "retention.graphs: at most {MAX_AGENT_GRAPHS} patterns"
                ));
            }
            for g in &r.graphs {
                if g.is_empty() || !iri_like(g) {
                    return Err(format!(
                        "retention.graphs: {g:?} is not a graph IRI or an IRI pattern with *"
                    ));
                }
            }
            if self.agent_graphs.is_empty() {
                return Err(
                    "retention deletes session graphs of agent memory: set agentGraphs".into(),
                );
            }
        }
        for name in self.agents.keys() {
            if name.is_empty() || name.len() > 200 {
                return Err(format!("agents: invalid agent name {name:?}"));
            }
        }
        if let Some(r) = &self.review {
            for (field, v) in [
                ("review.notifyAfter", &r.notify_after),
                ("review.repeatEvery", &r.repeat_every),
            ] {
                if let Some(d) = v
                    && duration_days(d).is_none_or(|x| x < MIN_EVERY_DAYS)
                {
                    return Err(format!(
                        "{field}: {d:?} is not a duration of at least 1h, such as 2d or 12h"
                    ));
                }
            }
        }
        if let Some(sb) = &self.scratch_branches
            && let Some(t) = &sb.ttl
            && t != SCRATCH_TTL_OFF
            && scratch_ttl(t).is_none()
        {
            return Err(format!(
                "scratchBranches.ttl: {t:?} is not a duration from 1m to 3650d, such as 24h, or off"
            ));
        }
        if let Some(sb) = &self.scratch_branches {
            if let Some(n) = sb.max_per_principal
                && !(1..=MAX_SCRATCH_PER_PRINCIPAL).contains(&n)
            {
                return Err(format!(
                    "scratchBranches.maxPerPrincipal: {n} is not from 1 to {MAX_SCRATCH_PER_PRINCIPAL}"
                ));
            }
            if let Some(t) = &sb.notify_before
                && scratch_ttl(t).is_none()
            {
                return Err(format!(
                    "scratchBranches.notifyBefore: {t:?} is not a duration from 1m to 3650d, such as 6h"
                ));
            }
        }
        if let Some(r) = &self.redaction {
            r.validate()?;
        }
        Ok(())
    }

    /// All custom secret patterns configured for the dataset: legacy
    /// `imports.secretPatterns` and `redaction.patterns`.
    pub fn effective_secret_patterns(&self) -> Vec<&SecretPattern> {
        self.imports
            .iter()
            .flat_map(|i| i.secret_patterns.iter())
            .chain(self.redaction.iter().flat_map(|r| r.patterns.iter()))
            .collect()
    }

    /// How server-side document ingestion handles redaction matches (`redact` by default).
    #[cfg_attr(not(feature = "mcp"), allow(dead_code))]
    pub fn server_ingest_redaction(&self) -> ServerIngestRedaction {
        self.redaction
            .as_ref()
            .map_or(ServerIngestRedaction::Redact, |r| r.server_ingest)
    }

    /// Whether `register_source` checks every graph rather than only graphs under `imports.base`.
    #[cfg_attr(not(feature = "mcp"), allow(dead_code))]
    pub fn redaction_everywhere(&self) -> bool {
        self.redaction.as_ref().is_some_and(|r| r.everywhere)
    }

    /// Whether known secret values (server secrets on the server) are redacted.
    #[cfg_attr(not(feature = "mcp"), allow(dead_code))]
    pub fn redaction_known_values(&self) -> bool {
        self.redaction.as_ref().is_none_or(|r| r.known_values)
    }

    /// Build the unified redaction [`sparkles_memory_import::redact::Policy`] for this
    /// dataset, merging built-in patterns, `imports.secretPatterns`, `redaction`, and
    /// any caller-supplied known values.
    #[cfg(feature = "mcp")]
    pub fn redaction_policy(
        &self,
        known_values: Vec<String>,
        known_label: &str,
    ) -> sparkles_memory_import::redact::Policy {
        use sparkles_memory_import::redact;
        let mut patterns = redact::builtin();
        for p in self.effective_secret_patterns() {
            if let Ok(pat) = redact::Pattern::new(&p.name, &p.regex) {
                patterns.push(pat);
            }
        }
        let mut policy = redact::Policy::from_patterns(patterns);
        if let Some(r) = &self.redaction {
            if let Some(e) = r.entropy {
                policy.entropy = Some(redact::EntropyConfig {
                    min_length: e.min_length,
                    min_bits_per_char: e.min_bits_per_char,
                });
            }
            for cat in &r.personal {
                if let Some(c) = redact::PersonalCategory::parse(cat)
                    && !policy.personal.contains(&c)
                {
                    policy.personal.push(c);
                }
            }
            for expr in &r.allow {
                if let Ok(re) = regex::Regex::new(expr) {
                    policy.allow.push(re);
                }
            }
        }
        if self.redaction_known_values() && !known_values.is_empty() {
            policy = policy.with_known_values(known_values, known_label);
        }
        policy
    }
}

impl Imports {
    fn validate(&self, s: &MemorySettings) -> Result<(), String> {
        if oxrdf::NamedNode::new(format!("{}x", self.base)).is_err()
            || !(self.base.ends_with('/') || self.base.ends_with('#'))
        {
            return Err(format!(
                "imports.base: {:?} is not an IRI that ends in / or #",
                self.base
            ));
        }
        // imported facts stay unreviewed until a person promotes them
        if !s.is_agent_graph(&format!("{}x", self.base)) {
            return Err(format!(
                "imports.base: agentGraphs must match the import graphs; add {:?}",
                format!("{}*", self.base)
            ));
        }
        validate_secret_patterns("imports.secretPatterns", &self.secret_patterns)?;
        Ok(())
    }
}

fn volatile_id(ds: &Dataset) -> uuid::Uuid {
    ds.main()
        .map_or_else(|| ds.store.dataset_id(), |m| m.store.dataset_id())
}

pub(crate) fn read_file(st: &AppState, ds: &Dataset, file: &'static str) -> Result<Option<Value>> {
    match ds.store.root() {
        Some(root) => match std::fs::read(root.join(file)) {
            Ok(b) => {
                let v: Value =
                    serde_json::from_slice(&b).with_context(|| format!("{file} of {}", ds.name))?;
                // a version member newer than this release writes is refused
                if sparkles::formats::settings_file(file).is_some() {
                    sparkles::formats::check_settings(file, &v)
                        .with_context(|| format!("{file} of {}", ds.name))?;
                }
                Ok(Some(v))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {file} of {}", ds.name)),
        },
        None => Ok(st.volatile.0.lock().get(&(volatile_id(ds), file)).cloned()),
    }
}

pub(crate) fn write_file(st: &AppState, ds: &Dataset, file: &'static str, v: &Value) -> Result<()> {
    match ds.store.root() {
        Some(root) => {
            let mut v = v.clone();
            if sparkles::formats::settings_file(file).is_some() {
                sparkles::formats::stamp_settings(file, &mut v);
            }
            let bytes = serde_json::to_vec_pretty(&v)?;
            sparkles::guard::config::write_atomic(&root.join(file), &bytes)
                .with_context(|| format!("writing {file} of {}", ds.name))
        }
        None => {
            st.volatile
                .0
                .lock()
                .insert((volatile_id(ds), file), v.clone());
            Ok(())
        }
    }
}

/// Remove a dataset's file (nothing when there is none).
pub(crate) fn remove_file(st: &AppState, ds: &Dataset, file: &'static str) -> Result<()> {
    match ds.store.root() {
        Some(root) => match std::fs::remove_file(root.join(file)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("removing {file} of {}", ds.name))
            }
            _ => Ok(()),
        },
        None => {
            st.volatile.0.lock().remove(&(volatile_id(ds), file));
            Ok(())
        }
    }
}

impl Volatile {
    /// Forget the files of a deleted in-memory dataset instance.
    pub fn forget(&self, dataset_id: Option<uuid::Uuid>) {
        let Some(id) = dataset_id else {
            return;
        };
        self.0.lock().retain(|k, _| k.0 != id);
    }
}

impl crate::settings::Typed for MemorySettings {
    fn validate(&self, _: crate::settings::Providers) -> Result<(), String> {
        MemorySettings::validate(self)
    }
}

/// The effective memory settings of a dataset (spec C19 §4).
pub fn memory_settings(st: &AppState, ds: &Dataset) -> MemorySettings {
    crate::settings::effective(st, ds, &crate::settings::MEMORY)
}

/// Fail-closed memory settings read for review-policy enforcement: refuses when
/// `memory.json` is unreadable, corrupt, invalid, or stamped with an unsupported future
/// format instead of reverting to immediate mode.
pub fn try_memory_settings(
    st: &AppState,
    ds: &Dataset,
) -> std::result::Result<MemorySettings, String> {
    crate::settings::try_effective(st, ds, &crate::settings::MEMORY)
}

/// The agent key in `memory.json` matching `p` (user name first, then roles) whose policy
/// satisfies `pred`, along with whether the match came from a role (`true`) or user (`false`).
pub fn matched_agent_policy(
    p: &Principal,
    settings: &MemorySettings,
    pred: impl Fn(&AgentPolicy) -> bool,
) -> Option<(String, bool)> {
    let c = p.caller();
    if let Some(user) = &c.user
        && settings.agents.get(user).is_some_and(&pred)
    {
        return Some((user.clone(), false));
    }
    c.roles
        .iter()
        .find(|role| settings.agents.get(*role).is_some_and(&pred))
        .map(|role| (role.clone(), true))
}

/// Whether `p` matches `agent_key` as its user name or one of its roles.
pub fn principal_matches_agent_key(p: &Principal, agent_key: &str) -> bool {
    let c = p.caller();
    c.user.as_deref() == Some(agent_key) || c.roles.iter().any(|r| r == agent_key)
}

/// Enforce reviewer eligibility when publishing (merging or cherry-picking) changes into
/// `main` (C33 approval queue). Refuses self-approval by any principal subject to
/// `sparqlUpdates: "review"`, or by the creator/agent of a `sparqlUpdates` review-queue
/// branch, and fails closed if `memory.json` cannot be read.
pub fn check_publish_to_main(
    st: &AppState,
    ds: &Dataset,
    p: &Principal,
    source_info: Option<&sparkles::branch::BranchInfo>,
) -> std::result::Result<(), (u16, &'static str, String)> {
    let settings = try_memory_settings(st, ds).map_err(|msg| (500, "invalid-settings", msg))?;
    if let Some((agent, _)) = matched_agent_policy(p, &settings, |a| {
        a.sparql_updates == ConversationFacts::Review
    }) {
        return Err((
            403,
            "forbidden",
            format!(
                "sparqlUpdates is review for {agent}: another reviewer must approve and merge changes into main"
            ),
        ));
    }
    if let Some(info) = source_info
        && let Some(scratch) = &info.scratch
        && let Some(queue) = &scratch.review_queue
        && queue.kind == "sparqlUpdates"
        && queue.target == sparkles::branch::MAIN
        && !p.is_local()
        && (scratch.creator == p.id() || principal_matches_agent_key(p, &queue.agent))
    {
        return Err((
            403,
            "forbidden",
            format!(
                "branch {} is a sparqlUpdates review queue for {}: another reviewer must approve and merge it into main",
                info.name, queue.agent
            ),
        ));
    }
    Ok(())
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/$/memory/{ds}", get(get_memory).put(put_memory))
        .route(
            "/$/queries/{ds}/suggestions",
            get(list_suggestions)
                .post(suggest)
                .delete(delete_suggestion),
        )
}

async fn get_memory(State(st): St, Path(name): Path<String>) -> ApiResult<Json<Value>> {
    let ds = dataset(&st, &name)?;
    Ok(Json(
        serde_json::to_value(memory_settings(&st, &ds)).unwrap_or_default(),
    ))
}

/// `PUT /$/memory/{ds}`: the `PUT` of `/$/settings/{ds}/memory`, with the answer of
/// `GET`.
async fn put_memory(
    State(st): St,
    Path(name): Path<String>,
    headers: axum::http::HeaderMap,
    AdminBody(body): AdminBody,
) -> ApiResult<Json<Value>> {
    let ds = dataset(&st, &name)?;
    let r = crate::settings::http::write(
        st,
        ds,
        &crate::settings::MEMORY,
        crate::settings::http::Write::Put(body),
        &headers,
    )
    .await?;
    Ok(Json(r.effective))
}

/// One suggested example.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Suggestion {
    id: String,
    question: String,
    query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    explanation: Option<String>,
    by: String,
    at: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SuggestBody {
    question: String,
    query: String,
    explanation: Option<String>,
}

fn suggestions_of(st: &AppState, ds: &Dataset) -> Result<Vec<Suggestion>> {
    Ok(match read_file(st, ds, SUGGESTIONS_FILE)? {
        Some(v) => serde_json::from_value(v.get("suggestions").cloned().unwrap_or_default())
            .with_context(|| format!("{SUGGESTIONS_FILE} of {}", ds.name))?,
        None => Vec::new(),
    })
}

fn store_suggestions(st: &AppState, ds: &Dataset, list: &[Suggestion]) -> Result<()> {
    write_file(
        st,
        ds,
        SUGGESTIONS_FILE,
        &json!({ "format": 1, "suggestions": list }),
    )
}

/// Serializes the read-modify-write of suggestion files.
static SUGGESTIONS_LOCK: Mutex<()> = Mutex::new(());

async fn list_suggestions(State(st): St, Path(name): Path<String>) -> ApiResult<Json<Value>> {
    let ds = dataset(&st, &name)?;
    blocking(move || {
        let mut list = suggestions_of(&st, &ds)
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
        list.reverse();
        Ok(Json(json!({ "dataset": ds.name, "suggestions": list })))
    })
    .await
}

async fn suggest(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    AdminBody(body): AdminBody,
) -> ApiResult<Response> {
    let ds = dataset(&st, &name)?;
    let b: SuggestBody =
        serde_json::from_slice(&body).map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    let question = b.question.trim().to_string();
    if question.is_empty() || question.chars().count() > 2000 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "question must hold 1 to 2000 characters",
        ));
    }
    if b.query.trim().is_empty() || b.query.chars().count() > 65536 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "query must hold 1 to 65536 characters",
        ));
    }
    if b.explanation
        .as_ref()
        .is_some_and(|e| e.chars().count() > 400)
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "explanation must be at most 400 characters",
        ));
    }
    let mut prefixes = sparkles::io::standard_prefixes();
    prefixes.extend(ds.store.prefixes());
    let pv: Vec<(String, String)> = prefixes.into_iter().collect();
    if let Err(e) = sparkles::sparql::parse_query(&b.query, None, &pv) {
        return Err(
            if sparkles::sparql::update::parse_update(
                &b.query,
                &sparkles::sparql::QueryOptions {
                    prefixes: pv.clone(),
                    ..Default::default()
                },
            )
            .is_ok()
            {
                err_code(
                    StatusCode::BAD_REQUEST,
                    "not-a-query",
                    "this is SPARQL Update; only queries can be examples",
                )
            } else {
                err_code(StatusCode::BAD_REQUEST, "syntax", e.to_string())
            },
        );
    }
    let s = Suggestion {
        id: uuid::Uuid::new_v4().simple().to_string()[..16].to_string(),
        question,
        query: b.query,
        explanation: b.explanation.filter(|e| !e.trim().is_empty()),
        by: p.id(),
        at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    };
    blocking(move || {
        let _g = SUGGESTIONS_LOCK.lock();
        let mut list = suggestions_of(&st, &ds)
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
        if list.len() >= MAX_SUGGESTIONS {
            return Err(err_code(
                StatusCode::CONFLICT,
                "too-many-suggestions",
                format!(
                    "dataset {} already has {MAX_SUGGESTIONS} suggestions; an administrator must review them first",
                    ds.name
                ),
            ));
        }
        list.push(s.clone());
        store_suggestions(&st, &ds, &list)
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
        Ok((StatusCode::CREATED, Json(s)).into_response())
    })
    .await
}

#[derive(Deserialize)]
struct IdParam {
    id: String,
}

async fn delete_suggestion(
    State(st): St,
    Path(name): Path<String>,
    Query(q): Query<IdParam>,
) -> ApiResult<StatusCode> {
    let ds = dataset(&st, &name)?;
    blocking(move || {
        let _g = SUGGESTIONS_LOCK.lock();
        let mut list = suggestions_of(&st, &ds)
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
        let before = list.len();
        list.retain(|s| s.id != q.id);
        if list.len() == before {
            return Err(err_code(
                StatusCode::NOT_FOUND,
                "unknown-suggestion",
                format!("no suggestion {:?}", q.id),
            ));
        }
        store_suggestions(&st, &ds, &list)
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    async fn send(app: &Router, req: Request<Body>) -> (StatusCode, Value) {
        let res = app.clone().oneshot(req).await.unwrap();
        let s = res.status();
        let b = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
    }

    fn json_req(method: &str, uri: &str, body: Value) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn memory_settings_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let st = Arc::new(
            AppState::new(
                dir.path(),
                sparkles::store::StoreOptions::default(),
                std::time::Duration::from_secs(30),
            )
            .unwrap(),
        );
        let ds = st.create("org", crate::state::DbType::Persistent).unwrap();
        let app = crate::http::router(st.clone());
        let (s, v) = send(
            &app,
            Request::get("/$/memory/org").body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v, json!({"agentGraphs": [], "agents": {}}));
        let set = json!({
            "agentGraphs": ["https://example.org/memory/agents/*"],
            "consolidatedGraph": "https://example.org/memory/consolidated",
            "agents": {"agent-7": {"conversationFacts": "immediate"}}
        });
        let (s, v) = send(&app, json_req("PUT", "/$/memory/org", set.clone())).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v, set);
        assert!(ds.store.root().unwrap().join(MEMORY_FILE).exists());
        let m = memory_settings(&st, &ds);
        assert!(m.is_agent_graph("https://example.org/memory/agents/agent-7/sessions/s1"));
        assert!(!m.is_agent_graph("https://example.org/hr"));
        for bad in [
            json!({"agentGraphs": ["not an iri"]}),
            json!({"agentGraphs": [], "unknown": 1}),
            json!({"agentGraphs": ["https://x.example/*"], "consolidatedGraph": "https://x.example/c"}),
            json!({"agents": {"a": {"conversationFacts": "later"}}}),
            json!({"agents": {"a": {"sparqlUpdates": "later"}}}),
            json!({"redaction": {"personal": ["ssn"]}}),
            json!({"redaction": {"entropy": {"minLength": 4}}}),
            json!({"redaction": {"entropy": {"minLength": 1025}}}),
            json!({"redaction": {"entropy": {"minBitsPerChar": -0.1}}}),
            json!({"redaction": {"entropy": {"minBitsPerChar": 9.0}}}),
            json!({"redaction": {"allow": ["[invalid"]}}),
            json!({"redaction": {"serverIngest": "ignore"}}),
        ] {
            let (s, _) = send(&app, json_req("PUT", "/$/memory/org", bad.clone())).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}");
        }
        // Without `redaction`, memory.json stays at format 1 for older releases.
        let disk: Value = serde_json::from_slice(
            &std::fs::read(ds.store.root().unwrap().join(MEMORY_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(disk["format"], 1, "{disk}");
        // With `redaction`, memory.json stamps format 4.
        let with_red = json!({
            "agentGraphs": ["https://example.org/memory/agents/*"],
            "redaction": {
                "patterns": [{"name": "acme-id", "regex": "ACME-[0-9]{6}"}],
                "entropy": {"minLength": 20, "minBitsPerChar": 4.0},
                "personal": ["email", "iban"],
                "allow": ["ACME-000000"],
                "knownValues": true,
                "everywhere": true,
                "serverIngest": "refuse"
            }
        });
        let (s, v) = send(&app, json_req("PUT", "/$/memory/org", with_red)).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["redaction"]["serverIngest"], "refuse", "{v}");
        let disk: Value = serde_json::from_slice(
            &std::fs::read(ds.store.root().unwrap().join(MEMORY_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(disk["format"], 4, "{disk}");
        // With `sparqlUpdates: "review"`, memory.json stamps format 5.
        let with_review_updates = json!({
            "agents": {"agent-7": {"sparqlUpdates": "review"}}
        });
        let (s, v) = send(&app, json_req("PUT", "/$/memory/org", with_review_updates)).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["agents"]["agent-7"]["sparqlUpdates"], "review", "{v}");
        let disk: Value = serde_json::from_slice(
            &std::fs::read(ds.store.root().unwrap().join(MEMORY_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(disk["format"], 5, "{disk}");
        for entropy in [
            json!({"minLength": 8, "minBitsPerChar": 8.0}),
            json!({"minLength": 1024, "minBitsPerChar": 0.0}),
        ] {
            let (s, v) = send(
                &app,
                json_req(
                    "PUT",
                    "/$/memory/org",
                    json!({
                        "redaction": { "entropy": entropy }
                    }),
                ),
            )
            .await;
            assert_eq!(s, StatusCode::OK, "{v}");
            assert_eq!(v["redaction"]["entropy"], entropy, "{v}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn suggestions() {
        let st = Arc::new(AppState::standalone(
            sparkles::store::StoreOptions::default(),
            std::time::Duration::from_secs(30),
        ));
        st.attach("org", crate::state::DbType::Mem, None).unwrap();
        let app = crate::http::router(st.clone());
        let q = "SELECT ?p WHERE { ?p ?q ?o }";
        let (s, v) = send(
            &app,
            json_req(
                "POST",
                "/$/queries/org/suggestions",
                json!({"question": "Who is on the payments team?", "query": q}),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        assert_eq!(v["by"], "local");
        let id = v["id"].as_str().unwrap().to_string();
        let (s, v) = send(
            &app,
            json_req(
                "POST",
                "/$/queries/org/suggestions",
                json!({"question": "x", "query": "INSERT DATA { <urn:a> <urn:b> <urn:c> }"}),
            ),
        )
        .await;
        assert_eq!(
            (s, v["code"].clone()),
            (StatusCode::BAD_REQUEST, json!("not-a-query"))
        );
        let (s, _) = send(
            &app,
            json_req(
                "POST",
                "/$/queries/org/suggestions",
                json!({"question": "", "query": q}),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, v) = send(
            &app,
            Request::get("/$/queries/org/suggestions")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            v["suggestions"][0]["question"],
            "Who is on the payments team?"
        );
        let (s, _) = send(
            &app,
            Request::delete(format!("/$/queries/org/suggestions?id={id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (s, _) = send(
            &app,
            Request::delete(format!("/$/queries/org/suggestions?id={id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        // the cap
        let ds = st.get("org").unwrap();
        let many: Vec<Suggestion> = (0..MAX_SUGGESTIONS)
            .map(|i| Suggestion {
                id: format!("{i}"),
                question: "q".into(),
                query: q.into(),
                explanation: None,
                by: "x".into(),
                at: "2026-10-09T00:00:00Z".into(),
            })
            .collect();
        store_suggestions(&st, &ds, &many).unwrap();
        let (s, v) = send(
            &app,
            json_req(
                "POST",
                "/$/queries/org/suggestions",
                json!({"question": "q", "query": q}),
            ),
        )
        .await;
        assert_eq!(
            (s, v["code"].clone()),
            (StatusCode::CONFLICT, json!("too-many-suggestions"))
        );
    }
}
