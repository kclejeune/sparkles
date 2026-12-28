//! The governance routes: `/$/vocabularies/{ds}[/{id}]` and
//! `/api/v1/datasets/{ds}/change-requests[/{id}[/reviews|/merge]]`.
//!
//! Every route checks the ordinary grants first and the vocabulary's roles on top of
//! them. A vocabulary or a request on a branch the caller cannot read answers 404.

use crate::branches::{self, Op, check, main_dataset, whole, writable};
use crate::{ApiError, ApiResult, blocking, err_code};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{Value as J, json};
use sparkles::branch::MergeApproval;
use sparkles_runtime::auth::{Endpoint, Level, Principal};
use sparkles_runtime::governance::{
    Approvals, Body, ChangeRequest, Event, EventKind, Merging, Role, Stamp, Status, Verdict,
    Verifier, Vocabulary, entry, holds, identity, push_event, reviewing_role, valid_id,
    valid_member,
};
use sparkles_runtime::state::{AppState, Dataset};
use std::collections::{HashMap, HashSet};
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
/// The longest one page of requests spends reading branches, and the most requests it
/// scans. A page that stops early answers `partial` with `next` at the last scanned one.
const LIST_BUDGET: Duration = Duration::from_secs(2);
const MAX_SCAN: usize = 2000;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/datasets/{ds}/vocabularies", get(list_vocabularies))
        .route(
            "/api/v1/datasets/{ds}/vocabularies/{id}",
            get(get_vocabulary)
                .put(put_vocabulary)
                .delete(delete_vocabulary),
        )
        .route(
            "/api/v1/datasets/{ds}/change-requests",
            get(list_requests).post(create_request),
        )
        .route(
            "/api/v1/datasets/{ds}/change-requests/{id}",
            get(get_request).patch(patch_request),
        )
        .route(
            "/api/v1/datasets/{ds}/change-requests/{id}/reviews",
            post(review),
        )
        .route(
            "/api/v1/datasets/{ds}/change-requests/{id}/merge",
            post(merge),
        )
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

/// The verifier of approvals for a request made by `p`.
fn verifier<'a>(st: &'a AppState, p: &'a Principal) -> Verifier<'a> {
    Verifier {
        caller: p,
        auth: st.auth.as_deref(),
    }
}

/// Write on the whole of source branch `branch`, as branch routes need it: what opening
/// a request, the author's edits and withdrawal need.
fn writes_source(p: &Principal, name: &str, branch: &str) -> ApiResult<()> {
    check(p, name, branch, Level::Write, Some(Endpoint::Branches))?;
    whole(p, name, branch)
}

/// Write on the whole release branch `branch`, as merges need it: what approving, asking
/// for changes, an approver's rejection and a merge need.
fn writes_release(p: &Principal, name: &str, branch: &str) -> ApiResult<()> {
    check(p, name, branch, Level::Write, Some(Endpoint::Merge))?;
    whole(p, name, branch)
}

/// The records of dataset `ds`.
fn of_dataset(ds: &Dataset) -> uuid::Uuid {
    ds.store.dataset_id()
}

/// The listed name of branch `id` of `ds`.
fn name_of(ds: &Dataset, id: uuid::Uuid) -> ApiResult<Option<String>> {
    Ok(ds.store.branch_name_of(id)?)
}

/// Like [`name_of`], bounding the branch-table wait to `o`.
fn name_of_until(
    ds: &Dataset,
    id: uuid::Uuid,
    o: &sparkles::guard::WriteOptions,
) -> ApiResult<Option<String>> {
    Ok(ds.store.branch_name_of_until(id, o)?)
}

/// The current name of branch `id` of `ds`, or its final name at deletion from core's
/// retired entries and tombstones.
fn last_name_of(ds: &Dataset, id: uuid::Uuid) -> ApiResult<Option<String>> {
    Ok(ds.store.branch_last_name_of(id)?)
}

/// Like [`last_name_of`], bounding the branch-table wait to `o`.
fn last_name_of_until(
    ds: &Dataset,
    id: uuid::Uuid,
    o: &sparkles::guard::WriteOptions,
) -> ApiResult<Option<String>> {
    Ok(ds.store.branch_last_name_of_until(id, o)?)
}

/// The head of branch `name` of `ds` and its incarnation.
fn head_of(ds: &Dataset, name: &str) -> ApiResult<(u64, uuid::Uuid)> {
    let b = ds.store.branch(name)?;
    Ok((b.head_commit().seq, b.branch_id()))
}

/// The head of listed branch incarnation `id` of `ds`, resolved directly by UUID and
/// bounded by `o` across table lookup, branch opening, and writer wait. Returns `None`
/// when `id` is not a listed branch.
fn head_of_id_until(
    ds: &Dataset,
    id: uuid::Uuid,
    o: &sparkles::guard::WriteOptions,
) -> ApiResult<Option<u64>> {
    let Some(b) = ds.store.listed_branch_by_id_until(id, o)? else {
        return Ok(None);
    };
    if b.branch_id() != id {
        return Err(err_code(
            StatusCode::SERVICE_UNAVAILABLE,
            "branch-unreadable",
            format!("branch {id} changed incarnation while being read"),
        ));
    }
    Ok(Some(b.head_commit_until(o)?.seq))
}

/// Whether `p` may see vocabulary `v`: read access to its release branch (using core's
/// final name at deletion once deleted; when the final name cannot be established, only
/// a dataset-wide unrestricted admin may see it).
fn sees_vocabulary(p: &Principal, name: &str, ds: &Dataset, v: &Vocabulary) -> ApiResult<bool> {
    match last_name_of(ds, v.branch_id)? {
        Some(b) => Ok(check(p, name, &b, Level::Read, None).is_ok()),
        None => Ok(p.admin_everywhere(name)),
    }
}

/// Whether `p` may see request `r`: read access to both its target and its source, using
/// core's current or final-at-deletion branch name by UUID (never stale request names).
/// When a branch's final name cannot be established, only a dataset-wide unrestricted
/// admin may see it.
fn sees_request_until(
    p: &Principal,
    name: &str,
    ds: &Dataset,
    r: &ChangeRequest,
    o: &sparkles::guard::WriteOptions,
) -> ApiResult<bool> {
    let target_ok = match last_name_of_until(ds, r.target_id, o)? {
        Some(t) => check(p, name, &t, Level::Read, None).is_ok(),
        None => p.admin_everywhere(name),
    };
    if !target_ok {
        return Ok(false);
    }
    match last_name_of_until(ds, r.source_id, o)? {
        Some(s) => Ok(check(p, name, &s, Level::Read, None).is_ok()),
        None => Ok(p.admin_everywhere(name)),
    }
}

fn sees_request(p: &Principal, name: &str, ds: &Dataset, r: &ChangeRequest) -> ApiResult<bool> {
    sees_request_until(p, name, ds, r, &sparkles::guard::WriteOptions::default())
}

