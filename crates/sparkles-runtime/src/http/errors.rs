//! API errors, response guards, dataset lookup, and blocking task dispatch.

use super::*;

pub struct ApiError(pub StatusCode, pub J);

/// How deeply a JSON value nests, counted without recursion.
pub fn json_depth(v: &J) -> usize {
    let mut deepest = 0;
    let mut todo = vec![(v, 1)];
    while let Some((v, d)) = todo.pop() {
        deepest = deepest.max(d);
        match v {
            J::Array(a) => todo.extend(a.iter().map(|c| (c, d + 1))),
            J::Object(o) => todo.extend(o.values().map(|c| (c, d + 1))),
            _ => {}
        }
    }
    deepest
}

/// The stack levels that writing and dropping the plan in an error body need, or `None`
/// for a body without a plan. A JSON value nests about twice as deep as the plan it
/// describes, and the stack allowance per level covers that.
fn plan_stack(body: &J) -> Option<usize> {
    body.get("plan").map(|_| json_depth(body))
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        // the body of a failed query holds its plan, which is written and dropped by
        // recursion
        match plan_stack(&self.1) {
            Some(depth) => sparkles::sparql::depth::with_stack(depth, || self.respond()),
            None => self.respond(),
        }
    }
}

impl ApiError {
    pub fn new(status: StatusCode, body: J) -> Self {
        ApiError(status, body)
    }

    pub fn bad_request(msg: &str) -> Self {
        err(StatusCode::BAD_REQUEST, msg)
    }

    pub fn not_found(msg: &str) -> Self {
        err(StatusCode::NOT_FOUND, msg)
    }

    pub fn internal(msg: &str) -> Self {
        err(StatusCode::INTERNAL_SERVER_ERROR, msg)
    }

    pub fn dataset_unavailable(name: &str, u: &crate::state::Unavailable, _is_admin: bool) -> Self {
        unavailable_error(name, u)
    }

    pub fn into_parts(self) -> (StatusCode, J) {
        (self.0, self.1)
    }

    /// The response's status.
    pub fn status(&self) -> StatusCode {
        self.0
    }

    pub fn audit_code(&self) -> &str {
        self.1
            .get("code")
            .and_then(J::as_str)
            .unwrap_or(match self.0 {
                StatusCode::BAD_REQUEST => "bad-request",
                StatusCode::FORBIDDEN => "forbidden",
                StatusCode::NOT_FOUND => "not-found",
                StatusCode::CONFLICT => "conflict",
                StatusCode::UNSUPPORTED_MEDIA_TYPE => "unsupported-media-type",
                StatusCode::REQUEST_TIMEOUT => "timeout",
                StatusCode::SERVICE_UNAVAILABLE => "unavailable",
                _ => "operation-failed",
            })
    }

    /// The error's message, for a task that reports it.
    pub fn message(&self) -> String {
        self.1
            .get("error")
            .and_then(J::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| self.1.to_string())
    }

    fn respond(self) -> Response {
        // engine errors with an outcome of their own have their own status codes (see
        // `From<Error>`): 408 timeout, 503 cancelled, 507 with a `budget` field
        let budget = self
            .1
            .get("budget")
            .and_then(J::as_str)
            .and_then(|b| BudgetKind::ALL.into_iter().find(|k| k.as_str() == b));
        let outcome = match self.0 {
            StatusCode::REQUEST_TIMEOUT => Some(Outcome::Timeout),
            StatusCode::SERVICE_UNAVAILABLE if budget == Some(BudgetKind::ServerMemory) => {
                Some(Outcome::Budget)
            }
            // a dataset that does not serve yet is an error of the server, not a
            // cancelled request
            StatusCode::SERVICE_UNAVAILABLE
                if matches!(
                    self.1.get("code").and_then(J::as_str),
                    Some("dataset-opening" | "dataset-failed")
                ) =>
            {
                None
            }
            StatusCode::SERVICE_UNAVAILABLE => Some(Outcome::Cancelled),
            StatusCode::INSUFFICIENT_STORAGE if budget.is_some() => Some(Outcome::Budget),
            _ => None,
        };
        let mut body = self.1;
        // a rejection's header and Turtle report travel beside the JSON body
        let (vheader, turtle) = match body.as_object_mut() {
            Some(o) => (o.remove("_validationHeader"), o.remove("_turtle")),
            None => (None, None),
        };
        let mut resp = RequestReport {
            outcome,
            budget,
            ..Default::default()
        }
        .attach((self.0, Json(body.clone())).into_response());
        if let Some(h) = vheader.as_ref().and_then(J::as_str)
            && let Ok(v) = header::HeaderValue::from_str(h)
        {
            resp.headers_mut()
                .insert(validation::SPARKLES_VALIDATION, v);
        }
        if let Some(t) = turtle.as_ref().and_then(J::as_str) {
            resp.extensions_mut()
                .insert(validation::RejectionTurtle(t.to_string()));
        }
        // only a refusal that a retry can pass says when to retry: a request larger than
        // the whole pool answers 507 without it
        let code = body.get("code").and_then(J::as_str);
        if (budget == Some(BudgetKind::ServerMemory) || code == Some("view-behind"))
            && self.0 == StatusCode::SERVICE_UNAVAILABLE
        {
            resp.headers_mut()
                .insert(header::RETRY_AFTER, header::HeaderValue::from_static("1"));
        }
        if code == Some("dataset-opening") && self.0 == StatusCode::SERVICE_UNAVAILABLE {
            resp.headers_mut()
                .insert(header::RETRY_AFTER, header::HeaderValue::from_static("5"));
        }
        resp.extensions_mut().insert(ErrorJson(body));
        resp
    }
}

