//! JSON-LD forms of RDF responses. A layer around the routes rewrites a JSON-LD body as
//! an expanded, compacted, flattened or framed document when the request asks for one,
//! with a `profile` parameter in `Accept` or with the `jsonld` URL parameter. It applies
//! to every route that answers in JSON-LD: CONSTRUCT and DESCRIBE, Graph Store reads and
//! linked data documents.
//!
//! Contexts and frames come from the request itself or from the documents that
//! `serve --jsonld-context` registers. The server fetches none.

use super::*;
use axum::extract::{MatchedPath, Request};
use axum::http::HeaderValue;
use axum::middleware::Next;
use futures_util::StreamExt;
use sparkles::jsonld::{self, ContextLoader, Form, JsonLdError, Options};
use sparkles_runtime::linked_data::MemoryCharge;
use std::time::Instant;

const MEDIA: &str = "application/ld+json";
const SAVED_QUERY: &str = "/{ds}/queries/{name}";
const NS: &str = "http://www.w3.org/ns/json-ld#";

/// Working memory reserved for each byte of the body, for the maps of the intermediate
/// documents, and the least reserved for a small body.
const WORKSPACE_PER_BYTE: u64 = 64;
const MIN_WORKSPACE: u64 = 16 << 20;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Expanded,
    Compacted,
    Flattened,
    /// Flattened, and compacted with the prefixes when the request gives no context.
    FlattenedCompacted,
    Framed,
}

impl Mode {
    fn named(name: &str) -> Option<Mode> {
        Some(match name {
            "expand" | "expanded" => Mode::Expanded,
            "compact" | "compacted" => Mode::Compacted,
            "flatten" | "flattened" => Mode::Flattened,
            "frame" | "framed" => Mode::Framed,
            _ => return None,
        })
    }

    /// The form that a `profile` value names, a list of IRIs separated by spaces.
    fn of_profile(profile: &str) -> Option<Mode> {
        let has = |form: &str| {
            profile
                .split_ascii_whitespace()
                .any(|iri| iri.strip_prefix(NS) == Some(form))
        };
        if has("framed") {
            Some(Mode::Framed)
        } else if has("flattened") {
            Some(if has("compacted") {
                Mode::FlattenedCompacted
            } else {
                Mode::Flattened
            })
        } else if has("compacted") {
            Some(Mode::Compacted)
        } else {
            has("expanded").then_some(Mode::Expanded)
        }
    }
}

/// The form of the best JSON-LD range in `Accept`, when that range names one.
fn accepted(headers: &HeaderMap) -> Option<Mode> {
    let mut best: Option<(f32, Option<Mode>)> = None;
    for value in headers.get_all(header::ACCEPT) {
        let Ok(value) = value.to_str() else { continue };
        for range in value.split(',') {
            let mut parts = range.split(';');
            let media = parts.next().unwrap_or_default().trim();
            if !media.eq_ignore_ascii_case(MEDIA) {
                continue;
            }
            let (mut quality, mut mode) = (1.0f32, None);
            for (name, value) in parts.filter_map(|p| p.split_once('=')) {
                let (name, value) = (name.trim(), value.trim());
                if name.eq_ignore_ascii_case("q") {
                    quality = value.parse().unwrap_or(0.0);
                } else if name.eq_ignore_ascii_case("profile") {
                    mode = Mode::of_profile(value.trim_matches('"'));
                }
            }
            if quality > 0.0 && best.is_none_or(|(q, _)| quality > q) {
                best = Some((quality, mode));
            }
        }
    }
    best.and_then(|(_, mode)| mode)
}

/// What a request asks for.
struct Selection {
    mode: Mode,
    context: Option<J>,
    frame: Option<J>,
    /// Named by a URL parameter rather than by `Accept`.
    explicit: bool,
}

