//! Replication admin endpoints, health checks, and HTTP middleware (spec F10 §2.4–§2.7).

use super::config::{BulkMode, MAX_MIN_COMMIT_WAIT, ReplicaSpec, validate_primary_url};
use super::follower;
use super::{
    FollowerState, SPARKLES_MIN_COMMIT, SPARKLES_MIN_COMMIT_WAIT, SPARKLES_REPLICATION,
    wait_for_commit,
};
use crate::http::{ApiError, ErrorJson, Params, SPARKLES_DATASET_ID};
use crate::state::{AppState, Lookup};
use axum::Json;
use axum::extract::{MatchedPath, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use sparkles::replication::{LineageCheck, PrimaryRef, Role, check_lineage};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

fn open_dataset(st: &AppState, ds: &str) -> Result<Arc<crate::state::Dataset>, ApiError> {
    match st.lookup(ds) {
        Lookup::Open(d) => Ok(d),
        Lookup::Unavailable(u) => Err(ApiError::dataset_unavailable(ds, &u, false)),
        Lookup::Missing => Err(ApiError::not_found(&format!("no such dataset: /{ds}"))),
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromoteParams {
    pub catch_up: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromoteBody {
    pub catch_up_seconds: Option<u64>,
}

/// `POST /$/replication/{ds}/promote` — manually promote a replica to a writable primary
/// (spec F10 §2.7, §4.7).
pub async fn promote(
    State(st): State<Arc<AppState>>,
    Path(ds): Path<String>,
    Query(q): Query<PromoteParams>,
    body: Option<Json<PromoteBody>>,
) -> Result<Response, ApiError> {
    let _role_guard = st.replication.role_lock(&ds).lock_owned().await;
    let dataset = open_dataset(&st, &ds)?;
    if !dataset.store.role().is_replica() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            json!({
                "error": format!("dataset /{ds} has role '{}', expected 'replica'", dataset.store.role().as_str()),
                "code": "not-a-replica",
            }),
        ));
    }

    let catch_up_secs = body
        .and_then(|b| b.0.catch_up_seconds)
        .or(q.catch_up)
        .unwrap_or(0)
        .min(60);

    if catch_up_secs > 0
        && let Some(fh) = st.replication.follower(&ds)
    {
        let deadline = Instant::now() + Duration::from_secs(catch_up_secs);
        while Instant::now() < deadline {
            let snap = fh.snapshot(dataset.store.head_commit().seq, None);
            if snap.lag_commits == Some(0) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    // Stop and drain the follower task before mutating role & dataset identity (P1-8).
    follower::stop_follower_and_drain(&st, &ds).await;

    let ds_handle = Arc::clone(&dataset);
    let st_save = Arc::clone(&st);
    let ds_name = ds.clone();
    let (new_id, entry, lineage) = tokio::task::spawn_blocking(move || {
        let (nid, entry) = ds_handle.store.promote()?;
        let lineage = ds_handle.store.lineage();
        if let Err(e) = st_save.catalog.save() {
            tracing::warn!(
                target: "sparkles::replication",
                dataset = %ds_name,
                error = %e,
                "failed to persist updated catalog identity after promote"
            );
        }
        Ok::<_, sparkles::error::Error>((nid, entry, lineage))
    })
    .await
    .map_err(|e| ApiError::internal(&format!("promote task failed: {e}")))??;

    st.replication.clear_startup_fence(&ds);

    Ok((
        StatusCode::OK,
        Json(json!({
            "dataset": ds,
            "role": "primary",
            "datasetId": new_id.to_string(),
            "forkedFrom": {
                "id": entry.id.to_string(),
                "seq": entry.end,
            },
            "lineage": lineage,
        })),
    )
        .into_response())
}

/// `POST /$/replication/{ds}/demote` — demote a dataset so it refuses all writes
/// (spec F10 §2.7).
pub async fn demote(
    State(st): State<Arc<AppState>>,
    Path(ds): Path<String>,
) -> Result<Response, ApiError> {
    let _role_guard = st.replication.role_lock(&ds).lock_owned().await;
    let dataset = open_dataset(&st, &ds)?;
    follower::stop_follower_and_drain(&st, &ds).await;

    let ds_handle = Arc::clone(&dataset);
    tokio::task::spawn_blocking(move || {
        ds_handle
            .store
            .set_role_with_transition(Role::Demoted, Some("demote"))
    })
    .await
    .map_err(|e| ApiError::internal(&format!("demote task failed: {e}")))??;

    st.replication.clear_startup_fence(&ds);

    Ok((
        StatusCode::OK,
        Json(json!({
            "dataset": ds,
            "role": "demoted",
            "datasetId": dataset.store.dataset_id().to_string(),
        })),
    )
        .into_response())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowBody {
    pub primary: String,
    pub dataset: Option<String>,
    pub token_file: Option<PathBuf>,
    #[serde(default)]
    pub allow_http: bool,
    pub tls_ca: Option<PathBuf>,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    #[serde(default)]
    pub bulk: BulkMode,
    #[serde(default)]
    pub advertise: bool,
    pub max_lag_commits: Option<u64>,
    pub max_lag_seconds: Option<u64>,
    pub max_contact_age_seconds: Option<u64>,
}

/// `POST /$/replication/{ds}/follow` — point a replica (or demoted/new dataset) at a
/// primary URL (spec F10 §2.7, §4.7).
pub async fn follow(
    State(st): State<Arc<AppState>>,
    Path(ds): Path<String>,
    Json(body): Json<FollowBody>,
) -> Result<Response, ApiError> {
    let _role_guard = st.replication.role_lock(&ds).lock_owned().await;
    validate_primary_url(&body.primary, body.allow_http)
        .map_err(|e| ApiError::bad_request(&format!("{e:#}")))?;

    // Always enforce SSRF / outbound policy on HTTP-admin-supplied primary URLs,
    // regardless of `allowHttp` (P2-3).
    if let Err(e) = st.outbound.check_url(&body.primary) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            json!({
                "error": format!("primary URL rejected by outbound policy: {e}"),
                "code": "outbound-blocked",
            }),
        ));
    }

    let cfg = st.replication.config.load_full();
    let existing = st.replication.follower(&ds).map(|f| f.spec.read().clone());
    let mut spec =
        existing.unwrap_or_else(|| ReplicaSpec::from_primary_url(ds.clone(), body.primary.clone()));
    spec.primary = body.primary.trim_end_matches('/').to_string();
    if let Some(remote) = body.dataset {
        spec.remote = remote;
    }
    if body.token_file.is_some() {
        spec.token_file = body.token_file;
    } else if spec.token_file.is_none() {
        spec.token_file = cfg.default_token_file.clone();
    }
    spec.allow_http = body.allow_http;
    spec.enforce_outbound = true;
    if body.tls_ca.is_some() {
        spec.ca_file = body.tls_ca;
    }
    if body.tls_cert.is_some() {
        spec.client_cert_file = body.tls_cert;
    }
    if body.tls_key.is_some() {
        spec.client_key_file = body.tls_key;
    }
    spec.bulk = body.bulk;
    spec.advertise = body.advertise;
    if body.max_lag_commits.is_some() {
        spec.max_lag_commits = body.max_lag_commits;
    }
    if body.max_lag_seconds.is_some() {
        spec.max_lag_seconds = body.max_lag_seconds;
    }
    if body.max_contact_age_seconds.is_some() {
        spec.max_contact_age_seconds = body.max_contact_age_seconds;
    }

    let pds = spec.primary_dataset(&ds).to_string();
    if let Lookup::Open(dataset) = st.lookup(&ds) {
        if dataset.store.role().is_primary() {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                json!({
                    "error": format!("dataset /{ds} is a writable primary; demote it before following another primary"),
                    "code": "dataset-is-primary",
                }),
            ));
        }
        follower::stop_follower_and_drain(&st, &ds).await;
        let ds_handle = Arc::clone(&dataset);
        let pref = PrimaryRef {
            url: spec.primary.clone(),
            dataset: pds.clone(),
        };
        tokio::task::spawn_blocking(move || {
            ds_handle
                .store
                .set_role_with_transition(Role::Replica { primary: pref }, Some("follow"))
        })
        .await
        .map_err(|e| ApiError::internal(&format!("set_primary_ref task failed: {e}")))??;
        st.replication.clear_startup_fence(&ds);
    } else {
        follower::stop_follower_and_drain(&st, &ds).await;
    }

    follower::spawn_or_replace(Arc::clone(&st), ds.clone(), spec.clone());

    Ok((
        StatusCode::OK,
        Json(json!({
            "dataset": ds,
            "role": "replica",
            "primary": {
                "url": spec.primary,
                "dataset": pds,
            },
        })),
    )
        .into_response())
}

