//! The routes of spec C19 §6.
//!
//! - `GET /api/v1/server/settings` reports the settings file, its reads and the declared names that
//!   match no dataset (server `admin`).
//! - `GET /api/v1/datasets/{ds}/settings` answers every kind of a dataset, and
//!   `GET /api/v1/datasets/{ds}/settings/{kind}` one kind with its layers, sources and locks and an
//!   `ETag` of its runtime layer (`read`).
//! - `GET /api/v1/datasets/{ds}/settings/history` lists the recorded changes of the runtime layers
//!   (`admin`), newest first ([`super::log`]).
//! - `PATCH`, `PUT` and `DELETE /api/v1/datasets/{ds}/settings/{kind}` change the runtime layer
//!   (`admin`). They take `If-Match`, and writes to one kind of one dataset are
//!   serialized.
//!
//! The server-wide kinds of §11.3 have the same four methods at
//! `/api/v1/server/settings/{kind}` (server `admin`), through [`super::server::write`], and
//! the runtime secrets of §11.2 are at `/api/v1/server/secrets` ([`super::secrets`]).

use super::merge::{
    at, diff, forbidden_member, merged, parse_path, path_string, prune, remove_at, set_at,
};
use super::{
    KINDS, Kind, Providers, Resolved, SERVER_KINDS, kind, resolve_with_index_codec, runtime,
    server_kind, store_runtime,
};
use crate::auth::Principal;
use crate::http::errors::blocking_live;
use crate::http::{AdminBody, ApiResult, blocking, dataset, err, err_body, err_code};
use crate::state::{AppState, Dataset};
use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::sync::Arc;

type St = State<Arc<AppState>>;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/server/settings", get(status))
        .route("/api/v1/datasets/{ds}/settings", get(get_all))
        .route("/api/v1/datasets/{ds}/settings/history", get(get_history))
        .route(
            "/api/v1/datasets/{ds}/settings/{kind}",
            get(get_kind)
                .put(put_kind)
                .patch(patch_kind)
                .delete(delete_kind),
        )
        .route(
            "/api/v1/server/settings/{kind}",
            get(get_server)
                .put(put_server)
                .patch(patch_server)
                .delete(delete_server),
        )
        .merge(super::secrets::routes())
}

/// A change to a kind's runtime layer.
pub enum Write {
    /// replace the runtime layer for `index`, or set the effective object for other kinds
    Put(Bytes),
    /// merge the body into the runtime layer
    Patch(Bytes),
    /// clear the runtime layer, or one field of it
    Delete(Option<String>),
}

/// A change to a runtime layer, its body read.
pub enum Op {
    Put(Value),
    Patch(Value),
    Delete(Option<Vec<String>>),
}

pub fn bad(msg: impl Into<String>) -> crate::http::ApiError {
    err_code(StatusCode::BAD_REQUEST, "bad-settings", msg)
}

/// The body of a write as a JSON object. Only the model configuration (`models`) may
/// name endpoints and key references.
fn body_object(body: &[u8], kind: &Kind) -> ApiResult<Value> {
    let v: Value =
        serde_json::from_slice(body).map_err(|e| bad(format!("the body is not JSON: {e}")))?;
    if !v.is_object() {
        return Err(bad("the body must be a JSON object"));
    }
    if kind.scope == super::Scope::Dataset
        && !super::prefixes::is(kind)
        && let Some(f) = forbidden_member(&v)
    {
        return Err(bad(format!(
            "{f} is not allowed: providers are defined in the server's model configuration only"
        )));
    }
    if super::index::is(kind) {
        super::index::validate_layer(&v).map_err(|e| bad(format!("{}: {e}", kind.name)))?;
    }
    Ok(v)
}

/// Whether an `If-Match` value names `etag`.
fn etag_matches(if_match: &str, etag: &str) -> bool {
    if_match
        .split(',')
        .map(str::trim)
        .any(|t| t == "*" || t.trim_start_matches("W/") == etag)
}

