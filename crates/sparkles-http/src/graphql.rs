//! The GraphQL endpoint (C03): `GET` and `POST /{ds}/graphql` run a document against the
//! installed schema, `/{ds}/graphql/schema` returns the API schema, and
//! `/$/graphql/{ds}[/versions|/draft]` manages the configuration in `graphql.json`.
//! A request names a stored GraphQL query with `extensions.sparkles.storedQuery` in place
//! of a document, and `/{ds}/queries/{name}` runs one through [`run_stored`].
//! Every fetch group runs with the query options `/{ds}/sparql` would build for the
//! caller, so graph views, protections of triples, budgets and the result cache apply.
//! A mutation is a write with the checks and options of `/{ds}/update`.

use super::{
    AdminBody, ApiError, ApiResult, Params, QueryBody, St, blocking, budgets, cancel_on_drop,
    content_type, dataset, err, history, with_commit, write_error,
};
use axum::Extension;
use axum::Json;
use axum::Router;
use axum::extract::Path;
use axum::http::{Extensions, HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use parking_lot::Mutex;
use serde_json::{Map, Value as J, json};
use sparkles::history::{At, Resolved};
use sparkles::stored::Stored;
use sparkles_graphql::{Change, Code, Compiled, Config, GqlError, Request};
use sparkles_runtime::auth::{Endpoint, Level, Principal};
use sparkles_runtime::http::internal_error;
use sparkles_runtime::obs::{GraphqlReport, Op, Outcome, RequestReport};
use sparkles_runtime::state::{AppState, Dataset};
use std::sync::Arc;

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/{ds}/graphql", get(run).post(run))
        .route("/{ds}/graphql/schema", get(api_schema))
        .route(
            "/$/graphql/{ds}",
            get(get_config).put(put_config).delete(delete_config),
        )
        .route("/$/graphql/{ds}/versions", get(versions))
        .route("/$/graphql/{ds}/draft", get(draft_schema))
}

pub const GRAPHQL_RESPONSE: &str = "application/graphql-response+json";

/// A response whose body is a GraphQL response with one error.
fn gql_error(status: StatusCode, ct: &'static str, e: GqlError) -> Response {
    let mut r = (
        status,
        [(header::CONTENT_TYPE, ct)],
        Json(json!({ "errors": [e.to_json()] })),
    )
        .into_response();
    let report = RequestReport {
        operation: Some(Op::Graphql),
        ..Default::default()
    };
    r = report.attach(r);
    r
}

fn not_installed(ds: &str) -> GqlError {
    GqlError::new(
        Code::BadRequest,
        format!(
            "no GraphQL schema is installed for /{ds}; draft one with GET /$/graphql/{ds}/draft and install it with PUT /$/graphql/{ds}"
        ),
    )
}

/// The installed schema, compiled. The server owns that schema, so one that does not
/// compile is the server's failure and not the `400` of a schema that a caller sends.
fn compiled(ds: &Dataset) -> Result<Option<Arc<Compiled>>, ApiError> {
    ds.dataset.graphql().compiled().map_err(|e| {
        internal_error(format_args!(
            "the GraphQL schema installed for /{} does not compile: {e}",
            ds.name
        ))
    })
}

