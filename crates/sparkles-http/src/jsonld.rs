//! JSON-LD forms of RDF responses. A layer around the routes selects
//! an expanded, compacted, flattened or framed document when the request asks for one,
//! with a `profile` parameter in `Accept` or with the `jsonld` URL parameter. It applies
//! to every route that answers in JSON-LD: CONSTRUCT and DESCRIBE, Graph Store reads and
//! linked data documents. Native producers feed quads to the transformer directly.
//! Routes that supply only a JSON-LD body use the parser below.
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
use sparkles::sparql::output::OutputBudget;
use sparkles::sparql::progress::Outcome;
use sparkles_budget::{MemoryLease, ParentRefused, Scope};
use sparkles_runtime::linked_data::MemoryCharge;
use sparkles_runtime::state::running::Rewrite;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;
use std::time::Instant;

const MEDIA: &str = "application/ld+json";
const SAVED_QUERY: &str = "/api/v1/datasets/{ds}/stored-queries/{name}/run";
const NS: &str = "http://www.w3.org/ns/json-ld#";

/// The budgets that hold for a response, which a route leaves in the response's extensions
/// when the request lowered the server's.
#[derive(Clone, Copy)]
pub(super) struct ResponseLimits {
    pub(super) memory_bytes: Option<u64>,
    pub(super) result_bytes: Option<u64>,
    pub(super) timeout: Duration,
}

/// The processor installs its cancellation hook before the answer starts.
/// Start its timeout once, when the first quad or the empty answer arrives.
#[derive(Default)]
struct ConversionClock(OnceLock<Instant>);

impl ConversionClock {
    fn start(&self, timeout: Duration) {
        self.0.get_or_init(|| Instant::now() + timeout);
    }

    fn expired(&self) -> bool {
        self.0.get().is_some_and(|end| Instant::now() >= *end)
    }
}

/// The memory of a conversion, which its algorithms charge as they go.
struct Workspace {
    clock: Arc<ConversionClock>,
    memory: MemoryCharge,
    /// What the algorithms have charged.
    used: u64,
    /// The error of the last charge, when it was refused.
    refused: Option<Error>,
    cursor: Option<MemoryLease>,
}

impl Workspace {
    fn start(
        memory: MemoryCharge,
        loader: Arc<jsonld::MapLoader>,
        cancel: Arc<AtomicBool>,
        cancelled: Option<Arc<AtomicBool>>,
        clock: Arc<ConversionClock>,
    ) -> (Arc<Mutex<Self>>, Options) {
        let workspace = Arc::new(Mutex::new(Workspace {
            clock: clock.clone(),
            memory,
            used: 0,
            refused: None,
            cursor: None,
        }));
        let options = Options {
            loader,
            cancel: Some(Arc::new(move || {
                cancel.load(Ordering::Relaxed)
                    || cancelled
                        .as_ref()
                        .is_some_and(|c| c.load(Ordering::Relaxed))
                    || clock.expired()
            })),
            memory: Some(Arc::new({
                let workspace = workspace.clone();
                move |bytes| workspace.lock().take(bytes)
            })),
            ..Options::default()
        };
        (workspace, options)
    }

    fn finish(&mut self, converted: Result<J, JsonLdError>) -> Document {
        let refused = self.refused.take();
        let document = converted.map_err(|e| match (e, refused) {
            // the budget of the request, rather than a limit of the algorithms
            (JsonLdError::Limit { .. }, Some(refused)) => refused.into(),
            (e, _) => jsonld_error(e, self.clock.expired()),
        })?;
        let retained = jsonld::estimated_size(&document);
        if retained > self.used {
            self.reserve(retained - self.used)?;
        } else {
            self.release(self.used - retained);
        }
        let mut memory = std::mem::replace(&mut self.memory, MemoryCharge::new(None, None));
        // The document keeps its original credit through encoding. Count it against
        // the encoder's request limit without charging the shared pool a second time.
        if let Some(credit) = &self.cursor {
            memory.set_external(credit.bytes());
        }
        Ok(Converted {
            document,
            memory,
            credit: self.cursor.take(),
        })
    }

