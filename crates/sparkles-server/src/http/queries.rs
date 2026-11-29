//! Stored, parameterized queries and updates (C16): `/$/queries/{ds}[/{name}[/versions]]`
//! manages them and `/{ds}/queries/{name}` runs one. A run's parameter values are checked
//! against their types and bound to the query's variables as initial bindings, then the
//! query runs exactly as one sent to `/{ds}/sparql` with the caller's budgets and view.
//! Stored updates run through the write path with the same guards, branch selection, audit
//! and dry-run support as `/{ds}/update`. Private definitions are visible only to their
//! owner and to admins, and never leak existence or metadata to other callers.

use super::{AdminBody, ApiError, ApiResult, Params, St, blocking, content_type, dataset, err};
use crate::auth::{Endpoint, Level, Principal};
use crate::ratelimit::StoredRun;
use crate::state::{AppState, Dataset};
use axum::Extension;
use axum::Json;
use axum::body::Bytes;
use axum::extract::Path;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value as J, json};
use sparkles::stored::{Change, DefKind, Definition, RESERVED, RESERVED_UPDATE, Stored};
use std::collections::BTreeMap;
use std::sync::Arc;

/// The version of the stored query a run used.
pub const SPARKLES_QUERY_VERSION: &str = "sparkles-query-version";

/// The owner whose private query a run names. Only an admin names another owner, and
/// the management routes take `?owner=` instead.
pub const SPARKLES_QUERY_OWNER: &str = "sparkles-query-owner";

fn not_found(ds: &str, name: &str) -> ApiError {
    err(
        StatusCode::NOT_FOUND,
        format!("no stored query '{name}' in /{ds}"),
    )
}

fn etag(v: u64) -> HeaderValue {
    HeaderValue::from_str(&format!("\"v{v}\"")).unwrap_or(HeaderValue::from_static("\"v0\""))
}

/// The owner a management request names with `?owner=`.
fn owner_param(params: &Params) -> Option<String> {
    params
        .get("owner")
        .map(str::trim)
        .filter(|o| !o.is_empty())
        .map(str::to_string)
}

/// A stored version as JSON: the definition's fields, its name, kind and version.
pub(crate) fn stored_json(ds: &Dataset, name: &str, s: &Stored) -> J {
    let mut j = serde_json::to_value(&s.definition).unwrap_or_default();
    if let Some(o) = j.as_object_mut() {
        o.insert("name".into(), name.into());
        o.insert("dataset".into(), ds.name.clone().into());
        if let Ok(kind) = s.definition.check() {
            o.insert("kind".into(), json!(kind));
        }
        o.insert("mcp".into(), s.definition.mcp.into());
        o.insert(
            "version".into(),
            serde_json::to_value(&s.version).unwrap_or_default(),
        );
    }
    j
}

/// `GET /$/queries/{ds}`: list stored queries visible to the caller.
pub(super) async fn list(
    st: St,
    Path(ds_name): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &ds_name)?;
    let queries: Vec<J> = ds
        .dataset
        .queries()
        .list_visible(p.viewer(&ds.name, None))
        .into_iter()
        .map(|(name, s)| {
            let mut j = stored_json(&ds, &name, &s);
            if let Some(o) = j.as_object_mut() {
                o.remove("query");
                o.remove("dataset");
            }
            j
        })
        .collect();
    let mut out = json!({ "dataset": ds.name, "queries": queries });
    if let Some(e) = ds.dataset.queries().error() {
        out["warning"] = e.into();
    }
    Ok(Json(out))
}

/// The version in the URI of a stored run and the owner its `Sparkles-Query-Owner` header
/// names, which the auth layer resolves at admission as the run does. A version that
/// does not parse is left to the run to refuse.
pub(crate) fn run_target(uri: &Uri, headers: &HeaderMap) -> (Option<u64>, Option<String>) {
    let version = version_param(&Params::from_query(uri)).ok().flatten();
    (version, owner_header(headers))
}

/// The owner a `Sparkles-Query-Owner` header names, trimmed, or `None` when it is absent
/// or blank.
fn owner_header(headers: &HeaderMap) -> Option<String> {
    headers
        .get(SPARKLES_QUERY_OWNER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|o| !o.is_empty())
        .map(str::to_string)
}

/// The body of a stored run, read under the body limit of the kind it was admitted as:
/// `--max-update-body-mb` for a stored update and `--max-query-body-mb` otherwise. It
/// carries the admitted kind, which the run checks against the definition it resolves.
pub(super) struct StoredRunBody(Bytes, Option<StoredRun>);

impl axum::extract::FromRequest<Arc<AppState>> for StoredRunBody {
    type Rejection = ApiError;