/// `POST /$/replication/{ds}/pause` — pause a replica follower without changing its role.
pub async fn pause(
    State(st): State<Arc<AppState>>,
    Path(ds): Path<String>,
) -> Result<Response, ApiError> {
    let Some(fh) = st.replication.follower(&ds) else {
        return Err(ApiError::not_found(&format!(
            "no active replication follower for /{ds}"
        )));
    };
    *fh.paused.lock() = true;
    fh.set_state(FollowerState::Paused);
    fh.wake.notify_one();
    // Wait for any in-flight blocking apply to finish so pause is immediately quiescent.
    let _work = fh.work_lock.lock().await;
    Ok((
        StatusCode::OK,
        Json(json!({ "dataset": ds, "state": "paused" })),
    )
        .into_response())
}

/// `POST /$/replication/{ds}/resume` — resume a paused replica follower.
pub async fn resume(
    State(st): State<Arc<AppState>>,
    Path(ds): Path<String>,
) -> Result<Response, ApiError> {
    let Some(fh) = st.replication.follower(&ds) else {
        return Err(ApiError::not_found(&format!(
            "no active replication follower for /{ds}"
        )));
    };
    if fh.state.read().is_diverged() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            json!({
                "error": format!("replica /{ds} is diverged; reseed before resuming"),
                "code": "diverged",
            }),
        ));
    }
    *fh.paused.lock() = false;
    fh.set_state(FollowerState::CatchingUp);
    fh.wake.notify_one();
    Ok((
        StatusCode::OK,
        Json(json!({ "dataset": ds, "state": "catching-up" })),
    )
        .into_response())
}

