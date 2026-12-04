//! Per-[`AppState`] function-pointer hooks connecting `sparkles-mcp` to `sparkles-assist`
//! (Ask, Explain notes/model prose, GraphRAG community reads, and assist HTTP routes)
//! without cyclic crate dependencies or process-global state.

use crate::mcp::errors::ToolError;
use crate::mcp::memory::Reader;
use crate::mcp::tools::{ExplainArgs, ExplainCore};
use crate::mcp::{Call, McpServer, Outcome};
use crate::state::{AppState, AppStateBuilder, Dataset};
use parking_lot::RwLock;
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

    /// Populate any `None` slots of `self` from `defaults` without overwriting handlers
    /// that are already set (preserving intentional overrides).
    pub fn fill_missing(mut self, defaults: AssistHooks) -> AssistHooks {
        if self.ask.is_none() {
            self.ask = defaults.ask;
        }
        if self.explain_notes.is_none() {
            self.explain_notes = defaults.explain_notes;
        }
        if self.community_reports.is_none() {
            self.community_reports = defaults.community_reports;
        }
        if self.brief_reports.is_none() {
            self.brief_reports = defaults.brief_reports;
        }
        if self.seed_communities.is_none() {
            self.seed_communities = defaults.seed_communities;
        }
        if self.extra_routes.is_none() {
            self.extra_routes = defaults.extra_routes;
        }
        self
    }

    /// Whether `defaults` would populate at least one currently-`None` slot in `self`.
    pub fn has_missing_from(&self, defaults: &AssistHooks) -> bool {
        (self.ask.is_none() && defaults.ask.is_some())
            || (self.explain_notes.is_none() && defaults.explain_notes.is_some())
            || (self.community_reports.is_none() && defaults.community_reports.is_some())
            || (self.brief_reports.is_none() && defaults.brief_reports.is_some())
            || (self.seed_communities.is_none() && defaults.seed_communities.is_some())
            || (self.extra_routes.is_none() && defaults.extra_routes.is_some())
    }
}

/// Interior-mutable per-[`AppState`] holder so missing [`AssistHooks`] fields can be
/// composed without silently dropping updates when a partial or empty table was staged
/// earlier.
struct AssistHooksSlot(RwLock<AssistHooks>);

/// Active [`AssistHooks`] installed on this [`AppState`] instance (defaults to all `None`).
pub fn assist_hooks(st: &AppState) -> AssistHooks {
    if let Some(slot) = st.get_extension::<AssistHooksSlot>() {
        return *slot.0.read();
    }
    st.get_extension::<AssistHooks>()
        .map(|h| *h)
        .unwrap_or_default()
}

/// Stage default [`AssistHooks`] on an [`AppStateBuilder`] before [`AppState`] is built,
/// composing any unset slots while preserving intentional overrides already staged on the
/// builder (whether via [`with_assist_hooks_defaults`] or raw
/// `AppStateBuilder::with_extension(Arc::new(AssistHooks { .. }))`).
pub fn with_assist_hooks_defaults(
    builder: AppStateBuilder,
    defaults: AssistHooks,
) -> AppStateBuilder {
    let existing = if let Some(slot) = builder.get_extension::<AssistHooksSlot>() {
        *slot.0.read()
    } else if let Some(raw) = builder.get_extension::<AssistHooks>() {
        *raw
    } else {
        AssistHooks::default()
    };
    let composed = existing.fill_missing(defaults);
    builder.with_extension(Arc::new(AssistHooksSlot(RwLock::new(composed))))
}