/// The runtime layer that `op` makes of `cur`'s (§6): `If-Match` checked, a `PUT`
/// interpreted as a complete runtime layer for index settings or as a diff for other
/// kinds, and the locks of §4.1 applied. A write that leaves a locked field alone or restates
/// its value stores nothing for it, and any other is refused with `locked-by-config`.
/// `owner` names the dataset, or the server, in the messages. The caller checks the
/// effective object after the change and stores the layer.
pub fn plan(cur: &Resolved, op: Op, if_match: Option<&str>, owner: &str) -> ApiResult<Value> {
    let kind = cur.kind;
    if let Some(m) = if_match
        && !etag_matches(m, &cur.etag)
    {
        return Err(err_code(
            StatusCode::PRECONDITION_FAILED,
            "precondition-failed",
            format!(
                "the {} settings of {owner} changed since {m}; read them again",
                kind.name
            ),
        ));
    }
    let mut new = match op {
        Op::Patch(p) => {
            let mut new = merged(&cur.runtime, &p);
            // `null` for a member of a removable map that the declared layers define
            // removes it: the runtime layer keeps the `null`
            for m in kind.removable {
                let Some(Value::Object(members)) = p.get(*m) else {
                    continue;
                };
                for (name, v) in members {
                    let path = [m.to_string(), name.clone()];
                    if v.is_null() && at(&cur.base, &path).is_some() {
                        set_at(&mut new, &path, Value::Null);
                    }
                }
            }
            // the prefixes kind is such a map itself (spec C20 §3)
            if super::prefixes::is(kind)
                && let Value::Object(members) = &p
            {
                for (name, v) in members {
                    let path = [name.clone()];
                    if v.is_null() && at(&cur.base, &path).is_some() {
                        set_at(&mut new, &path, Value::Null);
                    }
                }
            }
            new
        }
        Op::Put(body) if super::index::is(kind) => {
            // Keep explicit values even when they match the current base. Omitted
            // and null values inherit the base again.
            merged(&Value::Object(Map::new()), &body)
        }
        Op::Put(mut body) => {
            let evidence = super::evidence::is(kind);
            let mut locked: Vec<_> = cur.locked.iter().collect();
            let locked_values = if evidence {
                // An omitted map or named policy inherits the whole value when locked.
                locked.sort_by_key(|l| l.len());
                &cur.base
            } else {
                &cur.effective
            };
            let mut omitted_policies = Vec::new();
            for l in locked {
                let Some(v) = at(locked_values, l) else {
                    continue;
                };
                if evidence {
                    // A field lock alone cannot supply a complete missing policy.
                    if l.len() == 3 && !at(&body, &l[..2]).is_some_and(Value::is_object) {
                        omitted_policies.push(path_string(l));
                        continue;
                    }
                    // Leave an explicitly supplied non-object map for validation.
                    if l.len() == 2 && at(&body, &l[..1]).is_some_and(|m| !m.is_object()) {
                        continue;
                    }
                }
                if at(&body, l).is_none() {
                    set_at(&mut body, l, v.clone());
                }
            }
            if !omitted_policies.is_empty() {
                return Err(locked_error_of(kind.name, &omitted_policies, owner));
            }
            let target = (kind.normalize)(&body).map_err(|e| {
                if super::evidence::is(kind) {
                    super::evidence::write_error(e)
                } else {
                    bad(e)
                }
            })?;
            let base = (kind.normalize)(&cur.base).unwrap_or_else(|_| cur.base.clone());
            let mut layer = diff(&base, &target).unwrap_or_else(|| Value::Object(Map::new()));
            if std::ptr::eq(kind, &super::GRAPHRAG) {
                crate::graphrag::configurations::tidy_layer(&mut layer, &cur.declared);
            }
            layer
        }
        Op::Delete(None) => Value::Object(Map::new()),
        Op::Delete(Some(f)) => {
            let mut v = cur.runtime.clone();
            remove_at(&mut v, &f);
            v
        }
    };
    prune(&mut new);
    // a locked field: a write that leaves its value alone or restates it stores
    // nothing for it, and any other is refused (§4.1)
    // compared with defaults filled in, so restating a value the settings file
    // implies (one it leaves out) is not a change
    let norm = |v: Value| (kind.normalize)(&v).unwrap_or(v);
    let base = norm(cur.base.clone());
    let before = norm(merged(&cur.base, &cur.runtime));
    let after = norm(merged(&cur.base, &new));
    let mut refused = Vec::new();
    for l in &cur.locked {
        if at(&after, l) == at(&base, l) {
            if l.is_empty() {
                // a lock of the whole kind (`prefixes`)
                new = Value::Object(Map::new());
            } else {
                remove_at(&mut new, l);
            }
            continue;
        }
        if at(&after, l) == at(&before, l) {
            continue;
        }
        refused.push(path_string(l));
    }
    if !refused.is_empty() {
        return Err(locked_error_of(kind.name, &refused, owner));
    }
    Ok(new)
}