/// The id that the server gave the request, which its log events carry.
fn request_id(headers: &HeaderMap) -> Option<String> {
    headers
        .get(&sparkles_runtime::obs::X_REQUEST_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

/// Put the request's id into the internal errors of a GraphQL response, where the other
/// routes answer `requestId`, so that the operator can find the logged cause.
fn add_request_id(body: &mut J, id: Option<&str>) {
    let (Some(id), Some(errors)) = (id, body.get_mut("errors").and_then(J::as_array_mut)) else {
        return;
    };
    for e in errors {
        if e["extensions"]["code"] == Code::Internal.as_str() {
            e["extensions"]["requestId"] = id.into();
        }
    }
}

/// The response media type: `application/graphql-response+json` when the client
/// accepts it, else `application/json`.
fn media_type(headers: &HeaderMap) -> &'static str {
    let accept = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let wants = accept.split(',').any(|part| {
        let mut it = part.split(';');
        let mt = it.next().unwrap_or("").trim();
        let q0 = it.any(|p| {
            p.trim()
                .strip_prefix("q=")
                .is_some_and(|q| q.trim().parse::<f32>().is_ok_and(|q| q == 0.0))
        });
        mt.eq_ignore_ascii_case(GRAPHQL_RESPONSE) && !q0
    });
    if wants {
        GRAPHQL_RESPONSE
    } else {
        "application/json"
    }
}

fn bad_request(msg: impl Into<String>) -> GqlError {
    GqlError::new(Code::BadRequest, msg)
}

/// What a request asks for: a document, or a stored query by name.
struct Asked {
    /// the document, empty when `stored` names one
    request: Request,
    stored: Option<String>,
}

/// The stored query that a request's `extensions` name (`sparkles.storedQuery`). Other
/// extensions are ignored, as the GraphQL over HTTP draft requires.
fn stored_query(extensions: Option<&J>) -> Result<Option<String>, (StatusCode, GqlError)> {
    let bad = |m: &str| (StatusCode::BAD_REQUEST, bad_request(m));
    match extensions {
        None | Some(J::Null) => Ok(None),
        Some(J::Object(o)) => match o.get("sparkles").and_then(|s| s.get("storedQuery")) {
            None | Some(J::Null) => Ok(None),
            Some(J::String(name)) => Ok(Some(name.clone())),
            Some(_) => Err(bad("extensions.sparkles.storedQuery must be a string")),
        },
        Some(_) => Err(bad("extensions must be a JSON object")),
    }
}

/// The GraphQL request of an HTTP request (GraphQL over HTTP): the query string of a
/// `GET`, or a JSON body (`application/json`) or a document body (`application/graphql`)
/// of a `POST`.
fn request(
    method: &Method,
    params: &Params,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<Asked, (StatusCode, GqlError)> {
    let bad = |m: String| (StatusCode::BAD_REQUEST, bad_request(m));
    let json_param = |k: &str| -> Result<Option<J>, (StatusCode, GqlError)> {
        match params.get(k) {
            None | Some("") => Ok(None),
            Some(s) => serde_json::from_str(s)
                .map(Some)
                .map_err(|e| bad(format!("{k} is not JSON: {e}"))),
        }
    };
    let variables = |v: Option<J>| -> Result<Map<String, J>, (StatusCode, GqlError)> {
        match v {
            None | Some(J::Null) => Ok(Map::new()),
            Some(J::Object(o)) => Ok(o),
            Some(_) => Err(bad("variables must be a JSON object".into())),
        }
    };
    // a request holds a document or names a stored query
    let asked = |query: Option<String>,
                 stored: Option<String>,
                 operation_name: Option<String>,
                 variables: Map<String, J>,
                 missing: &str| {
        let query = match (&stored, query) {
            (None, None) => return Err(bad(missing.into())),
            (Some(_), Some(_)) => {
                return Err(bad(
                    "give a document or extensions.sparkles.storedQuery, not both".into(),
                ));
            }
            (_, query) => query.unwrap_or_default(),
        };
        Ok(Asked {
            request: Request {
                query,
                operation_name,
                variables,
            },
            stored,
        })
    };
    if *method == Method::GET
        || *method == Method::HEAD
        || body.is_empty() && (params.has("query") || params.has("extensions"))
    {
        return asked(
            params.get("query").map(str::to_string),
            stored_query(json_param("extensions")?.as_ref())?,
            params.get("operationName").map(str::to_string),
            variables(json_param("variables")?)?,
            "missing 'query' parameter",
        );
    }
    match content_type(headers).as_str() {
        "application/json" => {
            let v: J = serde_json::from_slice(body)
                .map_err(|e| bad(format!("the body is not JSON: {e}")))?;
            let J::Object(mut o) = v else {
                return Err(bad("the body must be a JSON object".into()));
            };
            let query = match o.remove("query") {
                None | Some(J::Null) => None,
                Some(J::String(q)) => Some(q),
                Some(_) => return Err(bad("the body has no 'query' string".into())),
            };
            let stored = stored_query(o.get("extensions"))?;
            let operation_name = match o.remove("operationName") {
                None | Some(J::Null) => None,
                Some(J::String(s)) => Some(s),
                Some(_) => return Err(bad("operationName must be a string".into())),
            };
            asked(
                query,
                stored,
                operation_name,
                variables(o.remove("variables"))?,
                "the body has no 'query' string",
            )
        }
        "application/graphql" => asked(
            Some(String::from_utf8_lossy(body).into_owned()),
            stored_query(json_param("extensions")?.as_ref())?,
            params.get("operationName").map(str::to_string),
            variables(json_param("variables")?)?,
            "the body is empty",
        ),
        ct => Err((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            bad_request(format!(
                "send GraphQL requests as application/json or application/graphql, not {ct}"
            )),
        )),
    }
}

/// `GET` or `POST /{ds}/graphql`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run(
    st: St,
    Path(ds_name): Path<String>,
    Extension(p): Extension<Principal>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    extensions: Extensions,
    QueryBody(body): QueryBody,
) -> ApiResult {
    let ct = media_type(&headers);
    let Ok(ds) = dataset(&st, &ds_name) else {
        return Ok(gql_error(
            StatusCode::NOT_FOUND,
            ct,
            GqlError::new(Code::BadRequest, format!("no such dataset: /{ds_name}")),
        ));
    };
    let schema = compiled(&ds)?;
    let absent = || gql_error(StatusCode::NOT_FOUND, ct, not_installed(&ds.name));
    let params = Params::from_query(&uri);
    let Asked { request, stored } = match request(&method, &params, &headers, &body) {
        Ok(r) => r,
        Err(_) if schema.is_none() => return Ok(absent()),
        Err((status, e)) => return Ok(gql_error(status, ct, e)),
    };
    let (schema, req, stored) = match stored {
        None => match schema {
            Some(schema) => (schema, request, None),
            None => return Ok(absent()),
        },
        Some(name) => {
            // as `/{ds}/queries/{name}` resolves it: a hidden name answers as an unused one
            let Some(s) = ds
                .dataset
                .queries()
                .get_visible(&name, None, p.viewer(&ds.name, None))
                .filter(|s| s.definition.is_graphql())
            else {
                return Ok(gql_error(
                    StatusCode::NOT_FOUND,
                    ct,
                    bad_request(format!("no stored GraphQL query '{name}' in /{}", ds.name)),
                ));
            };
            if request.operation_name.is_some()
                && request.operation_name != s.definition.operation_name
            {
                return Ok(gql_error(
                    StatusCode::BAD_REQUEST,
                    ct,
                    bad_request("operationName: the stored query names its operation"),
                ));
            }
            let Some(schema) = schema else {
                return Ok(refused(ct, unfit(&ds.name, &name)));
            };
            match schema.stored_request(&name, &s.definition, request.variables) {
                Ok(req) => (schema, req, Some(s)),
                Err(e) => return Ok(refused(ct, e)),
            }
        }
    };
    // a stored query is never a mutation
    if stored.is_none() && method == Method::POST && schema.is_mutation(&req) {
        sparkles_runtime::obs::log_query_text(&req.query);
        return mutation(Mutation {
            st: st.0,
            ds,
            ds_name,
            p,
            schema,
            req,
            params,
            uri,
            headers,
            extensions,
            ct,
        })
        .await;
    }
    execute(st, ds, p, method, uri, headers, params, req, stored).await
}

/// The error of the stored query `name` on a dataset without a schema, on both routes.
fn unfit(ds: &str, name: &str) -> GqlError {
    GqlError::new(Code::StoredQueryInvalid, not_installed(ds).message).with("storedQuery", name)
}

/// The response of a request that fails before it runs, with the status of its code.
fn refused(ct: &'static str, e: GqlError) -> Response {
    let status = sparkles_graphql::Outcome::of(e.code).status(ct == GRAPHQL_RESPONSE);
    gql_error(
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        ct,
        e,
    )
}

/// Run the stored GraphQL query `stored` for `/{ds}/queries/{name}`, which the caller
/// may see. `text` holds the values of the query string and a form, which take the types
/// of the variables, and `json` those of a JSON body.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_stored(
    st: St,
    ds: Arc<Dataset>,
    p: Principal,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Params,
    name: &str,
    stored: Stored,
    text: std::collections::BTreeMap<String, J>,
    json: Map<String, J>,
) -> ApiResult {
    let ct = media_type(&headers);
    let Some(schema) = compiled(&ds)? else {
        return Ok(refused(ct, unfit(&ds.name, name)));
    };
    let req = schema
        .stored_variables(name, &stored.definition, text)
        .and_then(|mut variables| {
            variables.extend(json);
            schema.stored_request(name, &stored.definition, variables)
        });
    match req {
        Ok(req) => execute(st, ds, p, method, uri, headers, params, req, Some(stored)).await,
        Err(e) => Ok(refused(ct, e)),
    }
}

