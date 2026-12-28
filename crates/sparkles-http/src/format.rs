//! `POST /api/v1/tools/format`: format a document. A JSON body (`{text, language?, cursorOffset?,
//! options?}`, the UI) gets a JSON answer with the cursor mapped (in UTF-16 code units);
//! a raw body (curl) gets the formatted text in its own media type, with
//! `Sparkles-Format-Changed`. The style options are camelCase keys, in the JSON body or
//! the query string (the body wins). Formatting runs on a blocking thread behind one
//! slot per core, within `--format-timeout`.

use super::{ApiError, ApiResult, Params, St, blocking, content_type, err, read_body};
use axum::Router;
use axum::extract::{DefaultBodyLimit, Extension};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::IntoResponse;
use axum::routing::post;
use serde_json::Value as J;
use sparkles_fmt::options::{self, OptionError, Value};
use sparkles_fmt::protocol;
use sparkles_fmt::{FormatError, Language, Options};
use sparkles_runtime::auth::Principal;
use sparkles_runtime::state::{AppState, FormatEndpoint};
use std::sync::Arc;

/// `true` or `false`: whether a raw body's formatted text differs from it.
pub const SPARKLES_FORMAT_CHANGED: &str = "sparkles-format-changed";

pub fn routes(st: &AppState) -> Router<Arc<AppState>> {
    let limit = st.format.max_bytes.map_or(usize::MAX, |b| b as usize);
    Router::new()
        .route(
            "/api/v1/tools/format",
            post(format).layer(DefaultBodyLimit::max(limit)),
        )
        .route(
            "/api/v1/tools/lint",
            post(super::lint::lint_handler).layer(DefaultBodyLimit::max(limit)),
        )
}

/// What to format, from either body form.
struct Job {
    text: String,
    language: Language,
    opts: Options,
    /// the media type of a raw body (`None`: JSON)
    raw: Option<String>,
}

/// Reserve for input decoding, syntax trees, layout and verification. This is an
/// estimate, independent of the parser's hard input and nesting ceilings.
pub(super) fn workspace(
    st: &AppState,
    len: usize,
) -> ApiResult<sparkles_runtime::linked_data::MemoryCharge> {
    let mut memory = sparkles_runtime::linked_data::MemoryCharge::new(
        sparkles_runtime::server_memory::current_grant(),
        st.format.memory_bytes,
    );
    memory.charge((len as u64).saturating_mul(24))?;
    Ok(memory)
}

async fn format(
    axum::extract::State(st): St,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
    body: axum::body::Body,
) -> ApiResult {
    match st.format.endpoint {
        FormatEndpoint::Off => {
            return Err(err(
                StatusCode::NOT_FOUND,
                "formatting is turned off on this server (--format-endpoint off)",
            ));
        }
        FormatEndpoint::Authenticated if p.is_anonymous() => {
            return Err(err(
                StatusCode::UNAUTHORIZED,
                "formatting needs a signed-in caller on this server (--format-endpoint authenticated)",
            ));
        }
        _ => {}
    }
    let bytes = read_body(body, st.format.max_bytes, "--format-max-mb").await?;
    let memory = workspace(&st, bytes.len())?;
    let params = Params::from_query(&uri);
    let opts = query_options(&params)?;
    let mt = content_type(&headers);
    let mut job = if mt == "application/json" {
        json_job(&bytes, &params, opts)?
    } else {
        raw_job(&bytes, &mt, &params, opts)?
    };
    // a slot, then the work, all within the deadline
    let deadline = std::time::Instant::now() + st.format.timeout;
    let permit = tokio::time::timeout_at(
        tokio::time::Instant::from_std(deadline),
        st.format.permits.clone().acquire_owned(),
    )
    .await
    .map_err(|_| timed_out())?
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    job.opts.deadline = Some(deadline);
    blocking(move || {
        let _permit = permit;
        let f = sparkles_fmt::format(&job.text, job.language, &job.opts)
            .map_err(|e| format_error(&e, &job))?;
        Ok(match job.raw {
            Some(mt) => (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, mt),
                    (
                        header::HeaderName::from_static(SPARKLES_FORMAT_CHANGED),
                        f.changed.to_string(),
                    ),
                ],
                super::buffered::text(f.text, memory)?,
            )
                .into_response(),
            None => {
                let answer = protocol::formatted(&f);
                (
                    [(header::CONTENT_TYPE, "application/json")],
                    super::buffered::json(&answer, memory, None)?,
                )
                    .into_response()
            }
        })
    })
    .await
}