/// The JSON body of an [`ApiError`] response, for [`error_request_id`].
#[derive(Clone)]
pub struct ErrorJson(pub J);

/// Headers of every response: `nosniff`, and never in a frame. A response without a
/// policy of its own (all but the UI's pages, [`crate::ui::page_csp`]) also gets
/// `default-src 'none'`: API responses are data, never a page that runs anything.
pub(super) async fn security_headers(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    use header::HeaderValue;
    // Outside authentication/admission too: an availability read can change at
    // the same data commit, including a previously denied or failed request. An axiom
    // or entity read that names `classification` reads the kept result too, and its
    // refusals by authentication, the rate limiter and the pool are not cached either,
    // while the asserted reads of those routes keep their own caching.
    let kept_read = req
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .is_some_and(|p| kept_route(p.as_str(), req.method(), req.uri()));
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    if kept_read {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.entry(header::X_FRAME_OPTIONS)
        .or_insert(HeaderValue::from_static("DENY"));
    h.entry(header::CONTENT_SECURITY_POLICY)
        .or_insert(HeaderValue::from_static(
            "default-src 'none'; frame-ancestors 'none'",
        ));
    resp
}

/// Whether a request to `route`, a route such as `/$/ontology/{ds}/axioms`, reads the
/// kept classification, whose answers and refusals are never cached.
fn kept_route(route: &str, method: &Method, uri: &Uri) -> bool {
    match route {
        "/$/ontology/{ds}/classification" => true,
        "/$/ontology/{ds}/axioms" | "/$/ontology/{ds}/entity" => {
            matches!(*method, Method::GET | Method::HEAD)
                && Params::from_query(uri).get("classification").is_some()
        }
        _ => false,
    }
}

/// [`kept_route`] for a request that has not been routed, from its path, for the
/// refusals of the branch selection that runs before routing.
pub fn kept_request(method: &Method, uri: &Uri) -> bool {
    let Some((ds, tail)) = uri
        .path()
        .strip_prefix("/$/ontology/")
        .and_then(|rest| rest.split_once('/'))
    else {
        return false;
    };
    let route = match tail {
        "classification" => "/$/ontology/{ds}/classification",
        "axioms" => "/$/ontology/{ds}/axioms",
        "entity" => "/$/ontology/{ds}/entity",
        _ => return false,
    };
    !ds.is_empty() && kept_route(route, method, uri)
}

/// Add the request's id to JSON error bodies (`requestId`), so an error shown by a
/// client can be found in the logs. Runs inside the layer that assigns the id.
pub async fn error_request_id(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let id = req
        .headers()
        .get(&crate::obs::X_REQUEST_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    // `Accept: text/turtle` (named explicitly) turns a rejection into a Turtle report
    let turtle = req
        .headers()
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("text/turtle"));
    let mut resp = next.run(req).await;
    finalize_error_response(&mut resp, id, turtle);
    resp
}

/// Finalize error bodies before a body-owned admission permit is installed. Once
/// consumed, the markers make later outer formatting calls leave that body intact.
pub(super) fn finalize_error_response(resp: &mut Response, id: Option<String>, turtle: bool) {
    if let Some(validation::RejectionTurtle(t)) = resp.extensions_mut().remove()
        && turtle
    {
        resp.extensions_mut().remove::<ErrorJson>();
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("text/turtle"),
        );
        resp.headers_mut()
            .insert(header::CONTENT_LENGTH, t.len().into());
        *resp.body_mut() = axum::body::Body::from(t);
        return;
    }
    add_request_id(resp, id);
}