/// The `409` of a write to locked fields of `kind`.
pub fn locked_error_of(kind: &str, fields: &[String], owner: &str) -> crate::http::ApiError {
    let shown: Vec<&str> = fields
        .iter()
        .map(|f| if f.is_empty() { kind } else { f.as_str() })
        .collect();
    err_body(
        StatusCode::CONFLICT,
        json!({
            "error": format!(
                "the settings file locks {} of {kind} for {owner}",
                shown.join(", "),
            ),
            "code": "locked-by-config",
            "scope": match kind {
                "models" => crate::config::Domain::Models,
                "connections" => crate::config::Domain::Connections,
                _ => crate::config::Domain::Settings,
            },
            "fields": fields,
        }),
    )
}

/// The `409` of a write to locked prefixes (spec C20 §5).
pub fn locked_error(prefixes: &[String], owner: &str) -> crate::http::ApiError {
    let fields: Vec<String> = prefixes
        .iter()
        .map(|p| path_string(std::slice::from_ref(p)))
        .collect();
    locked_error_of(super::prefixes::NAME, &fields, owner)
}

fn server_kind_of(name: &str) -> ApiResult<&'static Kind> {
    server_kind(name).ok_or_else(|| {
        err_code(
            StatusCode::NOT_FOUND,
            "unknown-kind",
            format!(
                "no server settings kind {name:?}; the kinds are {}",
                SERVER_KINDS.map(|k| k.name).join(", ")
            ),
        )
    })
}

fn kind_of(name: &str) -> ApiResult<&'static Kind> {
    kind(name).ok_or_else(|| {
        err_code(
            StatusCode::NOT_FOUND,
            "unknown-kind",
            format!(
                "no settings kind {name:?}; the kinds are {}",
                KINDS.map(|k| k.name).join(", ")
            ),
        )
    })
}

/// Apply `w` to the runtime layer of `kind` for `ds` (§6): check `If-Match`, the locks
/// and the effective object after the change, then store the layer. The answer is the
/// kind after the change. `author` is who makes it, for the settings history.
pub async fn write(
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    kind: &'static Kind,
    w: Write,
    headers: &HeaderMap,
    author: String,
) -> ApiResult<Resolved> {
    refuse_read_only(&st)?;
    let if_match = if_match(headers);
    let ingest_confirmation = headers
        .get("if-ingest-confirmation")
        .map(|value| {
            let value = percent_encoding::percent_decode(value.as_bytes()).decode_utf8_lossy();
            serde_json::from_str::<Value>(&value)
                .map_err(|_| bad("invalid If-Ingest-Confirmation header"))
        })
        .transpose()?;
    if ingest_confirmation.is_some()
        && (kind.name != super::ASSISTANT.name || !matches!(w, Write::Patch(_)))
    {
        return Err(bad(
            "If-Ingest-Confirmation is for PATCH on assistant settings",
        ));
    }
    let op = op_of(w, kind)?;
    let owner_dataset = (super::index::is(kind) && ds.store.is_branch())
        .then(|| crate::http::main_dataset(&st, &ds.name))
        .transpose()?;
    blocking_live(move || {
        apply(
            &st,
            &ds,
            kind,
            op,
            if_match.as_deref(),
            ingest_confirmation.as_ref(),
            owner_dataset.as_deref(),
            &author,
        )
    })
    .await
}

