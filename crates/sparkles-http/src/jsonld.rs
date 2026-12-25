//! JSON-LD forms of RDF responses. A layer around the routes rewrites a JSON-LD body as
//! an expanded, compacted, flattened or framed document when the request asks for one,
//! with a `profile` parameter in `Accept` or with the `jsonld` URL parameter. It applies
//! to every route that answers in JSON-LD: CONSTRUCT and DESCRIBE, Graph Store reads and
//! linked data documents.
//!
//! Contexts and frames come from the request itself or from the documents that
//! `serve --jsonld-context` registers. The server fetches none.

use super::*;
use axum::body::BodyDataStream;
use axum::extract::{MatchedPath, Request};
use axum::http::HeaderValue;
use axum::middleware::Next;
use futures_util::StreamExt;
use parking_lot::Mutex;
use sparkles::jsonld::{self, ContextLoader, Form, JsonLdError, Options};
use sparkles::sparql::progress::Outcome;
use sparkles_runtime::linked_data::MemoryCharge;
use sparkles_runtime::state::running::Rewrite;
use std::sync::atomic::Ordering;
use std::time::Instant;

const MEDIA: &str = "application/ld+json";
const SAVED_QUERY: &str = "/{ds}/queries/{name}";
const NS: &str = "http://www.w3.org/ns/json-ld#";

/// The budgets that hold for a response, which a route leaves in the response's extensions
/// when the request lowered the server's.
#[derive(Clone, Copy)]
pub(super) struct ResponseLimits {
    pub(super) memory_bytes: Option<u64>,
    pub(super) result_bytes: Option<u64>,
    pub(super) timeout: Duration,
}

/// The memory of a conversion, which its algorithms charge as they go.
struct Workspace {
    memory: MemoryCharge,
    /// What the algorithms have charged.
    used: u64,
    /// The error of the last charge, when it was refused.
    refused: Option<Error>,
}

impl Workspace {
    fn take(&mut self, bytes: u64) -> bool {
        self.refused = self.memory.charge(bytes).err();
        if self.refused.is_none() {
            self.used = self.used.saturating_add(bytes);
        }
        self.refused.is_none()
    }
}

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
    /// These share a registered document until the form needs its own copy.
    context: Option<Arc<J>>,
    frame: Option<Arc<J>>,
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
    fn form(self, prefixes: Vec<(String, String)>, options: &Options) -> Result<Form, JsonLdError> {
        let own = |document: Arc<J>| {
            take(options, jsonld::estimated_size(&document))?;
            Ok::<_, JsonLdError>(Arc::unwrap_or_clone(document))
        };
        let context = |given: Option<Arc<J>>| match given {
            Some(document) => own(document),
            None => Ok(jsonld::prefix_context(prefixes)),
        };
        Ok(match self.mode {
            Mode::Expanded => Form::Expanded,
            Mode::Compacted => Form::Compacted(context(self.context)?),
            Mode::Flattened => Form::Flattened(self.context.map(own).transpose()?),
            Mode::FlattenedCompacted => Form::Flattened(Some(context(self.context)?)),
            Mode::Framed => Form::Framed(self.frame.map(own).transpose()?.unwrap_or_default()),
        })
    }
}

/// Take memory from the budget of a conversion before the algorithms start.
fn take(options: &Options, bytes: u64) -> Result<(), JsonLdError> {
    match &options.memory {
        Some(take) if !take(bytes) => Err(JsonLdError::Limit {
            what: "working memory",
            limit: options.limits.max_bytes,
        }),
        _ => Ok(()),
    }
}

