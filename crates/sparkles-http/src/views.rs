//! Incremental views (spec F13 §2.1): `/api/v1/datasets/{ds}/views` lists a dataset's views with
//! their state, `/api/v1/datasets/{ds}/views/{name}` defines, reads and removes one, and
//! `/api/v1/datasets/{ds}/views/{name}/rebuild` evaluates one again. `SERVICE view:read` reads a
//! view's rows inside a query. `/api/v1/datasets/{ds}/view-graphs` lists the output graphs of `graph`
//! views and those marked as undeclassified, and `/api/v1/datasets/{ds}/view-graphs/declassify`
//! removes a mark.

use super::{AdminBody, ApiError, ApiResult, St, blocking, dataset, err};
use axum::Extension;
use axum::Json;
use axum::extract::{Path, Query};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value as J, json};
use sparkles::access::GraphAccess;
use sparkles::incr::ViewDef;
use sparkles_runtime::auth::{Endpoint, Principal};
use std::sync::Arc;
use std::time::Duration;

pub use sparkles_runtime::http::views_ctx::{declassified, manage_refused, start, status};

fn info_json(ds: &str, v: &sparkles::incr::ViewInfo) -> J {
    let mut j = serde_json::to_value(v).unwrap_or_default();
    j["dataset"] = ds.into();
    j
}

/// Leave out what a view's data discloses for a caller who may not read the view: its
/// row count, the size of its state, and the details of why it is suspended, which can
/// name the size of its state. `readable` is decided on the same registry entry as `j`.
fn redact(j: &mut J, readable: bool) {
    if readable {
        return;
    }
    let Some(o) = j.as_object_mut() else {
        return;
    };
    o.remove("rows");
    o.remove("stateBytes");
    if o.get("state").and_then(J::as_str) == Some("suspended")
        && let Some(reason) = o.get_mut("reason")
    {
        // keep the code that names the cause, such as `over-budget`, and drop the rest
        let code = reason
            .as_str()
            .and_then(|r| r.split_once(':'))
            .map(|(code, _)| code.trim())
            .filter(|c| !c.is_empty() && c.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'))
            .unwrap_or("suspended")
            .to_string();
        *reason = J::String(code);
    }
}

/// The grants a metadata route decides a caller's views by.
fn metadata_reader(
    ds: &sparkles_runtime::state::Dataset,
    p: &Principal,
) -> Option<Option<Arc<GraphAccess>>> {
    p.view_reader(&ds.name)
}

/// Whether `j` is readable for `reader` as [`metadata_reader`] gives it.
fn readable_for(reader: &Option<Option<Arc<GraphAccess>>>, readable: bool) -> bool {
    reader.is_some() && readable
}

/// `GET /api/v1/datasets/{ds}/views`
pub(super) async fn list(
    st: St,
    Path(ds_name): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &ds_name)?;
    let reader = metadata_reader(&ds, &p);
    let captured = ds
        .dataset
        .views()
        .list_readable(reader.as_ref().and_then(|r| r.as_ref()));
    #[cfg(test)]
    hooks::after_capture(&ds.dataset.store().dataset_id().to_string());
    let views: Vec<J> = captured
        .iter()
        .map(|(v, readable)| {
            let mut j = info_json(&ds.name, v);
            if let Some(o) = j.as_object_mut() {
                o.remove("plan");
                o.remove("dataset");
            }
            redact(&mut j, readable_for(&reader, *readable));
            j
        })
        .collect();
    Ok(Json(json!({ "dataset": ds.name, "views": views })))
}

/// `GET /api/v1/datasets/{ds}/views/{name}`
pub(super) async fn get_view(
    st: St,
    Path((ds_name, name)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &ds_name)?;
    let reader = metadata_reader(&ds, &p);
    let (v, readable) = ds
        .dataset
        .views()
        .get_readable(&name, reader.as_ref().and_then(|r| r.as_ref()))
        .ok_or_else(|| {
            ApiError::from(sparkles::incr::error(
                "view-not-found",
                format!("no view '{name}' in /{}", ds.name),
            ))
        })?;
    #[cfg(test)]
    hooks::after_capture(&ds.dataset.store().dataset_id().to_string());
    let mut j = info_json(&ds.name, &v);
    redact(&mut j, readable_for(&reader, readable));
    Ok(Json(j))
}

