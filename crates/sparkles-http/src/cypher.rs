//! Read-only openCypher (F01): `GET` and `POST /api/v1/datasets/{ds}/cypher` run one query, and
//! `/api/v1/datasets/{ds}/settings/cypher` holds the dataset's settings (`cypher.json`). A query runs with the
//! options `/{ds}/sparql` would build for the caller, so graph views, protections of
//! triples and budgets apply to the names it resolves, its rows and the properties of
//! the nodes it returns.

use super::sparql::{SPARKLES_GRAPH_SCOPE, graph_scope};
use super::{
    AdminBody, ApiError, ApiResult, Params, QueryBody, St, blocking, budgets, cancel_on_drop,
    content_type, dataset, err, format_param, history, negotiate, query_body, query_reasoning,
    read_receipt, truthy, with_commit, with_reasoning, with_timeout,
};
use axum::extract::Path;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde_json::{Map, Value as J, json};
use sparkles_cypher::settings::{check_language, check_namespace};
use sparkles_cypher::{CypherError, Format, Mode, MultiValued, Options, Settings};
use sparkles_runtime::auth::{Endpoint, Principal};
use sparkles_runtime::obs::{Op, RequestReport};
use sparkles_runtime::reasoning::SPARKLES_INFERENCES;
use sparkles_runtime::state::AppState;
use std::sync::Arc;
use std::time::Instant;

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/datasets/{ds}/cypher", get(run).post(run))
        .route(
            "/api/v1/datasets/{ds}/settings/cypher",
            get(get_settings).put(put_settings),
        )
}

/// The request parameters a JSON body may hold beside the query and its parameters.
const MEMBERS: &[&str] = &[
    "at",
    "default-graph-uri",
    "format",
    "languages",
    "max-result-mb",
    "max-rows",
    "max-rows-produced",
    "maxDerived",
    "memory-mb",
    "multi-valued",
    "namespace",
    "nocache",
    "rdfs",
    "reasoning",
    "reasoningProfile",
    "spill-mb",
    "strict",
    "timeout",
];

/// A SPARQL query that names no graph. No part of a Cypher query names one, so the options
/// of the request alone decide which graphs it reads.
const NO_GRAPH: &str = "ASK {}";

fn bad(message: impl Into<String>) -> ApiError {
    err(StatusCode::BAD_REQUEST, message)
}

fn failed(e: CypherError) -> ApiError {
    match e {
        CypherError::Engine(e) => e.into(),
        CypherError::Query(d) => ApiError(
            StatusCode::from_u16(d.code.status()).unwrap_or(StatusCode::BAD_REQUEST),
            d.to_json(),
        ),
    }
}

/// The query of a request and its parameters. The other members of a JSON body and the
/// other fields of a form join `params`.
fn request(
    method: &Method,
    headers: &HeaderMap,
    params: &mut Params,
    body: &[u8],
) -> ApiResult<(String, Map<String, J>)> {
    let mut query = None;
    let mut parameters = None;
    if *method == Method::POST && !body.is_empty() {
        match content_type(headers).as_str() {
            "application/json" => {
                let v: J = serde_json::from_slice(body)
                    .map_err(|e| bad(format!("the body is not JSON: {e}")))?;
                let J::Object(o) = v else {
                    return Err(bad("the body must be a JSON object"));
                };
                for (k, v) in o {
                    match (k.as_str(), v) {
                        ("query" | "statement", J::String(q)) => {
                            if query.replace(q).is_some() {
                                return Err(bad("give one of query and statement"));
                            }
                        }
                        ("query" | "statement", _) => {
                            return Err(bad(format!("{k} must be a string")));
                        }
                        ("parameters", v) => parameters = Some(v),
                        (name, v) if MEMBERS.contains(&name) => member(params, name, v)?,
                        _ => return Err(bad(format!("the body has an unknown member '{k}'"))),
                    }
                }
            }
            "application/x-www-form-urlencoded" => params.extend_form(body),
            ct => {
                return Err(err(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    format!(
                        "send a Cypher query as application/json or application/x-www-form-urlencoded, not '{ct}'"
                    ),
                ));
            }
        }
    }
    let query = query
        .or_else(|| params.get("query").map(str::to_string))
        .or_else(|| params.get("statement").map(str::to_string))
        .filter(|q| !q.trim().is_empty())
        .ok_or_else(|| bad("missing 'query' parameter"))?;
    let parameters = match (parameters, params.get("parameters")) {
        (Some(v), _) => v,
        (None, None | Some("")) => J::Null,
        (None, Some(text)) => {
            serde_json::from_str(text).map_err(|e| bad(format!("parameters is not JSON: {e}")))?
        }
    };
    match parameters {
        J::Null => Ok((query, Map::new())),
        J::Object(o) => Ok((query, o)),
        _ => Err(bad("parameters must be a JSON object")),
    }
}

