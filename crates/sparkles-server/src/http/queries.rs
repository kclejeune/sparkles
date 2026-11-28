//! Stored, parameterized queries and updates (C16): `/$/queries/{ds}[/{name}[/versions]]`
//! manages them and `/{ds}/queries/{name}` runs one. A run's parameter values are checked
//! against their types and bound to the query's variables as initial bindings, then the
//! query runs exactly as one sent to `/{ds}/sparql` with the caller's budgets and view.
//! Stored updates run through the write path with the same guards, branch selection, audit
//! and dry-run support as `/{ds}/update`. Private definitions are visible only to their
//! owner and to admins, and never leak existence or metadata to other callers.

use super::{
    AdminBody, ApiError, ApiResult, Params, QueryBody, St, blocking, content_type, dataset, err,
};
use crate::auth::{Level, Principal};
use crate::state::Dataset;
use axum::Extension;
use axum::Json;
use axum::extract::Path;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value as J, json};
use sparkles::stored::{Change, Definition, RESERVED, RESERVED_UPDATE, Stored};
use std::collections::BTreeMap;

/// The version of the stored query a run used.
pub const SPARKLES_QUERY_VERSION: &str = "sparkles-query-version";

fn not_found(ds: &str, name: &str) -> ApiError {
    err(
        StatusCode::NOT_FOUND,
        format!("no stored query '{name}' in /{ds}"),
    )
}

fn etag(v: u64) -> HeaderValue {
    HeaderValue::from_str(&format!("\"v{v}\"")).unwrap_or(HeaderValue::from_static("\"v0\""))
}

/// The caller's viewer name and admin status for visibility filtering.
fn viewer_info(p: &Principal, ds_name: &str) -> (Option<String>, bool) {
    let viewer = (!p.name.is_empty()).then(|| p.name.to_string());
    let is_admin = p.can(ds_name, Level::Admin);
    (viewer, is_admin)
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
    let (viewer, is_admin) = viewer_info(&p, &ds.name);
    let queries: Vec<J> = ds
        .dataset
        .queries()
        .list_visible(viewer.as_deref(), is_admin)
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
    let (viewer, is_admin) = viewer_info(&p, &ds.name);
    let version = version_param(&Params::from_query(&uri))?;
    // gate on current visibility, then select the requested version
    let current = ds
        .dataset
        .queries()
        .get_visible(&name, None, viewer.as_deref(), is_admin)
        .ok_or_else(|| not_found(&ds.name, &name))?;
    let s = match version {
        Some(_) => ds
            .dataset
            .queries()
            .get(&name, version)
            .ok_or_else(|| not_found(&ds.name, &name))?,
        None => current,
    };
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
) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &ds_name)?;
    let (viewer, is_admin) = viewer_info(&p, &ds.name);
    // gate on current visibility
    ds.dataset
        .queries()
        .get_visible(&name, None, viewer.as_deref(), is_admin)
        .ok_or_else(|| not_found(&ds.name, &name))?;
    let v = ds
        .dataset
        .queries()
        .versions(&name)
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
    // answer can be sent back as a PUT. `kind` in the GET answer is the SPARQL form
    // ("SELECT", "UPDATE"), while in the definition it is `DefKind` ("query", "update").
    // Normalize before stripping: "query"/"update" (the definition form) are kept,
    // but the SPARQL-form names and unrecognized values are removed so deserialization
    // succeeds.
    for k in ["name", "dataset", "version"] {
        o.remove(k);
    }
    if let Some(kind_val) = o.get("kind")
        && !matches!(kind_val.as_str(), Some("query" | "update"))
    {
        o.remove("kind");
    }
    // owner is always set by the server, never taken from the body
    o.remove("owner");
    let mut def: Definition = serde_json::from_value(j)
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid definition: {e}")))?;
    // set the owner from the authenticated principal
    if def.visibility == sparkles::stored::Visibility::Private {
        let owner_name = if !p.name.is_empty() {
            p.name.to_string()
        } else {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "a private definition requires an authenticated principal",
            ));
        };
        def.owner = Some(owner_name);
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
    let (viewer, is_admin) = viewer_info(&p, &ds.name);
    let if_version = precondition(
        &headers,
        ds.dataset
            .queries()
            .get_visible(&name, None, viewer.as_deref(), is_admin)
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
        let viewer_ref = viewer.as_deref();
        let saved = ds
            .dataset
            .queries()
            .put_as(&name, def, change, viewer_ref, is_admin)?;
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
    headers: HeaderMap,
) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &ds_name)?;
    let (viewer, is_admin) = viewer_info(&p, &ds.name);
    let exists = ds
        .dataset
        .queries()
        .get_visible(&name, None, viewer.as_deref(), is_admin)
        .is_some();
    let if_version = precondition(&headers, exists)?.filter(|v| *v > 0);
    blocking(move || {
        let viewer_ref = viewer.as_deref();
        if ds
            .dataset
            .queries()
            .delete_as(&name, if_version, viewer_ref, is_admin)?
        {
            Ok(StatusCode::NO_CONTENT.into_response())
        } else {
            Err(not_found(&ds.name, &name))
        }
    })
    .await
}