/// [`write`] once its body and headers are read, on a thread that may block. `owner_dataset`
/// is the dataset that stores the layer when it is not `ds`. A change is recorded in the
/// settings history.
#[allow(clippy::too_many_arguments)]
pub fn apply(
    st: &AppState,
    ds: &Dataset,
    kind: &'static Kind,
    op: Op,
    if_match: Option<&str>,
    ingest_confirmation: Option<&Value>,
    owner_dataset: Option<&Dataset>,
    author: &str,
) -> ApiResult<Resolved> {
    apply_with(
        st,
        ds,
        kind,
        |_| Ok(op),
        if_match,
        ingest_confirmation,
        owner_dataset,
        author,
    )
}

/// Choose the operation from the live settings under the write lock and
/// declaration guard. Both stay held through the write so a reload cannot
/// invalidate a precondition checked by `prepare`.
#[allow(clippy::too_many_arguments)]
pub fn apply_with(
    st: &AppState,
    ds: &Dataset,
    kind: &'static Kind,
    prepare: impl FnOnce(&Resolved) -> ApiResult<Op>,
    if_match: Option<&str>,
    ingest_confirmation: Option<&Value>,
    owner_dataset: Option<&Dataset>,
    author: &str,
) -> ApiResult<Resolved> {
    let internal = |e: anyhow::Error| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"));
    let lock = st.settings.write_lock(&ds.name, kind);
    let _g = lock.lock();
    // The same lock serializes model edits and declared settings reloads.
    let model_lock = ingest_confirmation
        .as_ref()
        .map(|_| st.settings.write_lock("", &super::MODELS));
    let _model_guard = model_lock.as_ref().map(|lock| lock.lock());
    // A migration can call apply from an older request snapshot. Revalidate
    // against live policy and prevent reload from installing a lock between
    // this check and the durable settings write.
    let _declarations = st.settings.declaration_guard.read_recursive();
    let models = st.models.load_full();
    let providers = Providers::Checked(models.as_deref());
    let declared = st.settings.live_declared();
    let rt = runtime(st, ds, kind).map_err(internal)?;
    let current = super::index::current_codec(kind, ds);
    let cur = resolve_with_index_codec(kind, &declared, &ds.name, rt, providers, current);
    let op = prepare(&cur)?;
    let owner = format!("/{}", ds.name);
    let new = plan(&cur, op, if_match, &owner)?;
    let r = resolve_with_index_codec(kind, &declared, &ds.name, new, providers, current);
    if let Err(e) = &r.status {
        let conflict = crate::graphrag::configurations::REPORT_GRAPH_CONFLICT;
        if std::ptr::eq(kind, &super::GRAPHRAG) && e.starts_with(conflict) {
            return Err(err_code(StatusCode::CONFLICT, conflict, e.clone()));
        }
        return Err(bad(format!("{}: {e}", kind.name)));
    }
    // no write hands a graph with one configuration's reports to another one. A build holds
    // the write lock of this kind from its last look at the settings to its commit, so its
    // reports are either in this snapshot or refused for the settings stored here. The
    // settings are main's, also when the request names a branch.
    if std::ptr::eq(kind, &super::GRAPHRAG) && r.runtime != cur.runtime {
        let next = r.typed::<crate::graphrag::configurations::Document>(&ds.name);
        let main = ds.main();
        if let Some(e) = main
            .as_deref()
            .into_iter()
            .chain([ds])
            .find_map(|d| next.conflict_in(&d.store.snapshot()))
        {
            let conflict = crate::graphrag::configurations::REPORT_GRAPH_CONFLICT;
            return Err(err_code(StatusCode::CONFLICT, conflict, e));
        }
    }
    if let Some(confirmed) = ingest_confirmation {
        check_ingest_confirmation(&cur, &r, models.as_deref(), confirmed)?;
    }
    if super::prefixes::is(kind) {
        let n = super::prefixes::entries(&r.runtime);
        let max = st.store_opts.max_prefixes;
        if max > 0 && n > max && n > super::prefixes::entries(&cur.runtime) {
            return Err(bad(format!(
                "the dataset would have {n} prefixes and removals, more than the {max} allowed; remove one first"
            )));
        }
    }
    if r.runtime != cur.runtime {
        let owner_dataset = owner_dataset.unwrap_or(ds);
        super::log::check(owner_dataset)?;
        store_runtime(st, owner_dataset, kind, &r.runtime).map_err(store_error)?;
        super::log::record(
            st,
            owner_dataset,
            kind.name,
            &cur.runtime,
            &r.runtime,
            author,
        );
    }
    Ok(r)
}