/// Run a request with the caller's budgets, view and `at`. `stored` is the definition it
/// comes from, whose version the response names.
#[allow(clippy::too_many_arguments)]
async fn execute(
    st: St,
    ds: Arc<Dataset>,
    p: Principal,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    params: Params,
    req: Request,
    stored: Option<Stored>,
) -> ApiResult {
    let ct = media_type(&headers);
    sparkles_runtime::obs::log_query_text(&req.query);
    let mut qopts =
        super::CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Graphql);
    let asked = match budgets::Overrides::parse(&params) {
        Ok(a) => a,
        Err(e) => {
            return Ok(gql_error(
                StatusCode::BAD_REQUEST,
                ct,
                bad_request(api_message(&e)),
            ));
        }
    };
    asked.apply(&mut qopts);
    let (cancel, _cancel_on_drop) = cancel_on_drop();
    qopts.cancel = Some(cancel);
    let at = match history::at_param(&params) {
        Ok(a) => a,
        Err(e) => {
            return Ok(gql_error(
                StatusCode::BAD_REQUEST,
                ct,
                bad_request(api_message(&e)),
            ));
        }
    };
    let opts = sparkles_graphql::Options {
        limits: st.graphql_limits,
        admin: p.can(&ds.name, Level::Admin),
        // a private query is its owner's own document, which nobody reviewed
        stored: stored
            .as_ref()
            .is_some_and(|s| s.definition.visibility.is_dataset()),
        explain: params.get("explain").is_some_and(super::truthy),
        get: method == Method::GET || method == Method::HEAD,
        at,
        // The transport enforces this while writing the wire representation.
        max_result_bytes: None,
        query: qopts,
    };
    let resolved: Arc<Mutex<Option<Resolved>>> = Arc::new(Mutex::new(None));
    let result_limit = asked.result_limit(st.limits.max_result_bytes);
    let request_id = request_id(&headers);
    let (r, bytes) = {
        let (ds, resolved) = (ds.clone(), resolved.clone());
        blocking(move || {
            let hist_opts = opts.query.clone();
            let resolve = |at: Option<&At>| {
                let (snap, r) = history::snapshot_for(&ds, at, &hist_opts)?;
                if r.is_some() {
                    *resolved.lock() = r;
                }
                Ok(snap)
            };
            let mut r = ds.dataset.graphql().execute_with(&req, &opts, &resolve)?;
            add_request_id(&mut r.body, request_id.as_deref());
            let memory = sparkles_runtime::linked_data::MemoryCharge::new(
                opts.query.grant.clone(),
                opts.query.max_memory_bytes,
            );
            let limit = (r.outcome == sparkles_graphql::Outcome::Executed)
                .then_some(result_limit)
                .flatten();
            let bytes = match super::buffered::json(&r.body, memory, limit) {
                Ok(bytes) => bytes,
                Err(e) => {
                    // A refusal must still fit on the wire when the result limit is zero.
                    let error = GqlError::from_engine(e);
                    r.outcome = sparkles_graphql::Outcome::of(error.code);
                    r.body = json!({"errors":[error.to_json()]});
                    add_request_id(&mut r.body, request_id.as_deref());
                    if let Some(commit) = r.commit {
                        r.body["extensions"] = json!({"sparkles":{"commit":commit}});
                    }
                    axum::body::Bytes::from(serde_json::to_vec(&r.body).expect("JSON value"))
                }
            };
            Ok((r, bytes))
        })
        .await?
    };
    let status = StatusCode::from_u16(r.outcome.status(ct == GRAPHQL_RESPONSE))
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let n = bytes.len() as u64;
    let mut resp = (status, [(header::CONTENT_TYPE, ct)], bytes).into_response();
    if let Some(commit) = r.commit {
        resp = with_commit(resp, &ds, commit);
    }
    if let Some(s) = &stored {
        resp.headers_mut().insert(
            super::queries::SPARKLES_QUERY_VERSION,
            HeaderValue::from(s.version.version),
        );
        if let Ok(h) = HeaderValue::from_str(&s.version.digest) {
            resp.headers_mut()
                .insert(super::queries::SPARKLES_QUERY_DIGEST, h);
        }
    }
    let resolved = resolved.lock().take();
    resp = history::history_headers(resp, resolved.as_ref(), &uri);
    let outcome = match r.outcome {
        sparkles_graphql::Outcome::Budget => Some(Outcome::Budget),
        sparkles_graphql::Outcome::Timeout => Some(Outcome::Timeout),
        sparkles_graphql::Outcome::Cancelled => Some(Outcome::Cancelled),
        sparkles_graphql::Outcome::Executed => None,
        _ => Some(Outcome::ClientError),
    };
    let budget = r.body["errors"][0]["extensions"]["budget"]
        .as_str()
        .and_then(|b| {
            sparkles::BudgetKind::ALL
                .into_iter()
                .find(|k| k.as_str() == b)
        });
    let report = RequestReport {
        operation: Some(Op::Graphql),
        outcome,
        budget,
        response_bytes: Some(n),
        graphql: Some(GraphqlReport {
            operation: r.operation_name.clone(),
            document: r.doc_hash.clone(),
            groups: r.groups as u64,
        }),
        ..Default::default()
    };
    Ok(report.attach(resp))
}

