//! Version tags for stored queries, stored mappings and GraphQL configurations.

use super::{ApiResult, err};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};

pub(super) fn etag(v: u64) -> HeaderValue {
    HeaderValue::from_str(&format!("\"v{v}\"")).unwrap_or(HeaderValue::from_static("\"v0\""))
}

/// The version an `If-Match` or `If-None-Match: *` header requires (`Some(0)`: none).
pub(super) fn precondition(
    headers: &HeaderMap,
    exists: bool,
    missing: &'static str,
) -> ApiResult<Option<u64>> {
    let text = |h| headers.get(h).and_then(|v: &HeaderValue| v.to_str().ok());
    if let Some(m) = text(header::IF_NONE_MATCH) {
        return if m.trim() == "*" {
            Ok(Some(0))
        } else {
            Err(err(
                StatusCode::BAD_REQUEST,
                "If-None-Match takes * only here",
            ))
        };
    }
    let Some(m) = text(header::IF_MATCH) else {
        return Ok(None);
    };
    let m = m.trim();
    if m == "*" {
        return if exists {
            Ok(None)
        } else {
            Err(err(StatusCode::PRECONDITION_FAILED, missing))
        };
    }
    m.trim_start_matches("W/")
        .trim_matches('"')
        .strip_prefix('v')
        .and_then(|v| v.parse::<u64>().ok())
        .map(Some)
        .ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                "If-Match must be a version tag such as \"v3\"",
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_tags_and_wildcards() {
        let mut headers = HeaderMap::new();
        let check = |headers: &HeaderMap, exists| precondition(headers, exists, "missing");
        assert!(matches!(check(&headers, false), Ok(None)));
        headers.insert(header::IF_MATCH, etag(3));
        assert!(matches!(check(&headers, true), Ok(Some(3))));
        headers.insert(header::IF_MATCH, HeaderValue::from_static("W/\"v4\""));
        assert!(matches!(check(&headers, true), Ok(Some(4))));
        headers.insert(header::IF_MATCH, HeaderValue::from_static("*"));
        assert!(matches!(check(&headers, true), Ok(None)));
        let error = check(&headers, false).unwrap_err();
        assert_eq!(error.status(), StatusCode::PRECONDITION_FAILED);
        assert_eq!(error.message(), "missing");

        headers.insert(header::IF_MATCH, HeaderValue::from_static("invalid"));
        assert_eq!(
            check(&headers, true).unwrap_err().status(),
            StatusCode::BAD_REQUEST
        );
        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_static("*"));
        assert!(matches!(check(&headers, true), Ok(Some(0))));
        headers.insert(header::IF_NONE_MATCH, etag(3));
        let error = check(&headers, true).unwrap_err();
        assert_eq!(error.status(), StatusCode::BAD_REQUEST);
        assert_eq!(error.message(), "If-None-Match takes * only here");
    }
}
