//! Tool execution errors shared by embedded [`crate::agent_memory`] and the MCP server.

use crate::error::{BudgetKind, ComponentError, Error};
use crate::error_class::ErrorCategory;
use crate::schema::SchemaError;
use serde_json::{Value, json};

/// `_meta` key of the error details.
pub const ERROR_META: &str = "io.github.kclejeune.sparkles/error";

#[derive(Debug, Clone, PartialEq)]
pub struct ToolError {
    /// stable machine-readable code, e.g. `timeout`
    pub code: Box<str>,
    /// the equivalent HTTP status (for logs and tests)
    pub status: u16,
    pub message: String,
    pub hint: Option<String>,
    /// the exceeded budget (`memory`, `rows`)
    pub budget: Option<&'static str>,
    /// details of the failure, such as every failed check of `assert_facts`: sent as
    /// JSON after the message and in `_meta`
    pub data: Option<Value>,
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ToolError {}

impl ToolError {
    pub fn new(code: impl Into<Box<str>>, status: u16, message: impl Into<String>) -> ToolError {
        ToolError {
            code: code.into(),
            status,
            message: message.into(),
            hint: None,
            budget: None,
            data: None,
        }
    }

    pub fn data(mut self, data: Value) -> ToolError {
        self.data = Some(data);
        self
    }

    pub fn hint(mut self, hint: impl Into<String>) -> ToolError {
        self.hint = Some(hint.into());
        self
    }

    pub fn bad_argument(message: impl Into<String>) -> ToolError {
        ToolError::new("bad-argument", 400, message)
    }

    pub fn internal(request_id: &str) -> ToolError {
        ToolError::new(
            "internal",
            500,
            format!("internal error (request id {request_id})"),
        )
    }

    /// `"<message>\nHint: <hint>"`, then the data as compact JSON on a line of its own
    pub fn text(&self) -> String {
        let mut t = match &self.hint {
            Some(h) => format!("{}\nHint: {h}", self.message),
            None => self.message.clone(),
        };
        if let Some(d) = &self.data {
            t.push('\n');
            t.push_str(&d.to_string());
        }
        t
    }

    /// `{code, status, budget?, data?}`
    pub fn meta(&self) -> Value {
        let mut m = json!({ "code": self.code, "status": self.status });
        if let Some(b) = self.budget {
            m["budget"] = b.into();
        }
        if let Some(d) = &self.data {
            m["data"] = d.clone();
        }
        m
    }
}

/// Convert a [`ToolError`] into a library [`Error`], keeping the stable code and
/// attaching the [`ToolError`] as the component error source.
pub fn binding_error(e: ToolError) -> Error {
    match e.code.as_ref() {
        "cancelled" => Error::Cancelled,
        "timeout" => Error::Timeout,
        _ => Error::Component(Box::new(
            ComponentError::new("memory", e.code.as_ref(), e.text()).with_source(e),
        )),
    }
}

/// Map a memory [`ComponentError`] to the canonical binding exception class name
/// (`BudgetExceededError`, `InvalidInputError`, `PermissionDeniedError`, `NotFoundError`,
/// `ConflictError`, `WriteRejectedError`, or `StorageError`).
pub fn error_class(error: &ComponentError) -> &'static str {
    let Some(e) = error
        .source
        .as_ref()
        .and_then(|s| s.downcast_ref::<ToolError>())
    else {
        return "StorageError";
    };
    match e.status {
        _ if e.budget.is_some() => "BudgetExceededError",
        400 | 413 => "InvalidInputError",
        403 => "PermissionDeniedError",
        404 | 410 => "NotFoundError",
        409 | 412 => "ConflictError",
        422 => "WriteRejectedError",
        _ => "StorageError",
    }
}

/// Map a memory [`ComponentError`] to its canonical [`ErrorCategory`].
pub(crate) fn error_category(error: &ComponentError) -> ErrorCategory {
    let Some(e) = error
        .source
        .as_ref()
        .and_then(|s| s.downcast_ref::<ToolError>())
    else {
        return ErrorCategory::Internal;
    };
    match e.status {
        _ if e.budget.is_some() => ErrorCategory::BudgetExceeded,
        400 | 413 => ErrorCategory::Invalid,
        403 => ErrorCategory::NotPermitted,
        404 | 410 => ErrorCategory::NotFound,
        409 | 412 => ErrorCategory::Conflict,
        422 => ErrorCategory::WriteRejected,
        _ => ErrorCategory::Internal,
    }
}