/// A mutation, from the request that named it.
struct Mutation {
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    /// the dataset as the path names it
    ds_name: String,
    p: Principal,
    schema: Arc<Compiled>,
    req: Request,
    params: Params,
    uri: Uri,
    headers: HeaderMap,
    extensions: Extensions,
    ct: &'static str,
}

/// Run a mutation. The route lets a caller with read access through, so what the update
/// endpoint asks of a caller is checked here: write access through `update` on the
/// branch, a primary dataset and the limits of the `update` class.
async fn mutation(m: Mutation) -> ApiResult {
    use sparkles_runtime::ratelimit::{Class, limit_as};
    if let Some(denied) = sparkles_runtime::auth::dataset_denial(
        &m.st,
        &m.p,
        &m.headers,
        &m.ds_name,
        Level::Write,
        Endpoint::Update,
    ) {
        return Ok(denied);
    }
    if let Some(fenced) =
        sparkles_runtime::replication::admin::check_write_fenced(&m.st, &m.ds_name)
    {
        return Ok(fenced);
    }
    let Some(rl) = m.st.rate_limit.clone() else {
        return Ok(admitted_mutation(m).await);
    };
    // the client is told by the address and headers of the request
    let mut req = axum::extract::Request::new(axum::body::Body::empty());
    *req.uri_mut() = m.uri.clone();
    *req.headers_mut() = m.headers.clone();
    *req.extensions_mut() = m.extensions.clone();
    let name = Some(m.ds_name.clone());
    Ok(limit_as(&rl, Class::Update, name, req, |_| admitted_mutation(m)).await)
}

