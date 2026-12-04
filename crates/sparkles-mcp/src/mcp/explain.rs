//! `explain_query` (C11, extended by C18 §9.6): plan size/stop primitives and MCP tool
//! dispatch. Notes and model-written explanations dispatch into `sparkles-assist` via
//! [`crate::AssistHooks::explain_notes`].

use super::Outcome;
use super::errors::ToolError;
use super::tools::{ExplainArgs, Tools, parse, plan_lines};
use serde::Serialize;
use serde_json::{Map, Value};
use std::time::Instant;

/// Default deadline for `explain_query` with `profile: "run"`.
pub const RUN_TIMEOUT_SECS: u64 = 30;
/// Deepest plan the explanation reader reads without refusing.
pub const MAX_DEPTH: usize = 256;
/// Largest plan the explanation reader reads without refusing.
pub const MAX_NODES: usize = 10_000;

/// Whether the engine's plan is within the limits that the explanation reader reads a plan
/// by, so that a caller can refuse a plan before it spends a run on it.
pub fn fits(plan: &sparkles::sparql::PlanInfo) -> Result<(), String> {
    // the reader counts the root at depth 0 and refuses a node past `MAX_DEPTH`
    if plan.depth() > MAX_DEPTH + 1 {
        return Err(format!("the plan nests deeper than {MAX_DEPTH} levels"));
    }
    let mut nodes = 0;
    let mut todo = vec![plan];
    while let Some(n) = todo.pop() {
        nodes += 1;
        if nodes > MAX_NODES {
            return Err(format!("the plan has more than {MAX_NODES} nodes"));
        }
        todo.extend(&n.children);
    }
    Ok(())
}

fn finite_f64(v: &Value) -> Option<f64> {
    v.as_f64().filter(|x| x.is_finite())
}

/// The budget that stopped a query (§6.6.4).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stop {
    /// `timeout`, `memory`, `rows` or `rows-produced`
    pub budget: String,
    /// seconds for the timeout, bytes or rows for the others
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<f64>,
}

impl Stop {
    /// The budget of an error body of `/{ds}/sparql` (`{error, budget, limit}` or a
    /// `408` with `timeoutSeconds`), when one stopped the query.
    pub fn of_error_body(e: &Value) -> Option<Stop> {
        if let Some(b) = e["budget"].as_str() {
            return Some(Stop {
                budget: b.to_string(),
                limit: finite_f64(&e["limit"]),
                elapsed_ms: None,
            });
        }
        if e.get("timeoutSeconds").is_some() || e["code"] == "timeout" {
            return Some(Stop {
                budget: "timeout".into(),
                limit: finite_f64(&e["timeoutSeconds"]),
                elapsed_ms: None,
            });
        }
        None
    }

    /// The budget of an engine error, when one stopped the query.
    pub fn of_error(e: &sparkles::error::Error, timeout: Option<f64>) -> Option<Stop> {
        use sparkles::error::Error;
        match e {
            Error::Timeout => Some(Stop {
                budget: "timeout".into(),
                limit: timeout,
                elapsed_ms: None,
            }),
            Error::BudgetExceeded(b) => Some(Stop {
                budget: serde_json::to_value(b.kind)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_default(),
                limit: Some(b.limit as f64),
                elapsed_ms: None,
            }),
            _ => None,
        }
    }
}

fn not_allowed() -> ToolError {
    ToolError::new(
        "server-model-not-allowed",
        403,
        "useServerModel needs the serverModels permission on this dataset",
    )
    .hint("call without useServerModel and write the prose from notes and asks")
}

impl Tools<'_> {
    pub(super) fn explain_query(&self, args: Map<String, Value>) -> Result<Outcome, ToolError> {
        let a: ExplainArgs = parse(args)?;
        if !matches!(a.profile.as_deref(), None | Some("estimate" | "run")) {
            return Err(ToolError::bad_argument("profile must be estimate or run"));
        }
        let use_model = a.use_server_model.unwrap_or(false);
        let notes = a.notes.unwrap_or(false) || use_model;
        // refused before anything runs, so the caller never pays for a refused call
        let notes_handler = if notes {
            let Some(handler) = crate::assist_hooks(&self.server.state).explain_notes else {
                return Err(ToolError::new(
                    "no-assistant",
                    404,
                    "assistant explain hooks are not installed on this server instance",
                ));
            };
            Some(handler)
        } else {
            None
        };
        if use_model {
            let ds = self.dataset(a.dataset.as_deref())?;
            if !self.call.principal.server_models(&ds.name) {
                return Err(not_allowed());
            }
        }
        let started = Instant::now();
        let core = self.explain_core(&a, None, notes)?;
        let Some(handler) = notes_handler else {
            return sparkles::sparql::depth::with_stack(core.depth, move || {
                let mut out = core.out;
                let plan = core.plan.as_ref().expect("the engine's plan");
                let mut lines = String::new();
                let cut = plan_lines(plan, 0, &mut lines, self.cfg().max_bytes);
                out["plan"] = lines.trim_end().into();
                if cut {
                    out["planTruncated"] = true.into();
                }
                Ok(Outcome::Structured(out))
            });
        };
        handler(self.server, self.call, &a, core, started)
    }
}