/// What an engine error means for the call that got it.
pub struct ErrorContext<'a> {
    /// the call's timeout, in seconds
    pub timeout_secs: f64,
    /// the server's largest timeout, in seconds
    pub max_timeout_secs: f64,
    /// the dataset's prefix names (for syntax error hints)
    pub prefix_names: &'a [&'a str],
    pub request_id: &'a str,
}

/// `{seconds}` without a trailing `.0`.
pub fn secs(s: f64) -> String {
    format!("{s}")
}

const BUDGET_HINT: &str = "make the query more selective, avoid cartesian products (patterns without shared variables), aggregate with COUNT/GROUP BY instead of listing, add LIMIT inside subqueries";

impl ErrorContext<'_> {
    pub fn engine(&self, e: Error) -> ToolError {
        match e {
            Error::SparqlSyntax(_) => {
                let names: Vec<&str> = self.prefix_names.iter().take(20).copied().collect();
                let more = if self.prefix_names.len() > 20 { ", …" } else { "" };
                ToolError::new("syntax", 400, syntax_summary(&e.to_string())).hint(format!(
                    "check PREFIX names; predeclared prefixes: {}{more}",
                    names.join(", ")
                ))
            }
            Error::Invalid(m) => ToolError::new("syntax", 400, m),
            Error::Timeout => ToolError::new(
                "timeout",
                408,
                format!("query exceeded the {} s timeout", secs(self.timeout_secs)),
            )
            .hint(format!(
                "add LIMIT, start from a class or constant, restrict with GRAPH, check the plan with explain_query, or raise timeoutSeconds (max {})",
                secs(self.max_timeout_secs)
            )),
            Error::BudgetExceeded(b) => {
                let (code, budget) = match b.kind {
                    BudgetKind::Memory => ("budget-memory", "memory"),
                    BudgetKind::Rows => ("budget-rows", "rows"),
                    BudgetKind::ResultBytes => ("budget-result-bytes", "result-bytes"),
                    BudgetKind::DecompressedBytes => {
                        ("budget-decompressed-bytes", "decompressed-bytes")
                    }
                    BudgetKind::OutboundBytes => ("budget-outbound-bytes", "outbound-bytes"),
                    BudgetKind::ValidationWork => ("budget-validation-work", "validation-work"),
                    BudgetKind::RowsProduced => ("budget-rows-produced", "rows-produced"),
                    BudgetKind::DatasetBytes => ("budget-dataset-bytes", "dataset-bytes"),
                    BudgetKind::HiddenQuads => ("budget-hidden-quads", "hidden-quads"),
                    BudgetKind::ServerMemory => ("budget-server-memory", "server-memory"),
                    BudgetKind::Spill => ("budget-spill", "spill"),
                };
                // the server's memory is in use, so a retry can succeed
                let status = if b.kind == BudgetKind::ServerMemory { 503 } else { 507 };
                let mut t = ToolError::new(code, status, b.to_string()).hint(BUDGET_HINT);
                t.budget = Some(budget);
                t
            }
            Error::Service(m) if m == "SERVICE is disabled" => {
                ToolError::new("service-disabled", 403, "SERVICE is disabled for MCP calls")
                    .hint("query the remote endpoint directly")
            }
            Error::Service(m) => ToolError::new("service-error", 502, format!("SERVICE error: {m}")),
            Error::TextUnavailable(m) => ToolError::new("text-unavailable", 503, m).hint(
                "retry later, or use FILTER(CONTAINS(LCASE(?x), \"…\")) with a narrow pattern",
            ),
            Error::Poisoned => ToolError::new(
                "write-failed",
                503,
                "writes are disabled until the server restarts; reads still work",
            ),
            Error::Unsupported(m) => ToolError::new("unsupported", 501, m),
            Error::NotPermitted(m) => ToolError::new("forbidden", 403, m),
            Error::Rejected(r) => ToolError::new("validation-failed", 422, r.to_string()).hint(
                "nothing was written: change the update so that the data conforms to the dataset's shapes",
            ),
            Error::GuardMissing(m) => ToolError::new("write-failed", 503, m),
            Error::GateFailed(v) => ToolError::new("gate-failed", 422, format!("merge gate failed: {v}")).hint(
                "nothing was merged: fix the source branch so that the required gate suites pass, or ask an administrator to override the gate through the HTTP API",
            ),
            Error::GateMissing(m) => ToolError::new("gate-missing", 503, m),
            Error::StorageFull(m) => ToolError::new("storage-full", 507, m),
            Error::PreconditionFailed(m) => ToolError::new("precondition-failed", 412, m).hint(
                "nothing was written: read the current state again, then retry with the head commit (list_commits) as ifHead",
            ),
            Error::Patch(p) => {
                let status = if p.kind == crate::patch::PatchErrorKind::PrevMismatch {
                    412
                } else {
                    400
                };
                ToolError::new("patch-error", status, p.to_string())
                    .hint("nothing was written: fix the patch and send it again")
            }
            Error::HistoryGone(g) => ToolError::new("unknown-commit", 410, g.message.clone())
                .hint("the dataset no longer keeps that state; see list_commits"),
            Error::HistoryUnsupported(m) => ToolError::new("unknown-commit", 410, m),
            Error::Branch(b) => ToolError::new(b.code, b.status(), b.message.clone()),
            Error::Managed(m) => ToolError::new(m.code, m.status(), m.message.clone())
                .hint("nothing was written: managed graphs change only through their profile's operations"),
            Error::Cancelled => ToolError::new("cancelled", 499, "call cancelled"),
            Error::Component(c) if c.component == "metric" => {
                let status = crate::stored::metric::status(&c.code);
                ToolError::new(c.code.as_str(), status, c.message.clone())
            }
            e => {
                tracing::error!(target: "sparkles::agent_memory::error", request_id = self.request_id, "agent memory call failed: {e}");
                ToolError::internal(self.request_id)
            }
        }
    }

    pub fn schema(&self, e: SchemaError) -> ToolError {
        match e {
            SchemaError::Cancelled => self.engine(Error::Cancelled),
            SchemaError::Store(e) => self.engine(e),
            e => self.schema_outcome(&e),
        }
    }

    /// [`schema`](Self::schema) for an error of the library's schema handle, which
    /// carries the schema discovery error as its source.
    pub fn schema_call(&self, e: Error) -> ToolError {
        match crate::handles::schema_error_of(&e) {
            Some(
                se @ (SchemaError::NoSuchGraph(_)
                | SchemaError::Timeout { .. }
                | SchemaError::TooManyEntries { .. }),
            ) => self.schema_outcome(se),
            _ => self.engine(e),
        }
    }

    fn schema_outcome(&self, e: &SchemaError) -> ToolError {
        match e {
            SchemaError::NoSuchGraph(g) => {
                ToolError::new("unknown-graph", 404, format!("no graph <{g}>"))
                    .hint("graph=union covers all graphs")
            }
            SchemaError::Timeout { phase } => ToolError::new(
                "timeout",
                408,
                format!(
                    "schema discovery exceeded the {} s timeout while {phase}",
                    secs(self.timeout_secs)
                ),
            )
            .hint("narrow graph to one named graph, or use sparql_query with GROUP BY"),
            e => ToolError::new("too-many-entries", 413, e.to_string())
                .hint("use sparql_query with GROUP BY"),
        }
    }
}