async fn admitted_mutation(m: Mutation) -> Response {
    let (ct, request_id) = (m.ct, request_id(&m.headers));
    match run_mutation(m).await {
        Ok(r) => r,
        Err(e) => refusal(e, ct, request_id.as_deref()),
    }
}

/// A refused write as a GraphQL error. The status is the one `/{ds}/update` answers with,
/// for either media type, and the members of its body are in the error's `extensions`. A
/// `403` keeps the plain body that every `403` of this route has. An internal error names
/// the request `request_id`.
fn refusal(e: ApiError, ct: &'static str, request_id: Option<&str>) -> Response {
    let status = e.0;
    if status == StatusCode::FORBIDDEN {
        return e.into_response();
    }
    let mut body = match &e.1 {
        J::Object(o) => o.clone(),
        _ => Map::new(),
    };
    let message = api_message(&e);
    // the status, the headers and the request's report are those of the plain error
    let (mut parts, _) = e.into_response().into_parts();
    parts.extensions.remove::<super::ErrorJson>();
    parts
        .extensions
        .remove::<sparkles_runtime::http::validation_ctx::RejectionTurtle>();
    let code = match status {
        StatusCode::REQUEST_TIMEOUT => Code::Timeout,
        StatusCode::CONFLICT => Code::Conflict,
        StatusCode::PRECONDITION_FAILED => Code::PreconditionFailed,
        StatusCode::UNPROCESSABLE_ENTITY => Code::ValidationRejected,
        StatusCode::INSUFFICIENT_STORAGE => Code::BudgetExceeded,
        _ if body.contains_key("budget") => Code::BudgetExceeded,
        StatusCode::SERVICE_UNAVAILABLE => Code::Unavailable,
        s if s.is_server_error() => Code::Internal,
        _ => Code::BadUserInput,
    };
    for k in ["error", "_validationHeader", "_turtle"] {
        body.remove(k);
    }
    if let Some(reason) = body.remove("code") {
        body.insert("reason".into(), reason);
    }
    let error = body
        .into_iter()
        .fold(GqlError::new(code, message), |e, (k, v)| e.with(&k, v));
    let mut body = json!({ "errors": [error.to_json()] });
    add_request_id(&mut body, request_id);
    let bytes = body.to_string();
    parts.headers.remove(header::CONTENT_LENGTH);
    parts
        .headers
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(ct));
    let mut r = Response::from_parts(parts, axum::body::Body::from(bytes));
    if let Some(report) = r.extensions_mut().get_mut::<RequestReport>() {
        report.operation = Some(Op::Graphql);
    }
    r
}

