//! Shared contract types for incremental views and live queries (`sparkles-incremental`).
//!
//! Kept in `sparkles-core` so `store`, `formats`, `sparql::ctx`, `sparql::group`, and
//! `sparql::viewsvc` share definitions, budgets, local term dictionaries, checkpoints,
//! and deferred publication cleanup with `sparkles-incremental` without a dependency cycle.

pub mod bridge;
pub mod budget;
pub mod graphs;
pub mod inference;
pub mod operation;
pub mod persist;
pub mod terms;
pub mod views;
pub mod zset;

use oxrdf::BlankNode;
use serde::Serialize;
use sha2::{Digest, Sha256};

/// The IRI of the local SERVICE that reads a `table` view (`view:read`).
pub const VIEW_READ: &str = "urn:x-sparkles:view#read";
/// The namespace of the view vocabulary (`view:`).
pub const VIEW_NS: &str = "urn:x-sparkles:view#";

/// Whether a node is maintained from the changes or evaluated again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Incremental,
    Recompute,
}

/// A node of a view's plan, as EXPLAIN shows it.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanNode {
    pub operator: String,
    pub mode: Mode,
    pub vars: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<PlanNode>,
}

impl PlanNode {
    /// Whether any node of the plan is a `recompute` node.
    pub fn has_recompute(&self) -> bool {
        self.mode == Mode::Recompute || self.children.iter().any(|c| c.has_recompute())
    }
}

/// An error of the views with its stable code, which the server maps to a status.
pub fn error(code: &str, message: impl Into<String>) -> crate::Error {
    crate::Error::Component(Box::new(crate::error::ComponentError::new(
        "views", code, message,
    )))
}

/// Deterministic blank node minted from a seed, template label, solution keys, and
/// optional multiplicity occurrence (spec F13 §4.6).
pub fn skolem(seed: &str, label: &str, keys: &[Vec<u8>], occurrence: Option<i64>) -> BlankNode {
    let mut h = Sha256::new();
    h.update(seed.as_bytes());
    h.update([0]);
    h.update(label.as_bytes());
    for k in keys {
        h.update((k.len() as u64).to_le_bytes());
        h.update(k);
    }
    if let Some(n) = occurrence {
        h.update([1]);
        h.update(n.to_le_bytes());
    }
    let d = h.finalize();
    let hex: String = d[..16].iter().map(|b| format!("{b:02x}")).collect();
    BlankNode::new_unchecked(format!("v{hex}"))
}