fn store_error(error: anyhow::Error) -> crate::http::ApiError {
    if let Some(reason) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<std::io::Error>())
        .and_then(crate::config::Refusal::storage)
    {
        return reason.into();
    }
    match error.downcast_ref::<sparkles::Error>() {
        Some(sparkles::Error::Invalid(m)) => bad(m.clone()),
        _ => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")),
    }
}

#[test]
fn resolved_dataset_settings_refuse_only_before_publication() {
    use std::io::{Error, ErrorKind};
    let erofs = || Error::from(ErrorKind::ReadOnlyFilesystem);
    for error in [
        anyhow::Error::new(erofs()),
        anyhow::Error::new(sparkles::Error::Io(erofs())),
    ] {
        let (status, body) = store_error(error.context("writing settings")).into_parts();
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["code"], "storage-read-only");
    }
    for error in [
        sparkles::fsutil::settings_sync_error(erofs()),
        ErrorKind::PermissionDenied.into(),
    ] {
        let (status, body) = store_error(error.into()).into_parts();
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_ne!(body["code"], "storage-read-only");
    }
}

fn check_ingest_confirmation(
    cur: &Resolved,
    next: &Resolved,
    models: Option<&crate::models::Models>,
    confirmed: &Value,
) -> ApiResult<()> {
    let fields = ["enabled", "ingest", "send"].map(|field| {
        let path = vec![field.to_string()];
        json!([
            field,
            cur.effective[field],
            cur.sources.get(&path).copied().unwrap_or("default")
        ])
    });
    let mut recipients = Vec::new();
    if let Some(models) = models
        && let Ok(s) =
            serde_json::from_value::<crate::assistant::AssistantSettings>(next.effective.clone())
        && s.enabled
        && s.ingest
    {
        for p in crate::assistant::configured_extract_pairs(models, &s) {
            if s.send_to(&p.provider) >= crate::assistant::Send::Documents {
                recipients.push([p.provider, p.model]);
            }
        }
    }
    let revision = models.map(|m| m.revision.to_string());
    if recipients.is_empty()
        || *confirmed
            != json!({ "fields": fields, "recipients": recipients, "modelRevision": revision })
    {
        return Err(err_code(
            StatusCode::PRECONDITION_FAILED,
            "precondition-failed",
            "the ingestion settings or document recipients changed: review the changes again",
        ));
    }
    Ok(())
}

/// A settings write on a read-only server (`serve --read-only`) is refused as other
/// admin writes are.
pub fn refuse_read_only(st: &AppState) -> ApiResult<()> {
    if st.read_only {
        return Err(crate::config::Refusal::ServerReadOnly.into());
    }
    if st.config_registry.lock_config {
        return Err(crate::config::Refusal::LockedByConfig {
            scope: crate::config::Domain::Settings,
        }
        .into());
    }
    Ok(())
}