async fn run_mutation(m: Mutation) -> ApiResult {
    let Mutation {
        st,
        ds,
        p,
        schema,
        req,
        params,
        headers,
        ct,
        ..
    } = m;
    if history::at_param(&params)?.is_some() {
        return Err(bad("a mutation changes the head, so it takes no at"));
    }
    let asked = budgets::Overrides::parse(&params)?;
    let mut qopts =
        super::CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Graphql);
    asked.apply(&mut qopts);
    let timeout = super::update_timeout(&st, &params);
    let mut write = super::validation::write_options_with_dry_run(
        &st,
        &params,
        &headers,
        timeout,
        sparkles_runtime::http::dry_run::Mode::Optional,
    )?;
    // the graphs and triples the caller may change and read as a writer
    let mut writer = sparkles::sparql::QueryOptions::default();
    sparkles_runtime::auth::restrict(&mut writer, &p, &ds.name, Endpoint::Update);
    write.graphs = writer.graphs;
    write.author = super::author(&p);
    if headers.contains_key(header::IF_MATCH) {
        write.precondition = super::conditional::write_precondition(
            &headers,
            ds.store.dataset_id(),
            &super::Target::Dataset,
        );
    }
    // the caller was authorized for a branch name, which has to name the same branch
    // when the write is published
    let reviewed = super::branches::reviewed_write(&ds, &mut write);
    let (cancel, _cancel_on_drop) = cancel_on_drop();
    qopts.cancel = Some(cancel.clone());
    write.cancel = Some(cancel);
    let restricted = write.graphs.is_some();
    let dry = write
        .dry_run
        .as_ref()
        .map(|d| {
            super::dry_run::Request::for_write(
                &st,
                &headers,
                &params,
                d,
                restricted,
                Some(&p),
                &ds,
                &write,
            )
        })
        .transpose()?;
    let feed = sparkles_runtime::server_memory::feed::admit(&st, &ds, &p, &headers)?;
    let opts = sparkles_graphql::Options {
        limits: st.graphql_limits,
        admin: p.can(&ds.name, Level::Admin),
        stored: false,
        explain: params.get("explain").is_some_and(super::truthy),
        get: false,
        at: None,
        max_result_bytes: None,
        query: qopts,
    };
    let result_limit = asked.result_limit(st.limits.max_result_bytes);
    let request_id = request_id(&headers);
    blocking(move || {
        let _feed = feed;
        let mut r = match sparkles_graphql::mutate(&schema, &ds.store, &req, &opts, write) {
            Ok(r) => r,
            Err(sparkles::Error::DryRun(preview)) if dry.is_some() => {
                return Ok(dry.expect("a dry run").respond(&ds, &preview));
            }
            Err(e) => return Err(write_error(e, restricted)),
        };
        // the branch the publication checked, whatever its name is by now
        let source = reviewed.unwrap_or_else(|| super::branches::ServingSource::of(&ds));
        if let Some(receipt) = &r.receipt {
            sparkles_runtime::otel::commit(receipt);
            describe_receipt(&mut r.body, &ds.name, &source.name, restricted);
        }
        add_request_id(&mut r.body, request_id.as_deref());
        let memory = sparkles_runtime::linked_data::MemoryCharge::new(
            opts.query.grant.clone(),
            opts.query.max_memory_bytes,
        );
        let limit = r.receipt.as_ref().and(result_limit);
        let bytes = match super::buffered::json(&r.body, memory, limit) {
            Ok(bytes) => bytes,
            // the write is committed, so the answer still says so
            Err(e) => {
                let mut body = json!({"errors":[GqlError::from_engine(e).to_json()]});
                add_request_id(&mut body, request_id.as_deref());
                if r.receipt.is_some() {
                    body["data"] = J::Null;
                    body["extensions"] = r.body["extensions"].take();
                }
                axum::body::Bytes::from(serde_json::to_vec(&body).expect("JSON value"))
            }
        };
        let status = StatusCode::from_u16(r.outcome.status(ct == GRAPHQL_RESPONSE))
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let n = bytes.len() as u64;
        let mut resp = (status, [(header::CONTENT_TYPE, ct)], bytes).into_response();
        if let Some(receipt) = &r.receipt {
            resp = super::validation::with_validation(
                with_commit(resp, &ds, receipt.commit.seq),
                receipt.validation.as_deref().filter(|_| !restricted),
            );
            source.attach(&mut resp);
        }
        let report = RequestReport {
            operation: Some(Op::Graphql),
            outcome: r.receipt.is_none().then_some(Outcome::ClientError),
            rows: r
                .receipt
                .as_ref()
                .map(|r| r.commit.inserted + r.commit.deleted),
            response_bytes: Some(n),
            graphql: Some(GraphqlReport {
                operation: r.operation_name.clone(),
                document: r.doc_hash.clone(),
                groups: r.groups as u64,
            }),
            ..Default::default()
        };
        Ok(report.attach(resp))
    })
    .await
    .map_err(|e| super::with_timeout(e, timeout))
}

/// Name the dataset and the branch in the receipt of a mutation's response. A caller
/// restricted to some graphs is not shown what describes the others.
fn describe_receipt(body: &mut J, ds: &str, branch: &str, restricted: bool) {
    let Some(receipt) = body
        .pointer_mut("/extensions/sparkles/receipt")
        .and_then(J::as_object_mut)
    else {
        return;
    };
    if restricted {
        receipt.remove("validation");
        if let Some(c) = receipt.get_mut("commit") {
            super::redact_commit_json(c);
        }
    }
    receipt.insert("dataset".into(), ds.into());
    receipt.insert("branch".into(), branch.into());
}

fn api_message(e: &ApiError) -> String {
    e.1.get("error")
        .and_then(J::as_str)
        .unwrap_or("bad request")
        .to_string()
}

/// `GET /{ds}/graphql/schema`: the API schema as SDL.
pub(super) async fn api_schema(st: St, Path(ds_name): Path<String>) -> ApiResult {
    let ds = dataset(&st, &ds_name)?;
    let c = compiled(&ds)?
        .ok_or_else(|| err(StatusCode::NOT_FOUND, not_installed(&ds.name).message))?;
    let content_type = [(header::CONTENT_TYPE, "text/plain; charset=utf-8")];
    Ok((content_type, c.api_sdl.clone()).into_response())
}