/// Add a member of a JSON body as the request parameter of its name, an array as one
/// parameter for each element.
fn member(params: &mut Params, name: &str, v: J) -> ApiResult<()> {
    let text = match v {
        J::Null => return Ok(()),
        J::String(s) => s,
        J::Bool(_) | J::Number(_) => v.to_string(),
        J::Array(items) => {
            for item in items {
                if item.is_array() {
                    return Err(bad(format!("{name} must not nest arrays")));
                }
                member(params, name, item)?;
            }
            return Ok(());
        }
        J::Object(_) => return Err(bad(format!("{name} must not be an object"))),
    };
    params.0.push((name.to_string(), text));
    Ok(())
}

/// The result format: the `format` parameter, or the best offer for `Accept`.
fn format(params: &Params, headers: &HeaderMap) -> ApiResult<Format> {
    let refused = || {
        err(
            StatusCode::NOT_ACCEPTABLE,
            "no acceptable result format for a Cypher query",
        )
    };
    if let Some(name) = format_param(params) {
        return Format::from_name(name).ok_or_else(refused);
    }
    let accept: Vec<&str> = headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    if accept.is_empty() {
        return Ok(Format::Json);
    }
    let offers = Format::OFFERS.map(|(media, _)| media);
    negotiate(&accept.join(","), &offers)
        .map(|i| Format::OFFERS[i].1)
        .ok_or_else(refused)
}

/// The parameters of a request that only Cypher has.
fn options(st: &AppState, params: &Params) -> ApiResult<Options> {
    let languages: Vec<String> = params
        .all("languages")
        .iter()
        .flat_map(|v| v.split(','))
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    for l in &languages {
        check_language(l).map_err(|e| bad(format!("languages: {e}")))?;
    }
    let multi_valued = params
        .get("multi-valued")
        .map(|v| {
            MultiValued::parse(v).ok_or_else(|| bad("multi-valued must be 'first' or 'error'"))
        })
        .transpose()?;
    let namespace = params.get("namespace").map(str::to_string);
    if let Some(n) = &namespace {
        check_namespace(n).map_err(bad)?;
    }
    Ok(Options {
        languages: params.has("languages").then_some(languages),
        multi_valued,
        namespace,
        strict: params.get("strict").is_some_and(truthy),
        max_path_length: Some(st.cypher_max_path_length),
        ..Default::default()
    })
}

