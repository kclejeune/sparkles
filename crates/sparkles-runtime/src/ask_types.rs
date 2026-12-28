//! Shared request options and role-list resolution types for natural-language Ask,
//! referenced by `assistant` in `sparkles-runtime` and implemented in `sparkles-mcp::ask`.

use crate::models::{Models, Pair, Role};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// The default complexity score from which a stronger pair starts (§5.5).
pub const DEFAULT_COMPLEXITY_THRESHOLD: u32 = 8;
/// The default score from which the best stored example's complexity counts.
pub const DEFAULT_EXAMPLE_SCORE: f64 = 0.8;

/// The pairs of each role, in order.
pub type RoleLists = BTreeMap<Role, Vec<Pair>>;

/// The lists of each role after a dataset's overrides (§3.5): a role the overrides name
/// replaces the server's list, an empty list turns the role off, and an absent role
/// uses its fallback after overrides (`repair` uses `draft`, `community` uses
/// `summarize`).
pub fn resolve_lists(models: &Models, overrides: &RoleLists) -> RoleLists {
    let mut out = RoleLists::new();
    for r in Role::ALL {
        if let Some(l) = overrides.get(&r).or_else(|| models.config.roles.get(&r)) {
            out.insert(r, l.clone());
        }
    }
    for role in Role::ALL {
        if !out.contains_key(&role)
            && let Some(fallback) = role.fallback()
            && let Some(pairs) = out.get(&fallback).cloned()
        {
            out.insert(role, pairs);
        }
    }
    out
}

/// Whether a question is answered from the data or from community reports (C22 §2.4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum AskMode {
    /// classify the question (C22 §7.1)
    #[default]
    Auto,
    /// answer from the data with a query
    Local,
    /// answer from the community reports
    Global,
}

impl AskMode {
    pub fn as_str(self) -> &'static str {
        match self {
            AskMode::Auto => "auto",
            AskMode::Local => "local",
            AskMode::Global => "global",
        }
    }
}

/// An earlier turn of the same conversation (§5.1).
#[derive(Clone, Debug, PartialEq)]
pub struct Turn {
    pub question: String,
    pub query: String,
}

/// Wrapper around [`sparkles::access::Preparation`] implementing `Debug` for [`AskOptions`].
#[derive(Clone)]
pub struct AskPreparation(pub sparkles::access::Preparation);

impl std::fmt::Debug for AskPreparation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AskPreparation(..)")
    }
}

/// What one ask is asked to do.
#[derive(Clone, Debug)]
pub struct AskOptions {
    /// Opt-in structured page grounding. Never infer this from question text.
    pub about_iri: Option<String>,
    pub dataset: String,
    pub question: String,
    /// the ask's id, reported in `usage` (`POST /api/v1/datasets/{ds}/ai/asks` gives one)
    pub id: Option<String>,
    /// pairs forced for some roles (`--pair`): the role's list is that pair alone
    pub pairs: Vec<(Role, Pair)>,
    /// the lists of each role (a dataset's, from [`resolve_lists`]); the server's
    /// lists when `None`
    pub lists: Option<RoleLists>,
    /// **Try harder**: the draft starts at this pair of its list (§5.5)
    pub draft_start: Option<usize>,
    /// earlier turns, oldest first
    pub context: Vec<Turn>,
    /// the answer to a `clarify` of an earlier ask of the same question
    pub clarification: Option<String>,
    /// a query to check, run and summarize instead of drafting one (the UI's
    /// **Summarize again** after an edit)
    pub query: Option<String>,
    /// run the checked query (false: stop after the check)
    pub run: bool,
    /// summarize the rows
    pub summary: bool,
    /// the rows returned in the result
    pub max_rows: usize,
    /// the rows sent to the summary
    pub rows_for_summary: usize,
    /// the deadline of the whole ask
    pub deadline: Duration,
    /// optional absolute deadline (takes precedence over `started + deadline`)
    pub deadline_at: Option<Instant>,
    /// the token budget of the whole ask
    pub max_tokens: u64,
    /// the complexity score from which a stronger pair starts (§5.5)
    pub complexity_threshold: u32,
    /// the score from which the best stored example's complexity counts
    pub example_score: f64,
    /// the state the tools read, as `at` of `/{ds}/sparql`
    pub at: Option<Value>,
    /// the branch the tools read
    pub branch: Option<String>,
    pub reasoning: Option<bool>,
    /// Query tools also support demand and auto, with an optional profile.
    pub reasoning_mode: Option<String>,
    pub reasoning_profile: Option<String>,
    /// also return the result in the `application/x-sparkles+json` form of
    /// `/{ds}/sparql` as `result.results`, which the UI renders
    pub full_results: bool,
    /// set when the client went away: the pipeline stops at its next step
    pub cancel: Option<Arc<AtomicBool>>,
    /// the query memory grant the HTTP request was admitted with, which the ask's tool
    /// queries charge. The pipeline runs on a blocking thread, where the request's
    /// task-local grant does not reach, so the route captures it here.
    pub grant: Option<Arc<sparkles::sparql::pool::PoolGrant>>,
    /// an existing request preparation owner to reuse (e.g. from an MCP tool call)
    pub preparation: Option<AskPreparation>,
    /// answer from the data, from community reports, or as the question needs
    pub mode: AskMode,
    /// The HTTP Ask surface supports review and matching policies in global answers.
    pub policy_scoped_global: bool,
    /// use only reviewed community reports (`reviewedOnly`, C22 A7)
    pub reviewed_only: bool,
    /// the draft and repair pairs may receive rows, so their grounding may hold the
    /// communities of the linked entities (C22 §7.3), an exploration may show sample
    /// values and a repair of a result's shape may show its first rows
    pub report_context: bool,
    /// explore the data once when a draft gives no query or its query returns no rows,
    /// and draft again with what the exploration found, on by default
    pub explore: bool,
    /// repair once when a result's shape does not fit the form of the question, and
    /// keep the first answer when the repair does not answer
    pub shape_check: bool,
    /// the first drafts asked, whose results vote on the query, 1 to `MAX_DRAFTS`
    pub drafts: usize,
    /// link each mention with the classes that the words around it name as type
    /// hints, and show how many triples name each candidate
    pub type_hints: bool,
    /// cite claim occurrences under this review policy in the summary (C25)
    pub review_policy: Option<String>,
    /// resolve the linked entities through this matching policy's map (C25)
    pub matching_policy: Option<String>,
}

impl Default for AskOptions {
    fn default() -> AskOptions {
        AskOptions {
            dataset: String::new(),
            question: String::new(),
            id: None,
            pairs: Vec::new(),
            lists: None,
            draft_start: None,
            context: Vec::new(),
            clarification: None,
            query: None,
            run: true,
            summary: true,
            max_rows: 1000,
            rows_for_summary: 50,
            deadline: Duration::from_secs(120),
            deadline_at: None,
            max_tokens: 50_000,
            complexity_threshold: DEFAULT_COMPLEXITY_THRESHOLD,
            example_score: DEFAULT_EXAMPLE_SCORE,
            at: None,
            branch: None,
            reasoning: None,
            reasoning_mode: None,
            reasoning_profile: None,
            full_results: false,
            cancel: None,
            grant: None,
            preparation: None,
            mode: AskMode::Auto,
            policy_scoped_global: false,
            reviewed_only: false,
            report_context: false,
            explore: true,
            shape_check: false,
            drafts: 1,
            type_hints: false,
            about_iri: None,
            review_policy: None,
            matching_policy: None,
        }
    }
}