/// The route of graph algorithm runs, which has its own admission and restore guard.
const ALGO_RUN: &str = "/$/algo/{ds}/run";

/// [`restoring_guard`] for every route but [`ALGO_RUN`], which has its own.
pub(super) async fn global_restoring_guard(
    st: St,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if req
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .is_some_and(|m| m.as_str() == ALGO_RUN)
    {
        return next.run(req).await;
    }
    restoring_guard(st, req, next).await
}

/// Answer `503` with `Retry-After: 5` to any request whose `{ds}` is being replaced in
/// place (an in-place restore takes the dataset out of service for the swap), so
/// clients see the old state, the new one, or a retryable error, never a 404.
///
/// A request that passes holds the dataset until its handler answers: the swap waits
/// for such requests before it takes the dataset out of the map, so a handler never
/// looks up a dataset that went missing after this check.
pub(super) async fn restoring_guard(
    State(st): St,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let route = req
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map(|m| m.as_str());
    let Some(ds) = crate::obs::ds_param(route, req.uri()) else {
        return next.run(req).await;
    };
    // A rename, delete or replication reseed must close/replace the dataset, so this
    // request cannot retain its handle. The catalog checks reservations and live handles
    // atomically.
    if route == Some("/$/datasets/{ds}/rename")
        || route == Some("/$/replication/{ds}/reseed")
        || (route == Some("/$/datasets/{ds}") && req.method() == axum::http::Method::DELETE)
    {
        // a dataset that is opening or failed to open cannot be renamed or deleted
        if let crate::state::Lookup::Unavailable(u) = st.lookup(&ds) {
            return unavailable_error(&ds, &u).into_response();
        }
        return next.run(req).await;
    }
    #[cfg(test)]
    algo::probe::event(req.extensions(), "restore");
    let checked = st
        .catalog
        .get_for_request(&ds)
        .map(|held| (st.get(&ds), held));
    match checked {
        // a dataset taken offline (Fuseki's `?state=offline`) refuses its services, not
        // the admin routes that name it
        Ok((Some(d), _))
            if d.offline.load(std::sync::atomic::Ordering::Relaxed)
                && route.is_some_and(|r| r.starts_with("/{ds}")) =>
        {
            fuseki::offline_response(&ds)
        }
        // a dataset that startup has not opened, or that failed to open, answers 503
        // (its readiness route reports the state itself)
        Ok((None, _))
            if route != Some("/$/ready/{ds}")
                && let crate::state::Lookup::Unavailable(u) = st.lookup(&ds) =>
        {
            unavailable_error(&ds, &u).into_response()
        }
        Ok(held) => {
            let resp = next.run(req).await;
            drop(held);
            resp
        }
        Err(task) => {
            let body = json!({
                "error": format!("dataset /{ds} is being restored (task {task})"),
                "code": "dataset-restoring",
            });
            let mut r = (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::RETRY_AFTER, "5")],
                Json(body.clone()),
            )
                .into_response();
            r.extensions_mut().insert(ErrorJson(body));
            r
        }
    }
}

/// Put `requestId` into a response's [`ErrorJson`] body (also used by the auth layer,
/// which answers outside [`error_request_id`]).
pub fn add_request_id(resp: &mut Response, id: Option<String>) {
    let Some(ErrorJson(body)) = resp.extensions_mut().remove() else {
        return;
    };
    // the body of a failed query holds its plan, which is written and dropped by recursion
    let stack = plan_stack(&body);
    let write = move || {
        let mut body = body;
        let (Some(id), Some(obj)) = (id, body.as_object_mut()) else {
            return None;
        };
        obj.insert("requestId".into(), id.into());
        Some(serde_json::to_vec(&body).unwrap_or_default())
    };
    let bytes = match stack {
        Some(depth) => sparkles::sparql::depth::with_stack(depth, write),
        None => write(),
    };
    if let Some(bytes) = bytes {
        resp.headers_mut()
            .insert(header::CONTENT_LENGTH, bytes.len().into());
        *resp.body_mut() = axum::body::Body::from(bytes);
    }
}