/// The read-only refusal of a view management request, recorded in the audit log.
fn read_only(ds: &str, view: &str, p: &Principal) -> ApiError {
    manage_refused(ds, view, p, "read-only");
    sparkles_runtime::config::Refusal::ServerReadOnly.into()
}

// Selectors also govern branches created later. A wildcard requires a
// dataset-wide grant, even if all currently open branches are covered.
fn authorize_branches<'a>(
    p: &'a Principal,
    ds: &'a str,
    name: &'a str,
) -> impl Fn(&ViewDef) -> sparkles::Result<()> + 'a {
    use sparkles_runtime::auth::{Level, on_branch};
    move |def| {
        if def.branches.iter().all(|branch| {
            if branch.contains('*') {
                p.admin_every_branch(ds)
            } else {
                p.can(&on_branch(ds, branch), Level::Admin)
            }
        }) {
            Ok(())
        } else {
            manage_refused(ds, name, p, "level");
            Err(sparkles::incr::error(
                "view-access",
                "view management requires admin on every selected branch",
            ))
        }
    }
}

/// `PUT /api/v1/datasets/{ds}/views/{name}`. Branch views retain their definer so each
/// branch resolves the user's own graph grants on that branch.
pub(super) async fn put_view(
    st: St,
    Path((ds_name, name)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    headers: axum::http::HeaderMap,
    AdminBody(body): AdminBody,
) -> ApiResult<Response> {
    if st.read_only {
        return Err(read_only(&ds_name, &name, &p));
    }
    let ds = dataset(&st, &ds_name)?;
    let mut j: J = serde_json::from_slice(&body)
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")))?;
    if let Some(o) = j.as_object_mut() {
        // the members of a GET answer, so that one can be sent back
        for k in [
            "name",
            "dataset",
            "state",
            "commit",
            "commits",
            "outputGraph",
            "outputCommit",
            "task",
            "columns",
            "rows",
            "stateBytes",
            "passes",
            "skipped",
            "passMs",
            "recomputeMs",
            "evaluation",
            "evaluationReason",
            "plan",
            "reason",
            "code",
            "error",
            "definition",
        ] {
            o.remove(k);
        }
    }
    let mut def: ViewDef = serde_json::from_value(j)
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid view: {e}")))?;
    authorize_branches(&p, &ds.name, &name)(&def)?;
    let propagates = def.branches.iter().any(|b| b != sparkles::branch::MAIN);
    if def.principal.is_none()
        && !p.is_local()
        && (propagates || p.view(&ds.name, Endpoint::Query).is_some())
    {
        if p.kind != sparkles_runtime::auth::Kind::User {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "name a configured user as the principal for a restricted or branch view",
            ));
        }
        def.principal = Some(p.name.to_string());
    }
    let create_only = match headers.get(axum::http::header::IF_NONE_MATCH) {
        None => false,
        Some(v) if v == "*" => true,
        Some(_) => return Err(err(StatusCode::BAD_REQUEST, "expected If-None-Match: *")),
    };
    let existed = !create_only && ds.dataset.views().get(&name).is_some();
    let who = p.id();
    let definer = p.clone();
    let ds2 = ds.clone();
    let n2 = name.clone();
    let state = (*st).clone();
    let (info, task) = blocking(move || {
        let (info, build) = ds2
            .dataset
            .inner_state()
            .views
            .put_build_conditional(
                &ds2.store,
                &n2,
                def,
                authorize_branches(&p, &ds2.name, &n2),
                create_only,
            )
            .map_err(|e| {
                if e.code() == "view-exists" {
                    err(StatusCode::PRECONDITION_FAILED, "view already exists")
                } else {
                    e.into()
                }
            })?;
        // the first evaluation, as a task the caller can follow
        let task = build_task(&state, &ds2, &n2, build);
        // a task that was not admitted has suspended the view
        let info = match ds2.dataset.views().get(&n2) {
            Some(now) if !task.active() && now.definition == info.definition => now,
            _ => info,
        };
        Ok((info, task))
    })
    .await?;
    tracing::info!(
        target: "sparkles::audit",
        event = "view_defined",
        op = "manage",
        decision = "allow",
        dataset = ds.name.as_str(),
        view = name.as_str(),
        principal = who.as_str()
    );
    declassified(&ds.name, &name, &info.definition, &definer);
    let mut out = info_json(&ds.name, &info);
    out["task"] = task.id.into();
    let code = if existed {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((code, Json(out)).into_response())
}

