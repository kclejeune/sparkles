//! Stored, parameterized queries and updates (C16): `/$/queries/{ds}[/{name}[/versions]]`
//! manages them and `/{ds}/queries/{name}` runs one. A run's parameter values are checked
//! against their types and bound to the query's variables as initial bindings, then the
//! query runs exactly as one sent to `/{ds}/sparql` with the caller's budgets and view.
//! Stored updates run through the write path with the same guards, branch selection, audit
//! and dry-run support as `/{ds}/update`. Private definitions are visible only to their
//! owner and to admins, and never leak existence or metadata to other callers.

use super::{AdminBody, ApiError, ApiResult, Params, St, blocking, content_type, dataset, err};
use axum::Extension;
use axum::Json;
use axum::body::Bytes;
use axum::extract::Path;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value as J, json};
use sparkles::stored::{
    Change, DefKind, Definition, RESERVED, RESERVED_GRAPHQL, RESERVED_UPDATE, Stored,
};
use sparkles_runtime::auth::{Endpoint, Level, Principal};
use sparkles_runtime::ratelimit::StoredRun;
use sparkles_runtime::state::{AppState, Dataset};
use std::collections::BTreeMap;
use std::sync::Arc;

mod metric;

pub use sparkles_runtime::http::queries_ctx::{
    SPARKLES_QUERY_OWNER, SPARKLES_QUERY_VERSION, StoredUpdateAudit, owner_header, resolve_run,
    run_target, version_param,
};

/// Version numbers restart when a definition is deleted and recreated.
pub(super) const SPARKLES_QUERY_DIGEST: &str = "sparkles-query-digest";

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

/// The metadata of a version as JSON. The account behind the author stays on the server,
/// since `author` is all that a reader of the dataset may learn about the caller.
fn version_json(v: &sparkles::stored::Version) -> J {
    let mut j = serde_json::to_value(v).unwrap_or_default();
    if let Some(o) = j.as_object_mut() {
        o.remove("authorIdentity");
    }
    j
}

/// A stored version as JSON: the definition's fields, its name, kind and version. The
/// kind is the SPARQL form, which a GraphQL definition does not have.
pub fn stored_json(ds: &Dataset, name: &str, s: &Stored) -> J {
    let mut j = serde_json::to_value(&s.definition).unwrap_or_default();
    if let Some(o) = j.as_object_mut() {
        o.insert("name".into(), name.into());
        o.insert("dataset".into(), ds.name.clone().into());
        if s.definition.is_graphql() {
            o.remove("kind");
        } else if let Ok(kind) = s.definition.check() {
            o.insert("kind".into(), json!(kind));
        }
        o.insert("mcp".into(), s.definition.mcp.into());
        o.insert("version".into(), version_json(&s.version));
    }
    j
}