fn etag(v: u64) -> HeaderValue {
    HeaderValue::from_str(&format!("\"v{v}\"")).unwrap_or(HeaderValue::from_static("\"v0\""))
}

fn stored_json(ds: &Dataset, s: &sparkles_graphql::Stored) -> J {
    let mut j = serde_json::to_value(s).unwrap_or_default();
    if let Some(o) = j.as_object_mut() {
        o.insert("dataset".into(), ds.name.clone().into());
    }
    j
}

/// `GET /$/graphql/{ds}`: the configuration with its version (`?version=N` for a kept
/// one).
pub(super) async fn get_config(st: St, Path(ds_name): Path<String>, uri: Uri) -> ApiResult {
    let ds = dataset(&st, &ds_name)?;
    let params = Params::from_query(&uri);
    let version = params
        .get("version")
        .map(|v| {
            v.trim_start_matches('v')
                .parse::<u64>()
                .map_err(|_| err(StatusCode::BAD_REQUEST, "version must be a version number"))
        })
        .transpose()?;
    let s = ds.dataset.graphql().get(version).ok_or_else(|| {
        err(
            StatusCode::NOT_FOUND,
            format!("no GraphQL configuration for /{}", ds.name),
        )
    })?;
    let mut r = Json(stored_json(&ds, &s)).into_response();
    r.headers_mut()
        .insert(header::ETAG, etag(s.version.version));
    Ok(r)
}

/// `GET /$/graphql/{ds}/versions`
pub(super) async fn versions(st: St, Path(ds_name): Path<String>) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &ds_name)?;
    Ok(Json(
        json!({ "dataset": ds.name, "versions": ds.dataset.graphql().versions() }),
    ))
}

/// The version an `If-Match` or `If-None-Match: *` header requires (`Some(0)`: none).
fn precondition(headers: &HeaderMap, exists: bool) -> ApiResult<Option<u64>> {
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
            Err(err(
                StatusCode::PRECONDITION_FAILED,
                "no GraphQL configuration is installed",
            ))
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

/// `?force=true`: change the schema although stored GraphQL queries do not fit it.
fn force(uri: &Uri) -> bool {
    Params::from_query(uri)
        .get("force")
        .is_some_and(super::truthy)
}

/// `PUT /$/graphql/{ds}`: the configuration as JSON (with an optional `message`), or the
/// SDL alone as `application/graphql`, which keeps the other fields. A schema that breaks
/// stored GraphQL queries answers `409` and names them, unless `force=true`.
pub(super) async fn put_config(
    st: St,
    Path(ds_name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
    AdminBody(body): AdminBody,
) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &ds_name)?;
    let force = force(&uri);
    let mut message = None;
    let config: Config = match content_type(&headers).as_str() {
        "application/graphql" | "text/plain" => {
            let sdl = String::from_utf8(body.to_vec())
                .map_err(|_| err(StatusCode::BAD_REQUEST, "the SDL is not UTF-8"))?;
            match ds.dataset.graphql().get(None) {
                Some(cur) => Config { sdl, ..cur.config },
                None => Config::new(sdl),
            }
        }
        _ => {
            let mut j: J = serde_json::from_slice(&body)
                .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")))?;
            let Some(o) = j.as_object_mut() else {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    "the body must be a JSON object",
                ));
            };
            message = match o.remove("message") {
                None | Some(J::Null) => None,
                Some(J::String(m)) => Some(m),
                Some(_) => return Err(err(StatusCode::BAD_REQUEST, "message must be a string")),
            };
            // the fields of a GET answer, so that one can be sent back
            for k in [
                "dataset",
                "version",
                "parent",
                "created",
                "author",
                "datasetCommit",
                "digest",
                "format",
            ] {
                o.remove(k);
            }
            let j = match o.remove("config") {
                Some(c) => c,
                None => j,
            };
            serde_json::from_value(j).map_err(|e| {
                err(
                    StatusCode::BAD_REQUEST,
                    format!("invalid configuration: {e}"),
                )
            })?
        }
    };
    if let Some(m) =
        super::commit_message_header(&headers).map_err(|e| err(StatusCode::BAD_REQUEST, e))?
        && message.is_none()
    {
        message = Some(m.to_string());
    }
    let message = message
        .as_deref()
        .map(sparkles::annotations::validate_user_message)
        .transpose()?
        .flatten()
        .map(|m| m.to_string());
    let if_version = precondition(&headers, ds.dataset.graphql().get(None).is_some())?;
    let author = (!p.name.is_empty()).then(|| p.name.to_string());
    blocking(move || {
        let change = Change {
            author,
            message,
            dataset_commit: Some(ds.store.snapshot().commit),
            if_version,
        };
        match ds.dataset.graphql().put_with(config, change, force) {
            Ok((saved, warnings)) => {
                let status = if saved.created {
                    StatusCode::CREATED
                } else {
                    StatusCode::OK
                };
                let mut body = stored_json(&ds, &saved.stored);
                body["changed"] = saved.changed.into();
                body["warnings"] = warnings.into();
                let mut r = (status, Json(body)).into_response();
                r.headers_mut()
                    .insert(header::ETAG, etag(saved.stored.version.version));
                Ok(r)
            }
            Err(e) => match sdl_errors(&e) {
                Some(errs) => Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    json!({
                        "error": e.to_string(),
                        "errors": errs.iter().map(|e| json!({ "message": e.message, "line": e.line })).collect::<Vec<_>>(),
                    }),
                )),
                None => Err(e.into()),
            },
        }
    })
    .await
}

