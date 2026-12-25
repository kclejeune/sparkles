//! Shared write-time validation options, header constants, and 422 rejection formatting.

use super::dry_run_ctx::{self, Mode};
use super::*;
use sparkles::guard::{ValidationSummary, WriteOptions};

pub const SPARKLES_VALIDATION: &str = "sparkles-validation";

/// The Turtle report of a rejection, served instead of JSON when the client asks for
/// `text/turtle` (see `error_request_id`).
#[derive(Clone)]
pub struct RejectionTurtle(pub String);

/// Guard options of a write: its deadline, a bypass (`validate=false`, only on servers
/// started with `--allow-unvalidated-writes`), and `validationLimit`.
pub fn write_options(
    st: &AppState,
    params: &Params,
    headers: &HeaderMap,
    deadline: Option<Duration>,
) -> ApiResult<WriteOptions> {
    write_options_with_dry_run(st, params, headers, deadline, Mode::Optional)
}

/// Write options for a representation that can require a dry run.
pub fn write_options_with_dry_run(
    st: &AppState,
    params: &Params,
    headers: &HeaderMap,
    deadline: Option<Duration>,
    dry_run: Mode,
) -> ApiResult<WriteOptions> {
    let bypass = params.get("validate").is_some_and(|v| v == "false")
        || headers
            .get("sparkles-validate")
            .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"off"));
    if bypass && !st.allow_unvalidated_writes {
        return Err(err(
            StatusCode::FORBIDDEN,
            "validation bypass is disabled on this server",
        ));
    }
    let report_limit = match params.get("validationLimit") {
        Some(v) => Some(
            v.parse::<usize>()
                .ok()
                .filter(|n| (1..=10_000).contains(n))
                .ok_or_else(|| {
                    err(
                        StatusCode::BAD_REQUEST,
                        "validationLimit must be between 1 and 10000",
                    )
                })?,
        ),
        None => None,
    };
    let preview = dry_run_ctx::parse_with_mode(st, params, headers, dry_run)?;
    if st.read_only && (!st.allow_dry_runs || preview.is_none()) {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    Ok(WriteOptions {
        bypass_validation: bypass,
        deadline: deadline.map(|d| std::time::Instant::now() + d),
        cancel: None,
        cancellation: None,
        report_limit,
        message: super::conditional::commit_message(headers)?,
        // the handler names the caller (see `super::author`)
        author: None,
        precondition: None,
        no_wait: false,
        preview_as_new_branch: false,
        preview_focus: None,
        before_publish: None,
        load_progress: None,
        graphs: None,
        max_bulk_preview_quads: Some(st.max_bulk_preview_quads),
        dry_run: preview,
    })
}

/// Add `Sparkles-Validation` to a write response.
pub fn with_validation(mut resp: Response, v: Option<&ValidationSummary>) -> Response {
    if let Some(v) = v
        && let Ok(h) = header::HeaderValue::from_str(&v.header())
    {
        resp.headers_mut().insert(SPARKLES_VALIDATION, h);
    }
    resp
}

/// The 422 body of a rejected write, with the header and Turtle report kept for
/// `ApiError::into_response`.
pub fn rejection(r: &sparkles::guard::Rejection) -> ApiError {
    let mut v = serde_json::to_value(&r.summary).unwrap_or(J::Null);
    v["head"] = json!(r.head);
    v["kind"] = json!(r.kind.name());
    let mut body = json!({ "error": r.to_string(), "validation": v });
    body["_validationHeader"] = json!(r.summary.header());
    if let Some(t) = &r.summary.report_turtle {
        body["_turtle"] = json!(t);
    }
    ApiError(StatusCode::UNPROCESSABLE_ENTITY, body)
}