/// `GET /$/queries/{ds}`: list stored queries visible to the caller. GraphQL definitions
/// are listed apart, so that a client of `queries` finds SPARQL there only.
pub(super) async fn list(
    st: St,
    Path(ds_name): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &ds_name)?;
    let (graphql, queries): (Vec<J>, Vec<J>) = ds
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
        .partition(|j| j["language"] == "graphql");
    let mut out = json!({ "dataset": ds.name, "queries": queries });
    if !graphql.is_empty() {
        out["graphql"] = graphql.into();
    }
    if let Some(e) = ds.dataset.queries().error() {
        out["warning"] = e.into();
    }
    Ok(Json(out))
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
        .ok_or_else(|| not_found(&ds.name, &name))?
        .iter()
        .map(version_json)
        .collect::<Vec<_>>();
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
    let message = message
        .as_deref()
        .map(sparkles::annotations::validate_user_message)
        .transpose()?
        .flatten()
        .map(|m| m.to_string());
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
            message,
            dataset_commit: Some(ds.store.snapshot().commit),
            if_version,
        };
        let saved = ds.dataset.queries().put_by(
            &name,
            def,
            change,
            p.viewer(&ds.name, owner.as_deref()),
            p.account(),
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
/// [`RESERVED`] for a query, and `also` for the other definitions ([`RESERVED_UPDATE`] or
/// [`RESERVED_GRAPHQL`]).
fn reserved(name: &str, also: &[&str]) -> bool {
    RESERVED.contains(&name) || also.contains(&name)
}

/// The parameter values of a run: the query string, a form body or a JSON object body,
/// without the request parameters. `$name` is the same as `name`. Repeated query-string
/// or form names are collected into JSON arrays (for list parameters). A name given in
/// both the query string and the JSON body is an error, and so is a request parameter in
/// the JSON body, which would otherwise be dropped without effect.
fn values(params: &Params, json_body: Option<J>, also: &[&str]) -> ApiResult<BTreeMap<String, J>> {
    let mut out: BTreeMap<String, J> = BTreeMap::new();
    for (k, v) in &params.0 {
        let k = k.strip_prefix('$').unwrap_or(k.as_str());
        if reserved(k, also) {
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
            if reserved(&k, also) {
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

/// The request parameters of a stored update's run that are not the write path's own.
struct UpdateControls {
    /// the head commit the write expects
    if_head: Option<u64>,
    /// the version of the definition the caller expects
    if_version: Option<u64>,
    /// the digest of the definition the caller expects
    if_digest: Option<String>,
    message: Option<Arc<str>>,
}

/// The `ifHead`, `ifVersion`, `ifDigest` and `message` request parameters of a stored
/// update's run.
fn update_controls(params: &Params) -> ApiResult<UpdateControls> {
    let number = |name: &str, what: &str| {
        params
            .get(name)
            .map(|v| {
                v.trim().parse::<u64>().map_err(|_| {
                    err(
                        StatusCode::BAD_REQUEST,
                        format!("{name} must be a {what} number"),
                    )
                })
            })
            .transpose()
    };
    let message = match params.get("message") {
        Some(m) => sparkles::annotations::validate_message(m)
            .map_err(|e| err(StatusCode::BAD_REQUEST, format!("message: {e}")))?,
        None => None,
    };
    Ok(UpdateControls {
        if_head: number("ifHead", "commit")?,
        if_version: number("ifVersion", "version")?,
        if_digest: params.get("ifDigest").map(|d| d.trim().to_string()),
        message,
    })
}

/// The answer to a run that the policy of its definition refuses before it starts.
fn governance_error(e: sparkles::Error) -> ApiError {
    if let sparkles::Error::Conflict(m) = &e
        && let Some(m) = m.strip_prefix(sparkles::stored_update::REVIEW_REQUIRED)
    {
        return super::err_code(StatusCode::CONFLICT, "review-required", m);
    }
    e.into()
}

/// `ifHead`: the write goes ahead only while commit `expected` is the dataset's head,
/// checked with the writer lock held after the condition `earlier`.
fn head_precondition(
    expected: u64,
    earlier: Option<sparkles::guard::Precondition>,
) -> sparkles::guard::Precondition {
    sparkles::guard::Precondition::new(move |head: &sparkles::store::Snapshot| {
        if let Some(p) = &earlier {
            p.check(head)?;
        }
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
    let mut stored = resolve_run(&st, &ds, &p, &name, version, owner.as_deref())
        .ok_or_else(|| not_found(&ds.name, &name))?;
    // a run that names no version of a metric uses its newest approved one
    if stored.definition.metric.is_some() && version.is_none() {
        stored = queries.approved_metric(&name, p.viewer(&ds.name, owner.as_deref()))?;
    }
    let writes = stored.definition.kind == DefKind::Update;
    let admissible = check_admitted(&headers, &name, &stored, admitted);
    if writes && method == Method::POST {
        // a request whose dry-run flag does not parse asked for no preview
        let preview = matches!(super::dry_run::parse(&st, &params, &headers), Ok(Some(_)));
        let record =
            StoredUpdateAudit::open(&p, &ds.name, &ds.branch_name(), &name, &stored, preview);
        let ran = match admissible {
            Ok(()) => run_update(&st, &ds, &p, params, headers, json_body, &name, &stored).await,
            Err(e) => Err(e),
        };
        if let Some(record) = record {
            match &ran {
                Ok(r) => record.completed(
                    r.status().as_u16(),
                    r.headers()
                        .get("sparkles-commit")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.parse().ok()),
                ),
                Err(e) => record.refused(e.status().as_u16(), e.audit_code()),
            }
        }
        return ran.map(|r| with_definition(r, &stored));
    }
    admissible?;
    if writes {
        return Err(err(
            StatusCode::METHOD_NOT_ALLOWED,
            "a stored update can only be run with POST",
        ));
    }

    if stored.definition.is_graphql() {
        // as `/{ds}/graphql` needs
        if !p.can_at(&ds.name, Endpoint::Graphql, Level::Read) {
            return Err(err(
                StatusCode::FORBIDDEN,
                format!(
                    "read access to the graphql endpoint of /{} required",
                    ds.name
                ),
            ));
        }
        #[cfg(feature = "graphql")]
        {
            // both sources are checked together, then only the text is converted
            let mut text = values(&params, json_body.clone(), RESERVED_GRAPHQL)?;
            let json: serde_json::Map<String, J> = match json_body {
                Some(J::Object(o)) => o
                    .into_iter()
                    .map(|(k, v)| (k.strip_prefix('$').unwrap_or(&k).to_string(), v))
                    .collect(),
                _ => Default::default(),
            };
            text.retain(|k, _| !json.contains_key(k));
            return super::graphql::run_stored(
                st, ds, p, method, uri, headers, params, &name, stored, text, json,
            )
            .await;
        }
        #[cfg(not(feature = "graphql"))]
        return Err(err(
            StatusCode::NOT_IMPLEMENTED,
            "this build has no GraphQL adapter",
        ));
    }

    // the route admits any reader of the dataset: a query needs the query endpoint
    if !p.can_at(&ds.name, Endpoint::Query, Level::Read) {
        return Err(err(
            StatusCode::FORBIDDEN,
            format!("read access to the query endpoint of /{} required", ds.name),
        ));
    }
    let given = values(&params, json_body, &[])?;
    if stored.definition.metric.is_some() {
        return metric::run(
            st.0.clone(),
            ds,
            p,
            uri,
            headers,
            params,
            name,
            stored,
            given,
        )
        .await;
    }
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
    sparkles_runtime::obs::log_query_text(&stored.definition.query);
    let r: Response = super::run_query(
        st.0.clone(),
        ds,
        p,
        uri,
        headers,
        params,
        stored.definition.query.clone(),
        bindings,
    )
    .await?;
    Ok(with_definition(r, &stored))
}

/// `r` with the version and the digest of the definition that answered.
fn with_definition(mut r: Response, stored: &Stored) -> Response {
    for (header, value) in [
        (SPARKLES_QUERY_VERSION, stored.version.version.to_string()),
        (SPARKLES_QUERY_DIGEST, stored.version.digest.clone()),
    ] {
        if let Ok(v) = HeaderValue::from_str(&value) {
            r.headers_mut().insert(header, v);
        }
    }
    r
}

/// Check that the definition the run resolved is the one its request was made and
/// admitted for.
fn check_admitted(
    headers: &HeaderMap,
    name: &str,
    stored: &Stored,
    admitted: Option<StoredRun>,
) -> ApiResult<()> {
    let writes = stored.definition.kind == DefKind::Update;
    // Check the very definition we bind later. A name and version alone can
    // identify an update after a delete followed by a new definition.
    let mut digests = headers.get_all(SPARKLES_QUERY_DIGEST).iter();
    if let Some(expected) = digests.next()
        && (digests.next().is_some()
            || writes
            || expected.as_bytes() != stored.version.digest.as_bytes())
    {
        return Err(super::err_code(
            StatusCode::PRECONDITION_FAILED,
            "precondition-failed",
            "the selected saved query changed or is an update",
        ));
    }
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
                "version {} of the stored query '{name}' is a stored {is}, and the request was admitted as a stored {was}; name the version in the URI",
                stored.version.version
            ),
        ));
    }
    Ok(())
}

/// Run the stored update `stored`, resolved as `name`, for `p`. The caller records the
/// outcome of a governed one, so every refusal of the run belongs in here.
#[allow(clippy::too_many_arguments)]
async fn run_update(
    st: &Arc<AppState>,
    ds: &Arc<Dataset>,
    p: &Principal,
    params: Params,
    headers: HeaderMap,
    json_body: Option<J>,
    name: &str,
    stored: &Stored,
) -> ApiResult {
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
    // the update itself refuses a request that is not a dry run
    if st.read_only && !st.allow_dry_runs {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    super::history::reject_at(&params)?;
    let given = values(&params, json_body, RESERVED_UPDATE)?;
    let bindings = ds.dataset.queries().bind_stored(stored, &given)?;
    let controls = update_controls(&params)?;
    stored.check_pins(controls.if_version, controls.if_digest.as_deref())?;
    let on_main = ds.branch_name() == sparkles::branch::MAIN;
    super::execute_update(
        st.clone(),
        ds.clone(),
        p.clone(),
        params,
        headers,
        stored.definition.query.clone(),
        stored.definition.preconditions.is_empty(),
        move |opts| {
            if let Some(h) = controls.if_head {
                // an If-Match of the request holds as well
                let earlier = opts.write.precondition.take();
                opts.write.precondition = Some(head_precondition(h, earlier));
            }
            if controls.message.is_some() {
                opts.write.message = controls.message;
            }
            sparkles::stored_update::govern(name, stored, &bindings, on_main, opts)
                .map_err(governance_error)?;
            opts.initial_bindings = bindings.initial;
            opts.list_bindings = bindings.lists;
            Ok(())
        },
    )
    .await
}

#[cfg(test)]
mod tests;