pub fn err(status: StatusCode, msg: impl Into<String>) -> ApiError {
    ApiError(status, json!({ "error": msg.into() }))
}

/// An error with a machine-readable `code` next to its message.
pub fn err_code(status: StatusCode, code: &str, msg: impl Into<String>) -> ApiError {
    ApiError(status, json!({ "error": msg.into(), "code": code }))
}

/// An error with a JSON body of the caller's making (it must hold `error`).
pub fn err_body(status: StatusCode, body: J) -> ApiError {
    ApiError(status, body)
}

impl From<Error> for ApiError {
    fn from(e: Error) -> Self {
        let msg = e.to_string();
        let status = match &e {
            Error::SparqlSyntax(_) | Error::Invalid(_) | Error::RdfParse(_) => {
                StatusCode::BAD_REQUEST
            }
            Error::Unsupported(_) => StatusCode::NOT_IMPLEMENTED,
            Error::Timeout => StatusCode::REQUEST_TIMEOUT,
            Error::Cancelled => StatusCode::SERVICE_UNAVAILABLE,
            Error::BudgetExceeded(b) if b.kind == BudgetKind::DecompressedBytes => {
                StatusCode::PAYLOAD_TOO_LARGE
            }
            // more memory than the whole pool: no retry can succeed
            Error::BudgetExceeded(b)
                if b.kind == BudgetKind::ServerMemory && b.requested > b.limit =>
            {
                StatusCode::INSUFFICIENT_STORAGE
            }
            // the server's query memory is in use: a retry can succeed
            Error::BudgetExceeded(b) if b.kind == BudgetKind::ServerMemory => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            Error::BudgetExceeded(_) => StatusCode::INSUFFICIENT_STORAGE,
            Error::Poisoned | Error::WriterBusy | Error::TextUnavailable(_) => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            Error::Service(_) => StatusCode::BAD_GATEWAY,
            Error::NotPermitted(_) | Error::ReadReplica { .. } | Error::Demoted => {
                StatusCode::FORBIDDEN
            }
            Error::StorageFull(_) => StatusCode::INSUFFICIENT_STORAGE,
            Error::NotFound(_) => StatusCode::NOT_FOUND,
            Error::HistoryGone(_) => StatusCode::GONE,
            Error::HistoryUnsupported(_) => StatusCode::NOT_IMPLEMENTED,
            Error::Conflict(_) | Error::Locked { .. } | Error::Diverged(_) => StatusCode::CONFLICT,
            Error::Rejected(_) => StatusCode::UNPROCESSABLE_ENTITY,
            Error::GuardMissing(_) | Error::GateMissing(_) => StatusCode::NOT_IMPLEMENTED,
            Error::GateFailed(_) => StatusCode::UNPROCESSABLE_ENTITY,
            Error::PreconditionFailed(_) => StatusCode::PRECONDITION_FAILED,
            Error::Patch(p) if p.kind == sparkles::patch::PatchErrorKind::PrevMismatch => {
                StatusCode::PRECONDITION_FAILED
            }
            Error::Patch(_) => StatusCode::BAD_REQUEST,
            Error::Branch(b) => {
                StatusCode::from_u16(b.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
            }
            Error::Managed(m) => {
                StatusCode::from_u16(m.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
            }
            Error::Component(c) if c.component == "views" => views::status(&c.code),
            // Manchester text that does not parse
            Error::Component(c) if c.component == "owl" => StatusCode::BAD_REQUEST,
            // query-time reasoning past a limit, or with rules it cannot evaluate
            Error::Component(c)
                if c.component == "reasoner"
                    && matches!(c.code.as_str(), "reasoning-budget" | "reasoning-rules") =>
            {
                StatusCode::UNPROCESSABLE_ENTITY
            }
            // a strict classification whose answer would not be complete
            Error::Component(c) if c.component == "classifier" => StatusCode::UNPROCESSABLE_ENTITY,
            // a write handler answers a dry run with its preview before errors are mapped
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let body = match e {
            Error::SparqlSyntax(_) => syntax_error_body(&msg),
            Error::HistoryGone(g) => history::gone_body(&g),
            Error::Rejected(r) => return validation::rejection(&r),
            Error::HistoryUnsupported(_) => json!({ "error": msg, "code": "history-unsupported" }),
            Error::ReadReplica { .. } => json!({ "error": msg, "code": "read-replica" }),
            Error::Demoted => json!({ "error": msg, "code": "demoted" }),
            Error::Diverged(_) => json!({ "error": msg, "code": "diverged" }),
            Error::StorageFull(_) => json!({ "error": msg, "code": "storage-full" }),
            Error::PreconditionFailed(_) => json!({ "error": msg, "code": "precondition-failed" }),
            Error::Patch(p) => json!({ "error": msg, "code": p.kind.code() }),
            Error::Branch(b) => branches::error_body(&b),
            Error::GateFailed(v) => {
                json!({ "error": msg, "code": "gate-failed", "gate": v.to_json() })
            }
            Error::GateMissing(_) => json!({ "error": msg, "code": "gate-missing" }),
            Error::Managed(m) => json!({ "error": m.message, "code": m.code }),
            Error::Component(c) if c.component == "views" => {
                json!({ "error": c.message, "code": c.code })
            }
            Error::Conflict(_) if msg.starts_with("history-limit") => {
                json!({ "error": msg, "code": "history-limit" })
            }
            Error::BudgetExceeded(b) => json!({
                "error": msg,
                "budget": b.kind,
                "limit": b.limit,
                "requested": b.requested,
            }),
            Error::Component(c) if c.component == "reasoner" => {
                json!({ "error": msg, "code": c.code })
            }
            Error::Component(c) if c.component == "classifier" => {
                json!({ "error": msg, "code": c.code })
            }
            #[cfg(feature = "ontology")]
            Error::Component(c) if c.component == "owl" => c
                .source
                .as_ref()
                .and_then(|s| {
                    s.downcast_ref::<sparkles::handles::ontology::dl_query::ManchesterFailure>()
                })
                .map(|f| f.json())
                .unwrap_or_else(|| json!({ "error": msg, "code": c.code })),
            _ => json!({ "error": msg }),
        };
        ApiError(status, body)
    }
}

/// `{error, detail?, line?, column?}` for a SPARQL parse error. Parser messages look like
/// "SPARQL syntax error: error at 3:14: expected one of …" and the list of expected
/// tokens can run to several hundred characters, so `error` gets a short summary and
/// the full text goes to `detail`.
pub(super) fn syntax_error_body(msg: &str) -> J {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?s)error at (\d+):(\d+):\s*(.*)").unwrap()
    });
    const MAX: usize = 160;
    let Some(c) = RE.captures(msg) else {
        return json!({ "error": msg });
    };
    let (line, column) = (
        c[1].parse::<u64>().unwrap_or(0),
        c[2].parse::<u64>().unwrap_or(0),
    );
    let rest = c[3].trim();
    let mut summary = format!("SPARQL syntax error at line {line}, column {column}: {rest}");
    let mut body = json!({ "line": line, "column": column });
    if summary.chars().count() > MAX {
        summary = summary
            .chars()
            .take(MAX)
            .collect::<String>()
            .trim_end()
            .to_string()
            + "…";
        body["detail"] = msg.into();
    }
    body["error"] = summary.into();
    body
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        match e.downcast::<Error>() {
            Ok(e) => e.into(),
            Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
        }
    }
}