/// The errors of a mapping schema that does not compile, if `e` is one.
fn sdl_errors(e: &sparkles::Error) -> Option<&[sparkles_graphql::mapping::SdlError]> {
    match e {
        sparkles::Error::Component(c) if c.component == "graphql" => {
            match c
                .source
                .as_ref()?
                .downcast_ref::<sparkles_graphql::PutError>()?
            {
                sparkles_graphql::PutError::Sdl(errs) => Some(errs),
                _ => None,
            }
        }
        _ => None,
    }
}

/// `DELETE /$/graphql/{ds}`: `409` while stored GraphQL queries fit the schema, unless
/// `force=true`.
pub(super) async fn delete_config(
    st: St,
    Path(ds_name): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &ds_name)?;
    let exists = ds.dataset.graphql().get(None).is_some();
    let if_version = precondition(&headers, exists)?.filter(|v| *v > 0);
    let force = force(&uri);
    blocking(move || {
        if ds.dataset.graphql().reset_with(if_version, force)? {
            Ok(StatusCode::NO_CONTENT.into_response())
        } else {
            Err(err(
                StatusCode::NOT_FOUND,
                format!("no GraphQL configuration for /{}", ds.name),
            ))
        }
    })
    .await
}

fn bad(msg: impl Into<String>) -> ApiError {
    err(StatusCode::BAD_REQUEST, msg)
}

/// `GET /$/graphql/{ds}/draft`: a mapping schema drafted from SHACL shapes
/// (`source=shapes`: the guard's, or `shapesGraph`) or from the data
/// (`source=observed`), as SDL, or as JSON with its decisions (`format=json`).
pub(super) async fn draft_schema(
    st: St,
    Path(ds_name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let ds = dataset(&st, &ds_name)?;
    let params = Params::from_query(&uri);
    let json_out = params.get("format") == Some("json")
        || headers
            .get(header::ACCEPT)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|a| a.contains("application/json"));
    let graph = params
        .get("graph")
        .map(|v| sparkles::schema::GraphSelection::parse(v).map_err(|e| bad(format!("graph: {e}"))))
        .transpose()?
        .unwrap_or(sparkles::schema::GraphSelection::Default);
    let support = match params.get("support") {
        None => 1.0,
        Some(v) => v
            .parse::<f64>()
            .ok()
            .filter(|s| *s > 0.0 && *s <= 1.0)
            .ok_or_else(|| bad(format!("support must be a number in (0, 1], not '{v}'")))?,
    };
    let mut classes = Vec::new();
    for c in params.all("class") {
        let c = c.trim();
        let iri = c
            .strip_prefix('<')
            .and_then(|i| i.strip_suffix('>'))
            .unwrap_or(c);
        oxrdf::NamedNode::new(iri).map_err(|e| bad(format!("class: invalid IRI '{iri}': {e}")))?;
        classes.push(iri.to_string());
    }
    let min_instances = match params.get("minInstances") {
        None => 1,
        Some(v) => v.parse::<u64>().map_err(|_| {
            bad(format!(
                "minInstances must be a non-negative integer, not '{v}'"
            ))
        })?,
    };
    let req = sparkles::handles::graphql::DraftRequest {
        source: params.get("source").map(str::to_string),
        shapes_graph: params.get("shapesGraph").map(str::to_string),
        graph,
        support,
        classes,
        min_instances,
        reasoning: params.get("reasoning") == Some("true"),
        timeout: super::timeout_param(&st, &params),
        view: p.view(&ds.name, Endpoint::Info),
        max_entries: st.schema_max_entries,
        // the admitted grant, read on the request's task before the blocking thread
        grant: sparkles_runtime::server_memory::current_grant(),
    };
    blocking(move || {
        let (d, commit) = ds.dataset.graphql().draft(&ds.name, req)?;
        Ok(if json_out {
            let mut j = serde_json::to_value(&d).unwrap_or_default();
            j["dataset"] = ds.name.clone().into();
            j["commit"] = commit.into();
            Json(j).into_response()
        } else {
            ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], d.sdl).into_response()
        })
    })
    .await
}

#[cfg(test)]
mod tests;
