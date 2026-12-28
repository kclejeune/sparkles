//! Durable jobs over HTTP (spec C26 §6): `GET` and `PUT /api/v1/datasets/{ds}/settings/jobs` read
//! and record a dataset's jobs settings, `POST /api/v1/datasets/{ds}/jobs` submits a run with an
//! idempotency key, `GET /api/v1/datasets/{ds}/jobs` and `GET /api/v1/datasets/{ds}/jobs/{id}` inspect visible runs,
//! `POST /api/v1/datasets/{ds}/jobs/claim` leases one eligible run to the calling worker, and the
//! `renew`, `publish`, `fail`, `cancel` and `retry` routes under `/api/v1/datasets/{ds}/jobs/{id}` move
//! a run through its states. `POST /api/v1/datasets/{ds}/jobs/recover` resumes selected work of a
//! restored dataset that its jobs recovery paused (spec C26 §7.3).
//!
//! Authorization (the route table in `auth/routes.rs`): the settings and the recovery
//! route need `admin` on `{ds}`, inspection needs `read`, and submission, claims and lease operations need
//! `write` through the update endpoint. The lease operations also need the bearer lease
//! token in `Sparkles-Job-Lease`, which the claim returned once. Neither that header nor
//! `Authorization` is written to a log, and no response echoes a token.
//!
//! A worker's publication writes its quads under the caller's update view, into the
//! definition's graphs only. Request bodies are JSON with an optional `format` member,
//! which is 1.

use crate::auth::{Endpoint, Kind, Level, Principal};
use crate::http::{AdminBody, ApiResult, blocking, err, err_code, main_dataset};
use crate::state::AppState;
use axum::Extension;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value as J, json};
use sparkles::jobs::{
    Caller, DeliveryReadAccess, Failure, ListFilter, Publication, Settings, SettingsFence,
    State as RunState, Submission, SubmissionFence,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

type St = State<Arc<AppState>>;

/// The header that carries the bearer lease token.
pub const LEASE_HEADER: &str = "sparkles-job-lease";

/// The largest request body of a job operation.
const MAX_BODY_BYTES: usize = 16 << 20;

pub fn routes() -> Router<Arc<AppState>> {
    classify_routes(Router::new())
        .route(
            "/api/v1/datasets/{ds}/settings/jobs",
            get(get_settings).put(put_settings),
        )
        .route("/api/v1/datasets/{ds}/jobs", get(list).post(submit))
        .route("/api/v1/datasets/{ds}/jobs/claim", post(claim))
        .route("/api/v1/datasets/{ds}/jobs/recover", post(recover))
        .route("/api/v1/datasets/{ds}/jobs/deliveries", get(deliveries))
        .route(
            "/api/v1/datasets/{ds}/jobs/deliveries/{id}",
            post(resolve_delivery),
        )
        .route("/api/v1/datasets/{ds}/jobs/recurring", get(recurring))
        .route(
            "/api/v1/datasets/{ds}/jobs/recurring/{name}",
            put(put_recurring)
                .post(pause_recurring)
                .delete(delete_recurring),
        )
        .route("/api/v1/datasets/{ds}/jobs/{id}", get(get_run))
        .route("/api/v1/datasets/{ds}/jobs/{id}/renew", post(renew))
        .route("/api/v1/datasets/{ds}/jobs/{id}/publish", post(publish))
        .route("/api/v1/datasets/{ds}/jobs/{id}/fail", post(fail))
        .route("/api/v1/datasets/{ds}/jobs/{id}/cancel", post(cancel))
        .route("/api/v1/datasets/{ds}/jobs/{id}/retry", post(retry))
}

/// The routes of the automatic classification, which needs the `ontology` feature.
fn classify_routes(r: Router<Arc<AppState>>) -> Router<Arc<AppState>> {
    #[cfg(feature = "ontology")]
    let r = r.route(
        "/api/v1/datasets/{ds}/settings/ontology-auto",
        get(classify::get_auto)
            .put(classify::put_auto)
            .delete(classify::delete_auto),
    );
    r
}

#[doc(hidden)]
pub fn caller(st: &AppState, name: &str, p: &Principal) -> Caller {
    let _ = st;
    Caller {
        principal: crate::evidence::principal_iri(p),
        admin: p.can(name, Level::Admin),
        // An all-graphs reader may have no graph filter but lack update
        // authority. Such a principal is not an unrestricted analysis owner.
        write: if p.can_at(name, Endpoint::Update, Level::Write) {
            p.view(name, Endpoint::Update)
        } else {
            use sparkles::access::{GraphAccess, Graphs};
            Some(Arc::new(GraphAccess::graphs(
                Graphs::none(),
                Graphs::none(),
            )))
        },
        read: p.view(name, Endpoint::Query),
    }
}

/// Runs of a reserved kind, those of Git sync (F25 Phase 3) and of source mirrors (C30),
/// are submitted and claimed only by their own routes and workers, never through the
/// generic routes.
fn reserved_kind() -> crate::http::ApiError {
    err_code(
        StatusCode::FORBIDDEN,
        "reserved-job-kind",
        "the server reserves this job operation for a dedicated worker",
    )
}

fn refuse_reserved_definition(ds: &sparkles::Dataset, definition: &str) -> ApiResult<()> {
    let settings = ds.jobs().settings()?.settings;
    if settings
        .definitions
        .get(definition)
        .is_some_and(|d| sparkles::jobs::reserved_kind(&d.kind))
    {
        return Err(reserved_kind());
    }
    Ok(())
}

/// The definitions a generic claim may take: those it names or, when it names none,
/// every definition that is not reserved. `None` when nothing is left to claim.
fn generic_claim_definitions(
    jobs: &sparkles::jobs::Jobs,
    asked: &[String],
) -> ApiResult<Option<Vec<String>>> {
    let settings = jobs.settings()?.settings;
    let reserved = |name: &String| {
        settings.definitions.get(name).is_some_and(|d| {
            sparkles::jobs::reserved_kind(&d.kind) || d.kind == sparkles::jobs::KIND_ANALYSIS
        })
    };
    if asked.iter().any(reserved) {
        return Err(reserved_kind());
    }
    if !asked.is_empty() {
        return Ok(Some(asked.to_vec()));
    }
    if !settings.definitions.keys().any(reserved) {
        return Ok(Some(Vec::new()));
    }
    let open: Vec<String> = settings
        .definitions
        .keys()
        .filter(|n| !reserved(n))
        .cloned()
        .collect();
    Ok((!open.is_empty()).then_some(open))
}

pub fn has_durable_identity(p: &Principal) -> bool {
    p.info.static_token
        || (p.info.token_id.is_none()
            && matches!(p.kind, Kind::Local | Kind::Anonymous | Kind::User))
}

fn parse<T: for<'de> Deserialize<'de>>(bytes: &[u8], what: &str) -> ApiResult<T> {
    if bytes.len() > MAX_BODY_BYTES {
        return Err(err(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("a job request holds at most {MAX_BODY_BYTES} bytes"),
        ));
    }
    let value: J = serde_json::from_slice(bytes).map_err(|e| {
        err_code(
            StatusCode::BAD_REQUEST,
            "invalid-request",
            format!("invalid {what}: {e}"),
        )
    })?;
    if let Some(f) = value.get("format")
        && !f.is_null()
        && f.as_u64() != Some(1)
    {
        return Err(err_code(
            StatusCode::BAD_REQUEST,
            "unsupported-format",
            format!("a job request has format 1, not {f}"),
        ));
    }
    typed(value, what)
}

fn typed<T: for<'de> Deserialize<'de>>(value: J, what: &str) -> ApiResult<T> {
    serde_json::from_value(value).map_err(|e| {
        err_code(
            StatusCode::BAD_REQUEST,
            "invalid-request",
            format!("invalid {what}: {e}"),
        )
    })
}

fn run_id(id: &str) -> ApiResult<Uuid> {
    Uuid::parse_str(id).map_err(|_| err(StatusCode::NOT_FOUND, "no such run"))
}

fn lease(headers: &HeaderMap) -> ApiResult<String> {
    let value = headers.get(LEASE_HEADER).ok_or_else(|| {
        err_code(
            StatusCode::UNAUTHORIZED,
            "lease-missing",
            "the Sparkles-Job-Lease header carries the lease token",
        )
    })?;
    let token = value
        .to_str()
        .map_err(|_| err(StatusCode::BAD_REQUEST, "the lease token is not ASCII"))?;
    if token.is_empty() || token.len() > 256 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "the lease token is empty or too long",
        ));
    }
    Ok(token.to_string())
}