pub type ApiResult<T = Response> = Result<T, ApiError>;

/// The dataset `name` itself, `main`, whatever branch the request chose.
pub fn main_dataset(st: &AppState, name: &str) -> ApiResult<Arc<Dataset>> {
    match st.lookup(name) {
        crate::state::Lookup::Open(ds) => Ok(ds),
        crate::state::Lookup::Unavailable(u) => Err(unavailable_error(name, &u)),
        crate::state::Lookup::Missing => Err(err(
            StatusCode::NOT_FOUND,
            format!("no such dataset: /{name}"),
        )),
    }
}

/// The dataset `name` on the branch the request chose, as [`dataset`] resolves it for
/// the handler, without recording it as the request's serving source. `None` when it
/// does not resolve, which the handler then reports. The auth layer resolves a stored
/// run's definition through it, so that admission reads the catalog the run reads.
pub fn selected_dataset(st: &AppState, name: &str) -> Option<Arc<Dataset>> {
    let crate::state::Lookup::Open(ds) = st.lookup(name) else {
        return None;
    };
    match branches::current() {
        Some(b) if b != sparkles::branch::MAIN => st.branch_dataset(&ds, &b).ok(),
        _ => Some(ds),
    }
}

pub fn dataset(st: &AppState, name: &str) -> ApiResult<Arc<Dataset>> {
    let ds = match st.lookup(name) {
        crate::state::Lookup::Open(ds) => ds,
        crate::state::Lookup::Unavailable(u) => return Err(unavailable_error(name, &u)),
        crate::state::Lookup::Missing => {
            return Err(err(
                StatusCode::NOT_FOUND,
                format!("no such dataset: /{name}"),
            ));
        }
    };
    // the branch the request chose (`?branch=`, `/{ds}@{branch}/…`)
    let ds = match branches::current() {
        Some(b) if b != sparkles::branch::MAIN => st.branch_dataset(&ds, &b)?,
        _ => ds,
    };
    branches::served(&ds);
    Ok(ds)
}

