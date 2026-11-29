//! The governance routes: `/$/vocabularies/{ds}[/{id}]` and
//! `/$/change-requests/{ds}[/{id}[/reviews|/merge]]`.
//!
//! Every route checks the ordinary grants first and the vocabulary's roles on top of
//! them. A vocabulary or a request on a branch the caller cannot read answers 404.

use super::{
    Approvals, ChangeRequest, Event, EventKind, Merging, Refusal, Role, Stamp, Status, Verdict,
    Vocabulary, holds, identity, push_event, reviewing_role, valid_id, valid_member,
};
use crate::auth::{Level, Principal};
use crate::http::branches::{self, Op, check, main_dataset, whole, writable};
use crate::http::{ApiError, ApiResult, blocking, err_code};
use crate::state::{AppState, Dataset};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{Value as J, json};
use sparkles::branch::{MAIN, MergeApproval};
use std::sync::Arc;
use std::time::{Duration, Instant};

type St = State<Arc<AppState>>;

/// The most requests one page lists, and the default.
const MAX_LIMIT: usize = 200;
const DEFAULT_LIMIT: usize = 50;
/// The longest a change of a branch's requirement waits for the branch's writer.
const REQUIREMENT_WAIT: Duration = Duration::from_secs(30);
/// The largest merge answer the route reads back to record the merge commit.
const MAX_MERGE_ANSWER: usize = 64 << 20;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/$/vocabularies/{ds}", get(list_vocabularies))
        .route(
            "/$/vocabularies/{ds}/{id}",
            get(get_vocabulary)
                .put(put_vocabulary)
                .delete(delete_vocabulary),
        )
        .route(
            "/$/change-requests/{ds}",
            get(list_requests).post(create_request),
        )
        .route(
            "/$/change-requests/{ds}/{id}",
            get(get_request).patch(patch_request),
        )
        .route("/$/change-requests/{ds}/{id}/reviews", post(review))
        .route("/$/change-requests/{ds}/{id}/merge", post(merge))
}

impl From<Refusal> for ApiError {
    fn from(r: Refusal) -> ApiError {
        match r {
            Refusal::Unavailable(m) => err_code(
                StatusCode::SERVICE_UNAVAILABLE,
                "governance-unavailable",
                format!("the governance file is refused: {m}"),
            ),
            Refusal::Limit(m) => err_code(StatusCode::CONFLICT, "governance-limit", m),
            Refusal::Save(m) => err_code(
                StatusCode::INTERNAL_SERVER_ERROR,
                "governance-not-saved",
                format!("the governance file could not be saved: {m}"),
            ),
        }
    }
}

fn bad(m: impl Into<String>) -> ApiError {
    err_code(StatusCode::BAD_REQUEST, "bad-request", m)
}

fn conflict(code: &str, m: impl Into<String>) -> ApiError {
    err_code(StatusCode::CONFLICT, code, m)
}

fn forbidden(code: &str, m: impl Into<String>) -> ApiError {
    err_code(StatusCode::FORBIDDEN, code, m)
}

fn no_vocabulary(id: &str) -> ApiError {
    err_code(
        StatusCode::NOT_FOUND,
        "no-such-vocabulary",
        format!("no such vocabulary: {id}"),
    )
}

fn no_request(id: &str) -> ApiError {
    err_code(
        StatusCode::NOT_FOUND,
        "no-such-change-request",
        format!("no such change request: {id}"),
    )
}

fn who(p: &Principal) -> ApiResult<String> {
    identity(p).ok_or_else(|| {
        forbidden(
            "governance-needs-identity",
            "vocabulary roles belong to users and accounts; anonymous callers and static tokens hold none",
        )
    })
}

/// The listed name of branch `id` of `ds`.
fn name_of(ds: &Dataset, id: uuid::Uuid) -> ApiResult<Option<String>> {
    Ok(ds.store.branch_name_of(id)?)
}

/// The head of branch `name` of `ds` and its incarnation.
fn head_of(ds: &Dataset, name: &str) -> ApiResult<(u64, uuid::Uuid)> {
    let b = ds.store.branch(name)?;
    Ok((b.head_commit().seq, b.branch_id()))
}

/// Whether `p` may see vocabulary `v`: read access to its release branch. A vocabulary
/// whose branch is gone is visible to whoever reads the dataset's `main`.
fn sees_vocabulary(p: &Principal, ds: &Dataset, v: &Vocabulary) -> ApiResult<bool> {
    let branch = name_of(ds, v.branch_id)?.unwrap_or_else(|| MAIN.to_string());
    Ok(check(p, &v.dataset, &branch, Level::Read, None).is_ok())
}

/// Whether `p` may see request `r`: read access to its target and its source.
fn sees_request(p: &Principal, ds: &Dataset, r: &ChangeRequest) -> ApiResult<bool> {
    let target = name_of(ds, r.target_id)?.unwrap_or_else(|| MAIN.to_string());
    if check(p, &r.dataset, &target, Level::Read, None).is_err() {
        return Ok(false);
    }
    Ok(match name_of(ds, r.source_id)? {
        Some(s) => check(p, &r.dataset, &s, Level::Read, None).is_ok(),
        None => true,
    })
}

fn roles_of(p: &Principal, v: &Vocabulary) -> Vec<Role> {
    [Role::Editor, Role::Reviewer, Role::Approver]
        .into_iter()
        .filter(|r| holds(p, v, *r))
        .collect()
}

