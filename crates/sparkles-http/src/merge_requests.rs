//! C31 proposals bind the two branch incarnations, both heads and the target's
//! suite pins. They never grant U12 approval or bypass merge admission.
use crate::branches::{self, Op, check, main_dataset, whole, writable};
use crate::{ApiError, ApiResult, blocking, err_code};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use sparkles::branch::{CommitRef, MAIN};
use sparkles::guard::{PublishHook, WriteOptions};
use sparkles::store::merge_requests::{MergeRequest, Review, Status};
use sparkles_runtime::auth::{Endpoint, Level, Principal};
use sparkles_runtime::governance::{configured_user, identity, now};
use sparkles_runtime::http::params::cancel_on_drop;
use sparkles_runtime::state::{AppState, Dataset};
use std::sync::Arc;
use uuid::Uuid;

type St = State<Arc<AppState>>;
type Item = Path<(String, Uuid)>;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/$/merge-requests/{ds}", get(list).post(create))
        .route("/$/merge-requests/{ds}/{id}", get(read).patch(patch))
        .route("/$/merge-requests/{ds}/{id}/reviews", post(review))
        .route("/$/merge-requests/{ds}/{id}/merge", post(merge))
}

fn missing() -> ApiError {
    err_code(
        StatusCode::NOT_FOUND,
        "no-such-merge-request",
        "no such merge request",
    )
}

fn refused(reason: &str) -> ApiError {
    err_code(StatusCode::CONFLICT, "merge-request-state", reason)
}

fn who(p: &Principal) -> ApiResult<String> {
    identity(p).ok_or_else(|| branches::forbidden("merge requests require an identity"))
}

fn access(p: &Principal, name: &str, source: &str, target: &str, write: bool) -> ApiResult<()> {
    check(p, name, source, Level::Read, Some(Endpoint::Merge))?;
    check(
        p,
        name,
        target,
        if write { Level::Write } else { Level::Read },
        Some(Endpoint::Merge),
    )?;
    whole(p, name, source)?;
    whole(p, name, target)
}

fn archived(ds: &Dataset, r: &MergeRequest) -> bool {
    r.dataset_id != ds.store.dataset_id()
        || ds.store.branch_id_of(&r.source).ok() != Some(r.source_id)
        || ds.store.branch_id_of(&r.target).ok() != Some(r.target_id)
}

fn visible(ds: &Dataset, p: &Principal, r: &MergeRequest) -> bool {
    if archived(ds, r) {
        return p.admin_everywhere(&ds.name);
    }
    access(p, &ds.name, &r.source, &r.target, false).is_ok()
}

fn load(ds: &Dataset, p: &Principal, id: Uuid) -> ApiResult<Arc<MergeRequest>> {
    ds.store
        .merge_request(id)?
        .filter(|r| visible(ds, p, r))
        .ok_or_else(missing)
}

// A client disconnect or a crash can leave the definition one write behind the
// target. Resolve the exact merge slot on reads without writing through a GET.
fn reconciled(ds: &Dataset, r: Arc<MergeRequest>) -> ApiResult<Arc<MergeRequest>> {
    if r.status != Status::Approved || archived(ds, &r) {
        return Ok(r);
    }
    Ok(match completed_request(ds, &r)? {
        Some(done) => Arc::new(done),
        None => r,
    })
}

fn current(ds: &Dataset, r: &MergeRequest) -> bool {
    r.dataset_id == ds.store.dataset_id()
        && ds
            .store
            .branch(&r.source)
            .is_ok_and(|s| s.branch_id() == r.source_id && s.snapshot().commit == r.source_head)
        && ds.store.branch(&r.target).is_ok_and(|t| {
            t.branch_id() == r.target_id
                && t.branch_protected()
                && t.snapshot().commit == r.target_head
        })
        && ds
            .store
            .required_suites(&r.target)
            .is_ok_and(|s| s == r.suites)
}

fn document(ds: &Dataset, r: &MergeRequest) -> Value {
    let mut doc = json!(r);
    doc["archived"] = json!(archived(ds, r));
    doc["stale"] = json!(r.status != Status::Merged && !current(ds, r));
    doc
}