/// Compose [`AssistHooks`] onto a specific [`AppState`] instance: any `None` slot is
/// populated from `hooks`, while handlers already set on this instance are preserved.
/// Prefer injecting at construction time via [`with_assist_hooks_defaults`].
pub fn install_assist_hooks(st: &AppState, hooks: AssistHooks) {
    if let Some(slot) = st.get_extension::<AssistHooksSlot>() {
        if !slot.0.read().has_missing_from(&hooks) {
            return;
        }
        let mut cur = slot.0.write();
        *cur = cur.fill_missing(hooks);
        return;
    }
    let seeded = st
        .get_extension::<AssistHooks>()
        .map(|h| *h)
        .unwrap_or_default();
    let slot = st.get_or_init_extension(|| Arc::new(AssistHooksSlot(RwLock::new(seeded))));
    if !slot.0.read().has_missing_from(&hooks) {
        return;
    }
    let mut cur = slot.0.write();
    *cur = cur.fill_missing(hooks);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn dummy_ask(_: &McpServer, _: &Call, _: Map<String, Value>) -> Result<Outcome, ToolError> {
        Ok(Outcome::Text("override-ask".into()))
    }

    fn default_ask(_: &McpServer, _: &Call, _: Map<String, Value>) -> Result<Outcome, ToolError> {
        Ok(Outcome::Text("default-ask".into()))
    }

    fn default_community(
        _: &McpServer,
        _: &Call,
        _: Map<String, Value>,
    ) -> Result<Outcome, ToolError> {
        Ok(Outcome::Text("default-community".into()))
    }

    fn default_explain(
        _: &McpServer,
        _: &Call,
        _: &ExplainArgs,
        _: ExplainCore,
        _: Instant,
    ) -> Result<Outcome, ToolError> {
        Ok(Outcome::Text("default-explain".into()))
    }

    #[test]
    fn partial_assist_hooks_composes_missing_and_preserves_override() {
        let partial = AssistHooks {
            ask: Some(dummy_ask),
            ..Default::default()
        };
        let defaults = AssistHooks {
            ask: Some(default_ask),
            explain_notes: Some(default_explain),
            community_reports: Some(default_community),
            ..Default::default()
        };

        // 1. Raw `with_extension(Arc::new(partial))` followed by runtime `install_assist_hooks`
        let st = AppStateBuilder::standalone(Default::default(), Duration::from_secs(5))
            .with_extension(Arc::new(partial))
            .build_standalone();
        assert!(assist_hooks(&st).ask.is_some());
        assert!(assist_hooks(&st).community_reports.is_none());

        install_assist_hooks(&st, defaults);
        let after = assist_hooks(&st);
        assert!(std::ptr::fn_addr_eq(
            after.ask.unwrap(),
            dummy_ask as ToolHook
        ));
        assert!(std::ptr::fn_addr_eq(
            after.explain_notes.unwrap(),
            default_explain as ExplainNotesHook
        ));
        assert!(std::ptr::fn_addr_eq(
            after.community_reports.unwrap(),
            default_community as ToolHook
        ));

        // 2. Empty `with_extension(Arc::new(AssistHooks::default()))` does NOT block later install
        let st_empty = AppStateBuilder::standalone(Default::default(), Duration::from_secs(5))
            .with_extension(Arc::new(AssistHooks::default()))
            .build_standalone();
        install_assist_hooks(&st_empty, defaults);
        let after_empty = assist_hooks(&st_empty);
        assert!(std::ptr::fn_addr_eq(
            after_empty.ask.unwrap(),
            default_ask as ToolHook
        ));
        assert!(std::ptr::fn_addr_eq(
            after_empty.community_reports.unwrap(),
            default_community as ToolHook
        ));

        // 3. Builder-time composition via `with_assist_hooks_defaults` preserves override
        let st_builder = with_assist_hooks_defaults(
            AppStateBuilder::standalone(Default::default(), Duration::from_secs(5))
                .with_extension(Arc::new(partial)),
            defaults,
        )
        .build_standalone();
        let after_builder = assist_hooks(&st_builder);
        assert!(std::ptr::fn_addr_eq(
            after_builder.ask.unwrap(),
            dummy_ask as ToolHook
        ));
        assert!(std::ptr::fn_addr_eq(
            after_builder.community_reports.unwrap(),
            default_community as ToolHook
        ));
    }
}