fn roles_of(p: &Principal, v: &Vocabulary) -> Vec<Role> {
    [Role::Editor, Role::Reviewer, Role::Approver]
        .into_iter()
        .filter(|r| holds(p, v, *r))
        .collect()
}

fn vocabulary_json(p: &Principal, name: &str, ds: &Dataset, v: &Vocabulary) -> ApiResult<J> {
    let branch = name_of(ds, v.branch_id)?;
    Ok(json!({
        "id": v.id,
        "title": v.title,
        "dataset": name,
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
    source_display: Option<String>,
    target: Option<String>,
    head: Option<u64>,
    approvals: Approvals,
    state: &'static str,
    /// a branch of the request could not be read; the request is not approved
    unreadable: bool,
}

fn now_of(
    st: &AppState,
    p: &Principal,
    ds: &Dataset,
    r: &ChangeRequest,
    v: Option<&Vocabulary>,
    deadline: Option<Instant>,
) -> Now {
    let mut unreadable = false;
    let head_opts = sparkles::guard::WriteOptions {
        deadline,
        ..Default::default()
    };
    let mut read = |id| {
        name_of_until(ds, id, &head_opts).unwrap_or_else(|e| {
            tracing::warn!(target: "sparkles::governance::http", request = %r.id, branch = %id, error = ?e.into_response().status(), "a branch of a change request could not be read");
            unreadable = true;
            None
        })
    };
    let mut source = read(r.source_id);
    let source_display = source.clone().or_else(|| {
        last_name_of_until(ds, r.source_id, &head_opts)
            .ok()
            .flatten()
    });
    let mut target = read(r.target_id);
    let head = if source.is_some() {
        match head_of_id_until(ds, r.source_id, &head_opts) {
            Ok(Some(h)) => Some(h),
            Ok(None) => {
                source = None;
                None
            }
            Err(e) => {
                tracing::warn!(target: "sparkles::governance::http", request = %r.id, branch = %r.source_id, error = ?e.into_response().status(), "the source of a change request could not be read");
                unreadable = true;
                None
            }
        }
    } else {
        None
    };
    if target.is_some() {
        match head_of_id_until(ds, r.target_id, &head_opts) {
            Ok(Some(_)) => {}
            Ok(None) => {
                target = None;
            }
            Err(e) => {
                tracing::warn!(target: "sparkles::governance::http", request = %r.id, branch = %r.target_id, error = ?e.into_response().status(), "the release branch of a change request could not be read");
                unreadable = true;
            }
        }
    }
    let head = if unreadable { None } else { head };
    let approvals = match (v, head) {
        (Some(v), Some(h)) if target.is_some() && !unreadable => {
            r.approvals(v, h, &verifier(st, p))
        }
        _ => Approvals::default(),
    };
    let state = match r.status {
        Status::Draft => "draft",
        Status::Review if approvals.approved => "approved",
        Status::Review => "review",
        Status::Merged => "merged",
        Status::Rejected => "rejected",
    };
    Now {
        source,
        source_display,
        target,
        head,
        approvals,
        state,
        unreadable,
    }
}

#[allow(clippy::too_many_arguments)]
fn request_json(
    st: &AppState,
    p: &Principal,
    name: &str,
    ds: &Dataset,
    r: &ChangeRequest,
    v: Option<&Vocabulary>,
    events: bool,
    deadline: Option<Instant>,
) -> J {
    let n = now_of(st, p, ds, r, v, deadline);
    let mut j = json!({
        "id": r.id,
        "vocabulary": r.vocabulary,
        "dataset": name,
        "source": n.source_display.as_deref().unwrap_or(&r.source),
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
        "unreadable": n.unreadable,
        "yourRoles": v.map(|v| roles_of(p, v)).unwrap_or_default(),
        "eventCount": r.events.len(),
    });
    if let Some(e) = r.events.iter().rev().find(|e| e.kind == EventKind::Merged) {
        j["mergedCommit"] = json!(e.commit);
    }
    if events {
        j["events"] = json!(r.events);
    }
    j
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
        .find(|r| r.id == id && r.dataset_id == of_dataset(ds))
        .cloned()
        .ok_or_else(|| no_request(id))?;
    let v = vocabulary_of(&b, &r).cloned();
    if !sees_request(p, name, ds, &r)? {
        return Err(no_request(id));
    }
    Ok((r, v))
}

/// The vocabulary of request `r`, bound to the same release branch incarnation.
fn vocabulary_of<'a>(b: &'a Body, r: &ChangeRequest) -> Option<&'a Vocabulary> {
    b.vocabularies.iter().find(|v| {
        v.id == r.vocabulary && v.dataset_id == r.dataset_id && v.branch_id == r.target_id
    })
}

/// Historical `Merged` events on `r` that have no recorded target merge commit sequence
/// number. Returns `None` when every merged event carries a commit number (or `r` has no
/// merge history). A `None` element represents an unknown source head (including a
/// `Status::Merged` request without any `Merged` event), which cannot be ruled out from
/// matching a legacy candidate.
fn unattributed_merge_heads(r: &ChangeRequest) -> Option<Vec<Option<u64>>> {
    let mut saw_merged = false;
    let mut heads = Vec::new();
    for e in &r.events {
        if e.kind == EventKind::Merged {
            saw_merged = true;
            if e.commit.is_none() {
                heads.push(e.head);
            }
        }
    }
    if !heads.is_empty() {
        Some(heads)
    } else if r.status == Status::Merged && !saw_merged {
        Some(vec![None])
    } else {
        None
    }
}

/// Settle a merge intent that no merge of this process holds: a crash between a merge
/// commit and the request's update, or an inline refusal. Recovery matches direct merge
/// records on the pinned release branch incarnation — strictly for commit `target + 1`
/// when `m.target_bound` is set, or strictly after `target` (`seq > target`) for legacy
/// parent-version intents written before slot binding was enforced — and never claims a
/// commit already recorded on another request. Ambiguous legacy outcomes (including
/// overlapping pending intents and commit-less historical merged peers) and transient
/// lookup failures keep the intent and return `503`. When `expose_id` is `false` (called
/// while settling another request on the same release branch), error responses omit `id`
/// and log it internally instead.
fn reconcile(
    st: &AppState,
    ds: &Dataset,
    id: &str,
    inline: bool,
    expose_id: bool,
) -> ApiResult<()> {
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
    let unreadable = |what: &str| {
        if expose_id {
            err_code(
                StatusCode::SERVICE_UNAVAILABLE,
                "branch-unreadable",
                format!(
                    "could not verify the release branch's history for change request {id}: {what}"
                ),
            )
        } else {
            tracing::warn!(
                target: "sparkles::governance::http",
                request = %id,
                reason = %what,
                "could not verify the release branch's history while settling another pending merge intent"
            );
            err_code(
                StatusCode::SERVICE_UNAVAILABLE,
                "branch-unreadable",
                "could not verify the release branch's history for a pending merge on this release branch",
            )
        }
    };
    let dataset_id = r.dataset_id;
    let target_id = r.target_id;
    let source_id = r.source_id;
    let mut pending_peers: HashMap<String, (uuid::Uuid, Merging)> = HashMap::new();
    let mut unattributed_peers: HashMap<String, (uuid::Uuid, Vec<Option<u64>>)> = HashMap::new();
    if !m.target_bound && !m.baseline {
        for x in b
            .requests
            .iter()
            .filter(|x| x.id != id && x.dataset_id == dataset_id && x.target_id == target_id)
        {
            if let Some(xm) = x.merging.as_ref() {
                pending_peers.insert(x.id.clone(), (x.source_id, xm.clone()));
            }
            if let Some(heads) = unattributed_merge_heads(x) {
                unattributed_peers.insert(x.id.clone(), (x.source_id, heads));
            }
        }
    }
    drop(b);
    let target_head = head_of_id_until(ds, target_id, &write_options())
        .map_err(|_| unreadable("release branch unavailable"))?;
    let own_ref = sparkles::branch::CommitRef {
        branch_id: source_id,
        seq: m.head,
    };
    let candidates = match target_head {
        None => Vec::new(),
        Some(_) if m.baseline => Vec::new(),
        Some(target_head) => ds
            .store
            .merge_commits_of(target_id, target_head, own_ref, m.target, m.target_bound)
            .map_err(|e| unreadable(&e.to_string()))?,
    };
    let mut want: Option<sparkles::branch::CommitRef> = None;
    let mut pending_index: HashMap<
        String,
        (uuid::Uuid, Merging, Option<sparkles::branch::CommitRef>),
    > = HashMap::new();
    let mut unattributed_index: HashMap<String, (uuid::Uuid, Vec<Option<u64>>, bool)> =
        HashMap::new();
    if !m.target_bound && !candidates.is_empty() {
        let mut raw_refs: Vec<sparkles::branch::CommitRef> = Vec::new();
        let mut seen_refs: HashSet<sparkles::branch::CommitRef> = HashSet::new();
        let mut add_ref = |c: sparkles::branch::CommitRef| {
            if seen_refs.insert(c) {
                raw_refs.push(c);
            }
        };
        add_ref(own_ref);
        for (osrc, om) in pending_peers.values() {
            if !om.baseline {
                add_ref(sparkles::branch::CommitRef {
                    branch_id: *osrc,
                    seq: om.head,
                });
            }
        }
        for (osrc, heads) in unattributed_peers.values() {
            for h in heads.iter().flatten() {
                add_ref(sparkles::branch::CommitRef {
                    branch_id: *osrc,
                    seq: *h,
                });
            }
        }
        let norm_refs = ds
            .store
            .normalize_commits(&raw_refs)
            .map_err(|e| unreadable(&e.to_string()))?;
        let norm_map: HashMap<sparkles::branch::CommitRef, sparkles::branch::CommitRef> =
            raw_refs.into_iter().zip(norm_refs).collect();
        let normalized_want = norm_map[&own_ref];
        want = Some(normalized_want);
        pending_index.reserve(pending_peers.len());
        for (oid, (osrc, om)) in pending_peers {
            let onorm = (!om.baseline).then(|| {
                norm_map[&sparkles::branch::CommitRef {
                    branch_id: osrc,
                    seq: om.head,
                }]
            });
            pending_index.insert(oid, (osrc, om, onorm));
        }
        unattributed_index.reserve(unattributed_peers.len());
        for (oid, (osrc, heads)) in unattributed_peers {
            let conflicts = heads.iter().any(|h| match h {
                None => true,
                Some(seq) => {
                    norm_map[&sparkles::branch::CommitRef {
                        branch_id: osrc,
                        seq: *seq,
                    }] == normalized_want
                }
            });
            unattributed_index.insert(oid, (osrc, heads, conflicts));
        }
    }
    st.governance.update_terminal(|b| -> ApiResult<()> {
        let Some(cur) = b.requests.iter().find(|r| r.id == id) else {
            return Ok(());
        };
        if cur.merging.as_ref() != Some(&m)
            || cur.dataset_id != dataset_id
            || cur.target_id != target_id
            || cur.source_id != source_id
        {
            return Ok(());
        }
        let claimed: HashSet<u64> = b
            .requests
            .iter()
            .filter(|x| x.id != id && x.dataset_id == dataset_id && x.target_id == target_id)
            .flat_map(|x| x.events.iter())
            .filter(|e| e.kind == EventKind::Merged)
            .filter_map(|e| e.commit)
            .collect();
        let unclaimed: Vec<u64> = candidates
            .into_iter()
            .filter(|seq| !claimed.contains(seq))
            .collect();
        // Legacy intents written before slot binding was enforced can land after
        // intervening commits (`seq > target`) and may coexist with other legacy intents
        // or commit-less historical merges. Retain ambiguous outcomes rather than
        // attributing a commit to the wrong caller.
        if !m.target_bound && !unclaimed.is_empty() {
            if unclaimed.len() > 1 {
                return Err(unreadable(
                    "multiple unclaimed merge commits match this legacy merge intent",
                ));
            }
            let cand = unclaimed[0];
            let want = want.expect("normalized when candidates is non-empty");
            for x in b
                .requests
                .iter()
                .filter(|x| x.id != id && x.dataset_id == dataset_id && x.target_id == target_id)
            {
                if let Some(xm) = x.merging.as_ref() {
                    match pending_index.get(&x.id) {
                        Some((snap_src, snap_m, onorm))
                            if *snap_src == x.source_id && snap_m == xm =>
                        {
                            let window_matches = xm.target.is_none_or(|prev| {
                                if xm.target_bound {
                                    Some(cand) == prev.checked_add(1)
                                } else {
                                    cand > prev
                                }
                            });
                            if *onorm == Some(want) && window_matches {
                                return Err(unreadable(
                                    "another pending merge intent shares a candidate merge commit on this release branch",
                                ));
                            }
                        }
                        _ => {
                            return Err(unreadable(
                                "another pending merge intent changed on this release branch",
                            ));
                        }
                    }
                }
                if let Some(heads) = unattributed_merge_heads(x) {
                    match unattributed_index.get(&x.id) {
                        Some((snap_src, snap_heads, conflicts))
                            if *snap_src == x.source_id && snap_heads == &heads =>
                        {
                            if *conflicts {
                                return Err(unreadable(
                                    "a completed change request without a recorded merge commit matches this legacy merge intent",
                                ));
                            }
                        }
                        _ => {
                            return Err(unreadable(
                                "historical merge records changed on this release branch",
                            ));
                        }
                    }
                }
            }
        }
        let matched = unclaimed.into_iter().next();
        let r = b
            .requests
            .iter_mut()
            .find(|r| r.id == id)
            .expect("found above");
        r.merging = None;
        if let Some(commit_seq) = matched {
            r.status = Status::Merged;
            let mut e = Event::new(EventKind::Merged, &m.by);
            e.head = Some(m.head);
            e.commit = Some(commit_seq);
            e.body = Some(if inline {
                "recorded from the release branch's history".into()
            } else {
                "recorded after a restart from the release branch's history".into()
            });
            push_event(r, e)?;
        }
        Ok(())
    })
}

/// Settle any non-live pending merge intents targeting `(did, target_id)` before admitting
/// a new merge on that release branch. Refuses with `409 merge-in-progress` if another
/// merge on the same release branch is actively running in this process, without exposing
/// another request's ID in caller-facing error responses.
fn settle_target_intents(
    st: &AppState,
    ds: &Dataset,
    did: uuid::Uuid,
    target_id: uuid::Uuid,
    current_id: &str,
) -> ApiResult<()> {
    let pending: Vec<String> = st
        .governance
        .read()?
        .requests
        .iter()
        .filter(|x| x.dataset_id == did && x.target_id == target_id && x.merging.is_some())
        .map(|x| x.id.clone())
        .collect();
    for other_id in pending {
        let is_self = other_id == current_id;
        if st.governance.merging_here(&other_id) {
            if is_self {
                return Err(conflict(
                    "merge-in-progress",
                    format!("change request {current_id} is being merged"),
                ));
            }
            tracing::debug!(
                target: "sparkles::governance::http",
                request = %current_id,
                blocking_request = %other_id,
                "refusing change-request merge because another merge is active on the release branch"
            );
            return Err(conflict(
                "merge-in-progress",
                "another change request is being merged into this release branch",
            ));
        }
        reconcile(st, ds, &other_id, false, is_self)?;
    }
    Ok(())
}

/// Refuse an action on a request whose merge runs, after settling a stale intent.
fn settle(st: &AppState, ds: &Dataset, r: &ChangeRequest) -> ApiResult<ChangeRequest> {
    if r.merging.is_none() {
        return Ok(r.clone());
    }
    reconcile(st, ds, &r.id, false, true)?;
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
        if p.level_any_branch(&name).is_none() {
            return Err(err_code(
                StatusCode::NOT_FOUND,
                "no-such-dataset",
                format!("no such dataset: /{name}"),
            ));
        }
        let b = st.governance.read()?;
        let mut out = Vec::new();
        for v in b
            .vocabularies
            .iter()
            .filter(|v| v.dataset_id == of_dataset(&ds))
        {
            if sees_vocabulary(&p, &name, &ds, v)? {
                out.push(vocabulary_json(&p, &name, &ds, v)?);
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
            .find(|v| v.id == id && v.dataset_id == of_dataset(&ds))
            .ok_or_else(|| no_vocabulary(&id))?;
        if !sees_vocabulary(&p, &name, &ds, v)? {
            return Err(no_vocabulary(&id));
        }
        Ok(Json(vocabulary_json(&p, &name, &ds, v)?))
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
    if list.len() > sparkles_runtime::governance::MAX_MEMBERS {
        return Err(bad(format!(
            "{role}: at most {} members",
            sparkles_runtime::governance::MAX_MEMBERS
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

/// `PUT /api/v1/datasets/{ds}/vocabularies/{id}`: govern a protected release branch, or change a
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
        // Take the requirement lock before acquiring `Arc<Dataset>` so waiters never
        // stall a restore drain.
        let _req = st.governance.lock_requirement();
        let ds = main_dataset(&st, &name)?;
        if st.auth.is_none() {
            return Err(conflict(
                "governance-needs-auth",
                "vocabulary roles need authentication: without it every caller is the server's operator, who cannot approve its own change requests",
            ));
        }
        if st.governance.is_persistent() && ds.kind != sparkles_runtime::state::DbType::Persistent {
            return Err(conflict(
                "governance-needs-persistence",
                "in-memory datasets do not keep their identity across restarts and cannot be governed on a persistent server",
            ));
        }
        if !valid_id(&id) {
            return Err(bad(format!(
                "{id:?} is not a vocabulary id (1 to 64 letters, digits, '.', '_' and '-', starting with a letter or digit)"
            )));
        }
        let by = p.log_name().unwrap_or_else(|| "local".into());
        let did = of_dataset(&ds);
        let existing = st
            .governance
            .read()?
            .vocabularies
            .iter()
            .find(|v| v.id == id && v.dataset_id == did)
            .cloned();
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
        if title.trim().is_empty() || title.len() > sparkles_runtime::governance::MAX_TITLE {
            return Err(bad(format!("title: 1 to {} bytes", sparkles_runtime::governance::MAX_TITLE)));
        }
        if body.graphs.len() > sparkles_runtime::governance::MAX_GRAPHS {
            return Err(bad(format!("graphs: at most {}", sparkles_runtime::governance::MAX_GRAPHS)));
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
        if !(1..=sparkles_runtime::governance::MAX_APPROVALS).contains(&required) {
            return Err(bad(format!(
                "requiredApprovals: 1 to {}",
                sparkles_runtime::governance::MAX_APPROVALS
            )));
        }
        let info = ds.store.branch_info(&branch)?;
        if !info.protected {
            return Err(conflict(
                "branch-not-protected",
                format!("branch {branch} is not protected; protect it before governing it"),
            ));
        }
        // Check conflicts before setting the core flag so a refused PUT does not leave
        // the requirement set on an ungoverned branch.
        {
            let cur = st.governance.read()?;
            if cur
                .vocabularies
                .iter()
                .any(|v| v.id != id && v.dataset_id == did && v.branch_id == info.id)
            {
                return Err(conflict(
                    "vocabulary-exists",
                    format!("branch {branch} of /{name} is governed by another vocabulary"),
                ));
            }
            if cur.requests.iter().any(|r| {
                r.vocabulary == id
                    && r.dataset_id == did
                    && r.target_id == info.id
                    && r.merging.is_some()
            }) {
                return Err(conflict(
                    "merge-in-progress",
                    format!("a change request of vocabulary {id} is being merged"),
                ));
            }
        }
        // The requirement first: a vocabulary is never recorded on a branch that still
        // takes merges without change requests.
        ds.store
            .set_change_requests(&branch, true, Some(info.id), &write_options())?;
        let created = existing.is_none();
        let v = st.governance.update(|b| -> ApiResult<Vocabulary> {
            if b.vocabularies
                .iter()
                .any(|v| v.id != id && v.dataset_id == did && v.branch_id == info.id)
            {
                return Err(conflict(
                    "vocabulary-exists",
                    format!("branch {branch} of /{name} is governed by another vocabulary"),
                ));
            }
            if b.requests.iter().any(|r| {
                r.vocabulary == id
                    && r.dataset_id == did
                    && r.target_id == info.id
                    && r.merging.is_some()
            }) {
                return Err(conflict(
                    "merge-in-progress",
                    format!("a change request of vocabulary {id} is being merged"),
                ));
            }
            let stamp = Stamp::now(&by);
            match b
                .vocabularies
                .iter_mut()
                .find(|v| v.id == id && v.dataset_id == did)
            {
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
                    v.dataset = name.clone();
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
                        dataset_id: did,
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
        Ok((status, Json(vocabulary_json(&p, &name, &ds, &v)?)).into_response())
    })
    .await
}

/// `DELETE /api/v1/datasets/{ds}/vocabularies/{id}`: stop governing a release branch. Needs `admin`
/// on the whole branch, and no open request. The vocabulary goes first and the branch's
/// requirement after it, so a failure leaves the branch refusing merges.
async fn delete_vocabulary(
    State(st): St,
    Path((name, id)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
) -> ApiResult<StatusCode> {
    writable(&st)?;
    blocking(move || {
        // Take the requirement lock before acquiring `Arc<Dataset>` so waiters never
        // stall a restore drain.
        let _req = st.governance.lock_requirement();
        let ds = main_dataset(&st, &name)?;
        let did = of_dataset(&ds);
        let v = st
            .governance
            .read()?
            .vocabularies
            .iter()
            .find(|v| v.id == id && v.dataset_id == did)
            .cloned()
            .ok_or_else(|| no_vocabulary(&id))?;
        if !sees_vocabulary(&p, &name, &ds, &v)? {
            return Err(no_vocabulary(&id));
        }
        let branch = name_of(&ds, v.branch_id)?;
        match last_name_of(&ds, v.branch_id)? {
            Some(at) => {
                check(&p, &name, &at, Level::Admin, None)?;
                whole(&p, &name, &at)?;
            }
            None => {
                if !p.admin_everywhere(&name) {
                    return Err(forbidden(
                        "forbidden",
                        "admin access on all branches is required when the release branch name is unknown",
                    ));
                }
            }
        }
        let still_governed = st.governance.update_terminal(|b| -> ApiResult<bool> {
            let Some(cur) = b
                .vocabularies
                .iter()
                .find(|x| x.id == id && x.dataset_id == did)
            else {
                return Err(no_vocabulary(&id));
            };
            let branch_id = cur.branch_id;
            if b.requests.iter().any(|r| {
                r.vocabulary == id
                    && r.dataset_id == did
                    && r.target_id == branch_id
                    && (r.status.open() || r.merging.is_some())
            }) {
                return Err(conflict(
                    "vocabulary-in-use",
                    format!("vocabulary {id} has open change requests; reject them first"),
                ));
            }
            b.vocabularies
                .retain(|v| !(v.id == id && v.dataset_id == did));
            Ok(b.vocabularies
                .iter()
                .any(|x| x.dataset_id == did && x.branch_id == branch_id))
        })?;
        if !still_governed
            && let Some(branch) = &branch
        {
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

/// `GET /api/v1/datasets/{ds}/change-requests`: the requests the caller may see, newest first, a page
/// at a time (`after` is the last id of the previous page).
async fn list_requests(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<J>> {
    blocking(move || {
        let deadline = Instant::now() + LIST_BUDGET;
        let ds = main_dataset(&st, &name)?;
        if p.level_any_branch(&name).is_none() {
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
        let did = of_dataset(&ds);
        let mut rs: Vec<&ChangeRequest> = b
            .requests
            .iter()
            .filter(|r| r.dataset_id == did)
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
        let list_opts = sparkles::guard::WriteOptions {
            deadline: Some(deadline),
            ..Default::default()
        };
        let mut out = Vec::new();
        let mut next = None;
        let mut partial = false;
        for (scanned, r) in rs[start..].iter().enumerate() {
            if scanned > 0 && (scanned >= MAX_SCAN || Instant::now() >= deadline) {
                // the previous entry was the last one scanned
                next = Some(rs[start + scanned - 1].id.clone());
                partial = true;
                break;
            }
            let v = vocabulary_of(&b, r);
            match sees_request_until(&p, &name, &ds, r, &list_opts) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(_) if Instant::now() >= deadline => {
                    if scanned > 0 {
                        next = Some(rs[start + scanned - 1].id.clone());
                        partial = true;
                        break;
                    }
                    return Err(err_code(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "branch-unreadable",
                        "could not read the dataset's branch table within the listing budget",
                    ));
                }
                Err(_) => continue,
            }
            let j = request_json(&st, &p, &name, &ds, r, v, false, Some(deadline));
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
        Ok(Json(
            json!({ "changeRequests": out, "next": next, "partial": partial }),
        ))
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
        if r.merging.is_some()
            && !st.read_only
            && let Err(e) = reconcile(&st, &ds, &id, false, true)
        {
            tracing::warn!(
                target: "sparkles::governance::http",
                dataset = %name,
                request = %id,
                status = %e.into_response().status(),
                "could not reconcile a change request's merge intent during read"
            );
        }
        let (r, v) = find(&st, &p, &ds, &name, &id)?;
        Ok(Json(request_json(
            &st,
            &p,
            &name,
            &ds,
            &r,
            v.as_ref(),
            true,
            None,
        )))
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
    if title.trim().is_empty() || title.len() > sparkles_runtime::governance::MAX_TITLE {
        return Err(bad(format!(
            "title: 1 to {} bytes",
            sparkles_runtime::governance::MAX_TITLE
        )));
    }
    if description.len() > sparkles_runtime::governance::MAX_TEXT {
        return Err(bad(format!(
            "description: at most {} bytes",
            sparkles_runtime::governance::MAX_TEXT
        )));
    }
    Ok(())
}

/// `POST /api/v1/datasets/{ds}/change-requests`: open a change request that proposes the source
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
        let did = of_dataset(&ds);
        let v = st
            .governance
            .read()?
            .vocabularies
            .iter()
            .find(|v| v.id == body.vocabulary && v.dataset_id == did)
            .cloned()
            .ok_or_else(|| no_vocabulary(&body.vocabulary))?;
        if !sees_vocabulary(&p, &name, &ds, &v)? {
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
        writes_source(&p, &name, &body.source)?;
        check(&p, &name, &target, Level::Read, None)?;
        let (_, source_id) = head_of(&ds, &body.source)?;
        if source_id == v.branch_id {
            return Err(bad(
                "the source of a change request is not its release branch",
            ));
        }
        let at = sparkles_runtime::governance::now();
        let mut r = ChangeRequest {
            id: uuid::Uuid::new_v4().to_string(),
            vocabulary: v.id.clone(),
            dataset: name.clone(),
            dataset_id: did,
            source: body.source.clone(),
            source_id,
            target: target.clone(),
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
        let (r, v) = st
            .governance
            .update(|b| -> ApiResult<(ChangeRequest, Vocabulary)> {
                let v_cur = b
                    .vocabularies
                    .iter()
                    .find(|x| x.id == r.vocabulary && x.dataset_id == did)
                    .ok_or_else(|| no_vocabulary(&r.vocabulary))?;
                if v_cur.branch_id != r.target_id {
                    return Err(conflict(
                        "vocabulary-changed",
                        format!(
                            "vocabulary {} was rebound to another branch; read it again",
                            r.vocabulary
                        ),
                    ));
                }
                if !holds(&p, v_cur, Role::Editor) {
                    return Err(forbidden(
                        "vocabulary-role-required",
                        format!(
                            "opening a change request on {} needs the editor role",
                            v_cur.id
                        ),
                    ));
                }
                if b.requests.iter().any(|x| {
                    x.dataset_id == r.dataset_id
                        && x.vocabulary == r.vocabulary
                        && x.target_id == r.target_id
                        && x.source_id == r.source_id
                        && x.status.open()
                }) {
                    return Err(conflict(
                        "change-request-exists",
                        format!(
                            "branch {} already has an open change request on {}",
                            r.source, r.vocabulary
                        ),
                    ));
                }
                let v_out = v_cur.clone();
                b.requests.push(r.clone());
                Ok((r, v_out))
            })?;
        Ok((
            StatusCode::CREATED,
            Json(request_json(&st, &p, &name, &ds, &r, Some(&v), true, None)),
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

/// `PATCH /api/v1/datasets/{ds}/change-requests/{id}`: the author edits the title and description,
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
    if let Some(t) = &body.title {
        check_text(t, "")?;
    }
    if let Some(d) = &body.description {
        check_text("x", d)?;
    }
    blocking(move || {
        let ds = main_dataset(&st, &name)?;
        let me = who(&p)?;
        let (r, _) = find(&st, &p, &ds, &name, &id)?;
        let r = settle(&st, &ds, &r)?;
        let did = of_dataset(&ds);
        let source_branch = last_name_of(&ds, r.source_id)?;
        let target_branch = last_name_of(&ds, r.target_id)?;
        let terminal = body.status == Some(Status::Rejected)
            && body.title.is_none()
            && body.description.is_none();
        let (r, v) = st.governance.update_maybe(
            terminal,
            |b| -> ApiResult<((ChangeRequest, Vocabulary), bool)> {
                let x = b
                    .requests
                    .iter()
                    .find(|x| x.id == id && x.dataset_id == did)
                    .ok_or_else(|| no_request(&id))?;
                if x.merging.is_some() {
                    return Err(conflict(
                        "merge-in-progress",
                        format!("change request {id} is being merged"),
                    ));
                }
                let v = vocabulary_of(b, x)
                    .cloned()
                    .ok_or_else(|| no_vocabulary(&x.vocabulary))?;
                let source_access = || match source_branch.as_deref() {
                    Some(s) => writes_source(&p, &name, s),
                    None if p.admin_everywhere(&name) => Ok(()),
                    None => Err(forbidden(
                        "vocabulary-role-required",
                        "the source branch name is unknown",
                    )),
                };
                let release_access = || match target_branch.as_deref() {
                    Some(t) => writes_release(&p, &name, t),
                    None if p.admin_everywhere(&name) => Ok(()),
                    None => Err(forbidden(
                        "vocabulary-role-required",
                        "the release branch name is unknown",
                    )),
                };
                let is_author = x.author == me && holds(&p, &v, Role::Editor);
                let is_approver = holds(&p, &v, Role::Approver);
                let editing = body.title.is_some() || body.description.is_some();

                // Authorize each supplied field independently against the locked record.
                if editing {
                    if !is_author {
                        return Err(forbidden(
                            "vocabulary-role-required",
                            "only the request's author, while an editor, changes its title and description",
                        ));
                    }
                    source_access()?;
                }
                if let Some(s) = body.status {
                    match (x.status, s) {
                        (Status::Draft, Status::Review) | (Status::Review, Status::Draft) => {
                            if !is_author {
                                return Err(forbidden(
                                    "vocabulary-role-required",
                                    "the author moves its request between draft and review; the author or an approver rejects it",
                                ));
                            }
                            source_access()?;
                        }
                        (Status::Draft | Status::Review, Status::Rejected) => {
                            let ok_author = is_author && source_access().is_ok();
                            let ok_approver = is_approver && release_access().is_ok();
                            if !ok_author && !ok_approver {
                                if !is_author && !is_approver {
                                    return Err(forbidden(
                                        "vocabulary-role-required",
                                        "the author moves its request between draft and review; the author or an approver rejects it",
                                    ));
                                }
                                if is_author {
                                    source_access()?;
                                } else {
                                    release_access()?;
                                }
                            }
                        }
                        (a, b) if a == b => {
                            let ok_author = is_author && source_access().is_ok();
                            let ok_approver = is_approver && release_access().is_ok();
                            if !ok_author && !ok_approver {
                                if !is_author && !is_approver {
                                    return Err(forbidden(
                                        "vocabulary-role-required",
                                        "only the author or an approver may update a change request",
                                    ));
                                }
                                if is_author {
                                    source_access()?;
                                } else {
                                    release_access()?;
                                }
                            }
                        }
                        _ => {
                            return Err(conflict(
                                "invalid-transition",
                                format!(
                                    "a change request moves from {:?} to {s:?} only through a merge or not at all",
                                    x.status
                                ),
                            ));
                        }
                    }
                } else if !editing {
                    let ok_author = is_author && source_access().is_ok();
                    let ok_approver = is_approver && release_access().is_ok();
                    if !ok_author && !ok_approver {
                        if !is_author && !is_approver {
                            return Err(forbidden(
                                "vocabulary-role-required",
                                "only the author or an approver may update a change request",
                            ));
                        }
                        if is_author {
                            source_access()?;
                        } else {
                            release_access()?;
                        }
                    }
                }
                if !x.status.open() {
                    return Err(conflict(
                        "change-request-closed",
                        format!("change request {id} is closed"),
                    ));
                }
                let x = b
                    .requests
                    .iter_mut()
                    .find(|x| x.id == id && x.dataset_id == did)
                    .expect("found above");
                let mut changed = false;
                if editing {
                    let next_title = body.title.as_deref().map(|t| t.trim().to_string());
                    let title_diff = next_title.as_deref().is_some_and(|t| t != x.title);
                    let desc_diff = body.description.as_deref().is_some_and(|d| d != x.description);
                    if title_diff || desc_diff {
                        if let Some(t) = next_title {
                            x.title = t;
                        }
                        if let Some(d) = body.description.clone() {
                            x.description = d;
                        }
                        push_event(x, Event::new(EventKind::Edited, &me))?;
                        changed = true;
                    }
                }
                if let Some(s) = body.status
                    && s != x.status
                {
                    x.status = s;
                    let mut e = Event::new(EventKind::Status, &me);
                    e.status = Some(s);
                    push_event(x, e)?;
                    changed = true;
                }
                Ok(((x.clone(), v), changed))
            },
        )?;
        Ok(Json(request_json(
            &st,
            &p,
            &name,
            &ds,
            &r,
            Some(&v),
            true,
            None,
        )))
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

/// `POST /api/v1/datasets/{ds}/change-requests/{id}/reviews`: comment, approve or ask for changes.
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
            .is_some_and(|b| b.len() > sparkles_runtime::governance::MAX_TEXT)
        {
            return Err(bad(format!("body: at most {} bytes", sparkles_runtime::governance::MAX_TEXT)));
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
        let head = head_of_id_until(&ds, r.source_id, &write_options())?.ok_or_else(|| {
            conflict(
                "source-gone",
                format!("the source branch of change request {id} no longer exists"),
            )
        })?;
        let target = name_of(&ds, r.target_id)?.ok_or_else(|| {
            conflict(
                "vocabulary-branch-gone",
                format!("the release branch of change request {id} no longer exists"),
            )
        })?;
        match body.verdict {
            Verdict::Comment => {
                if let Err(e) = writes_release(&p, &name, &target) {
                    writes_source(&p, &name, &source).map_err(|_| e)?;
                }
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
                writes_release(&p, &name, &target)?;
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
                            return Err(bad(
                                "an approval names the source head it approves (head)",
                            ));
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
        let (r, v) = st.governance.update(|b| -> ApiResult<(ChangeRequest, Vocabulary)> {
            let x = b
                .requests
                .iter()
                .find(|x| x.id == id && x.dataset_id == of_dataset(&ds))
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
            let v_cur = vocabulary_of(b, x)
                .cloned()
                .ok_or_else(|| no_vocabulary(&x.vocabulary))?;
            let role_cur = reviewing_role(&p, &v_cur);
            match body.verdict {
                Verdict::Comment => {
                    if role_cur.is_none() && !holds(&p, &v_cur, Role::Editor) && x.author != me {
                        return Err(forbidden(
                            "vocabulary-role-required",
                            format!(
                                "commenting on change requests of {} needs a role of the vocabulary",
                                v_cur.id
                            ),
                        ));
                    }
                }
                _ => {
                    if role_cur.is_none() {
                        return Err(forbidden(
                            "vocabulary-role-required",
                            format!(
                                "reviewing change requests of {} needs the reviewer or approver role",
                                v_cur.id
                            ),
                        ));
                    }
                }
            }
            let x = b
                .requests
                .iter_mut()
                .find(|x| x.id == id && x.dataset_id == of_dataset(&ds))
                .expect("found above");
            let mut e = Event::new(EventKind::Review, &me);
            e.verdict = Some(body.verdict);
            e.role = role_cur;
            e.head = Some(head);
            e.revision = Some(v_cur.revision);
            if role_cur == Some(Role::Approver) {
                e.via = entry(&p, &v_cur.approvers);
            }
            e.body = body.body.clone().filter(|b| !b.trim().is_empty());
            push_event(x, e)?;
            Ok((x.clone(), v_cur))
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
        Ok(Json(request_json(
            &st,
            &p,
            &name,
            &ds,
            &r,
            Some(&v),
            true,
            None,
        )))
    })
    .await
}

/// `POST /api/v1/datasets/{ds}/change-requests/{id}/merge`: merge an approved request into its
/// release branch. Needs the approver role and the access of an ordinary merge. The
/// merge is bound to the approved source head and both branch incarnations, takes no
/// resolutions, conflict rule, squash or replay, and meets the branch's gate suites.
/// The body may carry `message`, `dryRun`, `changes`, `gateOverride` (which needs
/// `admin`) and `expect.target`.
async fn merge(
    State(st): St,
    uri: axum::http::Uri,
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
    let dry_run = match body.get("dryRun") {
        None | Some(J::Null) => false,
        Some(J::Bool(b)) => *b,
        Some(_) => {
            return Err(err_code(
                StatusCode::BAD_REQUEST,
                "invalid-merge",
                "dryRun must be a boolean",
            ));
        }
    };
    branches::check_publication_preview(&crate::Params::from_query(&uri), dry_run)?;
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
        if let Some(t) = name_of(&ds2, r.target_id)? {
            writes_release(&p2, &name2, &t)?;
        }
        if !holds(&p2, &v, Role::Approver) {
            return Err(forbidden(
                "vocabulary-role-required",
                format!("merging change requests of {} needs the approver role", v.id),
            ));
        }
        let n = now_of(&st2, &p2, &ds2, &r, Some(&v), None);
        if n.unreadable {
            return Err(err_code(
                StatusCode::SERVICE_UNAVAILABLE,
                "branch-unreadable",
                format!("a branch of change request {id2} cannot be read now"),
            ));
        }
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
    if ask.dry_run || dry_run {
        return branches::execute(&st, &p, &name, ds, &headers, &v_json, op, o, true).await;
    }
    let did = of_dataset(&ds);
    let target_id = r.target_id;
    let (st_settle, ds_settle, id_settle) = (st.clone(), ds.clone(), id.clone());
    blocking(move || settle_target_intents(&st_settle, &ds_settle, did, target_id, &id_settle))
        .await?;
    if !st.governance.start_merge(&id, did, target_id) {
        return Err(conflict(
            "merge-in-progress",
            format!("change request {id} or another request on its release branch is being merged"),
        ));
    }
    let live = Live {
        st: st.clone(),
        id: id.clone(),
    };
    // The merge runs in a task of its own, which the request awaits. A client that goes
    // away stops waiting but not the merge, so the task always records the outcome and
    // ends the live mark only once the merge is over.
    let task = Merge {
        st: st.clone(),
        p,
        name,
        ds,
        id,
        me,
        vocabulary: v.id,
        source_id: r.source_id,
        target_id: r.target_id,
        head,
        headers,
        v_json,
        op,
        o,
    };
    let work = task.run(live);
    let work = tracing::Instrument::in_current_span(work);
    let work = tracing::instrument::WithSubscriber::with_current_subscriber(work);
    match tokio::spawn(work).await {
        Ok(res) => res,
        Err(e) => Err(err_code(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            format!("the merge of a change request stopped: {e}"),
        )),
    }
}

/// Marks a request's merge as running in this process until it is dropped.
struct Live {
    st: Arc<AppState>,
    id: String,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.st.governance.end_merge(&self.id);
    }
}

/// Admit request `id` of dataset `did` to merge at source head `head`, and record the
/// intent. This runs under the lock of the governance file, so no review, role change,
/// state change or other merge comes between the decision and the intent: the request
/// must still be in review with no intent, `p` must still hold the approver role, and
/// the approvals must hold at `head` under the vocabulary's current revision.
#[cfg(all(test, feature = "auth"))]
pub(crate) fn admit(
    b: &mut Body,
    st: &AppState,
    p: &Principal,
    did: uuid::Uuid,
    id: &str,
    head: u64,
    by: &str,
) -> ApiResult<Merging> {
    admit_with(b, st, p, did, id, head, None, false, by)
}

#[allow(clippy::too_many_arguments)]
fn admit_with(
    b: &mut Body,
    st: &AppState,
    p: &Principal,
    did: uuid::Uuid,
    id: &str,
    head: u64,
    target_head: Option<u64>,
    baseline: bool,
    by: &str,
) -> ApiResult<Merging> {
    let x = b
        .requests
        .iter()
        .find(|x| x.id == id && x.dataset_id == did)
        .ok_or_else(|| no_request(id))?;
    if x.merging.is_some() {
        return Err(conflict(
            "merge-in-progress",
            format!("change request {id} is being merged"),
        ));
    }
    let target_id = x.target_id;
    if b.requests.iter().any(|o| {
        o.id != id && o.dataset_id == did && o.target_id == target_id && o.merging.is_some()
    }) {
        return Err(conflict(
            "merge-in-progress",
            "another change request is being merged into this release branch",
        ));
    }
    let v = vocabulary_of(b, x).ok_or_else(|| no_vocabulary(&x.vocabulary))?;
    // Re-read configured user roles from live auth configuration so role changes made
    // before admission take effect immediately for the submitting caller too.
    let caller_is_approver = if let Some(name) = identity(p)
        .as_deref()
        .and_then(|me| me.strip_prefix("user:"))
        && st.auth.is_some()
    {
        sparkles_runtime::governance::configured_user(st.auth.as_deref(), name)
            .is_some_and(|live_p| holds(&live_p, v, Role::Approver))
    } else {
        holds(p, v, Role::Approver)
    };
    if !caller_is_approver {
        return Err(forbidden(
            "vocabulary-role-required",
            format!(
                "merging change requests of {} needs the approver role",
                v.id
            ),
        ));
    }
    let a = x.approvals(v, head, &verifier(st, p));
    if !a.approved {
        return Err(conflict(
            "not-approved",
            format!(
                "change request {id} changed meanwhile: it needs {} approval(s) at source commit {head} and no request for changes",
                a.required
            ),
        ));
    }
    let m = Merging {
        head,
        by: by.to_string(),
        at: sparkles_runtime::governance::now(),
        target: target_head,
        baseline,
        target_bound: target_head.is_some(),
    };
    let x = b
        .requests
        .iter_mut()
        .find(|x| x.id == id && x.dataset_id == did)
        .expect("found above");
    x.merging = Some(m.clone());
    Ok(m)
}

/// The merge of an admitted request, with what it needs owned.
struct Merge {
    st: Arc<AppState>,
    p: Principal,
    name: String,
    ds: Arc<Dataset>,
    id: String,
    me: String,
    vocabulary: String,
    source_id: uuid::Uuid,
    target_id: uuid::Uuid,
    head: u64,
    headers: HeaderMap,
    v_json: J,
    op: Op,
    o: sparkles::branch::MergeOptions,
}

impl Merge {
    async fn run(self, live: Live) -> ApiResult {
        let Merge {
            st,
            p,
            name,
            ds,
            id,
            me,
            vocabulary,
            source_id,
            target_id,
            head,
            headers,
            v_json,
            op,
            o,
        } = self;
        let (st2, p2, ds2, id2, me2, did, expect_target) = (
            st.clone(),
            p.clone(),
            ds.clone(),
            id.clone(),
            me.clone(),
            of_dataset(&ds),
            o.expect_target,
        );
        let (intent, target_head) = blocking(move || {
            let target_head =
                head_of_id_until(&ds2, target_id, &write_options())?.ok_or_else(|| {
                    conflict(
                        "vocabulary-branch-gone",
                        format!("the release branch of change request {id2} no longer exists"),
                    )
                })?;
            if let Some(want) = expect_target
                && want != target_head
            {
                return Err(conflict(
                    "head-moved",
                    format!(
                        "the target head is commit {target_head}, not {want}; read the report again"
                    ),
                ));
            }
            let baseline = ds2.store.descends_from(
                target_id,
                target_head,
                sparkles::branch::CommitRef {
                    branch_id: source_id,
                    seq: head,
                },
            )?;
            let intent = st2.governance.update_terminal(|b| {
                admit_with(
                    b,
                    &st2,
                    &p2,
                    did,
                    &id2,
                    head,
                    Some(target_head),
                    baseline,
                    &me2,
                )
            })?;
            Ok((intent, target_head))
        })
        .await?;
        let mut o = o;
        let mut v_json = v_json;
        o.expect_target = Some(target_head);
        v_json["expect"]["target"] = json!(target_head);
        let res =
            branches::execute(&st, &p, &name, ds.clone(), &headers, &v_json, op, o, false).await;
        let landed = match res {
            Ok(r) if r.status().is_success() => r,
            other => {
                // Most refusals come before a commit; whether one landed is the store's
                // to say, so the intent is settled from it once the live mark is gone.
                drop(live);
                let (st3, ds3, id3) = (st.clone(), ds.clone(), id.clone());
                if let Err(e) = blocking(move || reconcile(&st3, &ds3, &id3, true, true)).await {
                    let status = e.into_response().status();
                    tracing::error!(target: "sparkles::governance::http", dataset = %name, request = %id, %status, "the intent of a refused change-request merge was not settled; it is settled when read");
                }
                return other;
            }
        };
        let (parts, b) = landed.into_parts();
        let bytes = axum::body::to_bytes(b, MAX_MERGE_ANSWER).await.ok();
        let answer: J = bytes
            .as_ref()
            .and_then(|b| serde_json::from_slice(b).ok())
            .unwrap_or(J::Null);
        let commit = answer["commit"]["seq"].as_u64();
        let (st4, id4, me4) = (st.clone(), id.clone(), me.clone());
        let saved = blocking(move || {
            st4.governance.update_terminal(|b| -> ApiResult<()> {
                let Some(x) = b.requests.iter_mut().find(|x| x.id == id4) else {
                    return Ok(());
                };
                if x.merging.as_ref() != Some(&intent) {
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
        if let Err(e) = saved {
            // the merge landed; the intent stays and is reconciled once no merge holds it
            let status = e.into_response().status();
            tracing::error!(target: "sparkles::governance::http", dataset = %name, request = %id, %status, "a merged change request was not recorded; it is reconciled when read");
        }
        drop(live);
        tracing::info!(
            target: "sparkles::audit",
            event = "change_request_merged",
            principal = %me,
            dataset = %name,
            request = %id,
            vocabulary = %vocabulary,
            head,
            commit = ?commit,
            "a change request was merged"
        );
        let Some(bytes) = bytes else {
            // built as a body, since the caller must learn that the merge happened
            return Err(ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({
                    "error": "the change request was merged, but its answer could not be read",
                    "code": "internal",
                }),
            ));
        };
        let mut resp = Response::from_parts(parts, axum::body::Body::from(bytes));
        resp.headers_mut()
            .remove(axum::http::header::CONTENT_LENGTH);
        Ok(resp)
    }
}