/// The `503` of a request to a dataset that is still opening (`dataset-opening`, with
/// `Retry-After`) or that failed to open (`dataset-failed`, with the failure's `kind`).
/// The reason itself names paths, so it is only in `GET /$/server` and `/$/ready` for
/// server administrators.
pub fn unavailable_error(name: &str, u: &crate::state::Unavailable) -> ApiError {
    match u {
        crate::state::Unavailable::Opening => err_code(
            StatusCode::SERVICE_UNAVAILABLE,
            "dataset-opening",
            format!("dataset /{name} is opening; retry later"),
        ),
        crate::state::Unavailable::Failed(r) => ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({
                "error": format!(
                    "dataset /{name} failed to open: {}",
                    crate::state::redacted_refusal(r.kind)
                ),
                "code": "dataset-failed",
                "kind": r.kind,
            }),
        ),
    }
}

/// Run `f` on a blocking thread, inside the request's span (so engine events carry the
/// request id and engine spans are its children). The thread holds the request's
/// concurrency permits until `f` returns, even when the client is gone, and runs on the
/// CPUs that request work goes to (see `cpus`).
pub async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> ApiResult<T> + Send + 'static,
) -> ApiResult<T> {
    let span = tracing::Span::current();
    let held = crate::ratelimit::hold();
    #[cfg(test)]
    let probe = algo::probe::current();
    tokio::task::spawn_blocking(move || {
        #[cfg(test)]
        let _completion = probe.blocking.clone().map(algo::probe::Completion);
        let _held = held;
        #[cfg(test)]
        if let Some(gate) = probe.blocking {
            gate.wait();
        }
        crate::cpus::place_request();
        span.in_scope(f)
    })
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::syntax_error_body;
    #[test]
    fn writer_busy_maps_to_service_unavailable() {
        use super::{ApiError, Error, StatusCode};

        let busy = ApiError::from(Error::WriterBusy);
        assert_eq!(busy.0, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            busy.1,
            serde_json::json!({"error": "another write is in progress"})
        );
        for (error, expected) in [
            (
                Error::PreconditionFailed("changed".into()),
                StatusCode::PRECONDITION_FAILED,
            ),
            (
                Error::NotPermitted("protected".into()),
                StatusCode::FORBIDDEN,
            ),
            (Error::Poisoned, StatusCode::SERVICE_UNAVAILABLE),
        ] {
            assert_eq!(ApiError::from(error).0, expected);
        }
    }

    #[test]
    fn syntax_errors() {
        let b = syntax_error_body("SPARQL syntax error: error at 3:2: expected OPTIONAL");
        assert_eq!(b["line"], 3);
        assert_eq!(b["column"], 2);
        assert_eq!(
            b["error"],
            "SPARQL syntax error at line 3, column 2: expected OPTIONAL"
        );
        assert!(b.get("detail").is_none());

        let long = format!(
            "SPARQL syntax error: error at 1:41: expected one of {}",
            "\"x\", ".repeat(100)
        );
        let b = syntax_error_body(&long);
        assert_eq!(b["line"], 1);
        assert!(b["error"].as_str().unwrap().ends_with('…'));
        assert!(b["error"].as_str().unwrap().chars().count() <= 161);
        assert_eq!(b["detail"], long.as_str());

        assert_eq!(
            syntax_error_body("something else")["error"],
            "something else"
        );
    }
}