/// "SPARQL syntax error at line L, column C: …" (at most about 160 characters) from the
/// parser's message ("SPARQL syntax error: error at L:C: expected one of …").
pub fn syntax_summary(msg: &str) -> String {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?s)error at (\d+):(\d+):\s*(.*)").unwrap()
    });
    const MAX: usize = 160;
    let Some(c) = RE.captures(msg) else {
        return msg.to_string();
    };
    let summary = format!(
        "SPARQL syntax error at line {}, column {}: {}",
        &c[1],
        &c[2],
        c[3].trim()
    );
    if summary.chars().count() <= MAX {
        return summary;
    }
    summary
        .chars()
        .take(MAX)
        .collect::<String>()
        .trim_end()
        .to_string()
        + "…"
}

#[cfg(test)]
mod tests {
    use super::ToolError;
    use serde_json::json;

    #[test]
    fn tool_errors_stay_below_the_large_result_error_boundary() {
        let size = std::mem::size_of::<ToolError>();
        assert!(size < 128, "ToolError occupies {size} bytes");
    }

    #[test]
    fn owned_http_error_codes_and_details_survive_cloning_and_serialization() {
        let expected_code = format!("http-specific-{}", "refusal".repeat(32));
        let mut error = ToolError::new(expected_code.clone(), 409, "conflict")
            .hint("retry later")
            .data(json!({"reference":"r"}));
        error.budget = Some("memory");
        let cloned = error.clone();
        assert_eq!(cloned, error);
        drop(error);
        assert_eq!(cloned.code.as_ref(), expected_code);
        assert_eq!(
            cloned.meta(),
            json!({"code":expected_code,"status":409,"budget":"memory","data":{"reference":"r"}})
        );
        assert_eq!(
            cloned.text(),
            "conflict\nHint: retry later\n{\"reference\":\"r\"}"
        );
    }
}
