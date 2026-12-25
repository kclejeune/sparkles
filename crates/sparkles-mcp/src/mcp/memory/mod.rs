//! The read and write tools of agent memory (spec C17).
//!
//! Transport-free execution lives in [`sparkles::agent_memory`]; this module connects
//! authenticated MCP sessions (`Tools`) via [`host::McpDataset`] and provides the
//! MCP-specific memory tools (`check_query`, `similar_queries`, `register_source`,
//! review inbox, consolidation/retention maintenance).

pub mod assert;
pub use assert::{date_time, now_ms, principal_iri};
mod brief;
pub mod check;
mod diagnose;
pub(super) mod episode;
pub(super) mod evidence_budget;
mod host;
pub mod inbox;
pub mod ingest;
pub mod link;
pub use link::evidence_probe;
mod maintain;
pub mod pending;
pub mod policy;
pub mod recall;
pub mod review;
#[cfg(feature = "fmt")]
mod satisfiable;
mod similar;
pub mod text;
mod timeline;

use super::errors::{ErrorContext, ToolError};
use super::tools::Tools;
use crate::state::Dataset;
use sparkles::store::Snapshot;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

pub use sparkles::agent_memory::reader::{
    DEFAULT_GRAPH, Kept, OWL_SAME_AS, PROV, RDF_REIFIES, RDF_TYPE, RDFS_SUBCLASS, RRF_K, Reader,
    ReaderSource, SKOS_ALT, SKOS_EXACT, SPK, age_days, exists_term, graphs_arg, iri, iri_arg,
    is_vector, local_name, regex_text, score_json, values_iris,
};
pub use sparkles::agent_memory::stored::{Asserted, StoredTerms, keep_line, triple_key};

impl Tools<'_> {
    /// The reader of a call: the snapshot it names, the caller's query options for the
    /// `query` endpoint, and the deadline. Internal queries set the union default graph
    /// off, so that [`Reader::quads`] reads each quad once, and leave out the inferred
    /// default graph, which [`Reader::quads`] reads by its name.
    pub fn reader(
        &self,
        ds: &Arc<Dataset>,
        at_commit: Option<u64>,
        at: Option<&serde_json::Value>,
        reasoning: Option<bool>,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<Reader, ToolError> {
        // The options check the caller's `query` grant, so a caller without it learns
        // nothing about which past states exist.
        let reasoning = Self::reasoning(ds, reasoning);
        let opts = self.probe_options(ds, reasoning, deadline, ctx)?;
        let snap = self.snapshot(ds, at_commit, at, deadline)?;
        Ok(Reader::for_probes(snap, opts, deadline, reasoning))
    }

    /// The reader of `snap`, such as the snapshot of an evidence view, with the
    /// caller's query options as [`Self::reader`] gives them.
    pub fn reader_on(
        &self,
        ds: &Arc<Dataset>,
        snap: Arc<Snapshot>,
        reasoning: Option<bool>,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<Reader, ToolError> {
        let reasoning = Self::reasoning(ds, reasoning);
        let opts = self.probe_options(ds, reasoning, deadline, ctx)?;
        Ok(Reader::for_probes(snap, opts, deadline, reasoning))
    }

    fn probe_options(
        &self,
        ds: &Dataset,
        reasoning: bool,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<sparkles::sparql::QueryOptions, ToolError> {
        self.query_options(
            &ds.name,
            crate::auth::Endpoint::Query,
            reasoning,
            deadline,
            &BTreeMap::new(),
        )
        .map_err(|e| ctx.engine(e))
    }

    /// The reader of an authenticated [`sparkles::store::BoundEvidenceView`], keeping
    /// the view's reservation alive without extracting a raw snapshot.
    pub fn reader_on_evidence(
        &self,
        ds: &Arc<Dataset>,
        view: sparkles::store::BoundEvidenceView,
        reasoning: Option<bool>,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<Reader, ToolError> {
        let reasoning = Self::reasoning(ds, reasoning);
        let mut opts = self.probe_options(ds, reasoning, deadline, ctx)?;
        opts.union_default_graph = Some(false);
        opts.default_graph_extra.clear();
        Ok(Reader::from_evidence(
            view,
            ds.dataset.clone(),
            opts,
            deadline,
            reasoning,
        ))
    }

    /// The schema report of the caller's view over every graph, or `None` when the
    /// caller's grants do not reach the `info` endpoint. A view restricted by graph
    /// grants or protections gets a report of its own.
    pub fn view_report(
        &self,
        ds: &Dataset,
        r: &Reader,
        ctx: &ErrorContext,
    ) -> Result<Option<Arc<sparkles::schema::SchemaReport>>, ToolError> {
        if self.info_endpoint(&ds.name).is_err() {
            return Ok(None);
        }
        let timeout = r.deadline.saturating_duration_since(self.call.arrived);
        self.schema_report(
            ds,
            r.snap(),
            super::tools::SchemaReportRequest {
                graph: sparkles::schema::GraphSelection::Union,
                reasoning: r.reasoning,
                subject_classes: false,
                timeout,
                ctx,
            },
        )
        .map(Some)
    }
}

/// The definition of `assert_facts`.
pub fn assert_tool(cfg: &super::McpConfig) -> [super::schemas::ToolDef; 1] {
    assert::tool_def(cfg)
}

/// The definition of `ingest_episode`.
pub fn episode_tool(cfg: &super::McpConfig) -> [super::schemas::ToolDef; 1] {
    episode::tool_def(cfg)
}

/// The definitions of the ingestion tools.
pub fn ingest_tools(cfg: &super::McpConfig) -> [super::schemas::ToolDef; 4] {
    ingest::tool_defs(cfg)
}