    async fn from_request(req: axum::extract::Request, st: &Arc<AppState>) -> ApiResult<Self> {
        let admitted = req.extensions().get::<StoredRun>().copied();
        let (limit, flag) = if admitted.is_some_and(|a| a.writes) {
            (st.limits.max_update_body_bytes, "--max-update-body-mb")
        } else {
            (st.limits.max_query_body_bytes, "--max-query-body-mb")
        };
        super::read_body(req.into_body(), limit, flag)
            .await
            .map(|b| StoredRunBody(b, admitted))
    }
}

fn version_param(params: &Params) -> ApiResult<Option<u64>> {
    params
        .get("version")
        .map(|v| {
            v.trim_start_matches('v')
                .parse::<u64>()
                .map_err(|_| err(StatusCode::BAD_REQUEST, "version must be a version number"))
        })
        .transpose()
}

/// `GET /$/queries/{ds}/{name}`: get a stored query visible to the caller.
pub(super) async fn get_query(
    st: St,
    Path((ds_name, name)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    uri: Uri,
) -> ApiResult {
    let ds = dataset(&st, &ds_name)?;
    let params = Params::from_query(&uri);
    let version = version_param(&params)?;
    let owner = owner_param(&params);
    // one lookup resolves the name for the caller and checks the version's visibility
    let s = ds
        .dataset
        .queries()
        .get_visible(&name, version, p.viewer(&ds.name, owner.as_deref()))
        .ok_or_else(|| not_found(&ds.name, &name))?;
    let mut r = Json(stored_json(&ds, &name, &s)).into_response();
    r.headers_mut()
        .insert(header::ETAG, etag(s.version.version));
    Ok(r)
}

/// `GET /$/queries/{ds}/{name}/versions`: versions of a visible query.
pub(super) async fn versions(
    st: St,
    Path((ds_name, name)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    uri: Uri,
) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &ds_name)?;
    let owner = owner_param(&Params::from_query(&uri));
    // only the versions the caller may see: a published query keeps its private past
    // from other readers
    let v = ds
        .dataset
        .queries()
        .versions_visible(&name, p.viewer(&ds.name, owner.as_deref()))
        .ok_or_else(|| not_found(&ds.name, &name))?;
    Ok(Json(
        json!({ "dataset": ds.name, "name": name, "versions": v }),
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
                "the stored query does not exist",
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

/// `PUT /$/queries/{ds}/{name}`: the JSON definition, with an optional `message`.
pub(super) async fn put_query(
    st: St,
    Path((ds_name, name)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
    AdminBody(body): AdminBody,
) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &ds_name)?;
    let mut j: J = serde_json::from_slice(&body)
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")))?;
    let Some(o) = j.as_object_mut() else {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "the body must be a JSON object",
        ));
    };
    let mut message = match o.remove("message") {
        None | Some(J::Null) => None,
        Some(J::String(m)) => Some(m),
        Some(_) => return Err(err(StatusCode::BAD_REQUEST, "message must be a string")),
    };
    // Strip fields a GET answer carries that are not part of the definition, so a GET
    // answer can be sent back as a PUT. The answer's `kind` is the SPARQL form
    // ("SELECT" or "UPDATE"), which maps to the definition's ("query" or "update").
    for k in ["name", "dataset", "version"] {
        o.remove(k);
    }
    if let Some(kind) = o.get_mut("kind") {
        *kind = match kind.as_str() {
            Some("query" | "SELECT" | "ASK" | "CONSTRUCT" | "DESCRIBE") => "query".into(),
            Some("update" | "UPDATE") => "update".into(),
            _ => {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    "kind must be \"query\" or \"update\"",
                ));
            }
        };
    }
    // the catalog sets the owner from the caller, never from the body
    o.remove("owner");
    let def: Definition = serde_json::from_value(j)
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid definition: {e}")))?;
    if def.visibility == sparkles::stored::Visibility::Private && p.identity().is_none() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "a private definition requires an authenticated principal",
        ));
    }
    if let Some(m) =
        super::commit_message_header(&headers).map_err(|e| err(StatusCode::BAD_REQUEST, e))?
        && message.is_none()
    {
        message = Some(m.to_string());
    }
    if let Some(m) = &message
        && (m.len() > 1024 || m.chars().any(char::is_control))
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "message must be at most 1024 bytes without control characters",
        ));
    }
    let owner = owner_param(&Params::from_query(&uri));
    let if_version = precondition(
        &headers,
        ds.dataset
            .queries()
            .get_visible(&name, None, p.viewer(&ds.name, owner.as_deref()))
            .is_some(),
    )?;
    let author = (!p.name.is_empty()).then(|| p.name.to_string());
    blocking(move || {
        let change = Change {
            author,
            message: message
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty()),
            dataset_commit: Some(ds.store.snapshot().commit),
            if_version,
        };
        let saved = ds.dataset.queries().put_as(
            &name,
            def,
            change,
            p.viewer(&ds.name, owner.as_deref()),
        )?;
        let status = if saved.created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        };
        let mut body = stored_json(&ds, &name, &saved.stored);
        body["changed"] = saved.changed.into();
        let mut r = (status, Json(body)).into_response();
        r.headers_mut()
            .insert(header::ETAG, etag(saved.stored.version.version));
        Ok(r)
    })
    .await
}