fn vocabulary_json(p: &Principal, ds: &Dataset, v: &Vocabulary) -> ApiResult<J> {
    let branch = name_of(ds, v.branch_id)?;
    Ok(json!({
        "id": v.id,
        "title": v.title,
        "dataset": v.dataset,
        "branch": branch,
        "branchId": v.branch_id,
        "graphs": v.graphs,
        "editors": v.editors,
        "reviewers": v.reviewers,
        "approvers": v.approvers,
        "requiredApprovals": v.required_approvals,
        "revision": v.revision,
        "created": v.created,
        "modified": v.modified,
        "yourRoles": roles_of(p, v),
    }))
}

/// What a request's state is now: its stored status, or `approved` while the approvals
/// hold at the source's head.
struct Now {
    source: Option<String>,
    target: Option<String>,
    head: Option<u64>,
    approvals: Approvals,
    state: &'static str,
}

fn now_of(ds: &Dataset, r: &ChangeRequest, v: Option<&Vocabulary>) -> ApiResult<Now> {
    let source = name_of(ds, r.source_id)?;
    let target = name_of(ds, r.target_id)?;
    let head = match &source {
        Some(s) => Some(head_of(ds, s)?.0),
        None => None,
    };
    let approvals = match (v, head) {
        (Some(v), Some(h)) if target.is_some() => r.approvals(v, h),
        _ => Approvals::default(),
    };
    let state = match r.status {
        Status::Draft => "draft",
        Status::Review if approvals.approved => "approved",
        Status::Review => "review",
        Status::Merged => "merged",
        Status::Rejected => "rejected",
    };
    Ok(Now {
        source,
        target,
        head,
        approvals,
        state,
    })
}

fn request_json(
    p: &Principal,
    ds: &Dataset,
    r: &ChangeRequest,
    v: Option<&Vocabulary>,
    events: bool,
) -> ApiResult<J> {
    let n = now_of(ds, r, v)?;
    let mut j = json!({
        "id": r.id,
        "vocabulary": r.vocabulary,
        "dataset": r.dataset,
        "source": n.source.as_deref().unwrap_or(&r.source),
        "sourceId": r.source_id,
        "sourceHead": n.head,
        "sourceGone": n.source.is_none(),
        "target": n.target,
        "targetId": r.target_id,
        "title": r.title,
        "description": r.description,
        "author": r.author,
        "created": r.created,
        "updated": r.updated,
        "status": r.status,
        "state": n.state,
        "approvals": n.approvals,
        "merging": r.merging.is_some(),
        "yourRoles": v.map(|v| roles_of(p, v)).unwrap_or_default(),
        "eventCount": r.events.len(),
    });
    if let Some(e) = r.events.iter().rev().find(|e| e.kind == EventKind::Merged) {
        j["mergedCommit"] = json!(e.commit);
    }
    if events {
        j["events"] = json!(r.events);
    }
    Ok(j)
}

/// The request `id` of `ds` and its vocabulary, when `p` may see the request.
fn find(
    st: &AppState,
    p: &Principal,
    ds: &Dataset,
    name: &str,
    id: &str,
) -> ApiResult<(ChangeRequest, Option<Vocabulary>)> {
    let b = st.governance.read()?;
    let r = b
        .requests
        .iter()
        .find(|r| r.id == id && r.dataset == name)
        .cloned()
        .ok_or_else(|| no_request(id))?;
    if !sees_request(p, ds, &r)? {
        return Err(no_request(id));
    }
    let v = b
        .vocabularies
        .iter()
        .find(|v| v.id == r.vocabulary)
        .cloned();
    Ok((r, v))
}

/// Settle a merge intent that no merge of this process holds: a crash between a merge
/// commit and the request's update. The request is merged when the source still stands
/// at the merged head and the target already holds it; otherwise the intent goes.
fn reconcile(st: &AppState, ds: &Dataset, id: &str) -> ApiResult<()> {
    let b = st.governance.read()?;
    let Some(r) = b.requests.iter().find(|r| r.id == id) else {
        return Ok(());
    };
    let Some(m) = r.merging.clone() else {
        return Ok(());
    };
    if st.governance.merging_here(id) {
        return Ok(());
    }
    let merged = match (name_of(ds, r.source_id)?, name_of(ds, r.target_id)?) {
        (Some(s), Some(t)) if head_of(ds, &s)?.0 == m.head => {
            let o = sparkles::branch::MergeOptions {
                expect_source: Some(m.head),
                deadline: Some(Instant::now() + REQUIREMENT_WAIT),
                ..Default::default()
            };
            ds.store
                .preview_merge(&s, &t, &o)
                .map(|rep| rep.up_to_date)
                .unwrap_or(false)
        }
        _ => false,
    };
    st.governance.update(|b| -> ApiResult<()> {
        let Some(r) = b.requests.iter_mut().find(|r| r.id == id) else {
            return Ok(());
        };
        if r.merging.as_ref() != Some(&m) {
            return Ok(());
        }
        r.merging = None;
        if merged {
            r.status = Status::Merged;
            let mut e = Event::new(EventKind::Merged, &m.by);
            e.head = Some(m.head);
            e.body = Some("recorded after a restart: the merge commit is not known".into());
            push_event(r, e)?;
        }
        Ok(())
    })
}