fn writable(st: &AppState) -> ApiResult<()> {
    if st.read_only {
        return Err(crate::config::Refusal::ServerReadOnly.into());
    }
    Ok(())
}

fn settings_json(status: sparkles::jobs::SettingsStatus) -> J {
    json!({
        "settings": status.settings,
        "digest": status.digest,
        "revision": status.revision,
        "control": status.control,
        "revisions": status.revisions,
        "terminalRetentionMs": sparkles::jobs::RETENTION_MS,
    })
}

async fn get_settings(State(st): St, Path(name): Path<String>) -> ApiResult<Json<J>> {
    let ds = main_dataset(&st, &name)?;
    let status = blocking(move || Ok(ds.dataset.jobs().settings()?)).await?;
    Ok(Json(settings_json(status)))
}

/// The `expect` member of a settings request. A server that does not know it refuses the
/// request, so a client never mistakes an unconditional write for a conditional one.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExpectedSettings {
    #[serde(default)]
    revision: Option<u64>,
    #[serde(default)]
    idle_analysis: Option<String>,
}

async fn put_settings(
    State(st): St,
    Path(name): Path<String>,
    AdminBody(bytes): AdminBody,
) -> ApiResult<Json<J>> {
    writable(&st)?;
    let mut body: J = parse(&bytes, "jobs settings")?;
    let expected: ExpectedSettings = match body.as_object_mut().and_then(|o| o.remove("expect")) {
        Some(expect) => typed(expect, "expected jobs settings")?,
        None => ExpectedSettings::default(),
    };
    let fence = SettingsFence {
        revision: expected.revision,
        idle_analysis: expected.idle_analysis,
    };
    let settings: Settings = typed(body, "jobs settings")?;
    let ds = main_dataset(&st, &name)?;
    let status = blocking(move || Ok(ds.dataset.jobs().configure_when(&settings, &fence)?)).await?;
    Ok(Json(settings_json(status)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SubmitRequest {
    #[serde(default, rename = "format")]
    _format: Option<u32>,
    definition: String,
    #[serde(default)]
    payload: J,
    idempotency_key: String,
    #[serde(default)]
    checkpoint: Option<String>,
    #[serde(default)]
    inputs: Vec<InputRef>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    expected_revision: Option<String>,
    #[serde(default)]
    expected_predecessor: Option<Uuid>,
}

/// A commit a run reads, by its branch id and sequence number.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InputRef {
    branch_id: Uuid,
    seq: u64,
}

fn require_resolvable_submitter(st: &AppState, caller: &Caller) -> ApiResult<()> {
    // A scoped token may submit as its owner. Outbox authority has a separate,
    // stricter credential check.
    if durable_principal(st, caller.principal.as_str()).is_none() {
        return Err(err_code(
            StatusCode::FORBIDDEN,
            "not-permitted",
            "the server must be able to resolve the submitter after the request ends",
        ));
    }
    Ok(())
}

async fn submit(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    AdminBody(bytes): AdminBody,
) -> ApiResult {
    writable(&st)?;
    let r: SubmitRequest = parse(&bytes, "submission")?;
    let ds = main_dataset(&st, &name)?;
    let c = caller(&st, &name, &p);
    #[cfg(feature = "ontology")]
    let dataset_name = name.clone();
    let fence = SubmissionFence {
        revision: r.expected_revision,
        predecessor: r.expected_predecessor,
    };
    let submission = Submission {
        definition: r.definition,
        payload: r.payload,
        idempotency_key: r.idempotency_key,
        checkpoint: r.checkpoint,
        inputs: r
            .inputs
            .into_iter()
            .map(|i| sparkles::branch::CommitRef {
                branch_id: i.branch_id,
                seq: i.seq,
            })
            .collect(),
        message: r.message,
        retry_of: None,
    };
    let s = blocking(move || {
        require_resolvable_submitter(&st, &c)?;
        #[cfg(feature = "ontology")]
        classify::check_submission(&st, &ds, &dataset_name, &submission.definition, &p)?;
        refuse_reserved_definition(&ds.dataset, &submission.definition)?;
        Ok(ds
            .dataset
            .jobs()
            .submit_when(&submission, &c, has_durable_identity(&p), &fence)?)
    })
    .await?;
    let location = format!("/api/v1/datasets/{name}/jobs/{}", s.run);
    let status = if s.replayed {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    Ok((status, [(header::LOCATION, location)], Json(json!(s))).into_response())
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ListQuery {
    cursor: Option<u64>,
    state: Option<RunState>,
    definition: Option<String>,
    limit: Option<usize>,
}

async fn list(
    State(st): St,
    Path(name): Path<String>,
    Query(q): Query<ListQuery>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    let ds = main_dataset(&st, &name)?;
    let c = caller(&st, &name, &p);
    let filter = ListFilter {
        state: q.state,
        definition: q.definition,
        limit: q.limit,
    };
    let page = blocking(move || Ok(ds.dataset.jobs().list_page(&filter, &c, q.cursor)?)).await?;
    let _hold = authority_hold(&st);
    if !st.access_current(&p) {
        return Err(err(
            StatusCode::FORBIDDEN,
            "job inspection authority changed",
        ));
    }
    Ok(Json(json!(page)))
}

async fn get_run(
    State(st): St,
    Path((name, id)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    let id = run_id(&id)?;
    let ds = main_dataset(&st, &name)?;
    let c = caller(&st, &name, &p);
    let run = blocking(move || {
        let jobs = ds.dataset.jobs();
        let Some(run) = jobs.get(id, &c)? else {
            return Ok(None);
        };
        let mut response = json!(run);
        if run.kind == sparkles::jobs::KIND_ANALYSIS {
            let Some(status) = jobs.analysis_status(id, &c)? else {
                return Ok(None);
            };
            let _hold = authority_hold(&st);
            if !st.access_current(&p) {
                return Ok(None);
            }
            response["analysis"] = json!(status);
        }
        Ok(Some(response))
    })
    .await?;
    match run {
        Some(run) => Ok(Json(run)),
        None => Err(err(StatusCode::NOT_FOUND, "no such run")),
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ClaimRequest {
    #[serde(default, rename = "format")]
    _format: Option<u32>,
    #[serde(default)]
    definitions: Vec<String>,
}

async fn claim(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    AdminBody(bytes): AdminBody,
) -> ApiResult {
    writable(&st)?;
    let r: ClaimRequest = if bytes.is_empty() {
        ClaimRequest::default()
    } else {
        parse(&bytes, "claim")?
    };
    let ds = main_dataset(&st, &name)?;
    let c = caller(&st, &name, &p);
    let claimed = blocking(move || {
        let jobs = ds.dataset.jobs();
        let Some(definitions) = generic_claim_definitions(&jobs, &r.definitions)? else {
            return Ok(None);
        };
        if st.phase() == crate::obs::Phase::Draining {
            return Err(err(StatusCode::SERVICE_UNAVAILABLE, "server draining"));
        }
        let result = jobs.claim_kind_with_fence(
            &definitions,
            &c,
            sparkles::jobs::KIND_QUADS,
            |id, graphs| {
                let hold = publication_authority(&st, &name, &p, false, None)?;
                if st.phase() == crate::obs::Phase::Draining {
                    return Err(sparkles::Error::Cancelled);
                }
                Ok(submitter_writes(&st, &name, id, graphs).then_some(hold))
            },
        );
        if matches!(result, Err(sparkles::Error::Cancelled)) {
            return Err(err(StatusCode::SERVICE_UNAVAILABLE, "server draining"));
        }
        Ok(result?)
    })
    .await?;
    match claimed {
        Some(claimed) => Ok(Json(json!(claimed)).into_response()),
        None => Ok(StatusCode::NO_CONTENT.into_response()),
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RenewRequest {
    #[serde(default, rename = "format")]
    _format: Option<u32>,
    #[serde(default)]
    extend_ms: Option<u64>,
    #[serde(default)]
    expected_version: Option<u64>,
}

async fn renew(
    State(st): St,
    Path((name, id)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    headers: HeaderMap,
    AdminBody(bytes): AdminBody,
) -> ApiResult<Json<J>> {
    writable(&st)?;
    let id = run_id(&id)?;
    let token = lease(&headers)?;
    let r: RenewRequest = if bytes.is_empty() {
        RenewRequest::default()
    } else {
        parse(&bytes, "renewal")?
    };
    let ds = main_dataset(&st, &name)?;
    let c = caller(&st, &name, &p);
    let renewed = blocking(move || {
        Ok(ds
            .dataset
            .jobs()
            .renew(id, &token, r.extend_ms, r.expected_version, &c)?)
    })
    .await?;
    Ok(Json(json!(renewed)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PublishRequest {
    #[serde(default, rename = "format")]
    _format: Option<u32>,
    operation: Uuid,
    #[serde(default)]
    expected_version: Option<u64>,
    /// N-Quads lines, one quad each, in the definition's graphs.
    #[serde(default)]
    insert: Vec<String>,
    #[serde(default)]
    delete: Vec<String>,
    #[serde(default)]
    checkpoint: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    deliveries: Vec<sparkles::jobs::DeliveryInput>,
}

fn parse_quads(field: &str, lines: &[String]) -> ApiResult<Vec<oxrdf::Quad>> {
    let mut out = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        let text = format!("{line}\n");
        let mut quads =
            oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::NQuads).for_slice(text.as_bytes());
        let quad = match quads.next() {
            Some(Ok(q)) => q,
            Some(Err(e)) => {
                return Err(err_code(
                    StatusCode::BAD_REQUEST,
                    "invalid-request",
                    format!("{field}[{i}]: {e}"),
                ));
            }
            None => {
                return Err(err_code(
                    StatusCode::BAD_REQUEST,
                    "invalid-request",
                    format!("{field}[{i}]: expected one quad"),
                ));
            }
        };
        if quads.next().is_some() {
            return Err(err_code(
                StatusCode::BAD_REQUEST,
                "invalid-request",
                format!("{field}[{i}]: expected one quad"),
            ));
        }
        out.push(quad);
    }
    Ok(out)
}

async fn publish(
    State(st): St,
    Path((name, id)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    headers: HeaderMap,
    AdminBody(bytes): AdminBody,
) -> ApiResult<Json<J>> {
    writable(&st)?;
    let id = run_id(&id)?;
    let token = lease(&headers)?;
    let r: PublishRequest = parse(&bytes, "publication")?;
    let mut publication = Publication::new(r.operation);
    publication.expected_version = r.expected_version;
    publication.insert = parse_quads("insert", &r.insert)?;
    publication.delete = parse_quads("delete", &r.delete)?;
    publication.checkpoint = r.checkpoint;
    publication.message = r.message;
    publication.deliveries = r.deliveries;
    let ds = main_dataset(&st, &name)?;
    let c = caller(&st, &name, &p);
    let read = delivery_read_access(&p, &name);
    let with_deliveries = !publication.deliveries.is_empty();
    let published = blocking(move || {
        Ok(ds.dataset.jobs().publish_with_delivery_fence(
            id,
            &token,
            &publication,
            &c,
            &read,
            |submitter| publication_authority(&st, &name, &p, with_deliveries, submitter),
        )?)
    })
    .await?;
    Ok(Json(json!(published)))
}

fn authority_hold(st: &AppState) -> Option<sparkles::access::authority::AuthorityHold> {
    #[cfg(feature = "auth")]
    let hold = st
        .auth
        .as_ref()
        .map(|auth| auth.authority_registry().begin_hold());
    #[cfg(not(feature = "auth"))]
    let hold = {
        let _ = st;
        None
    };
    hold
}

fn submitter_writes(st: &AppState, name: &str, id: &oxrdf::NamedNode, graphs: &[String]) -> bool {
    durable_principal(st, id.as_str()).is_some_and(|p| delivery_write_access(&p, name, graphs))
}

/// Order revocation and policy reload against the commit, without holding the
/// registry while waiting for the dataset writer.
#[doc(hidden)]
pub fn publication_authority(
    st: &AppState,
    name: &str,
    p: &Principal,
    with_deliveries: bool,
    submitter: Option<(&oxrdf::NamedNode, &[String])>,
) -> sparkles::Result<Option<sparkles::access::authority::AuthorityHold>> {
    let hold = authority_hold(st);
    if !st.access_current(p) {
        return Err(sparkles::managed::ManagedError::error(
            sparkles::managed::ManagedErrorKind::AuthorityChanged,
            "authorization changed before the job published",
        ));
    }
    if submitter.is_some_and(|(id, graphs)| !submitter_writes(st, name, id, graphs)) {
        return Err(sparkles::Error::NotPermitted(
            "the submitter no longer has the definition's current write grants".into(),
        ));
    }
    if with_deliveries
        && (!has_durable_identity(p)
            || durable_principal(st, crate::evidence::principal_iri(p).as_str()).is_none())
    {
        return Err(sparkles::Error::NotPermitted(
            "outbox publication requires a durable publisher with current grants".into(),
        ));
    }
    Ok(hold)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FailRequest {
    #[serde(default, rename = "format")]
    _format: Option<u32>,
    #[serde(default)]
    transient: bool,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    retry_after_ms: Option<u64>,
    #[serde(default)]
    expected_version: Option<u64>,
}

async fn fail(
    State(st): St,
    Path((name, id)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    headers: HeaderMap,
    AdminBody(bytes): AdminBody,
) -> ApiResult<Json<J>> {
    writable(&st)?;
    let id = run_id(&id)?;
    let token = lease(&headers)?;
    let r: FailRequest = parse(&bytes, "failure")?;
    let failure = Failure {
        transient: r.transient,
        reason: r.reason,
        retry_after_ms: r.retry_after_ms,
    };
    let ds = main_dataset(&st, &name)?;
    let c = caller(&st, &name, &p);
    let view = blocking(move || {
        Ok(ds
            .dataset
            .jobs()
            .fail(id, &token, &failure, r.expected_version, &c)?)
    })
    .await?;
    Ok(Json(json!(view)))
}

async fn cancel(
    State(st): St,
    Path((name, id)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    writable(&st)?;
    let id = run_id(&id)?;
    let ds = main_dataset(&st, &name)?;
    let c = caller(&st, &name, &p);
    let view = blocking(move || Ok(ds.dataset.jobs().cancel(id, &c)?)).await?;
    Ok(Json(json!(view)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RetryRequest {
    #[serde(default, rename = "format")]
    _format: Option<u32>,
    idempotency_key: String,
}

async fn retry(
    State(st): St,
    Path((name, id)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    AdminBody(bytes): AdminBody,
) -> ApiResult {
    writable(&st)?;
    let id = run_id(&id)?;
    let r: RetryRequest = parse(&bytes, "retry")?;
    let ds = main_dataset(&st, &name)?;
    let c = caller(&st, &name, &p);
    #[cfg(feature = "ontology")]
    let dataset_name = name.clone();
    let s = blocking(move || {
        let jobs = ds.dataset.jobs();
        require_resolvable_submitter(&st, &c)?;
        // the run's own kind, and the kind its definition has now, which its
        // successor would take
        if let Some(view) = jobs.get(id, &c)? {
            if sparkles::jobs::reserved_kind(&view.kind) {
                return Err(reserved_kind());
            }
            refuse_reserved_definition(&ds.dataset, &view.definition)?;
            #[cfg(feature = "ontology")]
            classify::check_submission(&st, &ds, &dataset_name, &view.definition, &p)?;
        }
        Ok(ds.dataset.jobs().retry_with_delivery_authority(
            id,
            &r.idempotency_key,
            &c,
            has_durable_identity(&p),
        )?)
    })
    .await?;
    let location = format!("/api/v1/datasets/{name}/jobs/{}", s.run);
    Ok((
        StatusCode::ACCEPTED,
        [(header::LOCATION, location)],
        Json(json!(s)),
    )
        .into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecoverRequest {
    #[serde(default, rename = "format")]
    _format: Option<u32>,
    /// the paused runs of the restored set to resume
    #[serde(default)]
    resume: Vec<Uuid>,
}

async fn recover(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    AdminBody(bytes): AdminBody,
) -> ApiResult<Json<J>> {
    writable(&st)?;
    let r: RecoverRequest = parse(&bytes, "recovery")?;
    let ds = main_dataset(&st, &name)?;
    let c = caller(&st, &name, &p);
    let status = blocking(move || Ok(ds.dataset.jobs().resume(&r.resume, &c)?)).await?;
    Ok(Json(json!(status)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DeliveryQuery {
    after: Option<Uuid>,
    #[serde(default = "default_delivery_limit")]
    limit: usize,
}

fn default_delivery_limit() -> usize {
    100
}

async fn deliveries(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    Query(query): Query<DeliveryQuery>,
) -> ApiResult<Json<J>> {
    let ds = main_dataset(&st, &name)?;
    let c = caller(&st, &name, &p);
    let rows =
        blocking(move || Ok(ds.dataset.jobs().deliveries(query.after, query.limit, &c)?)).await?;
    Ok(Json(json!(rows)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DeliveryDecision {
    #[serde(default, rename = "format")]
    _format: Option<u32>,
    discard: bool,
}

async fn resolve_delivery(
    State(st): St,
    Path((name, id)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    AdminBody(bytes): AdminBody,
) -> ApiResult<Json<J>> {
    writable(&st)?;
    let id = Uuid::parse_str(&id).map_err(|_| {
        err_code(
            StatusCode::BAD_REQUEST,
            "invalid-request",
            "invalid delivery UUID",
        )
    })?;
    let decision: DeliveryDecision = parse(&bytes, "delivery decision")?;
    let ds = main_dataset(&st, &name)?;
    let c = caller(&st, &name, &p);
    let row = blocking(move || {
        Ok(ds
            .dataset
            .jobs()
            .resolve_delivery(id, decision.discard, &c)?)
    })
    .await?;
    Ok(Json(json!(row)))
}

async fn recurring(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    let ds = main_dataset(&st, &name)?;
    let c = caller(&st, &name, &p);
    let jobs = blocking(move || Ok(ds.dataset.jobs().recurring(&c)?)).await?;
    Ok(Json(json!(jobs)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecurringRequest {
    #[serde(default, rename = "format")]
    _format: Option<u32>,
    definition: sparkles::jobs::RecurringDefinition,
}

async fn put_recurring(
    State(st): St,
    Path((name, schedule)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    AdminBody(bytes): AdminBody,
) -> ApiResult<Json<J>> {
    writable(&st)?;
    let request: RecurringRequest = parse(&bytes, "recurring job")?;
    let ds = main_dataset(&st, &name)?;
    let c = caller(&st, &name, &p);
    let job = blocking(move || {
        refuse_reserved_definition(&ds.dataset, &request.definition.definition)?;
        Ok(ds
            .dataset
            .jobs()
            .put_recurring(&schedule, &request.definition, &c)?)
    })
    .await?;
    Ok(Json(json!(job)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecurringDecision {
    #[serde(default, rename = "format")]
    _format: Option<u32>,
    paused: bool,
}

async fn pause_recurring(
    State(st): St,
    Path((name, schedule)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    AdminBody(bytes): AdminBody,
) -> ApiResult<Json<J>> {
    writable(&st)?;
    let decision: RecurringDecision = parse(&bytes, "recurring job decision")?;
    let ds = main_dataset(&st, &name)?;
    let c = caller(&st, &name, &p);
    let job = blocking(move || {
        Ok(ds
            .dataset
            .jobs()
            .pause_recurring(&schedule, decision.paused, &c)?)
    })
    .await?;
    Ok(Json(json!(job)))
}

async fn delete_recurring(
    State(st): St,
    Path((name, schedule)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
) -> ApiResult<StatusCode> {
    writable(&st)?;
    let ds = main_dataset(&st, &name)?;
    let c = caller(&st, &name, &p);
    blocking(move || Ok(ds.dataset.jobs().delete_recurring(&schedule, &c)?)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Only identities whose grants can be resolved without a submitted credential
/// may authorize work when the submitting request is gone.
pub fn durable_principal(st: &AppState, id: &str) -> Option<Principal> {
    #[cfg(feature = "auth")]
    if let Some(auth) = &st.auth {
        let name = id.strip_prefix("urn:x-sparkles:principal:")?;
        let name = percent_encoding::percent_decode_str(name)
            .decode_utf8()
            .ok()?;
        let p = if let Some(user) = name.strip_prefix("user:") {
            auth.user_principal(user)?
        } else if let Some(token) = name.strip_prefix("token:") {
            auth.configured_token_principal(token)?
        } else if name == "anonymous" {
            auth.anonymous_principal()
        } else {
            return None;
        };
        return (crate::evidence::principal_iri(&p).as_str() == id).then_some(p);
    }
    let _ = st;
    (id == "urn:x-sparkles:principal:local").then(Principal::local)
}

#[doc(hidden)]
pub fn delivery_read_access(p: &Principal, name: &str) -> DeliveryReadAccess {
    if !p.can_at(name, Endpoint::Query, Level::Read) {
        return DeliveryReadAccess::Denied;
    }
    // Unbound snapshot-dependent guards deny the footprint until an authorized fetch.
    p.view(name, Endpoint::Query)
        .map_or(DeliveryReadAccess::All, DeliveryReadAccess::Graphs)
}

fn delivery_write_access(p: &Principal, name: &str, graphs: &[String]) -> bool {
    p.can_at(name, Endpoint::Update, Level::Write)
        && p.view(name, Endpoint::Update).is_none_or(|view| {
            view.triples.is_none() && graphs.iter().all(|g| view.writable_iri(g))
        })
}

#[doc(hidden)]
pub fn delivery_outcome(
    st: &Arc<AppState>,
    name: &str,
    event: &sparkles::jobs::DeliveryEvent,
    epoch: u64,
) -> sparkles::jobs::DeliveryOutcome {
    use sparkles::jobs::DeliveryOutcome;
    let interrupted = || {
        epoch & 1 != 0 || epoch != st.access_epoch() || st.phase() == crate::obs::Phase::Draining
    };
    if interrupted() {
        return DeliveryOutcome::Release;
    }
    let can_write = |p: &Principal| delivery_write_access(p, name, &event.graphs);
    let authorized = durable_principal(st, event.sender.as_str())
        .is_some_and(|p| can_write(&p) && delivery_read_access(&p, name).allows_event(event))
        && durable_principal(st, event.submitter.as_str()).is_some_and(|p| can_write(&p))
        && durable_principal(st, &event.destination.recipient)
            .is_some_and(|p| delivery_read_access(&p, name).allows_event(event));
    if interrupted() {
        DeliveryOutcome::Release
    } else if authorized {
        crate::notify::durable_webhook(st, name, event, epoch)
    } else {
        DeliveryOutcome::Pause
    }
}

#[doc(hidden)]
pub fn dispatch_delivery(
    st: &Arc<AppState>,
    name: &str,
    jobs: &sparkles::jobs::Jobs,
) -> sparkles::Result<bool> {
    let dispatcher = Caller::admin(oxrdf::NamedNode::new_unchecked(
        "urn:x-sparkles:jobs:dispatcher",
    ));
    let Some(claim) =
        jobs.claim_delivery_with_fence(&dispatcher, || st.phase() != crate::obs::Phase::Draining)?
    else {
        return Ok(false);
    };
    let Some(event) = jobs.delivery_event(&claim, &dispatcher)? else {
        return Ok(true);
    };
    let outcome = delivery_outcome(st, name, &event, st.access_epoch());
    jobs.finish_delivery(&claim, &dispatcher, outcome)?;
    // A fresh tick will recheck grants after a pre-send interruption.
    Ok(!matches!(outcome, sparkles::jobs::DeliveryOutcome::Release))
}

fn ticker() -> tokio::time::Interval {
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ticker
}

fn ready(st: &AppState) -> bool {
    crate::lifecycle::background_ready(st)
}

fn tick_schedules(st: &AppState, sweep: bool) {
    for (name, ds) in st.datasets() {
        if !ready(st) {
            break;
        }
        let epoch = st.access_epoch();
        let jobs = ds.dataset.jobs();
        if sweep
            && ds.dataset.store().control_enabled()
            && let Err(error) = jobs.collect_terminal()
            && jobs.settings().is_ok_and(|s| s.settings.enabled)
        {
            tracing::warn!(target: "sparkles::jobs", dataset = %name, %error, "job retention failed");
        }
        let result = jobs.schedule_due_with_fence(
            |id| {
                let p = durable_principal(st, id.as_str())?;
                p.can_at(&name, Endpoint::Update, Level::Write)
                    .then(|| caller(st, &name, &p))
            },
            || epoch & 1 == 0 && epoch == st.access_epoch() && ready(st),
        );
        if let Err(e) = result {
            tracing::warn!(target: "sparkles::jobs", dataset = %name, error = %e, "recurring jobs tick failed");
        }
    }
}

const DISPATCH_CONCURRENCY: usize = 8;
const DISPATCH_BATCH: usize = 16;

fn dispatch_batch(st: &Arc<AppState>, name: &str, jobs: &sparkles::jobs::Jobs) {
    for _ in 0..DISPATCH_BATCH {
        if !ready(st) {
            break;
        }
        match dispatch_delivery(st, name, jobs) {
            Ok(true) => {}
            Ok(false) => break,
            Err(error) => {
                tracing::warn!(target: "sparkles::jobs", dataset = %name, %error, "durable delivery tick failed");
                break;
            }
        }
    }
}

mod analysis;

pub fn spawn(st: &Arc<AppState>) {
    if st.read_only {
        return;
    }
    #[cfg(feature = "ontology")]
    classify::spawn(st);
    analysis::spawn(st);
    let weak = Arc::downgrade(st);
    // Keep potentially expensive retained-history reads off the jobs ticker.
    // Each pass finishes before another starts and releases its worker on drain.
    let evidence = weak.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(300));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let Some(st) = evidence.upgrade() else { break };
            if st.phase() == crate::obs::Phase::Draining {
                break;
            }
            if ready(&st)
                && let Some(permit) = st.workers.enter()
                && let Err(error) = tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    for name in st.datasets().into_keys().collect::<Vec<_>>() {
                        if !ready(&st) { break; }
                        let Some(ds) = st.get(&name) else { continue };
                        if let Err(error) = sparkles::evidence::propose::reconcile_scheduled(&st.catalog, &ds.dataset)
                            && !matches!(error, sparkles::Error::WriterBusy | sparkles::Error::Timeout)
                        {
                            tracing::warn!(target: "sparkles::evidence", dataset = %name, %error, "scheduled hold reconciliation failed");
                        }
                    }
                }).await
            {
                tracing::warn!(target: "sparkles::evidence", %error, "scheduled hold reconciliation task failed");
            }
        }
    });
    let scheduler = weak.clone();
    tokio::spawn(async move {
        let mut ticker = ticker();
        let mut next_sweep = tokio::time::Instant::now();
        loop {
            ticker.tick().await;
            let sweep = tokio::time::Instant::now() >= next_sweep;
            if sweep {
                next_sweep = tokio::time::Instant::now() + Duration::from_secs(60);
            }
            let Some(st) = scheduler.upgrade() else { break };
            if st.phase() == crate::obs::Phase::Draining {
                break;
            }
            if ready(&st)
                && let Some(permit) = st.workers.enter()
                && let Err(error) = tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    tick_schedules(&st, sweep);
                    drop(st);
                })
                .await
            {
                tracing::warn!(target: "sparkles::jobs", %error, "recurring jobs task failed");
            }
        }
    });
    tokio::spawn(async move {
        use std::ops::Bound::{Excluded, Unbounded};
        let mut ticker = ticker();
        let mut tasks = tokio::task::JoinSet::new();
        let mut names = HashMap::new();
        let mut cursor = String::new();
        loop {
            ticker.tick().await;
            while let Some(result) = tasks.try_join_next_with_id() {
                let id = match result {
                    Ok((id, ())) => id,
                    Err(error) => {
                        tracing::warn!(target: "sparkles::jobs", %error, "durable delivery task failed");
                        error.id()
                    }
                };
                names.remove(&id);
            }
            let Some(st) = weak.upgrade() else { break };
            if st.phase() == crate::obs::Phase::Draining {
                break;
            }
            if !ready(&st) || tasks.len() >= DISPATCH_CONCURRENCY {
                continue;
            }
            let datasets = st.datasets();
            // Resume after the last admitted dataset, so a continuously busy
            // prefix of the dataset list cannot starve the rest of the catalog.
            let start = cursor.clone();
            let rotated = datasets
                .range::<String, _>((Excluded(&start), Unbounded))
                .chain(datasets.range::<String, _>(..=&start));
            for (name, ds) in rotated {
                if tasks.len() >= DISPATCH_CONCURRENCY {
                    break;
                }
                let jobs = ds.dataset.jobs();
                if !names.values().any(|active| active == name)
                    && jobs.has_active_deliveries().unwrap_or(true)
                {
                    cursor.clone_from(name);
                    let (st, name) = (st.clone(), name.clone());
                    let active_name = name.clone();
                    let Some(permit) = st.workers.enter() else {
                        break;
                    };
                    let task = tasks.spawn_blocking(move || {
                        let _permit = permit;
                        dispatch_batch(&st, &name, &jobs);
                        drop((jobs, st));
                    });
                    names.insert(task.id(), active_name);
                }
            }
        }
        // Allow a claimed event to finish or release on a graceful drain.
        while let Some(result) = tasks.join_next().await {
            if let Err(error) = result {
                tracing::warn!(target: "sparkles::jobs", %error, "durable delivery task failed");
            }
        }
    });
}

#[cfg(feature = "ontology")]
pub mod classify;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_and_cursor_pages_match_the_closed_job_schemas() {
        let ds = sparkles::Dataset::memory();
        let jobs = ds.jobs();
        let config = serde_json::from_value(json!({
            "format": 1, "profile": 1, "enabled": true,
            "maxQueuedPerPrincipal": 2, "maxRetainedPerPrincipal": 3,
            "definitions": {"collect": {"kind": "quads", "graphs": ["urn:g"]}}
        }))
        .unwrap();
        let status = settings_json(jobs.configure(&config).unwrap());
        let doc = crate::openapi::build("test");
        let check = |name: &str, body: &J| {
            let schema = &doc["components"]["schemas"][name];
            assert_eq!(
                sparkles_openapi::mismatch(&doc, schema, body, "$"),
                None,
                "{body}"
            );
        };
        check("JobsSettingsStatus", &status);
        assert_eq!(status["terminalRetentionMs"], sparkles::jobs::RETENTION_MS);
        assert_eq!(status["settings"]["maxQueuedPerPrincipal"], 2);
        assert_eq!(status["settings"]["maxRetainedPerPrincipal"], 3);
        let user = Caller::admin(crate::evidence::principal_iri(&Principal::local()));
        for key in ["first", "second"] {
            jobs.submit(&Submission::new("collect", J::Null, key), &user)
                .unwrap();
        }
        let filter = ListFilter {
            limit: Some(1),
            ..Default::default()
        };
        let first = json!(jobs.list_page(&filter, &user, None).unwrap());
        check("JobRuns", &first);
        let cursor = first["nextCursor"].as_u64().unwrap();
        let last = json!(jobs.list_page(&filter, &user, Some(cursor)).unwrap());
        check("JobRuns", &last);
        assert!(last.get("nextCursor").is_none());
        assert_ne!(first["runs"][0]["id"], last["runs"][0]["id"]);
        let list = &doc["paths"]["/api/v1/datasets/{ds}/jobs"]["get"];
        assert!(
            list["parameters"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["name"] == "cursor"
                    && p["in"] == "query"
                    && p["schema"]["type"] == "integer")
        );
    }

    #[tokio::test]
    async fn analysis_get_and_list_hide_runs_after_access_changes() {
        use crate::auth::{Access, Grants, Scheme};
        use sparkles::jobs::Definition;

        let dir = tempfile::tempdir().unwrap();
        let st = Arc::new(
            AppState::new(dir.path(), Default::default(), Duration::from_secs(30)).unwrap(),
        );
        let ds = st.create("d", crate::state::DbType::Persistent).unwrap();
        let jobs = ds.dataset.jobs();
        let principal = |name: &str, level| {
            Principal::new(
                Kind::User,
                name,
                Scheme::Basic,
                Access::of(Grants {
                    datasets: vec![("d".into(), level)],
                    ..Default::default()
                }),
            )
        };
        let alice = principal("alice", Level::Admin);
        let bob = principal("bob", Level::Admin);
        let owner = caller(&st, "d", &alice);
        let configure = |p: &Principal| {
            let mut settings = Settings {
                enabled: true,
                ..Default::default()
            };
            settings.definitions.insert(
                "count".into(),
                Definition::analysis(
                    crate::evidence::principal_iri(p).as_str().into(),
                    vec!["urn:g".into()],
                ),
            );
            jobs.configure(&settings).unwrap();
        };
        configure(&alice);
        jobs.submit(
            &Submission::new("count", json!({"executor":{"kind":"count"}}), "private"),
            &owner,
        )
        .unwrap();
        let c = jobs.claim(&[], &owner).unwrap().unwrap();
        let candidate = jobs
            .compute_analysis(&c, &owner, &sparkles::task::Control::none())
            .unwrap();
        jobs.publish_analysis(&c, Uuid::new_v4(), &candidate, &owner)
            .unwrap();
        let check = async |p: Principal, visible: bool| {
            let response = get_run(
                State(st.clone()),
                Path(("d".into(), c.run.to_string())),
                Extension(p.clone()),
            )
            .await;
            if visible {
                assert!(response.ok().unwrap().0["analysis"].is_object());
            } else {
                assert!(matches!(response, Err(e) if e.0 == StatusCode::NOT_FOUND));
            }
            let page = list(
                State(st.clone()),
                Path("d".into()),
                Query(ListQuery::default()),
                Extension(p),
            )
            .await
            .ok()
            .unwrap()
            .0;
            assert_eq!(page["runs"].as_array().unwrap().len(), usize::from(visible));
            assert!(page.get("nextCursor").is_none());
        };
        check(alice.clone(), true).await;
        check(bob.clone(), false).await;
        check(alice.clone().hiding_graphs(&["urn:g".into()]), false).await;
        check(principal("alice", Level::Read), false).await;
        configure(&bob);
        check(alice, false).await;
        check(bob, false).await;
    }

    #[tokio::test]
    async fn conditional_requests_are_fenced_by_the_store() {
        use sparkles::jobs::Definition;
        let dir = tempfile::tempdir().unwrap();
        let st = Arc::new(
            AppState::new(dir.path(), Default::default(), Duration::from_secs(30)).unwrap(),
        );
        let ds = st.create("d", crate::state::DbType::Persistent).unwrap();
        let jobs = ds.dataset.jobs();
        let me = caller(&st, "d", &Principal::local());
        let other = Caller::admin(oxrdf::NamedNode::new_unchecked("urn:analyst"));
        let define = |owner: &Caller, graph: &str| {
            let mut settings = Settings {
                enabled: true,
                ..Default::default()
            };
            settings.definitions.insert(
                "count".into(),
                Definition::analysis(owner.principal.as_str().into(), vec![graph.into()]),
            );
            settings
        };
        let put = async |settings: &Settings, expect: J| {
            let mut body = json!(settings);
            body["expect"] = expect;
            let bytes = serde_json::to_vec(&body).unwrap();
            put_settings(State(st.clone()), Path("d".into()), AdminBody(bytes.into())).await
        };
        jobs.configure(&define(&other, "urn:g")).unwrap();
        let read = jobs.settings().unwrap();
        let plan = json!({"executor":{"kind":"count"}});
        let private = jobs
            .submit(&Submission::new("count", plan.clone(), "private"), &other)
            .unwrap()
            .run;
        // the caller cannot see the run, and its edit is still refused
        assert!(jobs.get(private, &me).unwrap().is_none());
        let edited = define(&me, "urn:more");
        let expect = json!({"revision": read.revision, "idleAnalysis": "count"});
        let refused = put(&edited, expect.clone()).await;
        assert!(matches!(refused, Err(e) if e.0 == StatusCode::CONFLICT));
        assert_eq!(jobs.settings().unwrap(), read);
        let unknown = put(&edited, json!({"idle": "count"})).await;
        assert!(matches!(unknown, Err(e) if e.0 == StatusCode::BAD_REQUEST));
        jobs.cancel(private, &me).unwrap();
        assert!(put(&edited, expect.clone()).await.is_ok());
        let stale = put(&edited, expect).await;
        assert!(matches!(stale, Err(e) if e.0 == StatusCode::CONFLICT));

        let revision = jobs.settings().unwrap().revisions["count"].clone();
        let post = async |key: &str, revision: &str, predecessor: Uuid| {
            let body = json!({
                "definition": "count", "payload": plan, "idempotencyKey": key,
                "expectedRevision": revision, "expectedPredecessor": predecessor,
            });
            let bytes = serde_json::to_vec(&body).unwrap();
            submit(
                State(st.clone()),
                Path("d".into()),
                Extension(Principal::local()),
                AdminBody(bytes.into()),
            )
            .await
        };
        for (revision, predecessor) in [
            (revision.as_str(), Uuid::new_v4()),
            ("sha256:other", private),
        ] {
            let refused = post("next", revision, predecessor).await;
            assert!(matches!(refused, Err(e) if e.0 == StatusCode::CONFLICT));
        }
        let accepted = post("next", &revision, private).await.ok().unwrap();
        assert_eq!(accepted.status(), StatusCode::ACCEPTED);

        // a removed definition conflicts only with a request that names its revision
        let mut removed = jobs.settings().unwrap().settings;
        removed.definitions.clear();
        jobs.configure(&removed).unwrap();
        let refused = post("removed", &revision, private).await;
        assert!(matches!(refused, Err(e) if e.0 == StatusCode::CONFLICT));
        let body = json!({"definition": "count", "payload": plan, "idempotencyKey": "removed"});
        let refused = submit(
            State(st.clone()),
            Path("d".into()),
            Extension(Principal::local()),
            AdminBody(serde_json::to_vec(&body).unwrap().into()),
        )
        .await;
        assert!(matches!(refused, Err(e) if e.0 == StatusCode::NOT_FOUND));
    }

    #[tokio::test]
    async fn an_admin_can_cancel_a_private_lease_without_inspecting_it() {
        use sparkles::jobs::Definition;
        let dir = tempfile::tempdir().unwrap();
        let st = Arc::new(
            AppState::new(dir.path(), Default::default(), Duration::from_secs(30)).unwrap(),
        );
        let ds = st.create("d", crate::state::DbType::Persistent).unwrap();
        let jobs = ds.dataset.jobs();
        let owner = Caller::admin(oxrdf::NamedNode::new_unchecked("urn:analyst"));
        let mut settings = Settings {
            enabled: true,
            ..Default::default()
        };
        settings.definitions.insert(
            "private".into(),
            Definition::analysis(owner.principal.as_str().into(), vec!["urn:private".into()]),
        );
        jobs.configure(&settings).unwrap();
        jobs.submit(
            &Submission::new("private", json!({"executor":{"kind":"count"}}), "private"),
            &owner,
        )
        .unwrap();
        let lease = jobs.claim(&[], &owner).unwrap().unwrap();
        let admin = Principal::local();
        let path = || Path(("d".into(), lease.run.to_string()));
        let response = cancel(State(st.clone()), path(), Extension(admin.clone()))
            .await
            .ok()
            .unwrap()
            .0;
        let doc = crate::openapi::build("test");
        assert_eq!(
            sparkles_openapi::mismatch(
                &doc,
                &doc["components"]["schemas"]["JobRun"],
                &response,
                "$"
            ),
            None
        );
        assert_eq!(response["id"], lease.run.to_string());
        assert_eq!(response["state"], "cancelled");
        for field in [
            "definition",
            "revision",
            "kind",
            "principal",
            "payloadDigest",
        ] {
            assert_eq!(response[field], "");
        }
        for field in ["analysis", "attempt", "checkpoint", "publication", "reason"] {
            assert!(response.get(field).is_none());
        }
        assert_eq!(response["inputs"], json!([]));
        assert!(
            matches!(get_run(State(st), path(), Extension(admin)).await, Err(e) if e.0 == StatusCode::NOT_FOUND)
        );
        assert!(
            jobs.renew(lease.run, &lease.token, None, None, &owner)
                .is_err()
        );
        let full = jobs.get(lease.run, &owner).unwrap().unwrap();
        assert_eq!(full.state, RunState::Cancelled);
        assert_eq!(full.definition, "private");
        assert_eq!(json!(full)["attempt"]["state"], "cancelled");
        assert!(ds.store.source_holds().unwrap().is_empty());
    }

    #[test]
    fn analysis_kind_is_private_and_its_run_matches_the_wire_contract() {
        use sparkles::jobs::{Definition, KIND_ANALYSIS};
        let ds = sparkles::Dataset::memory();
        let jobs = ds.jobs();
        let owner = Caller::admin(crate::evidence::principal_iri(&Principal::local()));
        let mut settings = Settings {
            enabled: true,
            ..Default::default()
        };
        settings.definitions.insert(
            "count".into(),
            Definition::analysis(owner.principal.as_str().into(), vec!["urn:scope".into()]),
        );
        let status = settings_json(jobs.configure(&settings).unwrap());
        let doc = crate::openapi::build("test");
        assert_eq!(
            sparkles_openapi::mismatch(
                &doc,
                &doc["components"]["schemas"]["JobsSettingsStatus"],
                &status,
                "$"
            ),
            None
        );
        assert!(matches!(generic_claim_definitions(&jobs, &[]), Ok(None)));
        assert!(generic_claim_definitions(&jobs, &["count".into()]).is_err());
        jobs.submit(
            &Submission::new("count", json!({"executor":{"kind":"count"}}), "start"),
            &owner,
        )
        .unwrap();
        let c = jobs
            .claim_kind_with_fence(&[], &owner, KIND_ANALYSIS, |_, _| Ok(Some(())))
            .unwrap()
            .unwrap();
        let candidate = jobs
            .compute_analysis(&c, &owner, &sparkles::task::Control::none())
            .unwrap();
        jobs.publish_analysis(&c, Uuid::new_v4(), &candidate, &owner)
            .unwrap();
        let mut run = json!(jobs.get(c.run, &owner).unwrap().unwrap());
        run["analysis"] = json!(jobs.analysis_status(c.run, &owner).unwrap().unwrap());
        assert_eq!(
            sparkles_openapi::mismatch(&doc, &doc["components"]["schemas"]["JobRun"], &run, "$"),
            None
        );
    }
}