/// `POST /$/replication/{ds}/reseed` — reseed a replica from a fresh verified capture,
/// keeping `.replaced-<ds>-<time>` on disk (spec F10 §2.7).
pub async fn reseed(
    State(st): State<Arc<AppState>>,
    Path(ds): Path<String>,
) -> Result<Response, ApiError> {
    let _role_guard = st.replication.role_lock(&ds).lock_owned().await;
    let Some(fh) = st.replication.follower(&ds) else {
        return Err(ApiError::not_found(&format!(
            "no configured replication follower for /{ds}"
        )));
    };
    let head = follower::reseed_dataset(&st, &ds, &fh)
        .await
        .map_err(|e| ApiError::internal(&format!("reseed failed: {e:#}")))?;
    Ok((
        StatusCode::OK,
        Json(json!({
            "dataset": ds,
            "state": "following",
            "head": head,
        })),
    )
        .into_response())
}

/// `GET /$/health/primary` — `200` when at least one open dataset has `Role::Primary`, else `503`.
pub async fn health_primary(State(st): State<Arc<AppState>>) -> Response {
    let primaries: Vec<String> = st
        .open_datasets()
        .into_iter()
        .filter(|(_, d)| d.store.role().is_primary())
        .map(|(n, _)| n)
        .collect();
    if primaries.is_empty() {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "status": "unavailable", "primaries": [] })),
        )
            .into_response()
    } else {
        (
            StatusCode::OK,
            Json(json!({ "status": "ok", "primaries": primaries })),
        )
            .into_response()
    }
}

