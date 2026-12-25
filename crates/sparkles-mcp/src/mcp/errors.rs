//! Tool execution errors: results with `isError: true`, a message naming the remedy,
//! and `_meta["io.github.kclejeune.sparkles/error"] = {code, status, budget?}`.

use serde_json::Value;
pub use sparkles::agent_memory::error::{
    ERROR_META, ErrorContext, ToolError, secs, syntax_summary,
};

/// The tool error of an HTTP route's error: its `code`, else a code for its status,
/// with its message.
pub fn from_api(e: crate::http::ApiError) -> ToolError {
    let (status, body) = e.into_parts();
    let message = body
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("the request failed")
        .to_string();
    let code = match body.get("code").and_then(Value::as_str) {
        Some(c) => c.to_string(),
        None if status.as_u16() == 400 => "bad-argument".to_string(),
        None if status.as_u16() == 501 => "unsupported".to_string(),
        None => "failed".to_string(),
    };
    ToolError::new(code, status.as_u16(), message)
}

/// The error that a client reads. A tool error with the code `internal` carries the text
/// of an unexpected failure, so its text goes to the operator's log under `request_id`,
/// and the client reads only that id. Every other error keeps its message, its hint and
/// its data.
pub fn public(e: ToolError, request_id: &str) -> ToolError {
    if &*e.code != sparkles::error::INTERNAL_CODE {
        return e;
    }
    let answer = ToolError::internal(request_id);
    // the engine's and the HTTP layer's own mappings have logged what they redacted
    if e.message != answer.message && e.message != sparkles::error::INTERNAL_MESSAGE {
        tracing::error!(target: "sparkles::error", request_id, "MCP call failed: {}", e.message);
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::ApiError;
    use axum::http::StatusCode;
    use serde_json::json;

    const MARKER: &str = "/srv/marker-secret/databases/people";

    /// Everything of a tool error that a client can read.
    fn wire(e: &ToolError) -> String {
        format!("{} {}", e.text(), e.meta())
    }

    #[test]
    fn internal_failures_are_redacted_and_name_the_request() {
        let ctx = ErrorContext {
            timeout_secs: 1.0,
            max_timeout_secs: 1.0,
            prefix_names: &[],
            request_id: "req-7",
        };
        for e in [
            ctx.engine(sparkles::Error::Io(std::io::Error::other(MARKER))),
            ctx.engine(sparkles::Error::Corrupt(MARKER.into())),
            from_api(ApiError::from(anyhow::anyhow!("open {MARKER}"))),
            from_api(ApiError::internal(MARKER)),
            ToolError::new("internal", 500, MARKER)
                .hint(MARKER)
                .data(json!({ "path": MARKER })),
        ] {
            let e = public(e, "req-7");
            assert_eq!(&*e.code, "internal");
            assert_eq!(e.status, 500);
            assert!(e.message.contains("req-7"), "{}", e.message);
            assert!(!wire(&e).contains("marker-secret"), "{}", wire(&e));
        }
    }

    #[test]
    fn actionable_errors_stay_specific() {
        let refused = ToolError::bad_argument("limit must be positive").hint("use limit 10");
        let e = public(refused, "req-7");
        assert_eq!(e.message, "limit must be positive");
        assert_eq!(e.hint.as_deref(), Some("use limit 10"));
        let e = public(
            from_api(crate::http::err_code(
                StatusCode::CONFLICT,
                "merge-conflict",
                "two branches changed the same fact",
            )),
            "req-7",
        );
        assert_eq!(&*e.code, "merge-conflict");
        assert_eq!(e.message, "two branches changed the same fact");
    }
}