/// Follow the evaluation `build` of view `name` in a task. Cancelling the task suspends
/// the view until a rebuild, also while the task waits for a slot, and so does a server
/// that does not admit the task. A later evaluation of the view goes on.
fn build_task(
    st: &Arc<sparkles_runtime::state::AppState>,
    ds: &Arc<sparkles_runtime::state::Dataset>,
    name: &str,
    build: sparkles::incr::ViewBuild,
) -> sparkles_runtime::state::Task {
    let followed = ds.clone();
    let name = name.to_string();
    let (queued, queued_name, queued_build) = (ds.clone(), name.clone(), build.clone());
    st.start_follower_task(
        "view-build",
        &ds.name,
        move || {
            let runtime = &queued.dataset.inner_state().views;
            // the evaluation runs without the task; a view deleted since has none
            if let Err(e) = runtime.cancel_build(&queued_name, Some(&queued_build)) {
                tracing::debug!(
                    target: "sparkles::incr::runtime",
                    "view {queued_name}: nothing to cancel: {e}"
                );
            }
        },
        move |t| {
            // The evaluation of a view has no known length.
            t.progress(0.0, "evaluating the view");
            let runtime = &followed.dataset.inner_state().views;
            // the result of this evaluation, also when the task starts after a later one
            let limit = Duration::from_secs(24 * 3600);
            let built = runtime.wait_build(&name, &build, limit, &|| {
                if t.is_cancelled() {
                    return Err(sparkles::Error::Cancelled);
                }
                Ok(())
            });
            let v = match built {
                Err(sparkles::Error::Cancelled) if t.is_cancelled() => {
                    runtime.cancel_build(&name, Some(&build))?;
                    return Err(sparkles::Error::Cancelled.into());
                }
                built => built?,
            };
            match &v.state {
                // the runtime logged the cause
                sparkles::incr::ViewState::Failed { .. } => {
                    Err(sparkles_runtime::state::TaskFailure::error(format!(
                        "view {name} could not be evaluated; GET /api/v1/datasets/{}/views/{name} shows its state",
                        followed.name
                    )))
                }
                sparkles::incr::ViewState::Suspended { reason } => Err(
                    sparkles_runtime::state::TaskFailure::error(reason.to_string()),
                ),
                _ => Ok(format!(
                    "view {name} built at commit {}",
                    v.commit.unwrap_or(0)
                )),
            }
        },
    )
}

/// `?dropGraph=true`: whether a deleted `graph` view takes its triples along.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DeleteQuery {
    #[serde(default)]
    drop_graph: bool,
}