/// `GET /$/health/replica` — `200` when at least one replica dataset is ready, else `503`.
pub async fn health_replica(State(st): State<Arc<AppState>>) -> Response {
    let mut ready_replicas = Vec::new();
    for (name, d) in st.open_datasets() {
        if d.store.role().is_replica() && st.replication.dataset_readiness(&name, &d.store).ready {
            ready_replicas.push(name);
        }
    }
    if ready_replicas.is_empty() {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "status": "unavailable", "replicas": [] })),
        )
            .into_response()
    } else {
        (
            StatusCode::OK,
            Json(json!({ "status": "ok", "replicas": ready_replicas })),
        )
            .into_response()
    }
}

/// `GET /$/health/read` — `200` when at least one dataset can serve healthy reads (primary or
/// ready replica), else `503`.
pub async fn health_read(State(st): State<Arc<AppState>>) -> Response {
    let mut readable = Vec::new();
    for (name, d) in st.open_datasets() {
        let r = st.replication.dataset_readiness(&name, &d.store);
        if r.ready && !d.store.role().is_demoted() {
            readable.push(name);
        }
    }
    if readable.is_empty() {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "status": "unavailable", "datasets": [] })),
        )
            .into_response()
    } else {
        (
            StatusCode::OK,
            Json(json!({ "status": "ok", "datasets": readable })),
        )
            .into_response()
    }
}

/// Return true if `(route, method, uri, headers)` is a data write or followed-settings
/// mutation that a read replica or demoted dataset must refuse with `403`.
fn is_fenced_mutation(
    route: &str,
    method: &Method,
    uri: &axum::http::Uri,
    headers: &HeaderMap,
) -> bool {
    let safe = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    match route {
        // Explicit write routes.
        "/{ds}/update"
        | "/{ds}/upload"
        | "/{ds}/facts"
        | "/{ds}/claims"
        | "/{ds}/claims/review"
        | "/{ds}/claims/withdraw"
        | "/{ds}/mappings/{name}/run"
        | "/$/merge/{ds}"
        | "/$/revert/{ds}"
        | "/$/cherry-pick/{ds}"
        | "/$/ontology/{ds}/axioms"
        | "/$/ontology/{ds}/patterns/apply"
        | "/$/forms/{ds}/save" => !safe,
        "/{ds}/patch" | "/{ds}/data" | "/{ds}/{*graph}" | "/{ds}/sources" | "/{ds}/prefixes" => {
            !safe
        }
        "/{ds}" => {
            if safe {
                return false;
            }
            let ct = headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let params = Params::from_query(uri);
            if params.get("update").is_some() || ct == "application/sparql-update" {
                return true;
            }
            if params.get("query").is_some()
                || ct == "application/sparql-query"
                || (*method == Method::POST && ct == "application/x-www-form-urlencoded")
            {
                return false;
            }
            true
        }
        // Followed settings on main (R14a / §2.9).
        "/$/queries/{ds}/{name}"
        | "/$/reason/{ds}"
        | "/$/reason/{ds}/auto"
        | "/$/reason/{ds}/query"
        | "/$/rdfs/{ds}"
        | "/$/validation/{ds}"
        | "/$/text/{ds}"
        | "/$/geo/{ds}"
        | "/$/vector/{ds}"
        | "/$/vector/{ds}/{name}"
        | "/$/branches/{ds}"
        | "/$/branches/{ds}/{name}"
        | "/$/ontology/{ds}/entity"
        | "/$/ontology/{ds}/imports" => !safe,
        _ => false,
    }
}