fn timed_out() -> ApiError {
    err(
        StatusCode::REQUEST_TIMEOUT,
        "formatting did not finish within --format-timeout",
    )
}

fn bad_request(msg: impl AsRef<str>) -> ApiError {
    api_error(protocol::bad_request(msg))
}

/// A bad option, named in its HTTP spelling.
fn bad_option(e: OptionError) -> ApiError {
    let name = options::camel(&e.key).unwrap_or(&e.key).to_string();
    api_error(
        protocol::JsonOptionError {
            option: Some(name),
            message: e.message,
        }
        .into(),
    )
}

/// The options of the query string: every key in camelCase, `prefixGroup=a,b` once per
/// group, and `language`.
fn query_options(params: &Params) -> ApiResult<Options> {
    let mut o = Options::default();
    let mut groups = Vec::new();
    for (k, v) in &params.0 {
        match k.as_str() {
            "language" => {}
            "prefixGroup" => groups.push(options::group_from_list(v).map_err(bad_option)?),
            name => {
                let key = protocol::option_key(name).map_err(|e| api_error(e.into()))?;
                let value = match key {
                    "line-width" | "indent-width" => v
                        .parse::<i64>()
                        .map_or_else(|_| Value::Str(v.clone()), Value::Int),
                    "sort" | "prune-prefixes" | "type-shorthand" | "compact-iris"
                    | "align-values" => match v.as_str() {
                        "true" => Value::Bool(true),
                        "false" => Value::Bool(false),
                        _ => Value::Str(v.clone()),
                    },
                    "prefix-groups" => {
                        return Err(bad_option(OptionError {
                            key: key.into(),
                            message: "in a query string, give each group as prefixGroup=a,b".into(),
                        }));
                    }
                    _ => Value::Str(v.clone()),
                };
                options::set(&mut o, key, value).map_err(bad_option)?;
            }
        }
    }
    if !groups.is_empty() {
        options::set(&mut o, "prefix-groups", Value::Groups(groups)).map_err(bad_option)?;
    }
    Ok(o)
}

pub(super) fn api_error(e: protocol::Error) -> ApiError {
    ApiError(
        StatusCode::from_u16(e.status).expect("valid formatter status"),
        e.body,
    )
}

fn json_job(bytes: &[u8], params: &Params, mut opts: Options) -> ApiResult<Job> {
    let body: J =
        serde_json::from_slice(bytes).map_err(|e| bad_request(format!("invalid JSON: {e}")))?;
    let (text, language) =
        protocol::format_request(&body, params.get("language"), &mut opts).map_err(api_error)?;
    Ok(Job {
        text: text.to_string(),
        language,
        opts,
        raw: None,
    })
}

fn raw_job(bytes: &[u8], mt: &str, params: &Params, opts: Options) -> ApiResult<Job> {
    if mt == "application/rdf+xml" {
        return Err(err(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            sparkles_fmt::RDF_XML_MESSAGE,
        ));
    }
    let by_type = Language::from_media_type(mt);
    if by_type.is_none() && mt != "text/plain" {
        return Err(err(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            format!(
                "cannot format a body of type '{mt}': send application/json, or the document with its own media type"
            ),
        ));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| bad_request("the body is not UTF-8"))?
        .to_string();
    let name = params.get("language");
    if name.is_none() && by_type.is_none() {
        return Err(bad_request(
            "a text/plain body needs the language parameter",
        ));
    }
    let language =
        protocol::language(name, by_type, &text, protocol::rdf_xml).map_err(api_error)?;
    Ok(Job {
        text,
        language,
        opts,
        raw: Some(mt.to_string()),
    })
}

fn format_error(e: &FormatError, job: &Job) -> ApiError {
    if matches!(e, FormatError::Timeout) {
        return timed_out();
    }
    if matches!(
        e,
        FormatError::Unsupported { .. } | FormatError::Unsafe { .. }
    ) {
        tracing::warn!(
            target: "sparkles::http::format",
            code = e.code(),
            sha256 = %sha256_hex(&job.text),
            "the formatter refused its output: {e}"
        );
    }
    api_error(protocol::format_error(e, job.language))
}

fn sha256_hex(text: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