/// `DELETE /api/v1/datasets/{ds}/views/{name}`
pub(super) async fn delete_view(
    st: St,
    Path((ds_name, name)): Path<(String, String)>,
    Query(q): Query<DeleteQuery>,
    Extension(p): Extension<Principal>,
) -> ApiResult<StatusCode> {
    if st.read_only {
        return Err(read_only(&ds_name, &name, &p));
    }
    let ds = dataset(&st, &ds_name)?;
    // the triples go on every branch, also on those the definition does not select
    if q.drop_graph {
        whole_dataset(&p, &ds.name)?;
    }
    let ds2 = ds.clone();
    let n2 = name.clone();
    let admin = p.clone();
    blocking(move || {
        Ok(ds2.dataset.inner_state().views.remove(
            &ds2.store,
            &n2,
            q.drop_graph,
            authorize_branches(&admin, &ds2.name, &n2),
        )?)
    })
    .await?;
    tracing::info!(
        target: "sparkles::audit",
        event = "view_deleted",
        op = "manage",
        decision = "allow",
        dataset = ds.name.as_str(),
        view = name.as_str(),
        drop_graph = q.drop_graph,
        principal = p.id().as_str()
    );
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/datasets/{ds}/views/{name}/rebuild`
pub(super) async fn rebuild(
    st: St,
    Path((ds_name, name)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Response> {
    // a rebuild resumes a restored or cloned view, which rewrites its definition
    if st.read_only {
        return Err(read_only(&ds_name, &name, &p));
    }
    let ds = dataset(&st, &ds_name)?;
    let who = p.id();
    let (state, ds2, n2) = ((*st).clone(), ds.clone(), name.clone());
    let task = blocking(move || {
        let build = ds2
            .dataset
            .inner_state()
            .views
            .rebuild_build(&n2, authorize_branches(&p, &ds2.name, &n2))?;
        Ok(build_task(&state, &ds2, &n2, build))
    })
    .await?;
    tracing::info!(
        target: "sparkles::audit",
        event = "view_rebuilt",
        op = "manage",
        decision = "allow",
        dataset = ds.name.as_str(),
        view = name.as_str(),
        principal = who.as_str()
    );
    Ok((
        StatusCode::ACCEPTED,
        [(
            axum::http::header::LOCATION,
            format!("/api/v1/server/tasks/{}", task.id),
        )],
        Json(json!({ "dataset": ds.name, "name": name, "task": task.id })),
    )
        .into_response())
}

/// Refuse a caller who does not administer the whole dataset, since the record of view
/// graphs covers every branch.
fn whole_dataset(p: &Principal, ds: &str) -> ApiResult<()> {
    if p.admin_everywhere(ds) {
        return Ok(());
    }
    Err(err(
        StatusCode::FORBIDDEN,
        format!("admin access to every branch of /{ds} required"),
    ))
}

/// `GET /api/v1/datasets/{ds}/view-graphs`
pub(super) async fn list_graphs(
    st: St,
    Path(ds_name): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &ds_name)?;
    whole_dataset(&p, &ds.name)?;
    let graphs = ds.dataset.views().graphs()?;
    Ok(Json(json!({ "dataset": ds.name, "graphs": graphs })))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Declassify {
    graph: String,
}

/// `POST /api/v1/datasets/{ds}/view-graphs/declassify`
pub(super) async fn declassify(
    st: St,
    Path(ds_name): Path<String>,
    Extension(p): Extension<Principal>,
    AdminBody(body): AdminBody,
) -> ApiResult<Json<J>> {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &ds_name)?;
    whole_dataset(&p, &ds.name)?;
    let asked: Declassify = serde_json::from_slice(&body)
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")))?;
    let graph = asked.graph.clone();
    let released = ds.clone();
    let had = blocking(move || Ok(released.dataset.views().declassify_graph(&graph)?)).await?;
    if !had {
        return Err(err(
            StatusCode::NOT_FOUND,
            format!("graph <{}> of /{} is not marked", asked.graph, ds.name),
        ));
    }
    tracing::info!(
        target: "sparkles::audit",
        event = "view_graph_declassified",
        op = "manage",
        decision = "allow",
        dataset = ds.name.as_str(),
        graph = asked.graph.as_str(),
        principal = p.id().as_str()
    );
    Ok(Json(
        json!({ "dataset": ds.name, "graph": asked.graph, "undeclassified": false }),
    ))
}

#[cfg(test)]
pub mod hooks {
    //! Test hooks of the metadata routes, by dataset so that tests running together
    //! in one process do not see each other's.
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};

    pub type Hook = Arc<dyn Fn() + Send + Sync>;

    fn hooks() -> &'static Mutex<HashMap<String, Hook>> {
        static HOOKS: OnceLock<Mutex<HashMap<String, Hook>>> = OnceLock::new();
        HOOKS.get_or_init(Default::default)
    }

    /// Run `hook` in the metadata routes of dataset `ds` between capturing the views
    /// and answering.
    pub fn set_after_capture(ds: &str, hook: Option<Hook>) {
        let mut h = hooks().lock().unwrap();
        match hook {
            Some(hook) => h.insert(ds.to_string(), hook),
            None => h.remove(ds),
        };
    }

    pub(super) fn after_capture(ds: &str) {
        let hook = hooks().lock().unwrap().get(ds).cloned();
        if let Some(hook) = hook {
            hook();
        }
    }
}