/// Return true if `(route, method, uri, headers)` is a dataset read route where
/// `minCommit` / `Sparkles-Min-Commit` and replica `at=commit:N` waits apply (P2-4).
fn is_dataset_read_route(
    route: &str,
    method: &Method,
    uri: &axum::http::Uri,
    headers: &HeaderMap,
) -> bool {
    let safe = matches!(*method, Method::GET | Method::HEAD);
    match route {
        "/{ds}" => {
            if safe {
                return true;
            }
            if *method != Method::POST {
                return false;
            }
            let ct = headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let params = Params::from_query(uri);
            if params.get("update").is_some() || ct == "application/sparql-update" {
                return false;
            }
            params.get("query").is_some()
                || ct == "application/sparql-query"
                || ct == "application/x-www-form-urlencoded"
        }
        "/{ds}/sparql"
        | "/{ds}/query"
        | "/{ds}/queries/{name}"
        | "/{ds}/explain"
        | "/{ds}/text"
        | "/{ds}/graphql" => safe || *method == Method::POST,
        "/{ds}/get"
        | "/{ds}/data"
        | "/{ds}/{*graph}"
        | "/{ds}/diff"
        | "/{ds}/changes"
        | "/{ds}/history"
        | "/{ds}/geo"
        | "/{ds}/live"
        | "/{ds}/prefixes"
        | "/{ds}/sources"
        | "/{ds}/graphql/schema"
        | "/$/commits/{ds}"
        | "/$/commits/{ds}/timeline"
        | "/$/commits/{ds}/{reference}"
        | "/$/commit-graph/{ds}"
        | "/$/stats/{ds}"
        | "/$/prefixes/{ds}"
        | "/$/schema/{ds}"
        | "/$/schema/{ds}/classes"
        | "/$/schema/{ds}/predicates"
        | "/$/schema/{ds}/shapes"
        | "/$/schema/{ds}/constraints"
        | "/$/schema/{ds}/profiles"
        | "/$/schema/{ds}/diff" => safe,
        "/{ds}/shacl"
        | "/{ds}/shex"
        | "/{ds}/check"
        | "/{ds}/recall"
        | "/{ds}/sparql/diff"
        | "/{ds}/sparql/diagnose"
        | "/{ds}/sparql/explain"
        | "/{ds}/ask"
        | "/{ds}/memory/brief"
        | "/{ds}/claims/resolve"
        | "/{ds}/claims/identities"
        | "/{ds}/claims/dependents" => *method == Method::POST,
        _ => false,
    }
}

/// Extract requested `minCommit` (or replica `at=commit:N`) and bounded wait duration.
fn parse_min_commit(
    req: &Request,
    is_replica: bool,
    default_wait: Duration,
) -> Result<Option<(u64, Duration)>, ApiError> {
    let params = Params::from_query(req.uri());
    let min_commit_raw = params.get("minCommit").map(str::to_string).or_else(|| {
        req.headers()
            .get(SPARKLES_MIN_COMMIT)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    });

    let target = if let Some(raw) = min_commit_raw {
        let v = raw
            .trim()
            .parse::<u64>()
            .map_err(|_| ApiError::bad_request("minCommit must be a non-negative integer"))?;
        Some(v)
    } else if is_replica
        && let Some(at) = params.get("at")
        && let Some(rest) = at.strip_prefix("commit:")
        && let Ok(v) = rest.trim().parse::<u64>()
    {
        Some(v)
    } else {
        None
    };

    let Some(target) = target else {
        return Ok(None);
    };

    let wait_raw = params.get("minCommitWait").map(str::to_string).or_else(|| {
        req.headers()
            .get(SPARKLES_MIN_COMMIT_WAIT)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    });
    let wait = if let Some(raw) = wait_raw {
        let secs = raw
            .trim()
            .parse::<u64>()
            .map_err(|_| ApiError::bad_request("minCommitWait must be a non-negative integer"))?;
        Duration::from_secs(secs).min(MAX_MIN_COMMIT_WAIT)
    } else {
        default_wait.min(MAX_MIN_COMMIT_WAIT)
    };
    Ok(Some((target, wait)))
}

fn json_error_resp(status: StatusCode, body: serde_json::Value) -> Response {
    let mut r = (status, Json(body.clone())).into_response();
    r.extensions_mut().insert(ErrorJson(body));
    r
}

