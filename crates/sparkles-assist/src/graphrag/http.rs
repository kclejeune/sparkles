//! The GraphRAG routes (spec C22 §2.2, §2.3, §6.4).
//!
//! - `POST /api/v1/datasets/{ds}/ai/graphrag/build` and `POST /api/v1/datasets/{ds}/ai/graphrag/refresh` start a run as a
//!   task in `/$/tasks`. Without `"confirm": true` the run waits for
//!   `POST /api/v1/datasets/{ds}/ai/graphrag/confirm`.
//! - `GET /api/v1/datasets/{ds}/ai/graphrag` reports the state.
//! - `GET /api/v1/datasets/{ds}/ai/graphrag/communities` lists the communities, and
//!   `GET /api/v1/datasets/{ds}/ai/graphrag/community?iri=` shows one with its report.
//! - `POST /api/v1/datasets/{ds}/ai/graphrag/memberships` answers which communities hold the listed nodes,
//!   for the community colour lens of the graph canvas (spec U10 §2.3).
//! - `POST /api/v1/datasets/{ds}/ai/graphrag/review` sets a report's status, or replaces its title and
//!   summary with a person's edit.
//! - `POST /api/v1/datasets/{ds}/ai/graphrag/migrate` turns the single form of the settings into named
//!   configurations (spec C22b).
//!
//! Every route but the last takes `?config=NAME` for one of the dataset's report
//! configurations, and reads the default one without it.
//!
//! Everything derived from a reports graph is read through the caller's view bound to
//! the head snapshot, so a caller for whom the graph is not proven sees no title, member,
//! count or status of it (§6.4). Such a caller gets `available: false`.

use super::build::{self, Mode};
use super::configurations::{self, Document};
use super::guard::gr;
use super::settings::GraphragSettings;
use super::store::{self, Status};
use crate::auth::{Endpoint, Level, Principal};
use crate::http::{AdminBody, ApiError, ApiResult, QueryBody, blocking, dataset, err, err_code};
use crate::state::{AppState, Dataset};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use oxrdf::Term;
use serde::Deserialize;
use serde_json::{Value, json};
use sparkles::sparql::{self, QueryOptions};
use sparkles::store::Snapshot;
use std::collections::BTreeMap;
use std::sync::Arc;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/datasets/{ds}/ai/graphrag", get(get_status))
        .route("/api/v1/datasets/{ds}/ai/graphrag/build", post(post_build))
        .route(
            "/api/v1/datasets/{ds}/ai/graphrag/refresh",
            post(post_refresh),
        )
        .route(
            "/api/v1/datasets/{ds}/ai/graphrag/confirm",
            post(post_confirm),
        )
        .route(
            "/api/v1/datasets/{ds}/ai/graphrag/communities",
            get(get_communities),
        )
        .route(
            "/api/v1/datasets/{ds}/ai/graphrag/community",
            get(get_community),
        )
        .route(
            "/api/v1/datasets/{ds}/ai/graphrag/memberships",
            post(post_memberships),
        )
        .route(
            "/api/v1/datasets/{ds}/ai/graphrag/review",
            post(post_review),
        )
        .route(
            "/api/v1/datasets/{ds}/ai/graphrag/migrate",
            post(post_migrate),
        )
}

fn bad(m: impl Into<String>) -> crate::http::ApiError {
    err_code(StatusCode::BAD_REQUEST, "bad-argument", m)
}

fn body<T: Default + serde::de::DeserializeOwned>(b: &[u8]) -> ApiResult<T> {
    if b.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    serde_json::from_slice(b).map_err(|e| bad(format!("the body: {e}")))
}

/// The report configuration a request names (spec C22b). Without one, a request is for
/// the default configuration, and never for another one in its place.
#[derive(Default, Deserialize)]
struct Selector {
    config: Option<String>,
}

/// The configuration an administrator names. Settings that cannot be used say nothing of
/// which names exist, so they are the answer for every name.
fn chosen(st: &AppState, ds: &Dataset, q: &Selector) -> ApiResult<GraphragSettings> {
    named(&configurations::document(st, ds), q)
}

fn named(doc: &Document, q: &Selector) -> ApiResult<GraphragSettings> {
    if let Some(why) = doc.invalid() {
        return Err(err_code(
            StatusCode::BAD_REQUEST,
            configurations::INVALID_SETTINGS,
            why,
        ));
    }
    doc.select(q.config.as_deref())
        .ok_or_else(unknown_configuration)
}

fn unknown_configuration() -> crate::http::ApiError {
    err_code(
        StatusCode::NOT_FOUND,
        "unknown-configuration",
        "the dataset has no report configuration of that name",
    )
}

fn not_enabled() -> crate::http::ApiError {
    err_code(
        StatusCode::BAD_REQUEST,
        "not-enabled",
        "GraphRAG is not enabled for this dataset; set enabled in its graphrag settings",
    )
}

/// The configuration a reader names, when its reports graph is proven for them in `snap`,
/// which the caller then reads the reports from. A name that no configuration has and one
/// of a hidden configuration give the same `None`.
fn readable(
    st: &AppState,
    ds: &Dataset,
    snap: &Arc<Snapshot>,
    p: &Principal,
    q: &Selector,
) -> Option<GraphragSettings> {
    let found = configurations::document_at(st, ds, snap)
        .select(q.config.as_deref())
        .filter(|s| has_reports(snap, ds, p, s));
    #[cfg(test)]
    fire_read_hook(ds, ReadPoint::Checked);
    found
}