impl Selection {
    fn read(st: &AppState, req: &Request) -> ApiResult<Option<Selection>> {
        // the URL parameters of a saved query are its own, so there only `Accept` counts
        let saved = req
            .extensions()
            .get::<MatchedPath>()
            .is_some_and(|path| path.as_str() == SAVED_QUERY);
        let (uri, headers) = (req.uri(), req.headers());
        let has_params = !saved && uri.query().is_some_and(|q| q.contains("jsonld"));
        let accepted = accepted(headers);
        if !has_params && accepted.is_none() {
            return Ok(None);
        }
        let params = if has_params {
            Params::from_query(uri)
        } else {
            Params::empty()
        };
        let bad = |message: String| err_code(StatusCode::BAD_REQUEST, "invalid-jsonld", message);
        let context = document(st, &params, "jsonld-context")?;
        let frame = document(st, &params, "jsonld-frame")?;
        let named = match params.get("jsonld") {
            Some(name) => Some(Mode::named(name).ok_or_else(|| {
                bad(format!(
                    "unknown jsonld form '{name}': expected expand, compact, flatten or frame"
                ))
            })?),
            // a frame or a context alone names its operation
            None if accepted.is_some() => None,
            None if frame.is_some() => Some(Mode::Framed),
            None if context.is_some() => Some(Mode::Compacted),
            None => return Ok(None),
        };
        let Some(mode) = named.or(accepted) else {
            return Ok(None);
        };
        if (mode == Mode::Framed) != frame.is_some() {
            return Err(bad(if frame.is_some() {
                "jsonld-frame applies to jsonld=frame".into()
            } else {
                "a framed document needs the jsonld-frame parameter".into()
            }));
        }
        if context.is_some() && matches!(mode, Mode::Expanded | Mode::Framed) {
            return Err(bad(
                "jsonld-context applies to jsonld=compact and jsonld=flatten".into(),
            ));
        }
        Ok(Some(Selection {
            mode,
            context,
            frame,
            explicit: named.is_some(),
        }))
    }

    fn content_type(&self) -> HeaderValue {
        HeaderValue::from_static(match (self.mode, &self.context) {
            (Mode::Expanded, _) => {
                "application/ld+json;profile=\"http://www.w3.org/ns/json-ld#expanded\""
            }
            (Mode::Compacted, _) => {
                "application/ld+json;profile=\"http://www.w3.org/ns/json-ld#compacted\""
            }
            (Mode::Flattened, None) => {
                "application/ld+json;profile=\"http://www.w3.org/ns/json-ld#flattened\""
            }
            (Mode::Flattened | Mode::FlattenedCompacted, _) => {
                "application/ld+json;profile=\"http://www.w3.org/ns/json-ld#flattened \
                 http://www.w3.org/ns/json-ld#compacted\""
            }
            (Mode::Framed, _) => {
                "application/ld+json;profile=\"http://www.w3.org/ns/json-ld#framed\""
            }
        })
    }

    /// The form to write. Without a context of its own, a compacted document declares
    /// the prefixes of the response.
    fn form(self, prefixes: Vec<(String, String)>) -> Form {
        let context = |given: Option<J>| given.unwrap_or_else(|| jsonld::prefix_context(prefixes));
        match self.mode {
            Mode::Expanded => Form::Expanded,
            Mode::Compacted => Form::Compacted(context(self.context)),
            Mode::Flattened => Form::Flattened(self.context),
            Mode::FlattenedCompacted => Form::Flattened(Some(context(self.context))),
            Mode::Framed => Form::Framed(self.frame.unwrap_or_default()),
        }
    }
}

/// A context or frame parameter: the JSON itself, or the IRI of a registered document.
fn document(st: &AppState, params: &Params, name: &str) -> ApiResult<Option<J>> {
    let Some(value) = params.get(name).map(str::trim) else {
        return Ok(None);
    };
    if value.starts_with(['{', '[']) {
        return serde_json::from_str(value).map(Some).map_err(|e| {
            err_code(
                StatusCode::BAD_REQUEST,
                "invalid-jsonld",
                format!("{name} is not JSON: {e}"),
            )
        });
    }
    match st.jsonld_contexts.load(value) {
        Ok(document) => Ok(Some(document.document.as_ref().clone())),
        Err(e) => Err(err_code(
            StatusCode::BAD_REQUEST,
            "invalid-jsonld",
            format!("{name} <{value}>: {e}"),
        )),
    }
}

