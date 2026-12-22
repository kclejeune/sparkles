//! C33 templates are read-only drafts, delegated to [`sparkles::agent_memory::template`].

use super::Outcome;
use super::errors::ToolError;
use super::tools::Tools;
use serde_json::{Map, Value};

impl Tools<'_> {
    pub(super) fn shape_template(&self, args: Map<String, Value>) -> Result<Outcome, ToolError> {
        sparkles::agent_memory::template::shape_template(self, args).map(|out| match out {
            sparkles::agent_memory::host::Outcome::Structured(v) => Outcome::Structured(v),
            sparkles::agent_memory::host::Outcome::Text(t) => Outcome::Text(t),
        })
    }
}