/// Whether the caller may read the reports of `s`, whose owners were looked up in `snap`:
/// its graph holds them and no other configuration's, and is proven for the caller.
fn has_reports(snap: &Arc<Snapshot>, ds: &Dataset, p: &Principal, s: &GraphragSettings) -> bool {
    s.identity.graph_conflict.is_none() && proven(snap, ds, p, &s.reports_graph)
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadPoint {
    /// the owner of the reports graph was checked, and nothing was read yet
    Checked,
    /// a review is about to be written
    Publish,
}

/// What a test runs once at a point of a request about one dataset. A request reads on a
/// thread of its own, so the dataset names it.
#[cfg(test)]
type ReadHook = (uuid::Uuid, ReadPoint, Box<dyn FnOnce() + Send>);

#[cfg(test)]
static READ_HOOKS: parking_lot::Mutex<Vec<ReadHook>> = parking_lot::Mutex::new(Vec::new());

#[cfg(test)]
fn fire_read_hook(ds: &Dataset, point: ReadPoint) {
    let id = ds.store.dataset_id();
    let hook = {
        let mut hooks = READ_HOOKS.lock();
        hooks
            .iter()
            .position(|(d, p, _)| *d == id && *p == point)
            .map(|i| hooks.remove(i).2)
    };
    if let Some(f) = hook {
        f();
    }
}

/// Add the configuration `s` to an answer about its reports, in the named form or when
/// the request named it.
fn name_configuration(out: &mut Value, s: &GraphragSettings, q: &Selector) {
    if s.identity.is_named() || q.config.is_some() {
        out["configuration"] = s.identity.json();
    }
}

/// Log why a part of an answer is missing and name it in the answer's `errors`.
fn report_error(out: &mut Value, ds: &Dataset, message: &str, cause: &str) {
    tracing::warn!(target: "sparkles::graphrag", dataset = %ds.name, "{message}: {cause}");
    match out["errors"].as_array_mut() {
        Some(errors) => errors.push(message.into()),
        None => out["errors"] = json!([message]),
    }
}

const LEDGER_UNREADABLE: &str = "the token ledger cannot be read";
const STATE_UNREADABLE: &str = "the record of the last build cannot be read";
const REPORTS_UNREADABLE: &str = "the community reports cannot be read";

/// The daily ledger and the anomalies of a dataset, which its branches share.
fn ledger_of(
    st: &AppState,
    ds: &Dataset,
) -> Result<(super::budget::DayLedger, Vec<super::budget::Anomaly>), String> {
    let main = ds.main();
    let owner: &Dataset = main.as_deref().unwrap_or(ds);
    Ok(match owner.store.root() {
        Some(db) => {
            let l = super::ledger::DatasetLedger::open(db)?;
            let day = l.day.lock().clone();
            (day, l.anomalies())
        }
        None => (
            crate::graphrag::runtime(st).day_snapshot(owner.store.dataset_id()),
            crate::graphrag::runtime(st).anomalies(owner.store.dataset_id()),
        ),
    })
}

/// Whether footprint `fp` covers `graph` in `snap`.
fn footprint_present(snap: &Arc<Snapshot>, fp: &str, graph: &str) -> bool {
    let (Ok(f), Ok(g)) = (oxrdf::NamedNode::new(fp), oxrdf::NamedNode::new(graph)) else {
        return false;
    };
    let q = format!(
        "SELECT ?x WHERE {{ GRAPH <{}> {{ {f} <{}> {g} BIND(1 AS ?x) }} }} LIMIT 1",
        super::guard::DISCLOSURE_GRAPH,
        gr("covers"),
    );
    rows(snap, &QueryOptions::default(), &q).is_ok_and(|r| !r.is_empty())
}

/// The caller's query options on `ds`, under the server's query timeout and budgets.
fn caller_options(st: &AppState, ds: &Dataset, p: &Principal) -> QueryOptions {
    crate::http::caller::CallerContext::for_caller(st, ds, p).read_options()
}

/// Whether the caller may read the reports graph in `snap` (§6.3).
fn proven(snap: &Arc<Snapshot>, ds: &Dataset, p: &Principal, graph: &str) -> bool {
    match p.view(&ds.name, Endpoint::Query) {
        None => true,
        Some(v) => v.bound(snap).read.allows_iri(graph),
    }
}

fn rows(snap: &Arc<Snapshot>, opts: &QueryOptions, q: &str) -> ApiResult<Vec<Vec<Option<Term>>>> {
    sparql::query(snap.clone(), q, opts)
        .and_then(|r| r.rows())
        // An application copy, as before the retained row owners.
        .map(|rows| rows.iter().map(|row| row.values().to_vec()).collect())
        .map_err(ApiError::from)
}

fn lit(t: &Option<Term>) -> Option<String> {
    match t {
        Some(Term::Literal(l)) => Some(l.value().to_string()),
        _ => None,
    }
}

fn iri(t: &Option<Term>) -> Option<String> {
    match t {
        Some(Term::NamedNode(n)) => Some(n.as_str().to_string()),
        _ => None,
    }
}

fn int(t: &Option<Term>) -> Option<u64> {
    lit(t).and_then(|v| v.parse().ok())
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct BuildBody {
    /// start without waiting for confirmation of the estimate
    #[serde(default)]
    confirm: bool,
}

async fn post_build(
    st: State<Arc<AppState>>,
    path: Path<String>,
    p: Extension<Principal>,
    q: Query<Selector>,
    b: AdminBody,
) -> ApiResult<Response> {
    start(st, path, p, q, b, Mode::Build).await
}

async fn post_refresh(
    st: State<Arc<AppState>>,
    path: Path<String>,
    p: Extension<Principal>,
    q: Query<Selector>,
    b: AdminBody,
) -> ApiResult<Response> {
    start(st, path, p, q, b, Mode::Refresh).await
}

async fn start(
    State(st): State<Arc<AppState>>,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    Query(q): Query<Selector>,
    AdminBody(b): AdminBody,
    mode: Mode,
) -> ApiResult<Response> {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    if !p.can(&name, Level::Admin) {
        return Err(err(StatusCode::FORBIDDEN, "dataset admin required"));
    }
    let ds = dataset(&st, &name)?;
    let b: BuildBody = body(&b)?;
    let settings = chosen(&st, &ds, &q)?;
    if let Some(why) = &settings.identity.graph_conflict {
        return Err(err_code(
            StatusCode::CONFLICT,
            configurations::REPORT_GRAPH_CONFLICT,
            why.clone(),
        ));
    }
    if !settings.enabled {
        return Err(not_enabled());
    }
    settings
        .check()
        .map_err(|m| err_code(StatusCode::BAD_REQUEST, "invalid-settings", m))?;
    crate::http::task_start_check(&st, Some(build::TASK_KIND), &ds.name)?;
    let task = build::spawn(&st, ds, settings, mode, b.confirm, None).map_err(|id| {
        err(
            StatusCode::CONFLICT,
            format!(
                "a {} task of /{name} is already queued or running (task {id})",
                build::TASK_KIND
            ),
        )
    })?;
    Ok(sparkles_runtime::http::tasks_ctx::accepted(task))
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ConfirmBody {
    task: String,
    #[serde(default = "yes")]
    confirm: bool,
}

fn yes() -> bool {
    true
}

/// Answer a waiting run. The run was started for one configuration and keeps it, so a
/// `config` only checks that the task is of that configuration.
async fn post_confirm(
    State(st): State<Arc<AppState>>,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    Query(q): Query<Selector>,
    AdminBody(b): AdminBody,
) -> ApiResult<Response> {
    if !p.can(&name, Level::Admin) {
        return Err(err(StatusCode::FORBIDDEN, "dataset admin required"));
    }
    let ds = dataset(&st, &name)?;
    let b: ConfirmBody = body(&b)?;
    if b.task.is_empty() {
        return Err(bad("task names the waiting build"));
    }
    let configuration = match q.config {
        Some(_) => Some(chosen(&st, &ds, &q)?.identity.id),
        None => None,
    };
    if !crate::graphrag::runtime(&st).answer_of(&ds.name, configuration, &b.task, b.confirm) {
        return Err(err_code(
            StatusCode::CONFLICT,
            "not-waiting",
            "no build of this dataset waits for confirmation under that task",
        ));
    }
    Ok(Json(json!({ "task": b.task, "confirmed": b.confirm })).into_response())
}

fn check_migration_declarations(cur: &crate::settings::Resolved) -> ApiResult<()> {
    if cur.declared.as_object().is_some_and(|m| !m.is_empty()) {
        return Err(err_code(
            StatusCode::CONFLICT,
            "declared-settings",
            "the settings file declares graphrag settings of this dataset; write its configurations there",
        ));
    }
    Ok(())
}

/// `POST /api/v1/datasets/{ds}/ai/graphrag/migrate`: write the dataset's single form as the named form
/// with one configuration, `default`, which keeps its identity, its build state, its
/// reports graph and the day's charges (spec C22b §5). It replaces one settings file, so
/// an interruption leaves either form whole. It calls no model.
async fn post_migrate(
    State(st): State<Arc<AppState>>,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Response> {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    if !p.can(&name, Level::Admin) {
        return Err(err(StatusCode::FORBIDDEN, "dataset admin required"));
    }
    let ds = dataset(&st, &name)?;
    let (st2, ds2) = (st.clone(), ds.clone());
    let cur = blocking(move || {
        Ok(crate::settings::resolved(
            &st2,
            &ds2,
            &crate::settings::GRAPHRAG,
        ))
    })
    .await?;
    let answer = |migrated: bool, d: &Document| {
        let list: Vec<Value> = d.all().iter().map(|s| s.identity.json()).collect();
        Json(json!({ "dataset": ds.name, "migrated": migrated, "configurations": list }))
            .into_response()
    };
    cur.status
        .clone()
        .map_err(|m| err_code(StatusCode::BAD_REQUEST, "invalid-settings", m))?;
    let doc: Document = serde_json::from_value(cur.effective.clone())
        .map_err(|e| err_code(StatusCode::BAD_REQUEST, "invalid-settings", e.to_string()))?;
    let Some(next) = doc.migrated() else {
        return Ok(answer(false, &doc));
    };
    check_migration_declarations(&cur)?;
    if !doc.select(None).is_some_and(|s| s.enabled) {
        return Err(not_enabled());
    }
    let body = serde_json::to_value(&next)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    // no build starts between the check for one and the new settings, and a settings
    // change since the read is refused instead of overwritten
    let (ds2, author) = (ds.clone(), p.id());
    blocking(move || {
        build::while_idle(&st, &ds2, || {
            crate::settings::http::apply_with(
                &st,
                &ds2,
                &crate::settings::GRAPHRAG,
                |live| {
                    check_migration_declarations(live)?;
                    Ok(crate::settings::http::Op::Put(body))
                },
                Some(&cur.etag),
                None,
                None,
                &author,
            )
        })
        .map_err(|id| {
            err(
                StatusCode::CONFLICT,
                format!(
                    "a {} task of /{name} is queued or running (task {id}), which the migration would stop",
                    build::TASK_KIND
                ),
            )
        })?
    })
    .await?;
    Ok(answer(true, &next))
}

/// The reports of a graph by status, as the caller reads them.
fn statuses(
    snap: &Arc<Snapshot>,
    opts: &QueryOptions,
    graph: &str,
) -> ApiResult<BTreeMap<String, u64>> {
    let q = format!(
        "SELECT ?s (COUNT(?r) AS ?n) WHERE {{ GRAPH <{graph}> {{ ?c <{}> ?r . ?r <{}> ?s }} }} GROUP BY ?s",
        gr("report"),
        gr("status")
    );
    let mut out: BTreeMap<String, u64> = Status::ALL
        .iter()
        .map(|s| (s.as_str().to_string(), 0))
        .collect();
    for r in rows(snap, opts, &q)? {
        if let (Some(s), Some(n)) = (lit(&r[0]), int(&r[1])) {
            out.insert(s, n);
        }
    }
    Ok(out)
}

/// Why a status has no reports.
const UNAVAILABLE: &str = "the reports are not available to this caller, whose access does not cover everything the build read";

async fn get_status(
    State(st): State<Arc<AppState>>,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    Query(q): Query<Selector>,
) -> ApiResult<Response> {
    let ds = dataset(&st, &name)?;
    let st2 = st.clone();
    let v = blocking(move || {
        let snap = ds.store.snapshot();
        let doc = configurations::document_at(&st2, &ds, &snap);
        let admin = p.can(&ds.name, Level::Admin);
        let found = doc.select(q.config.as_deref());
        let visible = found
            .as_ref()
            .is_some_and(|s| has_reports(&snap, &ds, &p, s));
        #[cfg(test)]
        fire_read_hook(&ds, ReadPoint::Checked);
        // an answer that differed between a hidden configuration and none would tell a
        // reader that the hidden one exists
        if !visible && !admin && (doc.is_named() || q.config.is_some()) {
            // the members that every answer has say nothing here
            let mut out = json!({
                "dataset": ds.name,
                "enabled": false,
                "reportsGraph": "",
                "available": false,
                "reason": UNAVAILABLE,
            });
            if doc.is_named() {
                out["configurations"] = listed(&doc, &snap, &ds, &p, admin);
            }
            return Ok(out);
        }
        // an unknown name under settings that cannot be used is their error
        let s = match found {
            Some(s) => s,
            None => named(&doc, &q)?,
        };
        let graph = s.reports_graph.clone();
        let mut out = json!({
            "dataset": ds.name,
            "enabled": s.enabled,
            "reportsGraph": graph,
            "refresh": s.refresh.mode,
        });
        name_configuration(&mut out, &s, &q);
        if doc.is_named() {
            out["configurations"] = listed(&doc, &snap, &ds, &p, admin);
        }
        if !visible {
            out["available"] = false.into();
            // whose reports the graph holds is for an administrator to know
            out["reason"] = match &s.identity.graph_conflict {
                Some(why) if admin => why.as_str().into(),
                _ => UNAVAILABLE.into(),
            };
            return Ok(out);
        }
        out["available"] = true.into();
        let opts = caller_options(&st, &ds, &p);
        out["reports"] = json!(statuses(&snap, &opts, &graph)?);
        let q = format!(
            "SELECT ?l (COUNT(?c) AS ?n) WHERE {{ GRAPH <{graph}> {{ ?c a <{}> ; <{}> ?l }} }} GROUP BY ?l ORDER BY ?l",
            gr("Community"),
            gr("level")
        );
        let mut levels = Vec::new();
        for r in rows(&snap, &opts, &q)? {
            if let (Some(l), Some(n)) = (int(&r[0]), int(&r[1])) {
                levels.push(json!({ "level": l, "communities": n }));
            }
        }
        out["levels"] = levels.into();
        let state = match build::state_for(&st2, &ds, s.identity.id) {
            Ok(s) => Some(s),
            Err(e) => {
                report_error(&mut out, &ds, STATE_UNREADABLE, &e);
                None
            }
        };
        // the record of the last run says what that run read: it shows only for the
        // configured graph, and to a restricted caller only while the run's footprint is
        // part of the graph the caller is proven for (§6.4)
        let restricted = p.view(&ds.name, Endpoint::Query).is_some();
        if let Some(b) = state.and_then(|s| s.last_build)
            && b.reports_graph == graph
            && (!restricted || footprint_present(&snap, &b.footprint, &graph))
        {
            out["lastBuild"] = json!({
                "sourceCommit": b.source_commit,
                "branch": b.branch,
                "finishedAt": b.finished_at,
                "tokens": b.tokens,
                "pending": b.pending.len(),
            });
        }
        if admin {
            let used = match ledger_of(&st2, &ds) {
                Ok((day, anomalies)) => {
                    out["anomalies"] = serde_json::to_value(anomalies).unwrap_or_default();
                    let today = day.day == build::today();
                    let used = |n: u64| if today { n } else { 0 };
                    Some((used(day.used), used(day.used_by(s.identity.id))))
                }
                Err(e) => {
                    report_error(&mut out, &ds, LEDGER_UNREADABLE, &e);
                    None
                }
            };
            // the day's budget belongs to the dataset, and in the named form each
            // configuration has a cap of its own within it
            out["budget"] = json!({
                "tokensPerBuild": s.budget.tokens_per_build,
                "tokensPerDay": s.identity.dataset_tokens_per_day.unwrap_or(s.budget.tokens_per_day),
            });
            if s.identity.is_named() {
                out["budget"]["configuration"] = json!({ "tokensPerDay": s.budget.tokens_per_day });
            }
            // left out when it is not known, since the member is an integer
            if let Some((dataset, own)) = used {
                out["budget"]["usedToday"] = json!(dataset);
                if s.identity.is_named() {
                    out["budget"]["configuration"]["usedToday"] = json!(own);
                }
            }
        }
        Ok(out)
    })
    .await?;
    Ok(Json(v).into_response())
}

/// The configurations a caller may know of: every one for an administrator, and for
/// another reader those whose reports are proven for them.
fn listed(doc: &Document, snap: &Arc<Snapshot>, ds: &Dataset, p: &Principal, admin: bool) -> Value {
    doc.all()
        .iter()
        .filter_map(|s| {
            let available = has_reports(snap, ds, p, s);
            (admin || available).then(|| {
                let mut v = s.identity.json();
                v["enabled"] = s.enabled.into();
                v["available"] = available.into();
                v
            })
        })
        .collect::<Vec<_>>()
        .into()
}

async fn get_communities(
    State(st): State<Arc<AppState>>,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    Query(config): Query<Selector>,
) -> ApiResult<Response> {
    let ds = dataset(&st, &name)?;
    let st2 = st.clone();
    let v = blocking(move || {
        let snap = ds.store.snapshot();
        let Some(s) = readable(&st2, &ds, &snap, &p, &config) else {
            return Ok(json!({ "available": false, "communities": [] }));
        };
        let graph = &s.reports_graph;
        let opts = caller_options(&st, &ds, &p);
        let q = format!(
            "SELECT ?c ?l ?parent ?n ?r ?title ?status ?rating WHERE {{ GRAPH <{graph}> {{ ?c a <{community}> ; <{level}> ?l ; <{count}> ?n . OPTIONAL {{ ?c <{broader}> ?parent }} OPTIONAL {{ ?c <{report}> ?r . OPTIONAL {{ ?r <{label}> ?title }} OPTIONAL {{ ?r <{status}> ?status }} OPTIONAL {{ ?r <{rating}> ?rating }} }} }} }} ORDER BY ?l DESC(?rating) ?c LIMIT 100000",
            community = gr("Community"),
            level = gr("level"),
            count = gr("memberCount"),
            broader = store::SKOS_BROADER,
            report = gr("report"),
            label = store::RDFS_LABEL,
            status = gr("status"),
            rating = gr("rating"),
        );
        let list: Vec<Value> = rows(&snap, &opts, &q)?
            .into_iter()
            .map(|r| {
                json!({
                    "iri": iri(&r[0]),
                    "level": int(&r[1]),
                    "parent": iri(&r[2]),
                    "memberCount": int(&r[3]),
                    "report": iri(&r[4]).map(|rep| json!({
                        "iri": rep,
                        "title": lit(&r[5]),
                        "status": lit(&r[6]),
                        "rating": int(&r[7]),
                    })),
                })
            })
            .collect();
        let mut out = json!({ "available": true, "reportsGraph": graph, "communities": list });
        name_configuration(&mut out, &s, &config);
        Ok(out)
    })
    .await?;
    Ok(Json(v).into_response())
}

#[derive(Deserialize)]
struct CommunityQuery {
    iri: String,
    config: Option<String>,
}

/// The most members listed for one community.
const MAX_MEMBERS: usize = 500;

async fn get_community(
    State(st): State<Arc<AppState>>,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    Query(q): Query<CommunityQuery>,
) -> ApiResult<Response> {
    let ds = dataset(&st, &name)?;
    let c = oxrdf::NamedNode::new(q.iri.as_str()).map_err(|_| bad("iri is not an IRI"))?;
    let st2 = st.clone();
    let v = blocking(move || {
        let none = || err(StatusCode::NOT_FOUND, "no such community");
        let config = Selector { config: q.config };
        let snap = ds.store.snapshot();
        let s = readable(&st2, &ds, &snap, &p, &config).ok_or_else(none)?;
        let graph = &s.reports_graph;
        let opts = caller_options(&st, &ds, &p);
        let head = rows(
            &snap,
            &opts,
            &format!(
                "SELECT ?l ?parent ?n ?f ?r WHERE {{ GRAPH <{graph}> {{ {c} a <{}> ; <{}> ?l ; <{}> ?n ; <{}> ?f . OPTIONAL {{ {c} <{}> ?parent }} OPTIONAL {{ {c} <{}> ?r }} }} }}",
                gr("Community"),
                gr("level"),
                gr("memberCount"),
                gr("factCount"),
                store::SKOS_BROADER,
                gr("report"),
            ),
        )?;
        let Some(h) = head.into_iter().next() else {
            return Err(none());
        };
        let mut out = json!({
            "iri": c.as_str(),
            "level": int(&h[0]),
            "parent": iri(&h[1]),
            "memberCount": int(&h[2]),
            "factCount": int(&h[3]),
        });
        let members: Vec<Value> = rows(
            &snap,
            &opts,
            &format!(
                "SELECT ?m (SAMPLE(?label) AS ?l) WHERE {{ GRAPH <{graph}> {{ {c} <{}> ?m }} OPTIONAL {{ GRAPH ?g {{ ?m <{}> ?label }} }} }} GROUP BY ?m ORDER BY ?m LIMIT {MAX_MEMBERS}",
                gr("member"),
                store::RDFS_LABEL,
            ),
        )?
        .into_iter()
        .map(|r| json!({ "iri": iri(&r[0]), "label": lit(&r[1]) }))
        .collect();
        out["members"] = members.into();
        let children: Vec<Value> = rows(
            &snap,
            &opts,
            &format!(
                "SELECT ?k ?title WHERE {{ GRAPH <{graph}> {{ ?k <{}> {c} . OPTIONAL {{ ?k <{}> ?r . ?r <{}> ?title }} }} }} ORDER BY ?k",
                store::SKOS_BROADER,
                gr("report"),
                store::RDFS_LABEL,
            ),
        )?
        .into_iter()
        .map(|r| json!({ "iri": iri(&r[0]), "title": lit(&r[1]) }))
        .collect();
        out["children"] = children.into();
        if let Some(rep) = iri(&h[4]) {
            out["report"] = report_json(&snap, &opts, graph, &rep)?;
        }
        name_configuration(&mut out, &s, &config);
        Ok(out)
    })
    .await?;
    Ok(Json(v).into_response())
}

/// Nodes a memberships request may list.
const MAX_MEMBERSHIP_NODES: usize = 20_000;
/// Nodes in one membership query.
const MEMBERSHIP_BATCH: usize = 1_000;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct MembershipsRequest {
    nodes: Vec<String>,
    level: Option<u64>,
}

/// `POST /api/v1/datasets/{ds}/ai/graphrag/memberships`: the communities of the reports graph that hold
/// each listed node, at one level or at every level, with each community's member count
/// and report title. Read on main only and through the caller's view, under the coverage
/// rule of §6.3, so a caller for whom the graph is not proven gets `available: false`.
async fn post_memberships(
    State(st): State<Arc<AppState>>,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    Query(config): Query<Selector>,
    QueryBody(b): QueryBody,
) -> ApiResult<Response> {
    let ds = dataset(&st, &name)?;
    let req: MembershipsRequest = body(&b)?;
    if req.nodes.len() > MAX_MEMBERSHIP_NODES {
        return Err(bad(format!(
            "nodes lists {} terms; at most {MAX_MEMBERSHIP_NODES} are allowed",
            req.nodes.len()
        )));
    }
    let mut nodes = Vec::with_capacity(req.nodes.len());
    for n in &req.nodes {
        let n = n
            .strip_prefix('<')
            .and_then(|n| n.strip_suffix('>'))
            .unwrap_or(n);
        nodes.push(
            oxrdf::NamedNode::new(n).map_err(|_| bad(format!("'{n}' in nodes is not an IRI")))?,
        );
    }
    let branch = ds.store.branch_name();
    if branch != "main" {
        return Ok(Json(json!({
            "available": false,
            "reason": format!("GraphRAG communities are read on main, where their reports are built, and this request reads the branch '{branch}'"),
            "memberships": [],
            "communities": [],
        }))
        .into_response());
    }
    let st2 = st.clone();
    let v = blocking(move || {
        let snap = ds.store.snapshot();
        let Some(s) = readable(&st2, &ds, &snap, &p, &config) else {
            return Ok(json!({ "available": false, "memberships": [], "communities": [] }));
        };
        let graph = &s.reports_graph;
        let opts = caller_options(&st, &ds, &p);
        let level = req
            .level
            .map(|l| format!("FILTER(?l = {l})"))
            .unwrap_or_default();
        let mut memberships = Vec::new();
        let mut communities: BTreeMap<String, ()> = BTreeMap::new();
        for chunk in nodes.chunks(MEMBERSHIP_BATCH) {
            let values: String = chunk.iter().map(|n| format!("{n} ")).collect();
            let q = format!(
                "SELECT ?m ?c ?l WHERE {{ VALUES ?m {{ {values}}} GRAPH <{graph}> {{ ?c <{member}> ?m ; <{lvl}> ?l . }} {level} }}",
                member = gr("member"),
                lvl = gr("level"),
            );
            for r in rows(&snap, &opts, &q)? {
                let (Some(m), Some(c)) = (iri(&r[0]), iri(&r[1])) else {
                    continue;
                };
                communities.insert(c.clone(), ());
                memberships.push(json!({ "node": m, "community": c, "level": int(&r[2]) }));
            }
        }
        let mut list = Vec::new();
        let keys: Vec<String> = communities.into_keys().collect();
        for chunk in keys.chunks(MEMBERSHIP_BATCH) {
            let values: String = chunk.iter().map(|c| format!("<{c}> ")).collect();
            let q = format!(
                "SELECT ?c ?l ?n ?title WHERE {{ VALUES ?c {{ {values}}} GRAPH <{graph}> {{ ?c <{lvl}> ?l ; <{count}> ?n . OPTIONAL {{ ?c <{report}> ?r . ?r <{label}> ?title }} }} }}",
                lvl = gr("level"),
                count = gr("memberCount"),
                report = gr("report"),
                label = store::RDFS_LABEL,
            );
            for r in rows(&snap, &opts, &q)? {
                list.push(json!({
                    "iri": iri(&r[0]),
                    "level": int(&r[1]),
                    "memberCount": int(&r[2]),
                    "title": lit(&r[3]),
                }));
            }
        }
        let mut out = json!({
            "available": true,
            "reportsGraph": graph,
            "memberships": memberships,
            "communities": list,
        });
        name_configuration(&mut out, &s, &config);
        Ok(out)
    })
    .await?;
    Ok(Json(v).into_response())
}

/// A report with its findings, citations and provenance.
fn report_json(
    snap: &Arc<Snapshot>,
    opts: &QueryOptions,
    graph: &str,
    rep: &str,
) -> ApiResult<Value> {
    let r = rows(
        snap,
        opts,
        &format!(
            "SELECT ?title ?summary ?status ?rating ?failure ?model ?in ?out ?at ?prev ?dc ?du ?commit ?policy ?version ?configuration WHERE {{ GRAPH <{graph}> {{ <{rep}> <{status}> ?status . OPTIONAL {{ <{rep}> <{policy}> ?policy ; <{version}> ?version ; <{configuration}> ?configuration }} OPTIONAL {{ <{rep}> <{label}> ?title }} OPTIONAL {{ <{rep}> <{summary}> ?summary }} OPTIONAL {{ <{rep}> <{rating}> ?rating }} OPTIONAL {{ <{rep}> <{failure}> ?failure }} OPTIONAL {{ <{rep}> <{prov}wasGeneratedBy> ?a . ?a <{spk}model> ?model ; <{spk}inputTokens> ?in ; <{spk}outputTokens> ?out ; <{prov}startedAtTime> ?at }} OPTIONAL {{ <{rep}> <{prov}wasRevisionOf> ?prev }} OPTIONAL {{ <{rep}> <{dc}> ?dc }} OPTIONAL {{ <{rep}> <{du}> ?du }} OPTIONAL {{ <{rep}> <{sc}> ?commit }} }} }}",
            status = gr("status"),
            label = store::RDFS_LABEL,
            summary = gr("summary"),
            rating = gr("rating"),
            failure = gr("failure"),
            prov = store::PROV,
            spk = store::SPK,
            dc = gr("droppedCitations"),
            du = gr("droppedUnsupported"),
            sc = gr("sourceCommit"),
            policy = gr("reviewPolicy"),
            version = gr("policyVersion"),
            configuration = gr("evidenceConfiguration"),
        ),
    )?;
    let Some(r) = r.into_iter().next() else {
        return Ok(Value::Null);
    };
    let mut out = json!({
        "iri": rep,
        "title": lit(&r[0]),
        "summary": lit(&r[1]),
        "status": lit(&r[2]),
        "rating": int(&r[3]),
        "failure": lit(&r[4]),
        "revisionOf": iri(&r[9]),
        "droppedCitations": int(&r[10]),
        "droppedUnsupported": int(&r[11]),
        "sourceCommit": int(&r[12]),
    });
    // a report read under a review policy names it (spec C25, "Reports on accepted
    // evidence"); one without has no such member
    let policy = iri(&r[13]);
    if let Some(p) = &policy {
        out["reviewPolicy"] = json!({
            "iri": p,
            "version": int(&r[14]),
            "configuration": lit(&r[15]),
        });
    }
    if lit(&r[5]).is_some() {
        out["activity"] = json!({
            "model": lit(&r[5]),
            "inputTokens": int(&r[6]),
            "outputTokens": int(&r[7]),
            "startedAt": lit(&r[8]),
        });
    }
    let mut findings: BTreeMap<u64, Value> = BTreeMap::new();
    for f in rows(
        snap,
        opts,
        &format!(
            "SELECT ?n ?text ?p ?o WHERE {{ GRAPH <{graph}> {{ <{rep}> <{}> ?f . ?f <{}> ?n ; <{}> ?text . OPTIONAL {{ ?f ?p ?o FILTER(?p IN (<{}>, <{}>, <{}>, <{}>, <{}>)) }} }} }}",
            gr("finding"),
            gr("order"),
            gr("text"),
            gr("about"),
            gr("cites"),
            gr("unmatchedName"),
            gr("citesClaim"),
            gr("citesDecision"),
        ),
    )? {
        let (Some(n), Some(text)) = (int(&f[0]), lit(&f[1])) else {
            continue;
        };
        let e = findings.entry(n).or_insert_with(|| {
            let mut v = json!({ "text": text, "about": [], "cites": [], "unmatchedNames": [] });
            if policy.is_some() {
                v["claims"] = json!([]);
                v["decisions"] = json!([]);
            }
            v
        });
        let key = match iri(&f[2]).as_deref() {
            Some(p) if p == gr("about") => "about",
            Some(p) if p == gr("cites") => "cites",
            Some(p) if p == gr("unmatchedName") => "unmatchedNames",
            Some(p) if p == gr("citesClaim") && policy.is_some() => "claims",
            Some(p) if p == gr("citesDecision") && policy.is_some() => "decisions",
            _ => continue,
        };
        let v = match &f[3] {
            Some(Term::Literal(l)) => Value::String(l.value().to_string()),
            // claims and decisions are IRIs, as the evidence operations name them
            Some(Term::NamedNode(n)) if matches!(key, "claims" | "decisions") => {
                Value::String(n.as_str().to_string())
            }
            Some(t) => Value::String(t.to_string()),
            None => continue,
        };
        if let Some(a) = e[key].as_array_mut()
            && !a.contains(&v)
        {
            a.push(v);
        }
    }
    out["findings"] = findings.into_values().collect::<Vec<_>>().into();
    Ok(out)
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ReviewBody {
    report: String,
    /// `reviewed` or `rejected`
    #[serde(default)]
    status: Option<String>,
    /// a person's edit: a new report that supersedes this one, `reviewed`
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    summary: Option<String>,
}

/// The longest edited title and summary, in bytes.
const MAX_EDIT_BYTES: usize = 16 * 1024;

async fn post_review(
    State(st): State<Arc<AppState>>,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    Query(config): Query<Selector>,
    AdminBody(b): AdminBody,
) -> ApiResult<Response> {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    if !p.can(&name, Level::Write) {
        return Err(err(
            StatusCode::FORBIDDEN,
            "write access to the dataset required",
        ));
    }
    let ds = dataset(&st, &name)?;
    let b: ReviewBody = body(&b)?;
    let rep = oxrdf::NamedNode::new(b.report.as_str()).map_err(|_| bad("report is not an IRI"))?;
    let edit = b.title.is_some() || b.summary.is_some();
    let status = match b.status.as_deref() {
        None if edit => Status::Reviewed,
        None => {
            return Err(bad(
                "status is reviewed or rejected, or the body edits the report",
            ));
        }
        Some(s) => match Status::parse(s) {
            Some(s @ (Status::Reviewed | Status::Rejected)) => s,
            _ => return Err(bad("status is reviewed or rejected")),
        },
    };
    if edit && status != Status::Reviewed {
        return Err(bad("an edited report is reviewed"));
    }
    for t in [&b.title, &b.summary].into_iter().flatten() {
        if t.trim().is_empty() || t.len() > MAX_EDIT_BYTES {
            return Err(bad(
                "an edited title or summary is between 1 and 16384 bytes",
            ));
        }
    }
    let author = crate::http::author(&p);
    let st2 = st.clone();
    let v = blocking(move || {
        let none = || err(StatusCode::NOT_FOUND, "no such report");
        readable(&st2, &ds, &ds.store.snapshot(), &p, &config).ok_or_else(none)?;
        // only an unrestricted writer writes a guarded graph (§6.2): a restricted one
        // could otherwise write past its grants, or copy a report it sees only in part
        // a read-only grant on the update endpoint also has no restrictions, so the
        // caller must be allowed to write through that endpoint as well
        if !p.can_at(&ds.name, Endpoint::Update, Level::Write)
            || p.view(&ds.name, Endpoint::Update).is_some()
        {
            return Err(err_code(
                StatusCode::FORBIDDEN,
                "restricted-writer",
                "reviewing a community report needs write access to the dataset without graph or triple restrictions",
            ));
        }
        // reviews and builds of the dataset commit one at a time, and the report is read
        // under the same lock. The settings stay as they are read here until the commit.
        let lock = crate::graphrag::runtime(&st2).lock(&ds.name);
        let _held = lock.lock();
        let settings_lock = st2
            .settings
            .write_lock(&ds.name, &crate::settings::GRAPHRAG);
        let _settings = settings_lock.lock();
        let snap = ds.store.snapshot();
        let s = readable(&st2, &ds, &snap, &p, &config).ok_or_else(none)?;
        let graph = s.reports_graph.clone();
        // the report as the caller reads it, and its community
        let opts = caller_options(&st, &ds, &p);
        let found = rows(
            &snap,
            &opts,
            &format!(
                "SELECT ?c ?lang WHERE {{ GRAPH <{graph}> {{ ?c <{}> {rep} . OPTIONAL {{ {rep} <{}> ?summary BIND(LANG(?summary) AS ?lang) }} }} }}",
                gr("report"),
                gr("summary"),
            ),
        )?;
        let Some(f) = found.into_iter().next() else {
            return Err(none());
        };
        let community = iri(&f[0]).ok_or_else(none)?;
        let text = if edit {
            let lang = lit(&f[1]).filter(|l| !l.is_empty()).unwrap_or(s.language.clone());
            revision_text(&snap, &opts, &graph, rep.as_str(), &community, &lang, b.title.as_deref(), b.summary.as_deref())?
        } else {
            format!(
                "DELETE {{ GRAPH <{graph}> {{ {rep} <{status}> ?s }} }} INSERT {{ GRAPH <{graph}> {{ {rep} <{status}> \"{new}\" }} }} WHERE {{ GRAPH <{graph}> {{ {rep} <{status}> ?s }} }}",
                status = gr("status"),
                new = status.as_str(),
            )
        };
        // a direct write takes neither lock, so the owner and the report are checked again
        // under the writer lock, on the state the review is written to. An edit inserts what
        // it read, and would bring back a report that was dropped since.
        let owned = s.clone();
        let (community_term, report_term) = (format!("<{community}>"), rep.to_string());
        let still_there = sparkles::guard::Precondition::new(move |head| {
            if let Some(why) = configurations::graph_conflict(head, &owned) {
                return Err(sparkles::Error::PreconditionFailed(why));
            }
            let records = configurations::report_records(head, &owned.reports_graph)?;
            let linked = records
                .iter()
                .any(|[s, p, o]| *s == community_term && p == "report" && *o == report_term);
            let held = records
                .iter()
                .any(|[s, p, _]| *s == report_term && p == "status");
            if linked && held {
                Ok(())
            } else {
                Err(sparkles::Error::PreconditionFailed("no such report".into()))
            }
        });
        #[cfg(test)]
        fire_read_hook(&ds, ReadPoint::Publish);
        let o = QueryOptions {
            write: sparkles::guard::WriteOptions {
                message: Some("GraphRAG review".into()),
                author: author.clone(),
                precondition: Some(still_there),
                ..Default::default()
            },
            ..ds.dataset.query_options()
        };
        let stats =
            sparkles::sparql::update::update_as(&ds.store, &text, &o, sparkles::commit::CommitKind::Graphrag)
                .map_err(|e| match e {
                    // as a request that came after the write finds it
                    sparkles::Error::PreconditionFailed(_) => none(),
                    e => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
                })?;
        let after = ds.store.snapshot();
        if configurations::graph_conflict(&after, &s).is_none() {
            let counts = statuses(&after, &QueryOptions::default(), &graph)?;
            crate::graphrag::runtime(&st2)
                .update_if_live(&st2, &ds.name, super::runtime::owner_id(&ds), |f| {
                    let reports = Status::ALL
                        .iter()
                        .map(|s| (s.as_str(), counts.get(s.as_str()).copied().unwrap_or(0)))
                        .collect();
                    f.set(s.identity.id, reports, None);
                });
        }
        let mut out = json!({
            "report": b.report,
            "status": status.as_str(),
            "commit": stats.commit.map(|c| c.commit.seq),
        });
        name_configuration(&mut out, &s, &config);
        Ok(out)
    })
    .await?;
    Ok(Json(v).into_response())
}

/// The update that supersedes report `old` with a person's edit (§4). The new report
/// copies the old one's triples and those of its findings under new IRIs, with the
/// edited title or summary, status `reviewed` and `prov:wasRevisionOf` the old report.
/// It has no activity, since the commit's author is the person who wrote it. The old
/// report keeps its triples, and the community links to the new one.
#[allow(clippy::too_many_arguments)]
fn revision_text(
    snap: &Arc<Snapshot>,
    opts: &QueryOptions,
    graph: &str,
    old: &str,
    community: &str,
    lang: &str,
    title: Option<&str>,
    summary: Option<&str>,
) -> ApiResult<String> {
    use oxrdf::{Literal, NamedNode, NamedOrBlankNode, Triple};
    let new = store::new_report_iri();
    let moved = |t: &str| -> Option<String> {
        if t == old {
            Some(new.clone())
        } else {
            t.strip_prefix(old)
                .filter(|r| r.starts_with('#'))
                .map(|r| format!("{new}{r}"))
        }
    };
    let found = rows(
        snap,
        opts,
        &format!(
            "SELECT ?s ?p ?o WHERE {{ GRAPH <{graph}> {{ ?s ?p ?o FILTER(?s = <{old}> || STRSTARTS(STR(?s), \"{old}#\")) }} }}"
        ),
    )?;
    let skip = [
        store::RDFS_LABEL.to_string(),
        gr("summary"),
        gr("status"),
        format!("{}wasRevisionOf", store::PROV),
        format!("{}wasGeneratedBy", store::PROV),
        gr("editOf"),
    ];
    let activity = store::activity_iri(old);
    let mut triples: Vec<Triple> = Vec::new();
    let mut old_title = None;
    let mut old_summary = None;
    // an edit of a report read under a review policy keeps the report it edits, whose
    // activity names what the copied citations read (spec C25)
    let mut policy = false;
    for r in found {
        let (Some(Term::NamedNode(s)), Some(Term::NamedNode(p)), Some(o)) =
            (r[0].clone(), r[1].clone(), r[2].clone())
        else {
            continue;
        };
        if s.as_str() == activity {
            continue;
        }
        if s.as_str() == old {
            policy |= p.as_str() == gr("reviewPolicy");
            if p.as_str() == store::RDFS_LABEL {
                old_title = lit(&Some(o.clone()));
            } else if p.as_str() == gr("summary") {
                old_summary = lit(&Some(o.clone()));
            }
            if skip.iter().any(|k| k == p.as_str()) {
                continue;
            }
        }
        let subject = moved(s.as_str()).unwrap_or_else(|| s.as_str().to_string());
        let object = match &o {
            Term::NamedNode(n) => match moved(n.as_str()) {
                Some(m) => Term::NamedNode(NamedNode::new_unchecked(m)),
                None => o,
            },
            _ => o,
        };
        triples.push(Triple::new(
            NamedOrBlankNode::NamedNode(NamedNode::new_unchecked(subject)),
            p,
            object,
        ));
    }
    let text = |v: &str| {
        Term::Literal(
            Literal::new_language_tagged_literal(v, lang)
                .unwrap_or_else(|_| Literal::new_simple_literal(v)),
        )
    };
    let id = || NamedOrBlankNode::NamedNode(NamedNode::new_unchecked(new.as_str()));
    let pred = |p: &str| NamedNode::new_unchecked(p);
    if let Some(t) = title.map(str::to_string).or(old_title) {
        triples.push(Triple::new(id(), pred(store::RDFS_LABEL), text(&t)));
    }
    if let Some(t) = summary.map(str::to_string).or(old_summary) {
        triples.push(Triple::new(id(), pred(&gr("summary")), text(&t)));
    }
    triples.push(Triple::new(
        id(),
        pred(&gr("status")),
        Term::Literal(Literal::new_simple_literal(Status::Reviewed.as_str())),
    ));
    triples.push(Triple::new(
        id(),
        pred(&format!("{}wasRevisionOf", store::PROV)),
        Term::NamedNode(NamedNode::new_unchecked(old)),
    ));
    if policy {
        triples.push(Triple::new(
            id(),
            pred(&gr("editOf")),
            Term::NamedNode(NamedNode::new_unchecked(old)),
        ));
    }
    triples.push(Triple::new(
        NamedOrBlankNode::NamedNode(NamedNode::new_unchecked(community)),
        pred(&gr("report")),
        Term::NamedNode(NamedNode::new_unchecked(new.as_str())),
    ));
    let body: Vec<String> = triples
        .iter()
        .map(|t| format!("{} {} {} .", t.subject, t.predicate, t.object))
        .collect();
    Ok(format!(
        "DELETE DATA {{ GRAPH <{graph}> {{ <{community}> <{report}> <{old}> }} }} ;\nINSERT DATA {{ GRAPH <{graph}> {{\n{}\n}} }}",
        body.join("\n"),
        report = gr("report"),
    ))
}

/// The most unreviewed reports the inbox lists.
const MAX_INBOX_REPORTS: usize = 50;

/// The `communities` member of the review inbox (§2.3): the current unreviewed reports,
/// for a caller for whom the reports graph is proven, and for a dataset admin the
/// accounting anomalies (§3.5). A part that cannot be read is left out and named in
/// `errors`. `None` when GraphRAG is off for the dataset. It reads the default report
/// configuration.
pub fn inbox_member(st: &AppState, ds: &Dataset, p: &Principal) -> Option<Value> {
    let snap = &ds.store.snapshot();
    let s = configurations::selected_at(st, ds, snap);
    #[cfg(test)]
    fire_read_hook(ds, ReadPoint::Checked);
    // reports that cannot be read show no owner either, which disables their configuration
    let unreadable = s.identity.reports_unreadable;
    if !s.enabled && !unreadable {
        return None;
    }
    let admin = p.can(&ds.name, Level::Admin);
    let proven = proven(snap, ds, p, &s.reports_graph);
    let mut out = json!({ "reportsGraph": "" });
    // a reader learns of a named configuration only from reports they may read
    if proven || admin || !s.identity.is_named() {
        out["reportsGraph"] = s.reports_graph.clone().into();
        name_configuration(&mut out, &s, &Selector::default());
    }
    if admin {
        match ledger_of(st, ds) {
            Ok((_, anomalies)) => {
                out["anomalies"] = serde_json::to_value(anomalies).unwrap_or_default();
            }
            Err(e) => report_error(&mut out, ds, LEDGER_UNREADABLE, &e),
        }
    }
    if !proven {
        out["available"] = false.into();
        return Some(out);
    }
    out["available"] = true.into();
    if unreadable {
        let why = s.identity.graph_conflict.as_deref().unwrap_or_default();
        report_error(&mut out, ds, REPORTS_UNREADABLE, why);
        return Some(out);
    }
    let graph = &s.reports_graph;
    let opts = caller_options(st, ds, p);
    let q = format!(
        "SELECT ?c ?r ?title ?rating ?l WHERE {{ GRAPH <{graph}> {{ ?c <{report}> ?r ; <{level}> ?l . ?r <{status}> \"unreviewed\" . OPTIONAL {{ ?r <{label}> ?title }} OPTIONAL {{ ?r <{rating}> ?rating }} }} }} ORDER BY DESC(?rating) ?c LIMIT {}",
        MAX_INBOX_REPORTS + 1,
        report = gr("report"),
        level = gr("level"),
        status = gr("status"),
        label = store::RDFS_LABEL,
        rating = gr("rating"),
    );
    let read = rows(snap, &opts, &q).and_then(|r| Ok((r, statuses(snap, &opts, graph)?)));
    let (found, counts) = match read {
        Ok(r) => r,
        Err(e) => {
            report_error(&mut out, ds, REPORTS_UNREADABLE, &e.1.to_string());
            return Some(out);
        }
    };
    let mut list: Vec<Value> = found
        .into_iter()
        .map(|r| {
            json!({
                "community": iri(&r[0]),
                "report": iri(&r[1]),
                "title": lit(&r[2]),
                "rating": int(&r[3]),
                "level": int(&r[4]),
            })
        })
        .collect();
    let truncated = list.len() > MAX_INBOX_REPORTS;
    list.truncate(MAX_INBOX_REPORTS);
    out["unreviewed"] = counts.get("unreviewed").copied().unwrap_or(0).into();
    out["reports"] = list.into();
    out["truncated"] = truncated.into();
    Some(out)
}

/// The metrics of §8: reports by status, tokens by phase, stale communities and
/// accounting anomalies, as of the last build or review since the server started.
pub fn metrics(st: &AppState, out: &mut String) {
    use std::fmt::Write;
    let figures = crate::graphrag::runtime(st).figures(st);
    if figures.is_empty() {
        return;
    }
    let esc = |v: &str| {
        v.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
    };
    let family = |o: &mut String, name: &str, kind: &str, help: &str| {
        let _ = writeln!(o, "# HELP {name} {help}");
        let _ = writeln!(o, "# TYPE {name} {kind}");
    };
    family(
        out,
        "sparkles_graphrag_reports",
        "gauge",
        "Current GraphRAG community reports by status, as of the last build or review.",
    );
    for (ds, f) in &figures {
        for s in Status::ALL {
            let n = f.reports.get(s.as_str()).copied().unwrap_or(0);
            let _ = writeln!(
                out,
                "sparkles_graphrag_reports{{dataset=\"{}\",status=\"{}\"}} {n}",
                esc(ds),
                s.as_str()
            );
        }
    }
    family(
        out,
        "sparkles_graphrag_tokens_total",
        "counter",
        "Tokens counted against GraphRAG budgets, by phase (build or refresh).",
    );
    for (ds, f) in &figures {
        for phase in ["build", "refresh"] {
            let n = f.tokens.get(phase).copied().unwrap_or(0);
            let _ = writeln!(
                out,
                "sparkles_graphrag_tokens_total{{dataset=\"{}\",phase=\"{phase}\"}} {n}",
                esc(ds)
            );
        }
    }
    family(
        out,
        "sparkles_graphrag_stale_communities",
        "gauge",
        "Communities the last GraphRAG run left pending for a later one.",
    );
    for (ds, f) in &figures {
        let _ = writeln!(
            out,
            "sparkles_graphrag_stale_communities{{dataset=\"{}\"}} {}",
            esc(ds),
            f.stale
        );
    }
    family(
        out,
        "sparkles_graphrag_accounting_anomalies_total",
        "counter",
        "Model responses whose reported usage passed their reservation.",
    );
    for (ds, f) in &figures {
        let _ = writeln!(
            out,
            "sparkles_graphrag_accounting_anomalies_total{{dataset=\"{}\"}} {}",
            esc(ds),
            f.anomalies
        );
    }
}

#[cfg(test)]
mod tests;