fn is_jsonld(headers: &HeaderMap) -> bool {
    content_type(headers) == MEDIA
}

pub(super) async fn forms(State(st): St, mut req: Request, next: Next) -> Response {
    let head = req.method() == Method::HEAD;
    let reads = match *req.method() {
        Method::GET | Method::HEAD => true,
        // a query, not a write
        Method::POST => matches!(
            content_type(req.headers()).as_str(),
            "application/sparql-query" | "application/x-www-form-urlencoded"
        ),
        _ => false,
    };
    if !reads {
        return next.run(req).await;
    }
    let selection = match Selection::read(&st, &req) {
        Ok(Some(selection)) => selection,
        Ok(None) => return next.run(req).await,
        Err(e) => return e.into_response(),
    };
    let timeout = timeout_param(&st, &Params::from_query(req.uri()));
    let headers = req.headers_mut();
    if selection.explicit {
        headers.insert(header::ACCEPT, HeaderValue::from_static(MEDIA));
    }
    // the tags and dates of the plain document do not describe this one
    headers.remove(header::IF_NONE_MATCH);
    headers.remove(header::IF_MODIFIED_SINCE);
    let response = next.run(req).await;
    if response.status() != StatusCode::OK || !is_jsonld(response.headers()) {
        return response;
    }
    match rewrite(&st, selection, response, head, timeout).await {
        Ok(response) => response,
        Err(e) => with_timeout(e, Some(timeout)).into_response(),
    }
}

async fn rewrite(
    st: &AppState,
    selection: Selection,
    response: Response,
    head: bool,
    timeout: Duration,
) -> ApiResult {
    let (mut parts, body) = response.into_parts();
    parts.headers.remove(header::ETAG);
    parts.headers.remove(header::LAST_MODIFIED);
    parts.headers.remove(header::CONTENT_LENGTH);
    parts
        .headers
        .insert(header::CONTENT_TYPE, selection.content_type());
    if !selection.explicit {
        parts
            .headers
            .append(header::VARY, HeaderValue::from_static("accept"));
    }
    if head {
        return Ok(Response::from_parts(parts, axum::body::Body::empty()));
    }
    let deadline = Instant::now() + timeout;
    let mut memory = MemoryCharge::new(
        sparkles_runtime::server_memory::current_grant(),
        st.limits.query_memory_bytes,
    );
    let limit = st.limits.max_result_bytes;
    let text = read_whole(body, limit, &mut memory).await?;
    let workspace = (text.len() as u64)
        .saturating_mul(WORKSPACE_PER_BYTE)
        .max(MIN_WORKSPACE);
    // a small query budget still converts what fits in it
    let workspace = match memory.engine_budget()? {
        Some(left) => workspace.min(left),
        None => workspace,
    };
    memory.charge(workspace)?;
    let (cancel, _guard) = cancel_on_drop();
    let mut options = Options {
        loader: st.jsonld_contexts.clone(),
        cancel: Some(Arc::new(move || {
            cancel.load(std::sync::atomic::Ordering::Relaxed) || Instant::now() >= deadline
        })),
        ..Options::default()
    };
    options.limits.max_bytes = options.limits.max_bytes.min(workspace);
    let bytes = blocking(move || {
        let document = convert(&text, selection, &options)
            .map_err(|e| jsonld_error(e, Instant::now() >= deadline))?;
        drop(text);
        Ok(super::buffered::json(&document, memory, limit)?)
    })
    .await?;
    if let Some(report) = parts.extensions.get_mut::<RequestReport>() {
        report.response_bytes = Some(bytes.len() as u64);
    }
    Ok(Response::from_parts(parts, bytes.into()))
}