/// Names reserved by the request path itself, which no parameter may shadow. This is
/// `RESERVED` for queries, plus the write-path names (`dryRun`, `message`, `ifHead`,
/// `branch`, `validate`, `validationLimit`) for updates.
fn all_reserved(is_update: bool) -> &'static [&'static str] {
    if is_update {
        // a static slice that includes both RESERVED and the update-specific names
        static UPDATE_RESERVED: std::sync::LazyLock<Vec<&'static str>> =
            std::sync::LazyLock::new(|| {
                let mut v: Vec<&str> = RESERVED.to_vec();
                v.extend_from_slice(RESERVED_UPDATE);
                v.extend_from_slice(&["validate", "validationLimit"]);
                v
            });
        &UPDATE_RESERVED
    } else {
        RESERVED
    }
}

/// The parameter values of a run: the query string, a form body or a JSON object body,
/// without the reserved request parameters. `$name` is the same as `name`. Repeated
/// query-string names are collected into JSON arrays (for list parameters), while a
/// duplicate between query-string and JSON body is an error.
fn values(
    params: &Params,
    json_body: Option<J>,
    is_update: bool,
) -> ApiResult<BTreeMap<String, J>> {
    let reserved = all_reserved(is_update);
    let mut out: BTreeMap<String, J> = BTreeMap::new();
    // collect from the query string / form, aggregating repeated keys into arrays
    for (k, v) in &params.0 {
        let k = k.strip_prefix('$').unwrap_or(k.as_str());
        if reserved.contains(&k) {
            continue;
        }
        let entry = out.entry(k.to_string());
        match entry {
            std::collections::btree_map::Entry::Vacant(e) => {
                e.insert(J::String(v.clone()));
            }
            std::collections::btree_map::Entry::Occupied(mut e) => {
                let existing = e.get_mut();
                match existing {
                    J::Array(arr) => arr.push(J::String(v.clone())),
                    _ => {
                        let prev = existing.clone();
                        *existing = J::Array(vec![prev, J::String(v.clone())]);
                    }
                }
            }
        }
    }
    // merge from JSON body; a name from both query-string and JSON body is an error
    if let Some(body) = json_body {
        let J::Object(o) = body else {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "a JSON body must be an object of parameter values",
            ));
        };
        for (k, v) in o {
            let k_stripped = k.strip_prefix('$').unwrap_or(&k);
            if reserved.contains(&k_stripped) {
                continue;
            }
            if out.contains_key(k_stripped) {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "parameter '{k_stripped}' is given in both the query string and the JSON body"
                    ),
                ));
            }
            out.insert(k_stripped.to_string(), v);
        }
    }
    Ok(out)
}

/// `GET` or `POST /{ds}/queries/{name}`: run a stored query or update.
pub(super) async fn run(
    st: St,
    Path((ds_name, name)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    QueryBody(body): QueryBody,
) -> ApiResult {
    use sparkles::stored::DefKind;
    let ds = dataset(&st, &ds_name)?;
    let (viewer, is_admin) = viewer_info(&p, &ds.name);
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
    let queries = ds.dataset.queries();
    // visibility gate: use the current version's visibility, then select the requested
    // version. A private query that becomes dataset-visible at version N still allows
    // ?version=N-1, since the owner can see all versions of their own query.
    let stored_current = queries
        .get_visible(&name, None, viewer.as_deref(), is_admin)
        .ok_or_else(|| not_found(&ds.name, &name))?;
    let _ = stored_current;
    let is_update = queries
        .get(&name, version)
        .is_some_and(|s| s.definition.kind == DefKind::Update);
    let given = values(&params, json_body, is_update)?;
    let (stored, bindings) = queries.bind(&name, version, &given)?;
    let v = stored.version.version;

    if stored.definition.kind == DefKind::Update {
        if method != Method::POST {
            return Err(err(
                StatusCode::METHOD_NOT_ALLOWED,
                "a stored update can only be run with POST",
            ));
        }
        if st.read_only {
            return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
        }
        // the caller needs update-level access
        if !p.can_at(&ds.name, crate::auth::Endpoint::Update, Level::Read) {
            return Err(err(
                StatusCode::FORBIDDEN,
                "the caller does not have update access on this dataset",
            ));
        }
        crate::obs::log_query_text(&stored.definition.query);
        let mut opts = super::CallerContext::for_caller(&st, &ds, &p)
            .options(&params, crate::auth::Endpoint::Update);
        opts.initial_bindings = bindings.initial;
        opts.list_bindings = bindings.lists;
        let mut wopts = super::validation::write_options(&st, &params, &headers, opts.timeout)?;
        wopts.graphs = opts.graphs.clone();
        wopts.author = super::author(&p);
        let (cancel, _cancel_on_drop) = super::cancel_on_drop();
        opts.cancel = Some(cancel.clone());
        wopts.cancel = Some(cancel);
        opts.write = wopts;
        let query_text = stored.definition.query.clone();
        let wanted = super::receipt_wanted(&params, &headers);
        let restricted = opts.graphs.is_some();
        let dry = opts
            .write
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
                    &opts.write,
                )
            })
            .transpose()?;
        let r = super::blocking(move || {
            let stats = ds.dataset.update_with(&query_text, &opts);
            match (stats, dry) {
                (Err(sparkles::Error::DryRun(preview)), Some(d)) => Ok(d.respond(&ds, &preview)),
                (r, _) => r
                    .map_err(|e| super::write_error(e, restricted))
                    .map(|stats| super::update_response(&ds, stats, wanted, restricted)),
            }
        })
        .await?;
        let mut r = r;
        if let Ok(h) = HeaderValue::from_str(&v.to_string()) {
            r.headers_mut().insert(SPARKLES_QUERY_VERSION, h);
        }
        return Ok(r);
    }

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
