//! Shared write-preview (dry-run) request parsing used by validation options and HTTP handlers.

use super::*;
use sparkles::preview::{DryRun, MAX_LISTED_CHANGES};

/// Response header: the response describes a dry run, and nothing was written.
pub const SPARKLES_DRY_RUN: &str = "sparkles-dry-run";
/// Response header: how the previewed write would end (`commit`, `rejected`, …).
pub const SPARKLES_DRY_RUN_OUTCOME: &str = "sparkles-dry-run-outcome";

/// The body a dry run answers with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Json,
    Patch(&'static str),
    PatchBinary,
}

/// The entailment-preview controls of a write request read as text. A stored update's
/// run reads them too, so [`sparkles::stored::RESERVED_UPDATE`] holds each one.
#[cfg_attr(not(feature = "reasoning"), allow(dead_code))]
pub const ANALYSIS_TEXT_CONTROLS: &[&str] = &["profile", "rules"];

/// The entailment-preview controls of a write request read as JSON, which
/// [`sparkles::stored::RESERVED`] or [`sparkles::stored::RESERVED_UPDATE`] holds.
#[cfg_attr(not(feature = "reasoning"), allow(dead_code))]
pub const ANALYSIS_JSON_CONTROLS: &[&str] = &[
    "inputs",
    "vocabularies",
    "geoDefaultGeometry",
    "timeout",
    "maxMemory",
    "maxInferred",
    "threads",
];

/// `true`, `false` or empty (true); anything else is refused, so that a misspelt flag
/// never turns a preview into a write.
pub fn flag(v: &str, what: &str) -> ApiResult<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "" | "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err(err(
            StatusCode::BAD_REQUEST,
            format!("{what} must be true or false, not '{v}'"),
        )),
    }
}

/// JSON, or an RDF Patch when `Accept` prefers one.
pub fn format(headers: &HeaderMap) -> Format {
    let offers = [
        "application/json",
        SolutionsFormat::Sparkles.media_type(),
        sparkles::patch::MEDIA_TYPE,
        "text/rdf-patch",
        sparkles::patch::MEDIA_TYPE_BINARY,
    ];
    match headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .and_then(|a| negotiate(a, &offers))
    {
        Some(2) => Format::Patch(sparkles::patch::MEDIA_TYPE),
        Some(3) => Format::Patch("text/rdf-patch"),
        Some(4) => Format::PatchBinary,
        _ => Format::Json,
    }
}

/// The memory a preview may use for its reasoning: the request's `maxMemory`, at most the
/// server's limit of one query.
pub fn max_memory(st: &AppState, params: &Params) -> ApiResult<Option<u64>> {
    let asked = params
        .get("maxMemory")
        .map(|value| {
            value
                .parse::<u64>()
                .ok()
                .filter(|value| *value > 0)
                .ok_or_else(|| {
                    err(
                        StatusCode::BAD_REQUEST,
                        "maxMemory must be a positive number of bytes",
                    )
                })
        })
        .transpose()?;
    Ok(match (asked, st.limits.query_memory_bytes) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    })
}

/// Whether the request representation itself requires a preview.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Optional,
    Required,
}

/// The dry run an ordinary write request asks for: `None` for a real write.
pub fn parse(st: &AppState, params: &Params, headers: &HeaderMap) -> ApiResult<Option<DryRun>> {
    parse_with_mode(st, params, headers, Mode::Optional)
}

pub(super) fn parse_with_mode(
    st: &AppState,
    params: &Params,
    headers: &HeaderMap,
    mode: Mode,
) -> ApiResult<Option<DryRun>> {
    let required = mode == Mode::Required;
    let read_flag = |value: &str, name: &str| {
        let enabled = flag(value, name)?;
        if required && !enabled {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("{name} cannot disable a required dry run"),
            ));
        }
        Ok(enabled)
    };
    let mut on = required;
    for v in params.all("dryRun") {
        on |= read_flag(&v, "dryRun")?;
    }
    for (index, h) in headers.get_all(SPARKLES_DRY_RUN).iter().enumerate() {
        // Keep the first-header semantics of the legacy flag.
        if index != 0 && !required {
            break;
        }
        let v = h.to_str().map_err(|_| {
            err(
                StatusCode::BAD_REQUEST,
                "Sparkles-Dry-Run must be true or false",
            )
        })?;
        on |= read_flag(v, "Sparkles-Dry-Run")?;
    }
    let entailments = params
        .get("entailments")
        .map(|value| flag(value, "entailments"))
        .transpose()?
        .unwrap_or(false);
    if !on {
        if entailments {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "entailments requires a dry run",
            ));
        }
        return Ok(None);
    }
    #[cfg(not(feature = "reasoning"))]
    if entailments {
        return Err(err(
            StatusCode::NOT_IMPLEMENTED,
            "built without the reasoning feature",
        ));
    }
    if entailments && format(headers) != Format::Json {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "entailments requires a JSON preview response",
        ));
    }
    let memory = max_memory(st, params)?;
    let changes = match params.get("changes") {
        Some(v) => v
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|n| *n <= MAX_LISTED_CHANGES)
            .ok_or_else(|| {
                err(
                    StatusCode::BAD_REQUEST,
                    format!("changes must be a number from 0 to {MAX_LISTED_CHANGES}"),
                )
            })?,
        None => 0,
    };
    let patch = format(headers) != Format::Json;
    if patch && params.get("changes").is_some() {
        // a patch without some of its changes would lead to a wrong state
        return Err(err(
            StatusCode::BAD_REQUEST,
            "changes does not apply to RDF Patch: a patch lists every change",
        ));
    }
    Ok(Some(DryRun {
        changes,
        all_changes: patch,
        max_changes: st.limits.max_rows as u64,
        retain_states: entailments,
        state_max_memory: memory.map(|bytes| bytes / 8),
    }))
}
