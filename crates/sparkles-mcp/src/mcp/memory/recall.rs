//! `recall` (C17 §5.5): delegated to [`sparkles::agent_memory::recall`], with
//! server-side `DriftFence` evidence view opening on [`Tools::evidence_view`].

use super::host::from_outcome;
use crate::mcp::Outcome;
use crate::mcp::errors::{ErrorContext, ToolError};
use crate::mcp::tools::Tools;
use serde_json::{Map, Value};
use sparkles::error::Error;

pub use sparkles::agent_memory::recall::{
    HitRanks, ResolutionDoc, ResolvedDoc, Searched, Status, policy_error, rank_terms,
};

/// The memory an evidence view of a recall may hold while it selects its pair.
const VIEW_BYTES: u64 = 64 << 20;

impl Tools<'_> {
    pub fn recall(&self, args: Map<String, Value>) -> Result<Outcome, ToolError> {
        sparkles::agent_memory::recall::recall(self, args).map(from_outcome)
    }

    /// `recall` without seeds or a query, for a caller that names a policy: the
    /// policies and the map are checked at the selected view as `recall` checks them,
    /// and the result holds their metadata with no facts and no claims. Ask uses it
    /// before a question has entities, so no stand-in seed can bring in claims.
    pub fn recall_preflight(&self, args: Map<String, Value>) -> Result<Outcome, ToolError> {
        sparkles::agent_memory::recall::recall_preflight(self, args).map(from_outcome)
    }

    /// The evidence view a call that names a policy reads, selected from its own
    /// selector: Head, `atCommit` or `at`, including a named snapshot.
    pub fn evidence_view(
        &self,
        ds: &std::sync::Arc<crate::state::Dataset>,
        at_commit: Option<u64>,
        at: Option<&Value>,
        deadline: std::time::Instant,
        ctx: &ErrorContext,
    ) -> Result<sparkles::store::BoundEvidenceView, ToolError> {
        // before the selector, which would tell which past states exist
        self.read_endpoint(&ds.name, crate::auth::Endpoint::Query)?;
        let sel =
            crate::mcp::tools::selector(at_commit, at)?.unwrap_or(sparkles::history::At::Head);
        let main = match &ds.branch {
            Some(b) => b
                .main
                .upgrade()
                .ok_or_else(|| ToolError::new("unknown-dataset", 404, "the dataset is gone"))?,
            None => ds.clone(),
        };
        let drift = crate::settings::evidence::DriftFence::capture(&self.server.state, &main)
            .map_err(|e| ctx.engine(e))?;
        let control = sparkles::task::Control {
            deadline: Some(deadline),
            ..sparkles::task::Control::with_cancel(self.call.cancel.clone())
        };
        let query_limit = self.cfg().query_memory_bytes.unwrap_or(u64::MAX);
        let grant = self.call.grant.clone().or_else(|| {
            ds.dataset
                .query_options()
                .pool
                .map(|pool| std::sync::Arc::new(pool.empty_grant()))
        });
        let preparation = match grant {
            Some(grant) => sparkles::access::Preparation::with_grant(control, query_limit, grant),
            None => sparkles::access::Preparation::new(control, query_limit),
        }
        .and_then(|prep| prep.with_selection_limit(VIEW_BYTES))
        .map_err(|e| ctx.engine(e))?;
        let view = main
            .dataset
            .store()
            .evidence_view_with_branch(ds.dataset.store(), &sel, &preparation)
            .map_err(|e| match &e {
                Error::Managed(m) if m.code == "configuration-history-inactive" => {
                    ToolError::new(m.code, m.status(), m.message.clone()).hint(
                        "claim citations and identity resolution need activated configuration history; leave out reviewPolicy and matchingPolicy to recall facts alone",
                    )
                }
                _ => ctx.engine(e),
            });
        let _declared = self.server.state.settings.hold_evidence_declarations();
        drift.check(&self.server.state).map_err(|e| ctx.engine(e))?;
        view
    }
}
