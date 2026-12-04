//! Shared stored-query request target helpers used by auth admission and HTTP handlers.

use super::{ApiResult, Params, err};
use axum::http::{HeaderMap, StatusCode, Uri};

/// The version of the stored query a run used.
pub const SPARKLES_QUERY_VERSION: &str = "sparkles-query-version";

/// The owner whose private query a run names. Only an admin names another owner, and
/// the management routes take `?owner=` instead.
pub const SPARKLES_QUERY_OWNER: &str = "sparkles-query-owner";

/// The version in the URI of a stored run and the owner its `Sparkles-Query-Owner` header
/// names, which the auth layer resolves at admission as the run does. A version that
/// does not parse is left to the run to refuse.
pub fn run_target(uri: &Uri, headers: &HeaderMap) -> (Option<u64>, Option<String>) {
    let version = version_param(&Params::from_query(uri)).ok().flatten();
    (version, owner_header(headers))
}

/// The owner a `Sparkles-Query-Owner` header names, trimmed, or `None` when it is absent
/// or blank.
pub fn owner_header(headers: &HeaderMap) -> Option<String> {
    headers
        .get(SPARKLES_QUERY_OWNER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|o| !o.is_empty())
        .map(str::to_string)
}

pub fn version_param(params: &Params) -> ApiResult<Option<u64>> {
    params
        .get("version")
        .map(|v| {
            v.trim_start_matches('v')
                .parse::<u64>()
                .map_err(|_| err(StatusCode::BAD_REQUEST, "version must be a version number"))
        })
        .transpose()
}