/// The `If-Match` value of a write.
pub fn if_match(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

/// A write with its body read.
pub fn op_of(w: Write, kind: &Kind) -> ApiResult<Op> {
    Ok(match w {
        Write::Put(b) => Op::Put(body_object(&b, kind)?),
        Write::Patch(b) => Op::Patch(body_object(&b, kind)?),
        Write::Delete(None) => Op::Delete(None),
        Write::Delete(Some(f)) => Op::Delete(Some(parse_path(&f).ok_or_else(|| {
            bad(format!(
                "{f:?} is not a field such as send or budget.perRequest"
            ))
        })?)),
    })
}

fn with_etag(r: &Resolved, dataset: &str) -> Response {
    tagged(Json(r.json(dataset)).into_response(), &r.etag)
}

fn evidence_response(state: super::evidence::EvidenceState, dataset: &str) -> ApiResult<Response> {
    Ok(tagged(
        Json(state.json(dataset)?).into_response(),
        &state.resolved.etag,
    ))
}

async fn write_kind(
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    kind: &'static Kind,
    w: Write,
    headers: &HeaderMap,
    principal: &Principal,
) -> ApiResult<Response> {
    if kind.name == super::gate::GATE.name && !principal.admin_everywhere(&ds.name) {
        return Err(err(
            StatusCode::FORBIDDEN,
            "changing gate settings requires admin on the whole dataset",
        ));
    }
    if super::index::is(kind) && !principal.admin_everywhere(&ds.name) {
        return Err(err(
            StatusCode::FORBIDDEN,
            "changing index settings requires admin on the whole dataset",
        ));
    }
    if super::evidence::is(kind) {
        refuse_read_only(&st)?;
        let if_match = if_match(headers);
        let op = op_of(w, kind)?;
        let author = principal.id();
        return blocking_live(move || {
            let state = super::evidence::write_c19(&st, &ds, op, if_match.as_deref(), &author)?;
            evidence_response(state, &ds.name)
        })
        .await;
    }
    let r = write(st, ds.clone(), kind, w, headers, principal.id()).await?;
    Ok(with_etag(&r, &ds.name))
}

/// Whether `p` may read the `evidence` settings of `ds` (C25 decision 7: needs `admin`).
fn can_read_evidence(p: &Option<Extension<Principal>>, ds: &str) -> bool {
    match p {
        None => true,
        Some(Extension(p)) => p.can(ds, crate::auth::Level::Admin),
    }
}

fn tagged(mut resp: Response, etag: &str) -> Response {
    if let Ok(v) = HeaderValue::from_str(etag) {
        resp.headers_mut().insert(header::ETAG, v);
    }
    resp
}

fn with_etag_server(r: &Resolved) -> Response {
    tagged(Json(r.json_server()).into_response(), &r.etag)
}

/// The principal's log name, for the audit records.
pub fn who(p: Option<Extension<Principal>>) -> String {
    p.map_or_else(|| "local".into(), |Extension(p)| p.id())
}

async fn status(State(st): St) -> Json<Value> {
    Json(st.settings.status_json(&st))
}

async fn get_all(
    State(st): St,
    Path(name): Path<String>,
    p: Option<Extension<Principal>>,
) -> ApiResult<Json<Value>> {
    let ds = dataset(&st, &name)?;
    let allow_evidence = can_read_evidence(&p, &ds.name);
    let admin = allow_evidence;
    blocking(move || {
        let kinds = KINDS
            .iter()
            .filter(|k| allow_evidence || !super::evidence::is(k))
            .map(|k| {
                let value = if super::evidence::is(k) {
                    super::evidence::inspect(&st, &ds).and_then(|state| state.json(&ds.name))?
                } else {
                    let r = super::resolved(&st, &ds, k);
                    if !admin && names_configurations(&r) {
                        return Ok(None);
                    }
                    r.json(&ds.name)
                };
                Ok(Some((k.name.to_string(), value)))
            })
            .filter_map(Result::transpose)
            .collect::<ApiResult<Map<String, Value>>>()?;
        Ok(Json(json!({ "dataset": ds.name, "kinds": kinds })))
    })
    .await
}

/// Whether an answer about the kind would name report configurations, which only an
/// administrator may list (spec C22b).
fn names_configurations(r: &Resolved) -> bool {
    use crate::graphrag::configurations::is_named_form;
    std::ptr::eq(r.kind, &super::GRAPHRAG)
        && [&r.declared, &r.runtime, &r.effective]
            .into_iter()
            .any(is_named_form)
}

async fn get_kind(
    State(st): St,
    Path((name, kind)): Path<(String, String)>,
    p: Option<Extension<Principal>>,
) -> ApiResult<Response> {
    let ds = dataset(&st, &name)?;
    let kind = kind_of(&kind)?;
    let admin = can_read_evidence(&p, &ds.name);
    blocking(move || {
        if super::evidence::is(kind) {
            return evidence_response(super::evidence::inspect(&st, &ds)?, &ds.name);
        }
        let rt = runtime(&st, &ds, kind)
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
        let models = st.configured_models();
        let r = resolve_with_index_codec(
            kind,
            &st.settings.declared(),
            &ds.name,
            rt,
            Providers::Checked(models.as_deref()),
            super::index::current_codec(kind, &ds),
        );
        if !admin && names_configurations(&r) {
            return Err(err(
                StatusCode::FORBIDDEN,
                "reading the graphrag settings of this dataset requires dataset admin",
            ));
        }
        let extra = match kind.name {
            "assistant" => {
                crate::assistant::settings_json(&st, &crate::assistant::settings(&st, &ds))
            }
            "memory" => json!(crate::assist::memory_settings(&st, &ds)),
            "prefixes" => json!({"prefixes":super::prefixes::effective(&st,&ds)}),
            _ => return Ok(with_etag(&r, &ds.name)),
        };
        let mut value = r.json(&ds.name);
        if let (Some(obj), Value::Object(fields)) = (value.as_object_mut(), extra) {
            for (key, value) in fields {
                if key == "status"
                    && let Some(status) = obj.get_mut("status").and_then(Value::as_object_mut)
                    && let Some(details) = value.as_object()
                {
                    status.extend(details.clone());
                } else {
                    obj.entry(key).or_insert(value);
                }
            }
        }
        Ok(tagged(Json(value).into_response(), &r.etag))
    })
    .await
}

/// The changes `GET /api/v1/datasets/{ds}/settings/history` lists without `limit`.
const HISTORY_LIMIT: usize = 100;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryParams {
    /// only the changes of this kind
    kind: Option<String>,
    limit: Option<usize>,
    /// `?branch=` is read by the branch layer
    #[allow(dead_code)]
    branch: Option<String>,
}

/// `GET /api/v1/datasets/{ds}/settings/history`: the recorded changes, newest first. They name the
/// authors and cover every kind, so they are for an administrator of the whole dataset.
async fn get_history(
    State(st): St,
    Path(name): Path<String>,
    p: Option<Extension<Principal>>,
    Query(q): Query<HistoryParams>,
) -> ApiResult<Json<Value>> {
    let ds = dataset(&st, &name)?;
    if p.is_some_and(|Extension(p)| !p.admin_everywhere(&ds.name)) {
        return Err(err(
            StatusCode::FORBIDDEN,
            "the settings history requires admin on the whole dataset",
        ));
    }
    if let Some(k) = &q.kind
        && k != super::QUERY_REASONING
    {
        kind_of(k)?;
    }
    let max = super::log::MAX_ENTRIES;
    let limit = q.limit.unwrap_or(HISTORY_LIMIT);
    if limit == 0 || limit > max {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("limit must be between 1 and {max}"),
        ));
    }
    blocking(move || {
        let log =
            super::log::read(&st, &ds).map_err(|e| match e.downcast::<sparkles::Error>() {
                Ok(e) => e.into(),
                Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
            })?;
        let mut entries: Vec<_> = log
            .entries
            .into_iter()
            .rev()
            .filter(|e| q.kind.as_ref().is_none_or(|k| *k == e.kind))
            .take(limit + 1)
            .collect();
        let truncated = entries.len() > limit;
        entries.truncate(limit);
        Ok(Json(json!({
            "dataset": ds.main().map_or_else(|| ds.name.clone(), |m| m.name.clone()),
            "entries": entries,
            "truncated": truncated,
            "damaged": log.damaged,
        })))
    })
    .await
}

