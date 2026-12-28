//! API errors, response guards, dataset lookup, and blocking task dispatch.

use super::*;
use sparkles::error::{INTERNAL_CODE, INTERNAL_MESSAGE, report_internal};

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

    #[track_caller]
    pub fn internal(msg: &str) -> Self {
        internal_error(msg)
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
        // Only a typed cancellation counts as cancelled. Busy writers and
        // unavailable datasets also return 503.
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
            StatusCode::SERVICE_UNAVAILABLE if self.1["code"] == "cancelled" => {
                Some(Outcome::Cancelled)
            }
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
        if (budget == Some(BudgetKind::ServerMemory)
            || matches!(code, Some("view-behind" | "write-backpressure")))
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

/// Whether a request to `route`, a route such as `/api/v1/datasets/{ds}/ontology/axioms`, reads the
/// kept classification, whose answers and refusals are never cached.
pub fn kept_route(route: &str, method: &Method, uri: &Uri) -> bool {
    match route {
        "/api/v1/datasets/{ds}/ontology/classification" => true,
        "/api/v1/datasets/{ds}/ontology/axioms" | "/api/v1/datasets/{ds}/ontology/entity" => {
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
        .strip_prefix("/api/v1/datasets/")
        .and_then(|rest| rest.split_once("/ontology/"))
    else {
        return false;
    };
    let route = match tail {
        "classification" => "/api/v1/datasets/{ds}/ontology/classification",
        "axioms" => "/api/v1/datasets/{ds}/ontology/axioms",
        "entity" => "/api/v1/datasets/{ds}/ontology/entity",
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
pub fn finalize_error_response(resp: &mut Response, id: Option<String>, turtle: bool) {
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

/// An error with a message for the caller. The message of a `500` comes from code that
/// failed unexpectedly, so [`internal_error`] keeps it in the operator's log.
#[track_caller]
pub fn err(status: StatusCode, msg: impl Into<String>) -> ApiError {
    if status == StatusCode::INTERNAL_SERVER_ERROR {
        let context: String = msg.into();
        return internal_error(context);
    }
    ApiError(status, json!({ "error": msg.into() }))
}

/// An error with a machine-readable `code` next to its message. The message of the code
/// `internal` stays in the operator's log, as [`internal_error`] describes. A `500` with
/// another code answers with its message, which must be written for the caller.
#[track_caller]
pub fn err_code(status: StatusCode, code: &str, msg: impl Into<String>) -> ApiError {
    if code == INTERNAL_CODE {
        let context: String = msg.into();
        report_internal(context);
        return ApiError(status, internal_body());
    }
    ApiError(status, json!({ "error": msg.into(), "code": code }))
}

/// The `500` of an unexpected failure, such as a storage error, a dependency's error or a
/// panicked task. `context` goes to the operator's log only, since it can name paths and
/// other details of the server. The answer has a fixed message and the code `internal`,
/// and [`add_request_id`] adds the `requestId` that finds the log event.
#[track_caller]
pub fn internal_error(context: impl std::fmt::Display) -> ApiError {
    report_internal(context);
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, internal_body())
}

fn internal_body() -> J {
    json!({ "error": INTERNAL_MESSAGE, "code": INTERNAL_CODE })
}

/// An error with a JSON body of the caller's making (it must hold `error`). The body is
/// answered as it is, so it must not hold the text of an unexpected failure.
pub fn err_body(status: StatusCode, body: J) -> ApiError {
    ApiError(status, body)
}

/// A catalog conflict as a `code` and a message for the client: what the catalog says
/// about its own state ("registered but closed", "live handles", the directories under
/// the server's data directory) in terms of what the client can do, and without the
/// server's paths. `None` for any other conflict.
pub fn catalog_conflict(msg: &str) -> Option<(&'static str, String)> {
    let between = |prefix: &str, suffix: &str| {
        msg.strip_prefix(prefix)
            .and_then(|r| r.strip_suffix(suffix))
            .filter(|n| !n.is_empty() && !n.contains(' '))
            .map(str::to_string)
    };
    if let Some(n) = between(
        "dataset /",
        " is registered but closed; reopen the catalog to recover it",
    ) {
        return Some((
            "dataset-closed",
            format!(
                "dataset /{n} exists but is not open, because it failed to open or awaits recovery; delete a dataset that failed to open to reuse its name, and restart the server to recover one that awaits recovery"
            ),
        ));
    }
    if let Some(n) = [
        "still has live handles",
        "still has live requests",
        "is still updating its views",
    ]
    .into_iter()
    .find_map(|s| between("dataset /", &format!(" {s}")))
    {
        return Some((
            "dataset-busy",
            format!(
                "dataset /{n} is in use by requests, branches or tasks that have not finished; retry once they finish"
            ),
        ));
    }
    if let Some(n) = between(
        "directory databases/",
        " exists but is not a registered dataset; remove it first",
    ) {
        return Some((
            "dataset-files-exist",
            format!(
                "dataset /{n} cannot be created: the server already holds files under that name that belong to no dataset; a server administrator must move or remove them"
            ),
        ));
    }
    if let Some(n) = between(
        "the registry commit for /",
        " is indeterminate. Reopen the catalog to recover it",
    ) {
        return Some((
            "dataset-recovering",
            format!(
                "dataset /{n} awaits recovery after an interrupted change; a restart of the server recovers it"
            ),
        ));
    }
    None
}

/// A `409` for a conflict message, with the code and client-facing message of
/// [`catalog_conflict`] when the catalog wrote it.
pub fn conflict(msg: impl Into<String>) -> ApiError {
    let msg = msg.into();
    match catalog_conflict(&msg) {
        Some((code, message)) => err_code(StatusCode::CONFLICT, code, message),
        None => err(StatusCode::CONFLICT, msg),
    }
}

/// The answer to `e`, an engine error that [is internal](Error::is_internal). `context`
/// goes to the operator's log: the error itself, or the whole chain that holds it.
#[track_caller]
fn internal_engine_error(e: &Error, context: impl std::fmt::Display) -> ApiError {
    let answer = internal_error(context);
    match e {
        Error::Locked { .. } => err_code(
            StatusCode::CONFLICT,
            e.code(),
            "the database is in use by another process or its lock changed; retry, or ask the server's operator to release it",
        ),
        Error::Io(io) if io.kind() == std::io::ErrorKind::OutOfMemory => err_code(
            StatusCode::SERVICE_UNAVAILABLE,
            "out-of-memory",
            "the server could not allocate memory for the request; retry later",
        ),
        _ => answer,
    }
}

impl From<crate::config::Refusal> for ApiError {
    fn from(reason: crate::config::Refusal) -> Self {
        use crate::config::Refusal;
        let mut body = json!(reason);
        body["error"] = match reason {
            Refusal::ServerReadOnly => "server is read-only",
            Refusal::LockedByConfig { .. } => "configuration is locked",
            Refusal::StorageReadOnly => "storage is read-only",
        }
        .into();
        Self(reason.status(), body)
    }
}

impl From<Error> for ApiError {
    #[track_caller]
    fn from(e: Error) -> Self {
        if e.is_internal() {
            return internal_engine_error(&e, &e);
        }
        let msg = e.to_string();
        if let Error::Conflict(m) = &e
            && let Some((code, message)) = catalog_conflict(m)
        {
            return ApiError(
                StatusCode::CONFLICT,
                json!({ "error": message, "code": code }),
            );
        }
        if let Error::Component(c) = &e
            && c.code == "index-degraded"
        {
            return ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({
                    "error": msg, "code": c.code, "index": c.component, "state": "degraded",
                }),
            );
        }
        if let Error::Component(c) = &e
            && c.code == "preview-too-large"
        {
            return err_code(StatusCode::PAYLOAD_TOO_LARGE, "preview-too-large", msg);
        }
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
            Error::Conflict(_) | Error::Diverged(_) => StatusCode::CONFLICT,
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
            Error::Component(c) if c.component == "owl" && c.code == "ontology-size" => {
                StatusCode::INSUFFICIENT_STORAGE
            }
            // Manchester text that does not parse
            Error::Component(c) if c.component == "owl" => StatusCode::BAD_REQUEST,
            // query-time reasoning past a limit, or with rules it cannot evaluate
            Error::Component(c)
                if c.component == "reasoner"
                    && matches!(c.code.as_str(), "reasoning-budget" | "reasoning-rules") =>
            {
                StatusCode::UNPROCESSABLE_ENTITY
            }
            Error::Component(c) if c.component == "metric" => {
                StatusCode::from_u16(sparkles::stored::metric::status(&c.code))
                    .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
            }
            // a strict classification whose answer would not be complete
            Error::Component(c) if c.component == "classifier" => StatusCode::UNPROCESSABLE_ENTITY,
            // the internal errors returned above, and the other components
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let body = match e {
            Error::SparqlSyntax(_) => syntax_error_body(&msg),
            Error::TextUnavailable(_) => json!({
                "error": msg, "code": e.code(), "index": "text", "state": "degraded",
            }),
            Error::Cancelled => json!({ "error": msg, "code": e.code(), "retryable": false }),
            Error::WriterBusy => json!({
                "error": msg,
                "code": e.code(),
                "retryable": true,
                "writeOutcome": "not-committed",
            }),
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
            Error::Component(c) if matches!(c.component, "views" | "metric") => {
                json!({ "error": c.message, "code": c.code })
            }
            Error::Conflict(m) if m.starts_with("derived-graph:") => {
                json!({ "error": msg, "code": "derived-graph" })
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
            Error::Component(c) if c.component == "owl" && c.code == "ontology-size" => {
                json!({"error": msg, "code": c.code, "budget": c.code})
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
            Error::Component(c) => json!({ "error": msg, "code": c.code }),
            _ => json!({ "error": msg }),
        };
        ApiError(status, body)
    }
}

/// `{error, detail?, line?, column?}` for a SPARQL parse error. Parser messages look like
/// "SPARQL syntax error: error at 3:14: expected one of …" and the list of expected
/// tokens can run to several hundred characters, so `error` gets a short summary and
/// the full text goes to `detail`.
pub fn syntax_error_body(msg: &str) -> J {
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
    #[track_caller]
    fn from(e: anyhow::Error) -> Self {
        // the downcast below drops the context, which only the log shows
        if let Some(engine) = e.downcast_ref::<Error>()
            && engine.is_internal()
        {
            return internal_engine_error(engine, format_args!("{e:#}"));
        }
        match e.downcast::<Error>() {
            Ok(e) => e.into(),
            Err(e) => internal_error(format_args!("{e:#}")),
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
/// The reason itself names paths, so it is only in `GET /$/server` and `/api/v1/server/ready` for
/// server administrators.
pub fn unavailable_error(name: &str, u: &crate::state::Unavailable) -> ApiError {
    match u {
        crate::state::Unavailable::Idle | crate::state::Unavailable::Opening => err_code(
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
    blocking_live(crate::reload::pin(f)).await
}

/// Settings mutations take their own locks on the worker and must validate
/// against the latest declarations, including locks installed after admission.
pub(crate) async fn blocking_live<T: Send + 'static>(
    f: impl FnOnce() -> ApiResult<T> + Send + 'static,
) -> ApiResult<T> {
    tokio::task::spawn_blocking(request_job(f))
        .await
        .map_err(|e| internal_error(format_args!("a blocking task failed: {e}")))?
}

pub(super) fn request_job<T>(f: impl FnOnce() -> T) -> impl FnOnce() -> T {
    let span = tracing::Span::current();
    let held = crate::ratelimit::hold();
    #[cfg(any(test, feature = "failpoints"))]
    let probe = probe::current();
    move || {
        #[cfg(any(test, feature = "failpoints"))]
        let _completion = probe.blocking.clone().map(probe::Completion);
        let _held = held;
        #[cfg(any(test, feature = "failpoints"))]
        if let Some(gate) = probe.blocking {
            gate.wait();
        }
        crate::cpus::place_request();
        span.in_scope(f)
    }
}

#[cfg(test)]
mod tests {
    use super::syntax_error_body;
    #[tokio::test]
    async fn service_unavailable_distinguishes_busy_from_cancelled_on_the_wire() {
        use super::{
            ApiError, Error, IntoResponse, Outcome, RequestReport, StatusCode,
            finalize_error_response,
        };

        for (error, code, outcome) in [
            (Error::Cancelled, "cancelled", Some(Outcome::Cancelled)),
            (Error::WriterBusy, "writer-busy", None),
        ] {
            let mut response = ApiError::from(error).into_response();
            finalize_error_response(&mut response, Some("r1".into()), false);
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(
                response
                    .extensions()
                    .get::<RequestReport>()
                    .unwrap()
                    .outcome,
                outcome
            );
            let bytes = axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap();
            let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(json["code"], code);
            assert_eq!(json["requestId"], "r1");
            assert_eq!(json["retryable"], code == "writer-busy");
            if code == "writer-busy" {
                assert_eq!(json["writeOutcome"], "not-committed");
            } else {
                assert!(json.get("writeOutcome").is_none());
            }
        }
    }

    const MARKER: &str = "/srv/marker-secret/databases/people";

    /// The body a client reads for `e`, with the request id that the outer layer adds.
    async fn wire(e: super::ApiError) -> (super::StatusCode, String) {
        use axum::response::IntoResponse;
        let mut response = e.into_response();
        super::finalize_error_response(&mut response, Some("req-7".into()), false);
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 64 << 10)
            .await
            .unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    /// Unexpected failures answer with one fixed body, whose request id finds the log
    /// event that holds the details.
    #[tokio::test]
    async fn internal_failures_are_redacted_on_the_wire() {
        use super::{
            ApiError, Error, INTERNAL_MESSAGE, StatusCode, blocking, err, err_code, internal_error,
        };
        let panicked = blocking::<()>(|| panic!("no index at {MARKER}"))
            .await
            .expect_err("a panic is an error");
        for e in [
            ApiError::from(Error::Io(std::io::Error::other(MARKER))),
            ApiError::from(Error::Corrupt(format!("{MARKER}/spo.dat: bad block"))),
            ApiError::from(anyhow::anyhow!("open {MARKER}").context("reading the settings")),
            ApiError::from(
                anyhow::Error::new(Error::Io(std::io::Error::other(MARKER))).context(MARKER),
            ),
            ApiError::internal(MARKER),
            err(StatusCode::INTERNAL_SERVER_ERROR, MARKER),
            err_code(StatusCode::INTERNAL_SERVER_ERROR, "internal", MARKER),
            internal_error(MARKER),
            panicked,
        ] {
            let (status, text) = wire(e).await;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{text}");
            assert!(!text.contains("marker-secret"), "{text}");
            let json: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(
                json,
                serde_json::json!({
                    "error": INTERNAL_MESSAGE, "code": "internal", "requestId": "req-7",
                })
            );
        }
        // a lock keeps its status and code, without the directory and the process
        let (status, text) = wire(ApiError::from(Error::Locked {
            path: MARKER.into(),
            pid: Some(424_242),
        }))
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(text.contains(r#""code":"locked""#), "{text}");
        assert!(
            !text.contains("marker-secret") && !text.contains("424242"),
            "{text}"
        );
        // and so does an allocation that failed
        let oom = std::io::Error::new(std::io::ErrorKind::OutOfMemory, MARKER);
        let (status, text) = wire(ApiError::from(Error::Io(oom))).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(!text.contains("marker-secret"), "{text}");
    }

    /// Errors that the caller can act on keep their own message.
    #[tokio::test]
    async fn actionable_errors_stay_specific() {
        use super::{ApiError, Error, StatusCode, err, err_code};
        for (e, status) in [
            (
                ApiError::from(Error::invalid("the filter is wrong")),
                StatusCode::BAD_REQUEST,
            ),
            (
                ApiError::from(anyhow::Error::new(Error::invalid("the filter is wrong"))),
                StatusCode::BAD_REQUEST,
            ),
            (
                err(StatusCode::FORBIDDEN, "the filter is wrong"),
                StatusCode::FORBIDDEN,
            ),
            (
                err_code(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "import-map-unwritten",
                    "the filter is wrong",
                ),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
        ] {
            let (got, text) = wire(e).await;
            assert_eq!(got, status, "{text}");
            assert!(text.contains("the filter is wrong"), "{text}");
            assert!(text.contains(r#""requestId":"req-7""#), "{text}");
        }
    }

    /// The operator's log gets the whole chain, under the request's span.
    #[test]
    fn internal_failures_reach_the_log_with_their_request() {
        #[derive(Clone, Default)]
        struct Buf(std::sync::Arc<parking_lot::Mutex<Vec<u8>>>);
        impl std::io::Write for Buf {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let buf = Buf::default();
        let writer = buf.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            tracing::callsite::rebuild_interest_cache();
            let span = tracing::error_span!("request", request_id = "req-7");
            let _in = span.enter();
            let e = anyhow::anyhow!("open {MARKER}").context("reading the settings");
            let _ = super::ApiError::from(e);
            let io = super::Error::Io(std::io::Error::other("wrapped-io-marker"));
            let e = anyhow::Error::new(io).context("opening the index");
            let super::ApiError(status, body) = super::ApiError::from(e);
            assert_eq!(status, super::StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(body["error"], super::INTERNAL_MESSAGE);
        });
        let log = String::from_utf8(buf.0.lock().clone()).unwrap();
        assert!(log.contains("sparkles::error"), "{log}");
        assert!(log.contains("reading the settings: open"), "{log}");
        assert!(log.contains(MARKER), "{log}");
        assert!(log.contains("req-7"), "{log}");
        // an engine error inside a chain is logged once, with the chain's context
        assert!(log.contains("opening the index: "), "{log}");
        assert!(log.contains("wrapped-io-marker"), "{log}");
        assert_eq!(log.matches("ERROR").count(), 2, "{log}");
    }

    #[test]
    fn ontology_size_is_a_storage_budget_refusal() {
        use super::{ApiError, Error, StatusCode};
        let e = Error::Component(Box::new(sparkles::error::ComponentError::new(
            "owl",
            "ontology-size",
            "too many terminology triples",
        )));
        let ApiError(status, body) = ApiError::from(e);
        assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE);
        assert_eq!(body["code"], "ontology-size");
        assert_eq!(body["budget"], "ontology-size");
    }

    #[test]
    fn writer_busy_maps_to_service_unavailable() {
        use super::{ApiError, Error, StatusCode};

        let busy = ApiError::from(Error::WriterBusy);
        assert_eq!(busy.0, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(busy.message(), "another write is in progress");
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
