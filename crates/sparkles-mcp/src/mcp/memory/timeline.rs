//! `entity_timeline`: delegated to [`sparkles::agent_memory::timeline`].

use super::host::from_outcome;
use crate::mcp::Outcome;
use crate::mcp::errors::ToolError;
use crate::mcp::tools::Tools;
use serde_json::{Map, Value};

impl Tools<'_> {
    pub fn entity_timeline(&self, args: Map<String, Value>) -> Result<Outcome, ToolError> {
        sparkles::agent_memory::timeline::entity_timeline(self, args).map(from_outcome)
    }
}