async fn put_kind(
    State(st): St,
    Path((name, kind)): Path<(String, String)>,
    headers: HeaderMap,
    Extension(principal): Extension<Principal>,
    AdminBody(body): AdminBody,
) -> ApiResult<Response> {
    let ds = dataset(&st, &name)?;
    let kind = kind_of(&kind)?;
    write_kind(st, ds, kind, Write::Put(body), &headers, &principal).await
}

async fn patch_kind(
    State(st): St,
    Path((name, kind)): Path<(String, String)>,
    headers: HeaderMap,
    Extension(principal): Extension<Principal>,
    AdminBody(body): AdminBody,
) -> ApiResult<Response> {
    let ds = dataset(&st, &name)?;
    let kind = kind_of(&kind)?;
    write_kind(st, ds, kind, Write::Patch(body), &headers, &principal).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FieldParam {
    field: Option<String>,
    /// `?branch=` is read by the branch layer
    #[allow(dead_code)]
    branch: Option<String>,
}

async fn delete_kind(
    State(st): St,
    Path((name, kind)): Path<(String, String)>,
    headers: HeaderMap,
    Extension(principal): Extension<Principal>,
    Query(q): Query<FieldParam>,
) -> ApiResult<Response> {
    let ds = dataset(&st, &name)?;
    let kind = kind_of(&kind)?;
    write_kind(st, ds, kind, Write::Delete(q.field), &headers, &principal).await
}

// ------------------------------------------------------ server-wide kinds (§11.3) ------

async fn get_server(State(st): St, Path(kind): Path<String>) -> ApiResult<Response> {
    let kind = server_kind_of(&kind)?;
    blocking(move || Ok(with_etag_server(&super::server::resolved_kind(&st, kind)))).await
}

async fn put_server(
    State(st): St,
    Path(kind): Path<String>,
    p: Option<Extension<Principal>>,
    headers: HeaderMap,
    AdminBody(body): AdminBody,
) -> ApiResult<Response> {
    let kind = server_kind_of(&kind)?;
    let r = super::server::write(st, kind, Write::Put(body), &headers, who(p)).await?;
    Ok(with_etag_server(&r))
}

async fn patch_server(
    State(st): St,
    Path(kind): Path<String>,
    p: Option<Extension<Principal>>,
    headers: HeaderMap,
    AdminBody(body): AdminBody,
) -> ApiResult<Response> {
    let kind = server_kind_of(&kind)?;
    let r = super::server::write(st, kind, Write::Patch(body), &headers, who(p)).await?;
    Ok(with_etag_server(&r))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerFieldParam {
    field: Option<String>,
}

async fn delete_server(
    State(st): St,
    Path(kind): Path<String>,
    p: Option<Extension<Principal>>,
    headers: HeaderMap,
    Query(q): Query<ServerFieldParam>,
) -> ApiResult<Response> {
    let kind = server_kind_of(&kind)?;
    let r = super::server::write(st, kind, Write::Delete(q.field), &headers, who(p)).await?;
    Ok(with_etag_server(&r))
}