/// The whole body, charged to the request as it arrives.
async fn read_whole(
    body: axum::body::Body,
    limit: Option<u64>,
    memory: &mut MemoryCharge,
) -> ApiResult<Vec<u8>> {
    let mut stream = body.into_data_stream();
    let mut text = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| {
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("the response ended early: {e}"),
            )
        })?;
        let size = text.len().saturating_add(chunk.len()) as u64;
        if let Some(limit) = limit
            && size > limit
        {
            return Err(Error::BudgetExceeded(sparkles::Budget {
                kind: BudgetKind::ResultBytes,
                limit,
                requested: size,
            })
            .into());
        }
        // a vector that grows can hold twice what it contains
        memory.charge((chunk.len() as u64).saturating_mul(2))?;
        text.extend_from_slice(&chunk);
    }
    Ok(text)
}

/// Read the response as RDF, so that its collections become list objects, and write it in
/// the selected form.
fn convert(text: &[u8], selection: Selection, options: &Options) -> Result<J, JsonLdError> {
    let mut parser = oxrdfio::RdfParser::from_format(RdfFormat::JsonLd {
        profile: Default::default(),
    })
    .lenient()
    .for_slice(text);
    let mut quads = Vec::new();
    let mut prefixes = Vec::new();
    while let Some(quad) = parser.next() {
        let quad = quad.map_err(|e| {
            JsonLdError::Unsupported(format!("the response has no JSON-LD form: {e}"))
        })?;
        // they are in scope while the parser is inside the document
        if quads.is_empty() {
            prefixes = parser
                .prefixes()
                .map(|(prefix, iri)| (prefix.to_string(), iri.to_string()))
                .collect();
        }
        quads.push(quad);
        if quads.len().is_multiple_of(4096) && options.cancel.as_ref().is_some_and(|stop| stop()) {
            return Err(JsonLdError::Cancelled);
        }
    }
    jsonld::transform_rdf(&quads, &selection.form(prefixes), options)
}

fn jsonld_error(e: JsonLdError, late: bool) -> ApiError {
    match e {
        JsonLdError::Cancelled if late => Error::Timeout.into(),
        JsonLdError::Cancelled => Error::Cancelled.into(),
        e @ JsonLdError::Limit { .. } => err_code(
            StatusCode::INSUFFICIENT_STORAGE,
            "jsonld-limit",
            e.to_string(),
        ),
        JsonLdError::Unsupported(m) => {
            err_code(StatusCode::NOT_ACCEPTABLE, "jsonld-unsupported", m)
        }
        e => err_code(StatusCode::BAD_REQUEST, "invalid-jsonld", e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accept(value: &str) -> Option<Mode> {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT, HeaderValue::from_str(value).unwrap());
        accepted(&headers)
    }

    #[test]
    fn the_best_json_ld_range_names_the_form() {
        let profile = |form: &str| {
            format!("application/ld+json;profile=\"http://www.w3.org/ns/json-ld#{form}\"")
        };
        assert_eq!(accept(&profile("compacted")), Some(Mode::Compacted));
        assert_eq!(accept(&profile("expanded")), Some(Mode::Expanded));
        assert_eq!(accept(&profile("framed")), Some(Mode::Framed));
        assert_eq!(accept(&profile("streaming")), None);
        assert_eq!(accept("application/ld+json"), None);
        assert_eq!(accept("text/turtle, */*"), None);
        assert_eq!(
            accept(&profile("flattened http://www.w3.org/ns/json-ld#compacted")),
            Some(Mode::FlattenedCompacted)
        );
        // a plain range that the client prefers leaves the document as it is
        assert_eq!(
            accept(&format!(
                "application/ld+json, {};q=0.5",
                profile("expanded")
            )),
            None
        );
        assert_eq!(
            accept(&format!(
                "application/ld+json;q=0.2, {};q=0.5",
                profile("expanded")
            )),
            Some(Mode::Expanded)
        );
        assert_eq!(accept(&format!("{};q=0", profile("expanded"))), None);
    }
}