/// Refuse an action on a request whose merge runs, after settling a stale intent.
fn settle(st: &AppState, ds: &Dataset, r: &ChangeRequest) -> ApiResult<ChangeRequest> {
    if r.merging.is_none() {
        return Ok(r.clone());
    }
    reconcile(st, ds, &r.id)?;
    let b = st.governance.read()?;
    let r = b
        .requests
        .iter()
        .find(|x| x.id == r.id)
        .cloned()
        .ok_or_else(|| no_request(&r.id))?;
    if r.merging.is_some() {
        return Err(conflict(
            "merge-in-progress",
            format!("change request {} is being merged", r.id),
        ));
    }
    Ok(r)
}

// ---------------------------------------------------------------- vocabularies ----

async fn list_vocabularies(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    blocking(move || {
        let ds = main_dataset(&st, &name)?;
        if p.level(&name).is_none() {
            return Err(err_code(
                StatusCode::NOT_FOUND,
                "no-such-dataset",
                format!("no such dataset: /{name}"),
            ));
        }
        let b = st.governance.read()?;
        let mut out = Vec::new();
        for v in b.vocabularies.iter().filter(|v| v.dataset == name) {
            if sees_vocabulary(&p, &ds, v)? {
                out.push(vocabulary_json(&p, &ds, v)?);
            }
        }
        Ok(Json(json!({ "vocabularies": out })))
    })
    .await
}