/// `DELETE /$/queries/{ds}/{name}`
pub(super) async fn delete_query(
    st: St,
    Path((ds_name, name)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &ds_name)?;
    let owner = owner_param(&Params::from_query(&uri));
    let exists = ds
        .dataset
        .queries()
        .get_visible(&name, None, p.viewer(&ds.name, owner.as_deref()))
        .is_some();
    let if_version = precondition(&headers, exists)?.filter(|v| *v > 0);
    blocking(move || {
        if ds.dataset.queries().delete_as(
            &name,
            if_version,
            p.viewer(&ds.name, owner.as_deref()),
        )? {
            Ok(StatusCode::NO_CONTENT.into_response())
        } else {
            Err(not_found(&ds.name, &name))
        }
    })
    .await
}

/// Whether `name` is a request parameter of a run rather than a parameter value:
/// [`RESERVED`] for a query, and [`RESERVED_UPDATE`] as well for an update.
fn reserved(name: &str, is_update: bool) -> bool {
    RESERVED.contains(&name) || (is_update && RESERVED_UPDATE.contains(&name))
}

/// The parameter values of a run: the query string, a form body or a JSON object body,
/// without the request parameters. `$name` is the same as `name`. Repeated query-string
/// or form names are collected into JSON arrays (for list parameters). A name given in
/// both the query string and the JSON body is an error, and so is a request parameter in
/// the JSON body, which would otherwise be dropped without effect.
fn values(
    params: &Params,
    json_body: Option<J>,
    is_update: bool,
) -> ApiResult<BTreeMap<String, J>> {
    let mut out: BTreeMap<String, J> = BTreeMap::new();
    for (k, v) in &params.0 {
        let k = k.strip_prefix('$').unwrap_or(k.as_str());
        if reserved(k, is_update) {
            continue;
        }
        match out.entry(k.to_string()) {
            std::collections::btree_map::Entry::Vacant(e) => {
                e.insert(J::String(v.clone()));
            }
            std::collections::btree_map::Entry::Occupied(mut e) => match e.get_mut() {
                J::Array(arr) => arr.push(J::String(v.clone())),
                existing => {
                    let prev = existing.take();
                    *existing = J::Array(vec![prev, J::String(v.clone())]);
                }
            },
        }
    }
    if let Some(body) = json_body {
        let J::Object(o) = body else {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "a JSON body must be an object of parameter values",
            ));
        };
        for (k, v) in o {
            let k = k.strip_prefix('$').unwrap_or(&k).to_string();
            if reserved(&k, is_update) {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "'{k}' is a request parameter: give it in the query string, not in the JSON body"
                    ),
                ));
            }
            if out.contains_key(&k) {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!("parameter '{k}' is given in both the query string and the JSON body"),
                ));
            }
            out.insert(k, v);
        }
    }
    Ok(out)
}

/// The `ifHead` and `message` request parameters of a stored update's run.
fn update_controls(params: &Params) -> ApiResult<(Option<u64>, Option<std::sync::Arc<str>>)> {
    let if_head = params
        .get("ifHead")
        .map(|v| {
            v.trim()
                .parse::<u64>()
                .map_err(|_| err(StatusCode::BAD_REQUEST, "ifHead must be a commit number"))
        })
        .transpose()?;
    let message = match params.get("message") {
        Some(m) => sparkles::annotations::validate_message(m)
            .map_err(|e| err(StatusCode::BAD_REQUEST, format!("message: {e}")))?,
        None => None,
    };
    Ok((if_head, message))
}

/// `ifHead`: the write goes ahead only while commit `expected` is the dataset's head,
/// checked with the writer lock held.
fn head_precondition(expected: u64) -> sparkles::guard::Precondition {
    sparkles::guard::Precondition::new(move |head: &sparkles::store::Snapshot| {
        if head.commit == expected {
            Ok(())
        } else {
            Err(sparkles::Error::PreconditionFailed(format!(
                "ifHead: the head of the dataset is commit {}, not {expected}",
                head.commit
            )))
        }
    })
}