/// Replication middleware: early write/followed-settings fencing, `minCommit` / `at=commit:N`
/// read-your-writes wait with lineage verification, and RFC 9651 `Sparkles-Replication`
/// response header on replicas (spec F10 §2.1, §2.5, §2.7, §2.9).
pub async fn replication_middleware(
    State(st): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map(|m| m.as_str().to_string());
    let Some(route_str) = route.as_deref() else {
        return next.run(req).await;
    };
    if route_str.starts_with("/$/replication/")
        || route_str.starts_with("/$/health/")
        || route_str.starts_with("/$/ready")
    {
        return next.run(req).await;
    }

    let Some(ds_name) = crate::obs::ds_param(Some(route_str), req.uri()) else {
        return next.run(req).await;
    };
    let Lookup::Open(dataset) = st.lookup(&ds_name) else {
        return next.run(req).await;
    };

    let store = &dataset.store;
    let role = store.role();

    // 1. Write & followed-settings fencing on Replica / Demoted / startup-fenced datasets.
    let mutation = is_fenced_mutation(route_str, req.method(), req.uri(), req.headers());
    if mutation && st.replication.is_startup_fenced(&ds_name) {
        return json_error_resp(
            StatusCode::FORBIDDEN,
            json!({
                "error": format!("dataset /{ds_name} is fenced after a failed startup replica conversion"),
                "code": "replica-conversion-failed",
            }),
        );
    }
    if !role.is_primary() && mutation {
        return match role {
            Role::Replica { .. } => {
                let mut body = json!({
                    "error": format!("dataset /{ds_name} is a read-only replica"),
                    "code": "read-replica",
                });
                if let Some(primary) = st.replication.advertised_primary(&ds_name, store) {
                    body["primary"] = json!(primary);
                }
                json_error_resp(StatusCode::FORBIDDEN, body)
            }
            Role::Demoted => json_error_resp(
                StatusCode::FORBIDDEN,
                json!({
                    "error": format!("dataset /{ds_name} has been demoted and refuses writes"),
                    "code": "demoted",
                }),
            ),
            Role::Primary => unreachable!(),
        };
    }

    // 2. Read-your-writes `minCommit` / `Sparkles-Min-Commit` & replica `at=commit:N` wait
    //    (restricted to dataset read routes; P2-4).
    let parsed = if is_dataset_read_route(route_str, req.method(), req.uri(), req.headers()) {
        let cfg = st.replication.config.load_full();
        match parse_min_commit(&req, role.is_replica(), cfg.min_commit_wait) {
            Ok(p) => p,
            Err(e) => return e.into_response(),
        }
    } else {
        None
    };

    let req_dataset_id = req
        .headers()
        .get(SPARKLES_DATASET_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(uuid::Uuid::parse_str);

    if let Some((target_commit, wait_dur)) = parsed {
        // Validate caller's `Sparkles-Dataset-Id` against current id & lineage before waiting.
        if let Some(ref id_res) = req_dataset_id {
            let caller_id = match id_res {
                Ok(u) => *u,
                Err(_) => {
                    return ApiError::bad_request("invalid Sparkles-Dataset-Id header")
                        .into_response();
                }
            };
            let cur_id = store.dataset_id();
            let lineage = store.lineage();
            match check_lineage(cur_id, &lineage, caller_id, target_commit) {
                LineageCheck::Current | LineageCheck::AncestorCovered(_) => {}
                LineageCheck::AncestorLost(entry) => {
                    return json_error_resp(
                        StatusCode::CONFLICT,
                        json!({
                            "error": format!(
                                "commit {target_commit} on dataset {caller_id} is past failover fork commit {}",
                                entry.end
                            ),
                            "code": "commit-not-in-lineage",
                            "requested": target_commit,
                            "forkSeq": entry.end,
                            "datasetId": cur_id.to_string(),
                        }),
                    );
                }
                LineageCheck::Mismatch => {
                    return json_error_resp(
                        StatusCode::CONFLICT,
                        json!({
                            "error": format!(
                                "Sparkles-Dataset-Id {caller_id} does not match dataset {cur_id} or its lineage"
                            ),
                            "code": "dataset-id-mismatch",
                            "expected": cur_id.to_string(),
                            "requested": caller_id.to_string(),
                        }),
                    );
                }
            }
        }

        if store.head_commit().seq < target_commit {
            let t0 = Instant::now();
            st.replication.metrics.with_dataset(&ds_name, |m| {
                m.min_commit_waits.fetch_add(1, Ordering::Relaxed);
            });
            let after = wait_for_commit(store, target_commit, wait_dur).await;
            let waited_ms = t0.elapsed().as_millis().min(u64::MAX as u128) as u64;
            st.replication.metrics.with_dataset(&ds_name, |m| {
                m.min_commit_wait_ms_sum
                    .fetch_add(waited_ms, Ordering::Relaxed);
            });

            // Re-check lineage after wait in case a failover happened while waiting.
            if let Some(Ok(caller_id)) = req_dataset_id {
                let cur_id = store.dataset_id();
                let lineage = store.lineage();
                match check_lineage(cur_id, &lineage, caller_id, target_commit) {
                    LineageCheck::Current | LineageCheck::AncestorCovered(_) => {}
                    LineageCheck::AncestorLost(entry) => {
                        return json_error_resp(
                            StatusCode::CONFLICT,
                            json!({
                                "error": format!(
                                    "commit {target_commit} on dataset {caller_id} is past failover fork commit {}",
                                    entry.end
                                ),
                                "code": "commit-not-in-lineage",
                                "requested": target_commit,
                                "forkSeq": entry.end,
                                "datasetId": cur_id.to_string(),
                            }),
                        );
                    }
                    LineageCheck::Mismatch => {
                        return json_error_resp(
                            StatusCode::CONFLICT,
                            json!({
                                "error": format!(
                                    "Sparkles-Dataset-Id {caller_id} does not match dataset {cur_id} or its lineage"
                                ),
                                "code": "dataset-id-mismatch",
                                "expected": cur_id.to_string(),
                                "requested": caller_id.to_string(),
                            }),
                        );
                    }
                }
            }

            if after < target_commit {
                st.replication.metrics.with_dataset(&ds_name, |m| {
                    m.min_commit_timeouts.fetch_add(1, Ordering::Relaxed);
                });
                let mut r = json_error_resp(
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({
                        "error": format!(
                            "commit {target_commit} did not become visible on /{ds_name} within {}s (current head: {after})",
                            wait_dur.as_secs()
                        ),
                        "code": "commit-not-visible",
                        "requested": target_commit,
                        "current": after,
                    }),
                );
                r.headers_mut()
                    .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
                if let Ok(v) = HeaderValue::from_str(&after.to_string()) {
                    r.headers_mut()
                        .insert(crate::http::history::SPARKLES_HEAD, v);
                }
                return r;
            }
        }
    }

    let mut resp = next.run(req).await;

    // 3. Attach RFC 9651 `Sparkles-Replication` response header on replica datasets.
    if role.is_replica() {
        let applied = store.head_commit().seq;
        let hdr = if let Some(fh) = st.replication.follower(&ds_name) {
            let snap = fh.snapshot(applied, None);
            let mut parts = vec![
                "role=\"replica\"".to_string(),
                format!("state=\"{}\"", snap.state),
            ];
            if let Some(lc) = snap.lag_commits {
                parts.push(format!("lag-commits={lc}"));
            }
            if let Some(lm) = snap.lag_ms {
                parts.push(format!("lag-ms={lm}"));
            }
            parts.join(", ")
        } else {
            "role=\"replica\", state=\"paused\"".to_string()
        };
        if let Ok(v) = HeaderValue::from_str(&hdr) {
            resp.headers_mut().insert(SPARKLES_REPLICATION, v);
        }
    }

    resp
}
