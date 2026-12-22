//! `link_entities` (C17 §5.4): delegated to [`sparkles::agent_memory::link`].

use super::Reader;
use super::host::{McpDataset, from_outcome};
use crate::mcp::Outcome;
use crate::mcp::errors::{ErrorContext, ToolError};
use crate::mcp::tools::Tools;
use crate::state::Dataset;
use oxrdf::NamedNode;
use serde_json::{Map, Value};
use sparkles::error::Error;
use std::sync::Arc;

pub use sparkles::agent_memory::link::{
    Candidate, DetailEvidence, LIST_DEPTH, LinkEvidence, LinkSetup, Linked, Mention, USE_CAP,
    default_labels, evidence_probe, literals_of, types_of, unavailable,
};

impl Tools<'_> {
    pub fn link_entities(&self, args: Map<String, Value>) -> Result<Outcome, ToolError> {
        sparkles::agent_memory::link::link_entities(self, args).map(from_outcome)
    }

    pub fn link_setup(
        &self,
        ds: &Arc<Dataset>,
        r: &Reader,
        labels: Vec<NamedNode>,
        graphs: Vec<NamedNode>,
        ctx: &ErrorContext,
    ) -> Result<LinkSetup, ToolError> {
        let mds = McpDataset::from_state(ds.clone());
        sparkles::agent_memory::link::link_setup(self, &mds, r, labels, graphs, ctx)
    }

    pub fn link(
        &self,
        r: &Reader,
        setup: &LinkSetup,
        m: &Mention,
        k: usize,
        ctx: &ErrorContext,
    ) -> Result<(Linked, bool, bool), ToolError> {
        sparkles::agent_memory::link::link(self, r, setup, m, k, ctx)
    }

    pub fn text_hits(
        &self,
        r: &Reader,
        preds: &[NamedNode],
        query: &str,
        graphs: &[NamedNode],
    ) -> Result<Vec<(NamedNode, f64, String)>, Error> {
        sparkles::agent_memory::link::text_hits(r, preds, query, graphs)
    }

    pub fn vector_hits(
        &self,
        r: &Reader,
        pred: &NamedNode,
        text: &str,
        graphs: &[NamedNode],
    ) -> Result<Vec<(NamedNode, f64)>, Error> {
        sparkles::agent_memory::link::vector_hits(r, pred, text, graphs)
    }
}