/// `GET` or `POST /{ds}/queries/{name}`: run a stored query or update.
pub(super) async fn run(
    st: St,
    Path((ds_name, name)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    StoredRunBody(body, admitted): StoredRunBody,
) -> ApiResult {
    let ds = dataset(&st, &ds_name)?;
    let mut params = Params::from_query(&uri);
    let mut json_body = None;
    if method == Method::POST && !body.is_empty() {
        match content_type(&headers).as_str() {
            "application/x-www-form-urlencoded" => params.extend_form(&body),
            "application/json" => {
                json_body = Some(serde_json::from_slice(&body).map_err(|e| {
                    err(StatusCode::BAD_REQUEST, format!("invalid JSON body: {e}"))
                })?);
            }
            ct => {
                return Err(err(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    format!(
                        "send parameters as application/x-www-form-urlencoded or application/json, not {ct}"
                    ),
                ));
            }
        }
    }
    let version = version_param(&params)?;
    let owner = owner_header(&headers);
    let queries = ds.dataset.queries();
    // one lookup resolves the name for the caller and checks the requested version's own
    // visibility, and the run binds exactly that version
    let stored = queries
        .get_visible(&name, version, p.viewer(&ds.name, owner.as_deref()))
        .ok_or_else(|| not_found(&ds.name, &name))?;
    let v = stored.version.version;
    let writes = stored.definition.kind == DefKind::Update;
    // the run was admitted and charged as the kind the auth layer resolved from the URI;
    // a body `version` of the other kind, or a redefinition while the request waited,
    // would run under the wrong class
    if let Some(a) = admitted
        && a.writes != writes
    {
        let (was, is) = if writes {
            ("query", "update")
        } else {
            ("update", "query")
        };
        return Err(err(
            StatusCode::CONFLICT,
            format!(
                "version {v} of the stored query '{name}' is a stored {is}, and the request was admitted as a stored {was}; name the version in the URI"
            ),
        ));
    }

    if writes {
        if method != Method::POST {
            return Err(err(
                StatusCode::METHOD_NOT_ALLOWED,
                "a stored update can only be run with POST",
            ));
        }
        // write through the update endpoint, as `/{ds}/update` needs
        if !p.can(&ds.name, Level::Write) || !p.can_at(&ds.name, Endpoint::Update, Level::Write) {
            return Err(err(
                StatusCode::FORBIDDEN,
                format!(
                    "write access to the update endpoint of /{} required",
                    ds.name
                ),
            ));
        }
        if st.read_only {
            return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
        }
        super::history::reject_at(&params)?;
        let given = values(&params, json_body, true)?;
        let bindings = queries.bind_stored(&stored, &given)?;
        let (if_head, message) = update_controls(&params)?;
        let r = super::execute_update(
            st.0.clone(),
            ds,
            p,
            params,
            headers,
            stored.definition.query,
            move |opts| {
                opts.initial_bindings = bindings.initial;
                opts.list_bindings = bindings.lists;
                if let Some(h) = if_head {
                    opts.write.precondition = Some(head_precondition(h));
                }
                if message.is_some() {
                    opts.write.message = message;
                }
                Ok(())
            },
        )
        .await?;
        let mut r = r;
        if let Ok(h) = HeaderValue::from_str(&v.to_string()) {
            r.headers_mut().insert(SPARKLES_QUERY_VERSION, h);
        }
        return Ok(r);
    }

    // the route admits any reader of the dataset: a query needs the query endpoint
    if !p.can_at(&ds.name, Endpoint::Query, Level::Read) {
        return Err(err(
            StatusCode::FORBIDDEN,
            format!("read access to the query endpoint of /{} required", ds.name),
        ));
    }
    let given = values(&params, json_body, false)?;
    let bindings = queries.bind_stored(&stored, &given)?;
    // the definition's result format, unless the request names one
    let accept = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("*/*")
        .trim();
    if let Some(f) = &stored.definition.results
        && !params.has("format")
        && (accept.is_empty() || accept == "*/*")
    {
        params.0.push(("format".into(), f.clone()));
    }
    crate::obs::log_query_text(&stored.definition.query);
    let r: Response = super::run_query(
        st.0.clone(),
        ds,
        p,
        uri,
        headers,
        params,
        stored.definition.query,
        bindings,
    )
    .await?;
    let mut r = r;
    if let Ok(h) = HeaderValue::from_str(&v.to_string()) {
        r.headers_mut().insert(SPARKLES_QUERY_VERSION, h);
    }
    Ok(r)
}

#[cfg(test)]
mod tests;