async fn get_vocabulary(
    State(st): St,
    Path((name, id)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    blocking(move || {
        let ds = main_dataset(&st, &name)?;
        let b = st.governance.read()?;
        let v = b
            .vocabularies
            .iter()
            .find(|v| v.id == id && v.dataset == name)
            .ok_or_else(|| no_vocabulary(&id))?;
        if !sees_vocabulary(&p, &ds, v)? {
            return Err(no_vocabulary(&id));
        }
        Ok(Json(vocabulary_json(&p, &ds, v)?))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct VocabularyBody {
    title: Option<String>,
    branch: Option<String>,
    #[serde(default)]
    graphs: Vec<String>,
    #[serde(default)]
    editors: Vec<String>,
    #[serde(default)]
    reviewers: Vec<String>,
    #[serde(default)]
    approvers: Vec<String>,
    required_approvals: Option<u32>,
}

fn check_members(role: &str, list: &[String]) -> ApiResult<Vec<String>> {
    if list.len() > super::MAX_MEMBERS {
        return Err(bad(format!(
            "{role}: at most {} members",
            super::MAX_MEMBERS
        )));
    }
    let mut out: Vec<String> = Vec::new();
    for m in list {
        if !valid_member(m) {
            return Err(bad(format!(
                "{role}: {m:?} is not user:NAME, oidc:NAME, proxy:NAME, group:NAME, role:NAME or local"
            )));
        }
        if !out.contains(m) {
            out.push(m.clone());
        }
    }
    Ok(out)
}

fn write_options() -> sparkles::guard::WriteOptions {
    sparkles::guard::WriteOptions {
        deadline: Some(Instant::now() + REQUIREMENT_WAIT),
        ..Default::default()
    }
}

/// `PUT /$/vocabularies/{ds}/{id}`: govern a protected release branch, or change a
/// vocabulary's title, graphs and roles. Needs `admin` on the whole release branch.
/// Creating one requires change requests on the branch before the vocabulary is
/// written, so a failure leaves the branch refusing merges rather than open.
async fn put_vocabulary(
    State(st): St,
    Path((name, id)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    body: Bytes,
) -> ApiResult<Response> {
    writable(&st)?;
    let body: VocabularyBody =
        serde_json::from_slice(&body).map_err(|e| bad(format!("invalid request body: {e}")))?;
    blocking(move || {
        let ds = main_dataset(&st, &name)?;
        if !valid_id(&id) {
            return Err(bad(format!(
                "{id:?} is not a vocabulary id (1 to 64 letters, digits, '.', '_' and '-', starting with a letter or digit)"
            )));
        }
        let by = p.log_name().unwrap_or_else(|| "local".into());
        let existing = st
            .governance
            .read()?
            .vocabularies
            .into_iter()
            .find(|v| v.id == id);
        if existing.as_ref().is_some_and(|v| v.dataset != name) {
            return Err(conflict(
                "vocabulary-exists",
                format!("vocabulary {id} governs another dataset"),
            ));
        }
        let branch = match (&existing, &body.branch) {
            (Some(v), b) => {
                let live = name_of(&ds, v.branch_id)?.ok_or_else(|| {
                    conflict(
                        "vocabulary-branch-gone",
                        format!("the release branch of vocabulary {id} no longer exists"),
                    )
                })?;
                if b.as_ref().is_some_and(|b| *b != live) {
                    return Err(bad("a vocabulary's release branch cannot change"));
                }
                live
            }
            (None, Some(b)) => b.clone(),
            (None, None) => return Err(bad("branch is required")),
        };
        check(&p, &name, &branch, Level::Admin, None)?;
        whole(&p, &name, &branch)?;
        let title = body
            .title
            .clone()
            .or_else(|| existing.as_ref().map(|v| v.title.clone()))
            .unwrap_or_else(|| id.clone());
        if title.trim().is_empty() || title.len() > super::MAX_TITLE {
            return Err(bad(format!("title: 1 to {} bytes", super::MAX_TITLE)));
        }
        if body.graphs.len() > super::MAX_GRAPHS {
            return Err(bad(format!("graphs: at most {}", super::MAX_GRAPHS)));
        }
        let mut graphs: Vec<String> = Vec::new();
        for g in &body.graphs {
            oxrdf::NamedNode::new(g.as_str())
                .map_err(|_| bad(format!("graphs: {g:?} is not an absolute IRI")))?;
            if !graphs.contains(g) {
                graphs.push(g.clone());
            }
        }
        let editors = check_members("editors", &body.editors)?;
        let reviewers = check_members("reviewers", &body.reviewers)?;
        let approvers = check_members("approvers", &body.approvers)?;
        let required = body.required_approvals.unwrap_or(1);
        if !(1..=super::MAX_APPROVALS).contains(&required) {
            return Err(bad(format!(
                "requiredApprovals: 1 to {}",
                super::MAX_APPROVALS
            )));
        }
        let info = ds.store.branch_info(&branch)?;
        if !info.protected {
            return Err(conflict(
                "branch-not-protected",
                format!("branch {branch} is not protected; protect it before governing it"),
            ));
        }
        // The requirement first: a vocabulary is never recorded on a branch that still
        // takes merges without change requests.
        ds.store
            .set_change_requests(&branch, true, Some(info.id), &write_options())?;
        let created = existing.is_none();
        let v = st.governance.update(|b| -> ApiResult<Vocabulary> {
            if b.vocabularies
                .iter()
                .any(|v| v.id != id && v.dataset == name && v.branch_id == info.id)
            {
                return Err(conflict(
                    "vocabulary-exists",
                    format!("branch {branch} of /{name} is governed by another vocabulary"),
                ));
            }
            let stamp = Stamp::now(&by);
            match b.vocabularies.iter_mut().find(|v| v.id == id) {
                Some(v) => {
                    if v.branch_id != info.id {
                        return Err(conflict(
                            "vocabulary-branch-gone",
                            format!("the release branch of vocabulary {id} was replaced"),
                        ));
                    }
                    let roles_changed = v.editors != editors
                        || v.reviewers != reviewers
                        || v.approvers != approvers
                        || v.required_approvals != required;
                    v.title = title;
                    v.branch = branch.clone();
                    v.graphs = graphs;
                    v.editors = editors;
                    v.reviewers = reviewers;
                    v.approvers = approvers;
                    v.required_approvals = required;
                    if roles_changed {
                        v.revision += 1;
                    }
                    v.modified = stamp;
                    Ok(v.clone())
                }
                None => {
                    let v = Vocabulary {
                        id: id.clone(),
                        title,
                        dataset: name.clone(),
                        branch: branch.clone(),
                        branch_id: info.id,
                        graphs,
                        editors,
                        reviewers,
                        approvers,
                        required_approvals: required,
                        revision: 1,
                        created: stamp.clone(),
                        modified: stamp,
                    };
                    b.vocabularies.push(v.clone());
                    Ok(v)
                }
            }
        })?;
        tracing::info!(
            target: "sparkles::audit",
            event = if created { "vocabulary_created" } else { "vocabulary_changed" },
            principal = %by,
            dataset = %name,
            vocabulary = %id,
            branch = %branch,
            revision = v.revision,
            "a governed vocabulary was written"
        );
        let status = if created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        };
        Ok((status, Json(vocabulary_json(&p, &ds, &v)?)).into_response())
    })
    .await
}

/// `DELETE /$/vocabularies/{ds}/{id}`: stop governing a release branch. Needs `admin`
/// on the whole branch, and no open request. The vocabulary goes first and the branch's
/// requirement after it, so a failure leaves the branch refusing merges.
async fn delete_vocabulary(
    State(st): St,
    Path((name, id)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
) -> ApiResult<StatusCode> {
    writable(&st)?;
    blocking(move || {
        let ds = main_dataset(&st, &name)?;
        let v = st
            .governance
            .read()?
            .vocabularies
            .into_iter()
            .find(|v| v.id == id && v.dataset == name)
            .ok_or_else(|| no_vocabulary(&id))?;
        if !sees_vocabulary(&p, &ds, &v)? {
            return Err(no_vocabulary(&id));
        }
        let branch = name_of(&ds, v.branch_id)?;
        let at = branch.clone().unwrap_or_else(|| MAIN.to_string());
        check(&p, &name, &at, Level::Admin, None)?;
        whole(&p, &name, &at)?;
        st.governance.update(|b| -> ApiResult<()> {
            if b.requests
                .iter()
                .any(|r| r.vocabulary == id && (r.status.open() || r.merging.is_some()))
            {
                return Err(conflict(
                    "vocabulary-in-use",
                    format!("vocabulary {id} has open change requests; reject them first"),
                ));
            }
            b.vocabularies.retain(|v| v.id != id);
            Ok(())
        })?;
        if let Some(branch) = &branch {
            ds.store
                .set_change_requests(branch, false, Some(v.branch_id), &write_options())
                .map_err(|e| {
                    tracing::error!(
                        target: "sparkles::audit",
                        event = "vocabulary_requirement_kept",
                        dataset = %name,
                        vocabulary = %id,
                        branch = %branch,
                        error = %e,
                        "the vocabulary was removed but its branch still requires change requests; govern it again and remove it to retry"
                    );
                    ApiError::from(e)
                })?;
        }
        tracing::info!(
            target: "sparkles::audit",
            event = "vocabulary_removed",
            principal = %p.log_name().unwrap_or_else(|| "local".into()),
            dataset = %name,
            vocabulary = %id,
            "a governed vocabulary was removed"
        );
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

// ------------------------------------------------------------- change requests ----

#[derive(Deserialize)]
struct ListQuery {
    vocabulary: Option<String>,
    state: Option<String>,
    limit: Option<usize>,
    after: Option<String>,
}

/// `GET /$/change-requests/{ds}`: the requests the caller may see, newest first, a page
/// at a time (`after` is the last id of the previous page).
async fn list_requests(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<J>> {
    blocking(move || {
        let ds = main_dataset(&st, &name)?;
        if p.level(&name).is_none() {
            return Err(err_code(
                StatusCode::NOT_FOUND,
                "no-such-dataset",
                format!("no such dataset: /{name}"),
            ));
        }
        let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
        if let Some(s) = &q.state
            && !["draft", "review", "approved", "merged", "rejected", "open"].contains(&s.as_str())
        {
            return Err(bad(
                "state: draft, review, approved, merged, rejected or open",
            ));
        }
        let b = st.governance.read()?;
        let mut rs: Vec<&ChangeRequest> = b
            .requests
            .iter()
            .filter(|r| r.dataset == name)
            .filter(|r| q.vocabulary.as_deref().is_none_or(|v| v == r.vocabulary))
            .collect();
        rs.sort_by(|a, b| (&b.created, &b.id).cmp(&(&a.created, &a.id)));
        let start = match &q.after {
            Some(a) => rs
                .iter()
                .position(|r| r.id == *a)
                .map_or(rs.len(), |i| i + 1),
            None => 0,
        };
        let mut out = Vec::new();
        let mut next = None;
        for r in &rs[start..] {
            if !sees_request(&p, &ds, r)? {
                continue;
            }
            let v = b.vocabularies.iter().find(|v| v.id == r.vocabulary);
            let j = request_json(&p, &ds, r, v, false)?;
            let state = j["state"].as_str().unwrap_or("");
            let keep = match q.state.as_deref() {
                None => true,
                Some("open") => matches!(state, "draft" | "review" | "approved"),
                Some(s) => s == state,
            };
            if !keep {
                continue;
            }
            if out.len() == limit {
                next = out
                    .last()
                    .and_then(|j: &J| j["id"].as_str().map(str::to_string));
                break;
            }
            out.push(j);
        }
        Ok(Json(json!({ "changeRequests": out, "next": next })))
    })
    .await
}

async fn get_request(
    State(st): St,
    Path((name, id)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    blocking(move || {
        let ds = main_dataset(&st, &name)?;
        let (r, _) = find(&st, &p, &ds, &name, &id)?;
        if r.merging.is_some() && !st.read_only {
            reconcile(&st, &ds, &id)?;
        }
        let (r, v) = find(&st, &p, &ds, &name, &id)?;
        Ok(Json(request_json(&p, &ds, &r, v.as_ref(), true)?))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateBody {
    vocabulary: String,
    source: String,
    title: String,
    #[serde(default)]
    description: String,
    /// open the request for review at once
    #[serde(default)]
    review: bool,
}

fn check_text(title: &str, description: &str) -> ApiResult<()> {
    if title.trim().is_empty() || title.len() > super::MAX_TITLE {
        return Err(bad(format!("title: 1 to {} bytes", super::MAX_TITLE)));
    }
    if description.len() > super::MAX_TEXT {
        return Err(bad(format!(
            "description: at most {} bytes",
            super::MAX_TEXT
        )));
    }
    Ok(())
}

/// `POST /$/change-requests/{ds}`: open a change request that proposes the source
/// branch's edits to the vocabulary's release branch. Needs the editor role, write on
/// the whole source branch and read on the release branch.
async fn create_request(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    body: Bytes,
) -> ApiResult<Response> {
    writable(&st)?;
    let body: CreateBody =
        serde_json::from_slice(&body).map_err(|e| bad(format!("invalid request body: {e}")))?;
    blocking(move || {
        let ds = main_dataset(&st, &name)?;
        check_text(&body.title, &body.description)?;
        let me = who(&p)?;
        let v = st
            .governance
            .read()?
            .vocabularies
            .into_iter()
            .find(|v| v.id == body.vocabulary && v.dataset == name)
            .ok_or_else(|| no_vocabulary(&body.vocabulary))?;
        if !sees_vocabulary(&p, &ds, &v)? {
            return Err(no_vocabulary(&body.vocabulary));
        }
        let target = name_of(&ds, v.branch_id)?.ok_or_else(|| {
            conflict(
                "vocabulary-branch-gone",
                format!("the release branch of vocabulary {} no longer exists", v.id),
            )
        })?;
        if !holds(&p, &v, Role::Editor) {
            return Err(forbidden(
                "vocabulary-role-required",
                format!("opening a change request on {} needs the editor role", v.id),
            ));
        }
        check(&p, &name, &body.source, Level::Write, None)?;
        whole(&p, &name, &body.source)?;
        check(&p, &name, &target, Level::Read, None)?;
        let (_, source_id) = head_of(&ds, &body.source)?;
        if source_id == v.branch_id {
            return Err(bad(
                "the source of a change request is not its release branch",
            ));
        }
        let at = super::now();
        let mut r = ChangeRequest {
            id: uuid::Uuid::new_v4().to_string(),
            vocabulary: v.id.clone(),
            dataset: name.clone(),
            source: body.source.clone(),
            source_id,
            target_id: v.branch_id,
            title: body.title.trim().to_string(),
            description: body.description,
            author: me.clone(),
            created: at.clone(),
            updated: at,
            status: if body.review {
                Status::Review
            } else {
                Status::Draft
            },
            events: Vec::new(),
            merging: None,
        };
        push_event(&mut r, Event::new(EventKind::Created, &me))?;
        let r = st.governance.update(|b| -> ApiResult<ChangeRequest> {
            if b.requests.iter().any(|x| {
                x.vocabulary == r.vocabulary && x.source_id == r.source_id && x.status.open()
            }) {
                return Err(conflict(
                    "change-request-exists",
                    format!(
                        "branch {} already has an open change request on {}",
                        r.source, r.vocabulary
                    ),
                ));
            }
            b.requests.push(r.clone());
            Ok(r)
        })?;
        Ok((
            StatusCode::CREATED,
            Json(request_json(&p, &ds, &r, Some(&v), true)?),
        )
            .into_response())
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchBody {
    title: Option<String>,
    description: Option<String>,
    status: Option<Status>,
}

/// `PATCH /$/change-requests/{ds}/{id}`: the author edits the title and description,
/// moves a draft to review and back, or withdraws the request (`rejected`). An
/// approver rejects one.
async fn patch_request(
    State(st): St,
    Path((name, id)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    body: Bytes,
) -> ApiResult<Json<J>> {
    writable(&st)?;
    let body: PatchBody =
        serde_json::from_slice(&body).map_err(|e| bad(format!("invalid request body: {e}")))?;
    blocking(move || {
        let ds = main_dataset(&st, &name)?;
        let me = who(&p)?;
        let (r, v) = find(&st, &p, &ds, &name, &id)?;
        let r = settle(&st, &ds, &r)?;
        let v = v.ok_or_else(|| no_vocabulary(&r.vocabulary))?;
        let author = r.author == me && holds(&p, &v, Role::Editor);
        let approver = holds(&p, &v, Role::Approver);
        if (body.title.is_some() || body.description.is_some()) && !author {
            return Err(forbidden(
                "vocabulary-role-required",
                "only the request's author, while an editor, changes its title and description",
            ));
        }
        if let Some(s) = body.status {
            let allowed = match (r.status, s) {
                (Status::Draft, Status::Review) | (Status::Review, Status::Draft) => author,
                (Status::Draft | Status::Review, Status::Rejected) => author || approver,
                (a, b) if a == b => true,
                _ => {
                    return Err(conflict(
                        "invalid-transition",
                        format!("a change request moves from {:?} to {s:?} only through a merge or not at all", r.status),
                    ));
                }
            };
            if !allowed {
                return Err(forbidden(
                    "vocabulary-role-required",
                    "the author moves its request between draft and review; the author or an approver rejects it",
                ));
            }
        }
        let title = body.title.clone().unwrap_or_else(|| r.title.clone());
        let description = body.description.clone().unwrap_or_else(|| r.description.clone());
        check_text(&title, &description)?;
        let r = st.governance.update(|b| -> ApiResult<ChangeRequest> {
            let x = b
                .requests
                .iter_mut()
                .find(|x| x.id == id)
                .ok_or_else(|| no_request(&id))?;
            if x.merging.is_some() {
                return Err(conflict("merge-in-progress", format!("change request {id} is being merged")));
            }
            if x.status != r.status {
                return Err(conflict("request-changed", "the request changed meanwhile; read it again"));
            }
            if !x.status.open() {
                return Err(conflict(
                    "change-request-closed",
                    format!("change request {id} is closed"),
                ));
            }
            if body.title.is_some() || body.description.is_some() {
                x.title = title.trim().to_string();
                x.description = description;
                push_event(x, Event::new(EventKind::Edited, &me))?;
            }
            if let Some(s) = body.status
                && s != x.status
            {
                x.status = s;
                let mut e = Event::new(EventKind::Status, &me);
                e.status = Some(s);
                push_event(x, e)?;
            }
            Ok(x.clone())
        })?;
        Ok(Json(request_json(&p, &ds, &r, Some(&v), true)?))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewBody {
    verdict: Verdict,
    #[serde(default)]
    body: Option<String>,
    /// the source head the reviewer read, required for an approval
    #[serde(default)]
    head: Option<u64>,
}

/// `POST /$/change-requests/{ds}/{id}/reviews`: comment, approve or ask for changes.
/// Approvals and requests for changes need a reviewing role and a request in review;
/// an approval names the source head it approves, which must be the head now, and the
/// author's never counts. A comment needs any role of the vocabulary or authorship.
async fn review(
    State(st): St,
    Path((name, id)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    body: Bytes,
) -> ApiResult<Json<J>> {
    writable(&st)?;
    let body: ReviewBody =
        serde_json::from_slice(&body).map_err(|e| bad(format!("invalid request body: {e}")))?;
    blocking(move || {
        let ds = main_dataset(&st, &name)?;
        let me = who(&p)?;
        let (r, v) = find(&st, &p, &ds, &name, &id)?;
        let r = settle(&st, &ds, &r)?;
        let v = v.ok_or_else(|| no_vocabulary(&r.vocabulary))?;
        if body
            .body
            .as_ref()
            .is_some_and(|b| b.len() > super::MAX_TEXT)
        {
            return Err(bad(format!("body: at most {} bytes", super::MAX_TEXT)));
        }
        if !r.status.open() {
            return Err(conflict(
                "change-request-closed",
                format!("change request {id} is closed"),
            ));
        }
        let role = reviewing_role(&p, &v);
        let source = name_of(&ds, r.source_id)?.ok_or_else(|| {
            conflict(
                "source-gone",
                format!("the source branch of change request {id} no longer exists"),
            )
        })?;
        let (head, _) = head_of(&ds, &source)?;
        match body.verdict {
            Verdict::Comment => {
                if role.is_none() && !holds(&p, &v, Role::Editor) && r.author != me {
                    return Err(forbidden(
                        "vocabulary-role-required",
                        format!(
                            "commenting on change requests of {} needs a role of the vocabulary",
                            v.id
                        ),
                    ));
                }
                if body.body.as_deref().is_none_or(|b| b.trim().is_empty()) {
                    return Err(bad("a comment has a body"));
                }
            }
            verdict => {
                if role.is_none() {
                    return Err(forbidden(
                        "vocabulary-role-required",
                        format!(
                            "reviewing change requests of {} needs the reviewer or approver role",
                            v.id
                        ),
                    ));
                }
                if r.status != Status::Review {
                    return Err(conflict(
                        "not-in-review",
                        format!("change request {id} is a draft"),
                    ));
                }
                if verdict == Verdict::Approve {
                    if r.author == me {
                        return Err(forbidden(
                            "self-approval",
                            "the author of a change request cannot approve it",
                        ));
                    }
                    match body.head {
                        None => {
                            return Err(bad("an approval names the source head it approves (head)"));
                        }
                        Some(h) if h != head => {
                            return Err(conflict(
                                "head-moved",
                                format!(
                                    "the source head is commit {head}, not {h}; review it again"
                                ),
                            ));
                        }
                        Some(_) => {}
                    }
                }
            }
        }
        let r = st.governance.update(|b| -> ApiResult<ChangeRequest> {
            let x = b
                .requests
                .iter_mut()
                .find(|x| x.id == id)
                .ok_or_else(|| no_request(&id))?;
            if x.merging.is_some() {
                return Err(conflict(
                    "merge-in-progress",
                    format!("change request {id} is being merged"),
                ));
            }
            if x.status != r.status {
                return Err(conflict(
                    "request-changed",
                    "the request changed meanwhile; read it again",
                ));
            }
            let mut e = Event::new(EventKind::Review, &me);
            e.verdict = Some(body.verdict);
            e.role = role;
            e.head = Some(head);
            e.revision = Some(v.revision);
            e.body = body.body.clone().filter(|b| !b.trim().is_empty());
            push_event(x, e)?;
            Ok(x.clone())
        })?;
        if body.verdict != Verdict::Comment {
            tracing::info!(
                target: "sparkles::audit",
                event = "change_request_reviewed",
                principal = %me,
                dataset = %name,
                request = %id,
                verdict = ?body.verdict,
                head,
                "a change request was reviewed"
            );
        }
        Ok(Json(request_json(&p, &ds, &r, Some(&v), true)?))
    })
    .await
}

/// Clears a request's merge in this process, and its intent unless it was recorded.
struct Running<'a> {
    st: &'a AppState,
    id: String,
    intent: Option<Merging>,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if let Some(m) = self.intent.take() {
            let id = self.id.clone();
            let _ = self.st.governance.update(|b| -> Result<(), Refusal> {
                if let Some(r) = b.requests.iter_mut().find(|r| r.id == id)
                    && r.merging.as_ref() == Some(&m)
                {
                    r.merging = None;
                }
                Ok(())
            });
        }
        self.st.governance.end_merge(&self.id);
    }
}

/// `POST /$/change-requests/{ds}/{id}/merge`: merge an approved request into its
/// release branch. Needs the approver role and the access of an ordinary merge. The
/// merge is bound to the approved source head and both branch incarnations, takes no
/// resolutions, conflict rule, squash or replay, and meets the branch's gate suites.
/// The body may carry `message`, `dryRun`, `changes`, `gateOverride` (which needs
/// `admin`) and `expect.target`.
async fn merge(
    State(st): St,
    Path((name, id)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult {
    writable(&st)?;
    let ds = main_dataset(&st, &name)?;
    let body: J = if body.iter().all(u8::is_ascii_whitespace) {
        json!({})
    } else {
        serde_json::from_slice(&body).map_err(|e| bad(format!("invalid request body: {e}")))?
    };
    let obj = body
        .as_object()
        .ok_or_else(|| bad("the body is a JSON object"))?;
    for k in obj.keys() {
        if !["message", "dryRun", "changes", "gateOverride", "expect"].contains(&k.as_str()) {
            return Err(err_code(
                StatusCode::BAD_REQUEST,
                "invalid-merge",
                format!("{k} does not apply to a change-request merge"),
            ));
        }
    }
    let expect_target = match body.get("expect") {
        None | Some(J::Null) => None,
        Some(J::Object(e)) => {
            if e.keys().any(|k| k != "target") {
                return Err(err_code(
                    StatusCode::BAD_REQUEST,
                    "invalid-merge",
                    "expect takes target here: the request binds the source and both branches",
                ));
            }
            e.get("target").cloned()
        }
        Some(_) => return Err(bad("expect is an object")),
    };
    let me = who(&p)?;
    let (st2, p2, ds2, name2, id2) = (st.clone(), p.clone(), ds.clone(), name.clone(), id.clone());
    let (r, v, source, target, head) = blocking(move || {
        let (r, v) = find(&st2, &p2, &ds2, &name2, &id2)?;
        let r = settle(&st2, &ds2, &r)?;
        let v = v.ok_or_else(|| no_vocabulary(&r.vocabulary))?;
        if !holds(&p2, &v, Role::Approver) {
            return Err(forbidden(
                "vocabulary-role-required",
                format!("merging change requests of {} needs the approver role", v.id),
            ));
        }
        let n = now_of(&ds2, &r, Some(&v))?;
        let (Some(source), Some(target), Some(head)) = (n.source, n.target, n.head) else {
            return Err(conflict(
                "source-gone",
                format!("a branch of change request {id2} no longer exists"),
            ));
        };
        if !n.approvals.approved {
            return Err(conflict(
                "not-approved",
                format!(
                    "change request {id2} is {}: it needs {} approval(s) at source commit {head} and no request for changes",
                    n.state, v.required_approvals
                ),
            ));
        }
        Ok((r, v, source, target, head))
    })
    .await?;
    let dry_run = body.get("dryRun").and_then(J::as_bool).unwrap_or(false);
    let mut running = None;
    if !dry_run {
        if !st.governance.start_merge(&id) {
            return Err(conflict(
                "merge-in-progress",
                format!("change request {id} is being merged"),
            ));
        }
        let mut guard = Running {
            st: &st,
            id: id.clone(),
            intent: None,
        };
        let m = Merging {
            head,
            by: me.clone(),
            at: super::now(),
        };
        let (st3, id3, m3, status) = (st.clone(), id.clone(), m.clone(), r.status);
        blocking(move || {
            st3.governance.update(|b| -> ApiResult<()> {
                let x = b
                    .requests
                    .iter_mut()
                    .find(|x| x.id == id3)
                    .ok_or_else(|| no_request(&id3))?;
                if x.merging.is_some() || x.status != status {
                    return Err(conflict(
                        "request-changed",
                        "the request changed meanwhile; read it again",
                    ));
                }
                x.merging = Some(m3);
                Ok(())
            })
        })
        .await?;
        guard.intent = Some(m);
        running = Some(guard);
    }
    let mut v_json = json!({
        "source": source,
        "target": target,
        "expect": { "source": head, "sourceId": r.source_id, "targetId": r.target_id },
    });
    for k in ["message", "dryRun", "changes", "gateOverride"] {
        if let Some(x) = body.get(k) {
            v_json[k] = x.clone();
        }
    }
    if let Some(t) = expect_target {
        v_json["expect"]["target"] = t;
    }
    let ask = branches::merge_options(&st, &v_json, false)?;
    let mut o = ask.o;
    o.approval = Some(MergeApproval {
        request: id.clone(),
    });
    // the request's merge answers in the request: never a background task
    let mut headers = headers;
    headers.remove(axum::http::header::HeaderName::from_static("prefer"));
    let op = Op::Merge {
        source: ask.source,
        target: ask.target,
    };
    let res = branches::execute(&st, &p, &name, ds, &headers, &v_json, op, o, ask.dry_run).await;
    let Some(mut running) = running else {
        return res;
    };
    let res = res?;
    if !res.status().is_success() {
        return Ok(res);
    }
    let (parts, b) = res.into_parts();
    let bytes = axum::body::to_bytes(b, MAX_MERGE_ANSWER)
        .await
        .map_err(|e| err_code(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string()))?;
    let answer: J = serde_json::from_slice(&bytes).unwrap_or(J::Null);
    let commit = answer["commit"]["seq"].as_u64();
    let intent = running.intent.clone();
    let (st4, id4, me4) = (st.clone(), id.clone(), me.clone());
    let saved = blocking(move || {
        st4.governance.update(|b| -> ApiResult<()> {
            let Some(x) = b.requests.iter_mut().find(|x| x.id == id4) else {
                return Ok(());
            };
            if x.merging != intent {
                return Ok(());
            }
            x.merging = None;
            x.status = Status::Merged;
            let mut e = Event::new(EventKind::Merged, &me4);
            e.head = Some(head);
            e.commit = commit;
            push_event(x, e)?;
            Ok(())
        })
    })
    .await;
    match saved {
        // recorded: the intent is gone with it
        Ok(()) => running.intent = None,
        // the merge landed; the intent stays and is reconciled once no merge holds it
        Err(e) => {
            let status = e.into_response().status();
            tracing::error!(dataset = %name, request = %id, %status, "a merged change request was not recorded; it is reconciled when read");
            running.intent = None;
        }
    }
    drop(running);
    tracing::info!(
        target: "sparkles::audit",
        event = "change_request_merged",
        principal = %me,
        dataset = %name,
        request = %id,
        vocabulary = %v.id,
        head,
        commit = ?commit,
        "a change request was merged"
    );
    let mut resp = Response::from_parts(parts, axum::body::Body::from(bytes));
    resp.headers_mut()
        .remove(axum::http::header::CONTENT_LENGTH);
    Ok(resp)
}
