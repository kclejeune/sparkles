//! Per-[`AppState`] function-pointer hooks connecting `sparkles-mcp` to `sparkles-assist`
//! (Ask, Explain notes/model prose, GraphRAG community reads, and assist HTTP routes)
//! without cyclic crate dependencies or process-global state.

use crate::mcp::errors::ToolError;
use crate::mcp::memory::Reader;
use crate::mcp::tools::{ExplainArgs, ExplainCore};
use crate::mcp::{Call, McpServer, Outcome};
use crate::state::{AppState, Dataset};
use serde_json::{Map, Value};
use std::sync::Arc;
use std::time::Instant;

/// Compact summary of a GraphRAG community report rendered by `memory_brief` and `recall`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommunityReportSummary {
    pub iri: String,
    pub community: String,
    pub level: u32,
    pub title: String,
    pub summary: String,
    pub status: &'static str,
    pub member_count: u64,
}

/// Community reports attached to a `recall` response (`communities: true`).
#[derive(Clone, Debug, Default)]
pub struct SeedCommunities {
    /// The level asked for, or `None` for each seed's finest community.
    pub level: Option<u32>,
    /// Each report with the seed numbers its community holds.
    pub reports: Vec<(CommunityReportSummary, Vec<usize>)>,
    /// Why no report is shown, when none can be (`"off"` or `"access"`).
    pub unavailable: Option<&'static str>,
}

/// Hook executing an MCP tool (`ask` or `community_reports`).
pub type ToolHook = fn(&McpServer, &Call, Map<String, Value>) -> Result<Outcome, ToolError>;

/// Hook executing `explain_query` with `notes: true` (and optional `useServerModel: true`).
pub type ExplainNotesHook =
    fn(&McpServer, &Call, &ExplainArgs, ExplainCore, Instant) -> Result<Outcome, ToolError>;

/// Hook fetching best-rated coarsest-level community reports for `memory_brief`.
pub type BriefReportsHook = fn(
    &McpServer,
    &Dataset,
    &Reader,
    bool,
) -> Result<Vec<CommunityReportSummary>, sparkles::error::Error>;

/// Hook fetching seed community reports for `recall` (`communities: true`).
pub type SeedCommunitiesHook = fn(
    &McpServer,
    &Dataset,
    &Reader,
    &[(usize, String)],
    Option<u32>,
    Option<&str>,
) -> Result<SeedCommunities, sparkles::error::Error>;

/// Hook providing extra HTTP routes for local routers such as `sparkles memory --loc`.
pub type ExtraRoutesHook = fn(&Arc<AppState>) -> sparkles_runtime::http::ExtraRoutes;

/// Function-pointer hook table installed per [`AppState`] instance (via
/// `AppStateBuilder::with_extension(Arc::new(hooks))` or [`install_assist_hooks`]) so
/// MCP tools and local CLI routers can invoke `sparkles-assist` subsystems.
#[derive(Clone, Copy, Default)]
pub struct AssistHooks {
    /// Execute the `ask` MCP tool.
    pub ask: Option<ToolHook>,
    /// Execute `explain_query` with `notes: true` (and optional `useServerModel: true`).
    pub explain_notes: Option<ExplainNotesHook>,
    /// Execute the `community_reports` MCP tool.
    pub community_reports: Option<ToolHook>,
    /// Fetch the best-rated coarsest-level community reports for `memory_brief`.
    pub brief_reports: Option<BriefReportsHook>,
    /// Fetch seed community reports for `recall` (`communities: true`).
    pub seed_communities: Option<SeedCommunitiesHook>,
    /// Extra HTTP routes merged into local routers such as `sparkles memory --loc`.
    pub extra_routes: Option<ExtraRoutesHook>,
}

impl AssistHooks {
    /// Merge `other` into `self`: any non-`None` handler in `other` overrides the
    /// corresponding slot in `self`.
    pub fn merge(mut self, other: AssistHooks) -> AssistHooks {
        if other.ask.is_some() {
            self.ask = other.ask;
        }
        if other.explain_notes.is_some() {
            self.explain_notes = other.explain_notes;
        }
        if other.community_reports.is_some() {
            self.community_reports = other.community_reports;
        }
        if other.brief_reports.is_some() {
            self.brief_reports = other.brief_reports;
        }
        if other.seed_communities.is_some() {
            self.seed_communities = other.seed_communities;
        }
        if other.extra_routes.is_some() {
            self.extra_routes = other.extra_routes;
        }
        self
    }
}

/// Active [`AssistHooks`] installed on this [`AppState`] instance (defaults to all `None`).
pub fn assist_hooks(st: &AppState) -> AssistHooks {
    st.get_extension::<AssistHooks>()
        .map(|h| *h)
        .unwrap_or_default()
}

/// Install [`AssistHooks`] on a specific [`AppState`] instance if not already installed.
/// Prefer injecting at construction time via `AppStateBuilder::with_extension`.
pub fn install_assist_hooks(st: &AppState, hooks: AssistHooks) {
    let _ = st.set_extension_once(Arc::new(hooks));
}