/// `GET` or `POST /api/v1/datasets/{ds}/cypher`.
async fn run(
    st: St,
    Path(ds_name): Path<String>,
    Extension(p): Extension<Principal>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    QueryBody(body): QueryBody,
) -> ApiResult {
    let began = Instant::now();
    let ds = dataset(&st, &ds_name)?;
    let mut params = Params::from_query(&uri);
    let (query, parameters) = request(&method, &headers, &mut params, &body)?;
    drop(body);
    sparkles_runtime::obs::log_query_text(&query);
    let format = format(&params, &headers)?;
    let mut options = options(&st, &params)?;
    options.prefixes = sparkles_runtime::settings::prefixes::bound(&st, &ds)
        .into_iter()
        .collect();
    let mut qopts =
        super::CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Query);
    query_reasoning(&st, &ds, &params, &mut qopts)?;
    let scope = graph_scope(&ds, &qopts);
    let asked = budgets::Overrides::parse(&params)?;
    asked.apply(&mut qopts);
    let limit = asked.result_limit(st.limits.max_result_bytes);
    let at = history::at_param(&params)?;
    let timeout = qopts.timeout;
    let (cancel, guard) = cancel_on_drop();
    qopts.cancel = Some(cancel);
    let id = headers
        .get(&sparkles_runtime::obs::X_REQUEST_ID)
        .and_then(|h| h.to_str().ok())
        .map(str::to_owned)
        .unwrap_or_else(sparkles_runtime::obs::new_request_id);
    // the inventory of running queries shows the timeout, so it is still one here
    let running = st.running.register(&p, &ds, id, guard, &mut qopts);
    // one deadline for the past state, the names, the query and the shaping of its rows
    if let Some(end) = timeout.and_then(|t| began.checked_add(t)) {
        qopts.deadline = Some(qopts.deadline.map_or(end, |d| d.min(end)));
        qopts.timeout = None;
    }
    let query_id = HeaderValue::from_str(running.id())
        .expect("validated request or server-generated query id");
    let revision = read_receipt::revision(&ds, &qopts);
    options.query = qopts;
    let mut resp = blocking(move || {
        // the past state, the query, its rows and the body share one memory account
        options.query.pin_grant();
        let grant = options.query.grant.clone();
        let (snap, resolved) = match &at {
            None => history::snapshot_for(&ds, None, &options.query)?,
            Some(at) => {
                let replay = sparkles::access::Preparation::for_request(&options.query)?;
                let read = history::snapshot_for_controlled(&ds, Some(at), &replay)?;
                // the snapshot keeps what its replay holds, so the query gets the rest
                options.query.max_memory_bytes = options
                    .query
                    .max_memory_bytes
                    .map(|limit| limit.saturating_sub(replay.used()));
                read
            }
        };
        let trim = || {
            if let Some(grant) = &grant {
                grant.trim_to_used();
            }
        };
        let commit = snap.commit;
        let prepared = ds
            .dataset
            .cypher()
            .prepare_on(snap, &query, &parameters, &options)
            .map_err(failed)?;
        if prepared.mode == Mode::Explain {
            let explained = prepared.explain().map_err(failed)?;
            let bytes = query_body::write(explained.budget().clone(), limit, |buf| {
                explained.write(buf).map(|_| ())
            })
            .map_err(failed)?;
            trim();
            let resp = with_commit(body_of(Format::Json, bytes), &ds, commit);
            return Ok(history::history_headers(resp, resolved.as_ref(), &uri));
        }
        let profile = prepared.mode == Mode::Profile;
        // a SPARQL result format has no place for a plan
        let format = match format {
            Format::Sparql(_) if profile => Format::Json,
            f => f,
        };
        let compile_ms = prepared.compile_ms;
        let mut cursor = match format {
            Format::Json => prepared.open(),
            Format::Sparkles | Format::Sparql(_) => prepared.open_terms(),
        }
        .map_err(failed)?;
        let derived = cursor.reasoning();
        let read = read_receipt::Read {
            ds: &ds,
            query: NO_GRAPH,
            opts: &options.query,
            execution: cursor.reading(),
            commit,
            historical: resolved.as_ref().is_some_and(|r| r.historical),
            applied: derived.as_deref(),
            revision,
        };
        let inferences = read.inferences(read.sources(false), false);
        let (writing, opened_ms) = (Instant::now(), cursor.exec_ms());
        let bytes = query_body::write(cursor.budget().clone(), limit, |buf| {
            cursor
                .write(buf, format, profile, |c| {
                    json!({
                        "commit": commit,
                        "timing": {
                            "compileMs": compile_ms,
                            "execMs": c.exec_ms(),
                            "totalMs": began.elapsed().as_secs_f64() * 1000.0,
                        },
                    })
                })
                .map(|_| ())
        })
        .map_err(failed)?;
        // the rows are read while the body is written
        let pulled_ms = cursor.exec_ms() - opened_ms;
        let serialize_ms = (writing.elapsed().as_secs_f64() * 1000.0 - pulled_ms).max(0.0);
        let stats = cursor.stats();
        drop(cursor);
        trim();
        let mut timing = stats.timing;
        timing.serialize_ms = serialize_ms;
        let report = RequestReport {
            operation: Some(Op::Cypher),
            rows: Some(stats.emitted_rows),
            timing: Some(timing),
            serialize_ms: Some(serialize_ms),
            response_bytes: Some(bytes.len() as u64),
            mem_peak_bytes: Some(stats.mem_peak_bytes),
            rows_produced: Some(stats.rows_produced),
            ..Default::default()
        };
        let resp = with_commit(body_of(format, bytes), &ds, commit);
        let mut resp = with_reasoning(resp, derived.as_deref());
        if let Some(value) = inferences.header() {
            resp.headers_mut().insert(SPARKLES_INFERENCES, value);
        }
        let resp = history::history_headers(resp, resolved.as_ref(), &uri);
        Ok(report.attach(resp))
    })
    .await
    .map_err(|e| with_timeout(e, timeout))?;
    drop(running);
    let h = resp.headers_mut();
    h.insert(SPARKLES_GRAPH_SCOPE, scope);
    h.insert("sparkles-query-id", query_id);
    Ok(resp)
}

fn body_of(format: Format, bytes: axum::body::Bytes) -> Response {
    ([(header::CONTENT_TYPE, format.media_type())], bytes).into_response()
}

fn settings_json(ds: &sparkles_runtime::state::Dataset) -> J {
    serde_json::to_value(&*ds.dataset.cypher().settings()).unwrap_or_default()
}

/// `GET /api/v1/datasets/{ds}/settings/cypher`: the settings in effect.
async fn get_settings(st: St, Path(ds_name): Path<String>) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &ds_name)?;
    Ok(Json(settings_json(&ds)))
}

/// `PUT /api/v1/datasets/{ds}/settings/cypher`: replace the settings. A member the body leaves out takes its
/// default.
async fn put_settings(
    st: St,
    Path(ds_name): Path<String>,
    AdminBody(body): AdminBody,
) -> ApiResult<Json<J>> {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &ds_name)?;
    let settings: Settings =
        serde_json::from_slice(&body).map_err(|e| bad(format!("invalid Cypher settings: {e}")))?;
    let ceiling = st.cypher_max_path_length;
    if settings.max_path_length.is_some_and(|n| n > ceiling) {
        return Err(bad(format!(
            "maxPathLength cannot exceed the server's --cypher-max-path-length, {ceiling}"
        )));
    }
    blocking(move || {
        ds.dataset.cypher().set_settings(settings)?;
        tracing::info!(target: "sparkles::http::cypher", "/{}: Cypher settings replaced", ds.name);
        Ok(Json(settings_json(&ds)))
    })
    .await
}

#[cfg(test)]
mod tests;