async fn list(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult {
    let ds = main_dataset(&st, &name)?;
    blocking(move || {
        let mut items = Vec::new();
        for r in ds.store.merge_requests()? {
            if visible(&ds, &p, &r) {
                let r = reconciled(&ds, r)?;
                items.push(json!({
                    "id": r.id, "source": r.source, "target": r.target,
                    "title": r.title, "revision": r.revision, "status": r.status,
                    "archived": archived(&ds, &r)
                }));
            }
        }
        Ok(Json(json!({"requests":items})).into_response())
    })
    .await
}

async fn read(
    State(st): St,
    Path((name, id)): Item,
    Extension(p): Extension<Principal>,
) -> ApiResult {
    let ds = main_dataset(&st, &name)?;
    blocking(move || {
        let r = reconciled(&ds, load(&ds, &p, id)?)?;
        Ok(Json(document(&ds, &r)).into_response())
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    source: String,
    target: Option<String>,
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    review: bool,
}

async fn create(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    Json(body): Json<Create>,
) -> ApiResult {
    writable(&st)?;
    let author = who(&p)?;
    let ds = main_dataset(&st, &name)?;
    let target = body.target.unwrap_or_else(|| MAIN.into());
    access(&p, &name, &body.source, &target, false)?;
    check(
        &p,
        &name,
        &body.source,
        Level::Write,
        Some(Endpoint::Branches),
    )?;
    if body.title.trim().is_empty() || body.title.len() > 256 || body.description.len() > 16384 {
        return Err(err_code(
            StatusCode::BAD_REQUEST,
            "invalid-merge-request",
            "title requires 1 to 256 bytes and description at most 16 KiB",
        ));
    }
    let (cancel, _guard) = cancel_on_drop();
    blocking(move || {
        let mut o =
            branches::merge_options(&st, &json!({"source":body.source,"target":target}), true)?.o;
        branches::configure_gate(&st, &ds, &mut o)?;
        o.cancel = Some(cancel.clone());
        o.write.cancel = Some(cancel);
        o.write.deadline = o.deadline;
        let target_store = ds.store.branch_until(&target, &o.write)?;
        if !target_store.branch_protected() {
            return Err(refused("a merge request needs a protected target"));
        }
        let suites = ds.store.required_suites(&target)?;
        o.reviewed_suites = Some(suites.clone());
        o.expect_target_id = Some(target_store.branch_id());
        o.expect_source_id = Some(ds.store.branch_id_of(&body.source)?);
        let report = ds.store.preview_merge(&body.source, &target, &o)?;
        if report.up_to_date || report.conflicts.is_some() {
            return Err(refused("the proposal needs a conflict-free change"));
        }
        let r = MergeRequest {
            format: 1,
            revision: 1,
            id: Uuid::new_v4(),
            dataset_id: ds.store.dataset_id(),
            source: body.source,
            target,
            source_id: report.source.branch_id,
            target_id: report.target.branch_id,
            source_head: report.source.seq,
            target_head: report.target.seq,
            author,
            title: body.title,
            description: body.description,
            created: now(),
            status: if body.review {
                Status::Review
            } else {
                Status::Draft
            },
            reviews: Vec::new(),
            suites,
            gate: report.gate.map(|g| g.to_json()),
            commit: None,
        };
        if !visible(&ds, &p, &r) || !current(&ds, &r) {
            return Err(refused("the proposal changed during preview"));
        }
        let doc = document(&ds, &r);
        ds.store.save_merge_request(r, &o.write)?;
        Ok((StatusCode::CREATED, Json(doc)).into_response())
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Patch {
    revision: u64,
    status: Status,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    revision: u64,
    verdict: String,
    #[serde(default)]
    body: String,
}

async fn patch(
    State(st): St,
    Path((name, id)): Item,
    Extension(p): Extension<Principal>,
    Json(body): Json<Patch>,
) -> ApiResult {
    change(st, name, id, p, body.revision, move |r, by| {
        if r.author != by {
            return Err(branches::forbidden(
                "only the author may change the proposal",
            ));
        }
        match body.status {
            Status::Draft | Status::Review | Status::Rejected => r.status = body.status,
            _ => return Err(refused("approval and merge require their own actions")),
        }
        Ok(())
    })
    .await
}

async fn review(
    State(st): St,
    Path((name, id)): Item,
    Extension(p): Extension<Principal>,
    Json(body): Json<Decision>,
) -> ApiResult {
    let reviewer = p.clone();
    change(st, name.clone(), id, p, body.revision, move |r, by| {
        access(&reviewer, &name, &r.source, &r.target, true)?;
        if r.author == by && !reviewer.is_local() {
            return Err(branches::forbidden(
                "another principal must review this request",
            ));
        }
        if r.status == Status::Draft {
            return Err(refused("submit the draft for review first"));
        }
        if body.body.len() > 16384 {
            return Err(refused("a review holds at most 16 KiB"));
        }
        r.status = match body.verdict.as_str() {
            "approve" => Status::Approved,
            "changes" => Status::Draft,
            "reject" => Status::Rejected,
            "comment" if !body.body.trim().is_empty() => r.status,
            _ => {
                return Err(refused(
                    "expected approve, changes, reject or a nonempty comment",
                ));
            }
        };
        r.reviews.push(Review {
            by,
            at: now(),
            verdict: body.verdict,
            body: body.body,
        });
        Ok(())
    })
    .await
}

async fn change(
    st: Arc<AppState>,
    name: String,
    id: Uuid,
    p: Principal,
    revision: u64,
    f: impl FnOnce(&mut MergeRequest, String) -> ApiResult<()> + Send + 'static,
) -> ApiResult {
    writable(&st)?;
    let ds = main_dataset(&st, &name)?;
    let by = who(&p)?;
    let (cancel, _guard) = cancel_on_drop();
    blocking(move || {
        let mut r = (*load(&ds, &p, id)?).clone();
        if !current(&ds, &r)
            || r.revision != revision
            || matches!(r.status, Status::Merged | Status::Rejected)
        {
            return Err(refused("proposal stale, closed or at another revision"));
        }
        if by == r.author {
            check(&p, &name, &r.source, Level::Write, Some(Endpoint::Branches))?;
        }
        f(&mut r, by)?;
        r.revision += 1;
        let doc = document(&ds, &r);
        ds.store.save_merge_request(
            r,
            &WriteOptions {
                cancel: Some(cancel),
                deadline: Some(std::time::Instant::now() + st.default_timeout),
                ..Default::default()
            },
        )?;
        Ok(Json(doc).into_response())
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Publish {
    revision: u64,
    gate_override: Option<Value>,
    timeout: Option<f64>,
}

async fn merge(
    State(st): St,
    Path((name, id)): Item,
    Extension(p): Extension<Principal>,
    mut headers: HeaderMap,
    Json(body): Json<Publish>,
) -> ApiResult {
    writable(&st)?;
    let ds = main_dataset(&st, &name)?;
    let by = who(&p)?;
    let r = load(&ds, &p, id)?;
    access(&p, &name, &r.source, &r.target, true)?;
    if archived(&ds, &r) || r.status != Status::Approved || r.revision != body.revision {
        return Err(refused("the current proposal must be approved"));
    }
    let approval = r
        .reviews
        .iter()
        .rev()
        .find(|e| e.verdict == "approve")
        .ok_or_else(|| refused("missing approval"))?;
    if approval.by != by {
        let reviewer = approval
            .by
            .strip_prefix("user:")
            .and_then(|name| configured_user(st.auth.as_deref(), name))
            .ok_or_else(|| refused("the approval cannot be verified"))?;
        access(&reviewer, &name, &r.source, &r.target, true)?;
    }
    let mut value = json!({
        "source": r.source, "target": r.target, "message": format!("merge request {id}"),
        "expect": {
            "sourceId": r.source_id, "targetId": r.target_id,
            "source": r.source_head, "target": r.target_head
        }
    });
    if let Some(g) = body.gate_override {
        value["gateOverride"] = g;
    }
    if let Some(t) = body.timeout {
        value["timeout"] = json!(t);
    }
    let ask = branches::merge_options(&st, &value, false)?;
    let mut o = ask.o;
    o.reviewed_suites = Some(r.suites.clone());
    let check_ds = ds.clone();
    let revision = r.revision;
    o.write.before_publish = Some(PublishHook::branch_metadata(move || {
        if check_ds.store.merge_request(id)?.is_none_or(|live| {
            live.revision != revision
                || live.status != Status::Approved
                || check_ds.store.branch_id_of(&live.source).ok() != Some(live.source_id)
                || check_ds.store.branch_id_of(&live.target).ok() != Some(live.target_id)
        }) {
            return Err(sparkles::Error::PreconditionFailed(
                "merge request changed during merge".into(),
            ));
        }
        Ok(())
    }));
    headers.remove("prefer");
    let op = Op::Merge {
        source: ask.source,
        target: ask.target,
    };
    let response =
        branches::execute(&st, &p, &name, ds.clone(), &headers, &value, op, o, false).await?;
    blocking(move || {
        let completed = completed_request(&ds, &r)?
            .ok_or_else(|| refused("the request's merge could not be verified"))?;
        ds.store
            .save_merge_request(completed, &Default::default())?;
        Ok(response)
    })
    .await
}

// A merge has one possible slot. Both its source and its request marker must
// match before a retry can attribute a commit to this proposal.
fn completed_request(ds: &Dataset, r: &MergeRequest) -> ApiResult<Option<MergeRequest>> {
    let target = ds.store.branch(&r.target)?;
    let seq = r.target_head + 1;
    if target.branch_id() != r.target_id
        || target.snapshot().commit < seq
        || target.annotation(seq).and_then(|a| a.message).as_deref()
            != Some(&format!("merge request {}", r.id))
        || ds
            .store
            .merge_commits_of(
                r.target_id,
                seq,
                CommitRef {
                    branch_id: r.source_id,
                    seq: r.source_head,
                },
                Some(r.target_head),
                true,
            )?
            .is_empty()
    {
        return Ok(None);
    }
    let mut completed = r.clone();
    completed.revision += 1;
    completed.status = Status::Merged;
    completed.commit = Some(seq);
    Ok(Some(completed))
}