/// A context or frame parameter: the JSON itself, or the IRI of a registered document.
/// The request has no memory budget yet, so a registered document is not copied, and what
/// the JSON takes is bounded by the length of the request's URL.
fn document(st: &AppState, params: &Params, name: &str) -> ApiResult<Option<Arc<J>>> {
    let Some(value) = params.get(name).map(str::trim) else {
        return Ok(None);
    };
    if value.starts_with(['{', '[']) {
        return match serde_json::from_str(value) {
            Ok(document) => Ok(Some(Arc::new(document))),
            Err(e) => Err(err_code(
                StatusCode::BAD_REQUEST,
                "invalid-jsonld",
                format!("{name} is not JSON: {e}"),
            )),
        };
    }
    match st.jsonld_contexts.load(value) {
        Ok(document) => Ok(Some(document.document)),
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
    // the live progress of a query ends with the document, not with the answer it is made of
    let query = Rewrite::default();
    let response = query.run(next.run(req)).await;
    let made = response.status() == StatusCode::OK && is_jsonld(response.headers());
    if head || !made {
        query.release();
    }
    if !made {
        return response;
    }
    let limits = response.extensions().get::<ResponseLimits>().copied();
    let limits = limits.unwrap_or(ResponseLimits {
        memory_bytes: st.limits.query_memory_bytes,
        result_bytes: st.limits.max_result_bytes,
        timeout,
    });
    match rewrite(&st, selection, response, head, limits, &query).await {
        Ok(response) => {
            query.answered(None);
            response
        }
        Err(e) => {
            query.answered(Some(outcome(&e)));
            with_timeout(e, Some(limits.timeout)).into_response()
        }
    }
}

/// How a query ended whose response is `error`.
fn outcome(error: &ApiError) -> Outcome {
    if error.status() == StatusCode::REQUEST_TIMEOUT {
        Outcome::Timeout
    } else if error.1["budget"].is_string() {
        Outcome::Budget
    } else if error.1["code"] == "cancelled" {
        Outcome::Cancelled
    } else {
        Outcome::Error
    }
}

async fn rewrite(
    st: &AppState,
    selection: Selection,
    response: Response,
    head: bool,
    limits: ResponseLimits,
    query: &Rewrite,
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
    let deadline = Instant::now() + limits.timeout;
    let mut memory = MemoryCharge::new(
        sparkles_runtime::server_memory::current_grant(),
        limits.memory_bytes,
    );
    let limit = limits.result_bytes;
    let mut body = body.into_data_stream();
    let text = read_whole(&mut body, limit, &mut memory)
        .await
        // told while the body is there, since its drop would cancel the query
        .inspect_err(|e| query.answered(Some(outcome(e))))?;
    drop(body);
    let (cancel, _guard) = cancel_on_drop();
    let cancelled = query.cancel();
    let loader = st.jsonld_contexts.clone();
    let bytes = blocking(move || {
        let workspace = Arc::new(Mutex::new(Workspace {
            memory,
            used: 0,
            refused: None,
        }));
        let options = Options {
            loader,
            cancel: Some(Arc::new(move || {
                cancel.load(Ordering::Relaxed)
                    || cancelled
                        .as_ref()
                        .is_some_and(|c| c.load(Ordering::Relaxed))
                    || Instant::now() >= deadline
            })),
            memory: Some(Arc::new({
                let workspace = workspace.clone();
                move |bytes| workspace.lock().take(bytes)
            })),
            ..Options::default()
        };
        let converted = convert(&text, selection, &options);
        let (mut memory, used, refused) = {
            let mut w = workspace.lock();
            let memory = std::mem::replace(&mut w.memory, MemoryCharge::new(None, None));
            (memory, w.used, w.refused.take())
        };
        let document = converted.map_err(|e| match (e, refused) {
            // the budget of the request, rather than a limit of the algorithms
            (JsonLdError::Limit { .. }, Some(refused)) => refused.into(),
            (e, _) => jsonld_error(e, Instant::now() >= deadline),
        })?;
        // only the document is left, and the output needs room besides it
        memory.release((text.len() as u64).saturating_mul(BODY_CHARGE));
        drop(text);
        memory.release(used.saturating_sub(jsonld::estimated_size(&document)));
        Ok(super::buffered::json(&document, memory, limit)?)
    })
    .await?;
    if let Some(report) = parts.extensions.get_mut::<RequestReport>() {
        report.response_bytes = Some(bytes.len() as u64);
    }
    Ok(Response::from_parts(parts, bytes.into()))
}

/// Charged for each byte of the body, since a vector that grows can hold twice what it
/// contains.
const BODY_CHARGE: u64 = 2;

/// Charged for each prefix of the response besides its text, with a definition as a map.
const PREFIX: usize = 1 << 10;

/// The whole body, charged to the request as it arrives.
async fn read_whole(
    stream: &mut BodyDataStream,
    limit: Option<u64>,
    memory: &mut MemoryCharge,
) -> ApiResult<Vec<u8>> {
    let mut text = Vec::new();
    while let Some(chunk) = stream.next().await {
        // nothing was sent yet, so a query that fails late still answers with its status
        let chunk = chunk.map_err(|e| match super::stream::producer_failure(&e) {
            Some(failure) => failure.into(),
            None => err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("the response ended early: {e}"),
            ),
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
        memory.charge((chunk.len() as u64).saturating_mul(BODY_CHARGE))?;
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
    let first = parser.next();
    // the prefixes are in scope while the parser is inside the document
    let prefixes = match first {
        Some(_) => {
            let sizes = parser.prefixes().map(|(p, iri)| p.len() + iri.len());
            // the pairs here, and the entries of a context made from them
            let size: usize = sizes.map(|names| 2 * names + PREFIX).sum();
            take(options, size as u64)?;
            parser
                .prefixes()
                .map(|(prefix, iri)| (prefix.to_string(), iri.to_string()))
                .collect()
        }
        None => Vec::new(),
    };
    // one quad at a time, each charged before the next is read
    let quads = first.into_iter().chain(parser).map(|quad| {
        quad.map_err(|e| JsonLdError::Unsupported(format!("the response has no JSON-LD form: {e}")))
    });
    jsonld::try_transform_rdf(quads, &selection.form(prefixes, options)?, options)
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

    #[test]
    fn a_registered_document_is_charged_before_it_is_copied() {
        let document = Arc::new(serde_json::json!({"@context": {"t": "x".repeat(1000)}}));
        let form = |mode: Mode, budget: u64| {
            let shared = Some(document.clone());
            let (context, frame) = match mode {
                Mode::Framed => (None, shared),
                _ => (shared, None),
            };
            let selection = Selection {
                mode,
                context,
                frame,
                explicit: true,
            };
            let options = Options {
                memory: Some(Arc::new(move |bytes| bytes <= budget)),
                ..Options::default()
            };
            selection.form(Vec::new(), &options)
        };
        for mode in [Mode::Compacted, Mode::Flattened, Mode::Framed] {
            assert!(matches!(form(mode, 1000), Err(JsonLdError::Limit { .. })));
            assert!(form(mode, 1 << 20).is_ok());
        }
        assert_eq!(Arc::strong_count(&document), 1);
    }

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