    fn reserve(&mut self, bytes: u64) -> sparkles::Result<()> {
        if let Some(credit) = &mut self.cursor {
            credit.try_grow(bytes).map_err(memory_error)?;
        } else {
            self.memory.charge(bytes)?;
        }
        self.used = self.used.saturating_add(bytes);
        Ok(())
    }

    fn release(&mut self, bytes: u64) {
        if let Some(credit) = &mut self.cursor {
            credit
                .shrink(bytes)
                .expect("return only admitted workspace");
        } else {
            self.memory.release(bytes);
        }
        self.used -= bytes;
    }

    fn take(&mut self, bytes: u64) -> bool {
        self.refused = self.reserve(bytes).err();
        self.refused.is_none()
    }
}

fn memory_error(error: ParentRefused) -> Error {
    match error {
        ParentRefused::Limit {
            limit,
            requested,
            scope,
        } => Error::BudgetExceeded(sparkles::Budget {
            kind: if scope == Scope::Local {
                BudgetKind::Memory
            } else {
                BudgetKind::ServerMemory
            },
            limit,
            requested,
        }),
        error => Error::Invalid(error.to_string()),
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
#[derive(Clone)]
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

/// A handler with access to the RDF can build the document on its producer thread.
/// The layer still owns the final encoding, after the cursor and its charges are gone.
struct Converted {
    document: J,
    memory: MemoryCharge,
    credit: Option<MemoryLease>,
}

type Document = ApiResult<Converted>;

#[derive(Clone)]
struct RequestForm {
    selection: Selection,
    limits: ResponseLimits,
    loader: Arc<jsonld::MapLoader>,
    result: Arc<Mutex<Option<Document>>>,
    cancel: Arc<AtomicBool>,
}

tokio::task_local! {
    static REQUEST_FORM: RequestForm;
}

#[cfg(test)]
tokio::task_local! {
    pub(crate) static EXPECT_DIRECT: bool;
}

pub(super) struct Direct {
    request: RequestForm,
    memory: MemoryCharge,
}

/// Even with a sink the plain writer owns the current graph and subject and a
/// tree of emitted predicate strings. Bound each predicate as a distinct entry
/// and keep the largest simultaneous names, amortizing admission across rows.
#[derive(Default)]
struct SerializerScratch {
    predicates: u64,
    held: u64,
}

impl SerializerScratch {
    fn admit(&mut self, quad: &oxrdf::Quad, options: &Options) -> Result<(), JsonLdError> {
        let subject = match &quad.subject {
            oxrdf::NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
            oxrdf::NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
        };
        let graph = match &quad.graph_name {
            oxrdf::GraphName::DefaultGraph => 0,
            oxrdf::GraphName::NamedNode(n) => n.as_str().len(),
            oxrdf::GraphName::BlankNode(b) => b.as_str().len(),
        };
        self.predicates = self
            .predicates
            .saturating_add(quad.predicate.as_str().len() as u64 + 96);
        let needed = self
            .predicates
            .saturating_add((subject + graph) as u64 + 4096);
        if needed > self.held {
            let extra = needed - self.held;
            let batch = extra.max(16 << 10);
            if batch > extra && take(options, batch).is_ok() {
                self.held += batch;
            } else {
                take(options, extra)?;
                self.held = needed;
            }
        }
        Ok(())
    }
}

enum Failure {
    Source(Error),
    Form(JsonLdError),
}

impl From<JsonLdError> for Failure {
    fn from(e: JsonLdError) -> Self {
        Self::Form(e)
    }
}

pub(super) fn requested(params: &Params) -> bool {
    // Forced text/plain responses bypass the form layer and need the actual body.
    !params.has("force-accept") && REQUEST_FORM.try_with(|_| ()).is_ok()
}

impl Direct {
    pub(super) fn for_query(
        params: &Params,
        options: &QueryOptions,
        limit: Option<u64>,
    ) -> Option<Self> {
        if !requested(params) {
            return None;
        }
        Self::current(Some((options, limit)))
    }

    /// Capture the task's grant and any lower query limits before dispatch to the pool.
    pub(super) fn current(lowered: Option<(&QueryOptions, Option<u64>)>) -> Option<Self> {
        let mut request = REQUEST_FORM.try_with(Clone::clone).ok()?;
        if let Some((opts, limit)) = lowered {
            request.limits.memory_bytes = opts.max_memory_bytes;
            request.limits.result_bytes = limit;
            if let Some(timeout) = opts.timeout {
                request.limits.timeout = timeout;
            }
        }
        let memory = MemoryCharge::new(
            sparkles_runtime::server_memory::current_grant(),
            request.limits.memory_bytes,
        );
        Some(Self { request, memory })
    }

    pub(super) fn triples(
        self,
        triples: impl IntoIterator<Item = oxrdf::Triple>,
    ) -> sparkles::Result<()> {
        let cancel = self.request.cancel.clone();
        self.run(cancel, None, None, None, |push| {
            for triple in triples {
                push(&triple.in_graph(oxrdf::GraphName::DefaultGraph))?;
            }
            Ok(())
        })
    }

    pub(super) fn run(
        self,
        cancel: Arc<AtomicBool>,
        deadline: Option<Instant>,
        export_limit: Option<u64>,
        cursor: Option<OutputBudget>,
        produce: impl FnOnce(
            &mut dyn FnMut(&oxrdf::Quad) -> sparkles::Result<()>,
        ) -> sparkles::Result<()>,
    ) -> sparkles::Result<()> {
        let RequestForm {
            selection,
            limits,
            loader,
            result,
            ..
        } = self.request;
        // Production remains bounded even while waiting for the first batch.
        let deadline = deadline.unwrap_or_else(|| Instant::now() + limits.timeout);
        let clock = Arc::new(ConversionClock::default());
        let (workspace, options) =
            Workspace::start(self.memory, loader, cancel.clone(), None, clock.clone());
        if let Some(cursor) = cursor {
            // The child shares the live ledger in both directions, including the
            // next batch. It retains neither the cursor nor its query deadline.
            workspace.lock().cursor =
                Some(cursor.memory_parent()?.reserve(0).map_err(memory_error)?);
        }
        // Both limits apply to the plain representation, even if a frame omits almost
        // every node. Count its exact escaped bytes without storing or parsing them.
        // The plain writer also rejects triple terms with the original producer error.
        let limit = limits.result_bytes.into_iter().chain(export_limit).min();
        let mut counter = LimitedWriter::new(std::io::sink(), limit, Some(cancel.clone()));
        let convert = || -> Result<J, Failure> {
            // with_prefixes does not add a context to the plain JSON-LD serializer.
            let form = selection.form(Vec::new(), &options)?;
            jsonld::try_transform_rdf_with(
                |push| {
                    let mut plain = RdfSerializer::from_format(RdfFormat::JsonLd {
                        profile: Default::default(),
                    })
                    .for_writer(&mut counter);
                    let mut failure = None;
                    let mut scratch = SerializerScratch::default();
                    let mut rows = 0u64;
                    let written = produce(&mut |quad| {
                        if rows.is_multiple_of(1024) && Instant::now() >= deadline {
                            return Err(Error::Timeout);
                        }
                        if rows == 0 {
                            clock.start(limits.timeout);
                        }
                        rows += 1;
                        if cancel.load(Ordering::Relaxed) {
                            failure = Some(JsonLdError::Cancelled);
                            return Err(Error::Cancelled);
                        }
                        if let Err(error) = scratch.admit(quad, &options) {
                            failure = Some(error);
                            return Err(Error::Cancelled);
                        }
                        plain.serialize_quad(quad)?;
                        // Stop the scan immediately, carrying the original form
                        // error across the producer's sparkles::Result boundary.
                        push(quad).map_err(|error| {
                            failure = Some(error);
                            Error::Cancelled
                        })
                    })
                    .and_then(|()| plain.finish().map(|_| ()).map_err(Error::from));
                    if let Some(error) = failure {
                        return Err(error.into());
                    }
                    written.map_err(|e| Failure::Source(counter.classify(e)))?;
                    if Instant::now() >= deadline {
                        return Err(Failure::Source(Error::Timeout));
                    }
                    if rows == 0 {
                        clock.start(limits.timeout);
                    }
                    workspace.lock().release(scratch.held);
                    // Keep the old admission threshold even without the intermediate Vec.
                    take(&options, counter.written().saturating_mul(BODY_CHARGE))?;
                    Ok(())
                },
                &form,
                &options,
            )
        };
        let converted = match convert() {
            Ok(value) => Ok(value),
            Err(Failure::Source(e)) => return Err(e),
            Err(Failure::Form(e)) => Err(e),
        };
        *result.lock() = Some(workspace.lock().finish(converted));
        Ok(())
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
    let defaults = ResponseLimits {
        memory_bytes: st.limits.query_memory_bytes,
        result_bytes: st.limits.max_result_bytes,
        timeout,
    };
    let result = Arc::new(Mutex::new(None));
    let handler = query.run(next.run(req));
    let use_body = head;
    #[cfg(test)]
    let use_body = use_body || EXPECT_DIRECT.try_with(|direct| !direct).unwrap_or(false);
    let response = if use_body {
        handler.await
    } else {
        let (cancel, _guard) = cancel_on_drop();
        let request = RequestForm {
            selection: selection.clone(),
            loader: st.jsonld_contexts.clone(),
            limits: defaults,
            result: result.clone(),
            cancel,
        };
        let linked = request.clone();
        let grant = sparkles_runtime::server_memory::current_grant();
        let handler = sparkles_runtime::linked_data::http::JSONLD.scope(
            Arc::new(move |desc| {
                let memory = MemoryCharge::new(grant.clone(), desc.memory_charge.engine_budget()?);
                Direct {
                    request: linked.clone(),
                    memory,
                }
                .triples(desc.triples.as_slice().iter().cloned())?;
                Ok(())
            }),
            handler,
        );
        REQUEST_FORM.scope(request, handler).await
    };
    let made = response.status() == StatusCode::OK && is_jsonld(response.headers());
    if head || !made {
        query.release();
    }
    if !made {
        return response;
    }
    let limits = response.extensions().get::<ResponseLimits>().copied();
    let limits = limits.unwrap_or(defaults);
    let direct = result.lock().take();
    #[cfg(test)]
    if let Ok(expected) = EXPECT_DIRECT.try_with(|v| *v) {
        assert_eq!(direct.is_some(), expected);
    }
    match rewrite(&st, selection, response, head, limits, &query, direct).await {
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
    direct: Option<Document>,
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
    let grant = sparkles_runtime::server_memory::current_grant();
    let mut memory = MemoryCharge::new(grant.clone(), limits.memory_bytes);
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
        let mut converted = match direct {
            Some(result) => result?,
            None => {
                let clock = Arc::new(ConversionClock(OnceLock::from(deadline)));
                let (workspace, options) =
                    Workspace::start(memory, loader, cancel, cancelled, clock);
                let converted = convert(&text, selection, &options);
                workspace.lock().finish(converted)?
            }
        };
        converted
            .memory
            .release((text.len() as u64).saturating_mul(BODY_CHARGE));
        drop(text);
        let bytes = super::buffered::json(&converted.document, converted.memory, limit)?;
        // The encoder trimmed while the cursor lease still covered the document.
        // Release both before trimming the grant kept by a slow receiver.
        drop(converted.document);
        if let Some(credit) = converted.credit {
            drop(credit);
            if let Some(grant) = grant {
                grant.trim_to_used();
            }
        }
        Ok(bytes)
    })
    .await?;
    if let Some(report) = parts.extensions.get_mut::<RequestReport>() {
        report.response_bytes = Some(bytes.len() as u64);
    }
    if let Some(report) = parts
        .extensions
        .get::<sparkles_runtime::obs::DeferredReport>()
    {
        report.rewritten_bytes(bytes.len() as u64);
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

    fn direct(limit: u64) -> Direct {
        Direct {
            request: RequestForm {
                selection: Selection {
                    mode: Mode::Expanded,
                    context: None,
                    frame: None,
                    explicit: true,
                },
                limits: ResponseLimits {
                    memory_bytes: Some(limit),
                    result_bytes: None,
                    timeout: Duration::from_secs(10),
                },
                loader: Arc::new(jsonld::MapLoader::new()),
                result: Default::default(),
                cancel: Default::default(),
            },
            memory: MemoryCharge::new(None, Some(limit)),
        }
    }

    #[test]
    fn cursor_batches_share_credit_and_refusal_stops_the_producer() {
        use sparkles::sparql::{CursorOptions, graph_cursor, pool::QueryPool};
        use sparkles::store::Store;

        const LIMIT: u64 = 4 << 20;
        let store = Store::in_memory(Default::default());
        let pool = QueryPool::new(16 << 20);
        for refuse in [false, true] {
            let grant = Arc::new(pool.empty_grant());
            let opts = QueryOptions {
                max_memory_bytes: Some(LIMIT),
                grant: Some(grant.clone()),
                ..Default::default()
            };
            let mut cursor = graph_cursor(
                store.snapshot(),
                "CONSTRUCT { ?s <urn:p> ?s } WHERE { VALUES ?s { <urn:a> <urn:b> <urn:c> } }",
                &opts,
                &CursorOptions::new().with_batch_rows(1),
            )
            .unwrap();
            let budget = cursor.output_budget();
            let mut direct = direct(LIMIT);
            direct.memory = MemoryCharge::new(Some(grant.clone()), Some(LIMIT));
            let result = direct.request.result.clone();
            let mut batches = 0;
            direct
                .run(
                    cursor.cancellation_token(),
                    cursor.deadline(),
                    None,
                    Some(budget.clone()),
                    |push| {
                        while let Some(batch) = cursor.next_batch()? {
                            batches += 1;
                            let before = budget.live_bytes();
                            for quad in batch.quads() {
                                if refuse && batches == 2 {
                                    // A later cursor allocation leaves too little room for
                                    // the reader to copy this literal into its node map.
                                    let _other = budget.reserve(budget.room() - 1024)?;
                                    let mut large = quad.clone();
                                    large.object =
                                        oxrdf::Literal::new_simple_literal("x".repeat(128 << 10))
                                            .into();
                                    push(&large)?;
                                } else {
                                    push(quad)?;
                                }
                            }
                            if batches == 1 {
                                assert!(budget.live_bytes() >= before + (64 << 10));
                                // The cursor cannot spend the reader's credit again.
                                assert!(matches!(
                                    budget.reserve(LIMIT - before),
                                    Err(Error::BudgetExceeded(_))
                                ));
                            }
                        }
                        Ok(())
                    },
                )
                .unwrap();
            assert!(budget.peak_bytes() <= LIMIT);
            drop(cursor);
            drop(budget);
            let answer = result.lock().take().unwrap();
            if refuse {
                assert_eq!(batches, 2);
                let error = answer.err().unwrap();
                assert_eq!(error.status(), StatusCode::INSUFFICIENT_STORAGE);
                assert_eq!(error.1["budget"], "memory");
            } else {
                assert_eq!(batches, 3);
                let converted = answer.unwrap_or_else(|e| panic!("{}", e.1));
                let retained = jsonld::estimated_size(&converted.document);
                // The cursor ledger reserves pool credit in steps. Only the
                // document lease counts as live workspace during encoding.
                assert_eq!(converted.credit.as_ref().unwrap().bytes(), retained);
                assert!(grant.used() >= retained);
                assert_eq!(
                    converted.memory.engine_budget().unwrap(),
                    Some(LIMIT - retained)
                );
                drop(converted);
            }
            assert_eq!(grant.used(), 0);
        }
    }

    #[test]
    fn query_deadline_ends_production_but_conversion_gets_its_own_timeout() {
        // Context loading happens only after the producer finishes. Cross the
        // query deadline there and do enough work to poll the conversion clock.
        struct LateContext(Instant);
        impl ContextLoader for LateContext {
            fn load(&self, iri: &str) -> Result<jsonld::RemoteDocument, jsonld::LoadError> {
                std::thread::sleep(self.0.saturating_duration_since(Instant::now()));
                let terms: serde_json::Map<_, _> = (0..512)
                    .map(|i| (format!("t{i}"), J::from(format!("urn:t{i}"))))
                    .collect();
                Ok(jsonld::RemoteDocument {
                    document_url: iri.into(),
                    document: Arc::new(serde_json::json!({"@context": terms})),
                })
            }
        }

        let timeout = Duration::from_millis(400);
        for empty in [false, true] {
            let mut form = direct(8 << 20);
            form.request.limits.timeout = timeout;
            form.request.selection.mode = Mode::Compacted;
            form.request.selection.context = Some(Arc::new(J::from("http://example.org/context")));
            let deadline = Instant::now() + timeout;
            let loaded = deadline + timeout / 4;
            form.request.loader =
                Arc::new(jsonld::MapLoader::new().with_fallback(Arc::new(LateContext(loaded))));
            let result = form.request.result.clone();
            form.run(Default::default(), Some(deadline), None, None, |push| {
                // The first batch uses half the query timeout. Conversion
                // needs three quarters of the same timeout after that.
                std::thread::sleep(timeout / 2);
                if !empty {
                    push(&oxrdf::Quad::new(
                        oxrdf::NamedNode::new("urn:s").unwrap(),
                        oxrdf::NamedNode::new("urn:p").unwrap(),
                        oxrdf::Literal::new_simple_literal("x"),
                        oxrdf::GraphName::DefaultGraph,
                    ))?;
                }
                Ok(())
            })
            .unwrap();
            result
                .lock()
                .take()
                .unwrap()
                .unwrap_or_else(|e| panic!("empty={empty} {}", e.1));
            assert!(Instant::now() >= loaded);
            assert!(matches!(
                direct(8 << 20).run(Default::default(), Some(deadline), None, None, |_| Ok(())),
                Err(Error::Timeout)
            ));
        }
    }

    #[test]
    fn direct_conversion_observes_cancellation_and_aggregate_memory() {
        let input = oxrdf::Quad::new(
            oxrdf::NamedNode::new("urn:s").unwrap(),
            oxrdf::NamedNode::new("urn:p").unwrap(),
            oxrdf::Literal::new_simple_literal("x"),
            oxrdf::GraphName::DefaultGraph,
        );
        for (cancelled, limit, status) in [
            (true, 1 << 20, StatusCode::SERVICE_UNAVAILABLE),
            (false, 1, StatusCode::INSUFFICIENT_STORAGE),
        ] {
            let direct = direct(limit);
            let result = direct.request.result.clone();
            let cancel = Arc::new(AtomicBool::new(cancelled));
            let mut scanned = 0;
            direct
                .run(cancel, None, None, None, |push| {
                    for _ in 0..100 {
                        scanned += 1;
                        push(&input)?;
                    }
                    Ok(())
                })
                .unwrap();
            assert_eq!(scanned, 1);
            let error = result.lock().take().unwrap().err().unwrap();
            assert_eq!(error.status(), status);
            if cancelled {
                assert_eq!(error.1["code"], "cancelled");
            } else {
                assert_eq!(error.1["budget"], "memory");
            }
        }
    }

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
