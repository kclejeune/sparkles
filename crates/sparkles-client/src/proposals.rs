//! Typed change requests, which propose edits of a vocabulary, and merge requests, which
//! propose a merge into a protected branch.

use crate::admin_types::{GateOverride, GateVerdict, MergeResult};
use crate::client::{CallOptions, call_options};
use crate::error::Result;
use crate::operations::json_body;
use crate::{AdminOptions, Dataset, routes};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Filters and controls of a page of change requests.
#[derive(Clone, Debug, Default)]
pub struct ChangeRequestsOptions {
    vocabulary: Option<String>,
    state: Option<String>,
    limit: Option<u32>,
    after: Option<String>,
    call: CallOptions,
}

impl ChangeRequestsOptions {
    pub fn new() -> Self {
        Self::default()
    }
    /// Only the requests of this vocabulary.
    pub fn vocabulary(mut self, id: impl Into<String>) -> Self {
        self.vocabulary = Some(id.into());
        self
    }
    /// Only the requests in this state: `draft`, `review`, `approved`, `merged`,
    /// `rejected`, or `open` for the first three.
    pub fn state(mut self, state: impl Into<String>) -> Self {
        self.state = Some(state.into());
        self
    }
    /// The most requests listed, 50 by default and at most 200.
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }
    /// Continue after a page with its [`ChangeRequestList::next`].
    pub fn after(mut self, next: impl Into<String>) -> Self {
        self.after = Some(next.into());
        self
    }
}
call_options!(ChangeRequestsOptions);

/// A page of change requests, newest first, without their events.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeRequestList {
    pub change_requests: Vec<ChangeRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    /// The page stopped early at a budget, and `next` continues after the last request
    /// it scanned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial: Option<bool>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A change request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeRequest {
    pub id: String,
    pub dataset: String,
    pub vocabulary: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub author: String,
    /// `draft`, `review`, `approved`, `merged` or `rejected`. It is `approved` while a
    /// request in review has enough approvals at the source's head.
    pub state: String,
    /// The stored status: `draft`, `review`, `merged` or `rejected`.
    pub status: String,
    pub approvals: ChangeRequestApprovals,
    /// Whether a merge of the request is running.
    pub merging: bool,
    /// The branch whose edits the request proposes.
    pub source: String,
    pub source_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_head: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_gone: Option<bool>,
    /// The vocabulary's release branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub target_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_commit: Option<u64>,
    /// A branch of the request could not be read, and the request shows its stored status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreadable: Option<bool>,
    /// The caller's roles: `editor`, `reviewer` and `approver`.
    pub your_roles: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_count: Option<u64>,
    /// The history, which lists leave out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<Vec<ChangeRequestEvent>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// How far a request is from approval at the source's head.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeRequestApprovals {
    pub approved: bool,
    pub approved_by: Vec<String>,
    /// The reviewers whose request for changes blocks the merge.
    pub changes_by: Vec<String>,
    pub required: u64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// An entry of a change request's history.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChangeRequestEvent {
    /// `created`, `edited`, `status`, `review` or `merged`.
    pub kind: String,
    pub at: String,
    pub by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// The merge commit on the release branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<u64>,
    /// The source head that a review is about or that a merge took.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// `approve`, `changes` or `comment`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    /// The approver entry that an approval rested on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A new change request.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ChangeRequestCreate {
    pub vocabulary: String,
    /// The branch whose edits the request proposes.
    pub source: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Open the request for review instead of as a draft.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<bool>,
}

impl ChangeRequestCreate {
    pub fn new(
        vocabulary: impl Into<String>,
        source: impl Into<String>,
        title: impl Into<String>,
    ) -> Self {
        Self {
            vocabulary: vocabulary.into(),
            source: source.into(),
            title: title.into(),
            description: None,
            review: None,
        }
    }
}

/// A change of a change request. Omitted members keep their values.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ChangeRequestPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `draft`, `review` or `rejected`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

/// A review of a change request.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ChangeRequestReview {
    /// `approve`, `changes` or `comment`.
    pub verdict: String,
    /// The source head that the reviewer read, which an approval has to name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<u64>,
    /// The text, which a comment has to have.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

impl ChangeRequestReview {
    /// Approve the source at the head that the reviewer read.
    pub fn approve(head: u64) -> Self {
        Self {
            verdict: "approve".into(),
            head: Some(head),
            body: None,
        }
    }
    /// Block the merge until the same reviewer approves.
    pub fn request_changes(body: impl Into<String>) -> Self {
        Self {
            verdict: "changes".into(),
            head: None,
            body: Some(body.into()),
        }
    }
    pub fn comment(body: impl Into<String>) -> Self {
        Self {
            verdict: "comment".into(),
            head: None,
            body: Some(body.into()),
        }
    }
}

/// The options of a change request's merge.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeRequestMerge {
    /// The commit message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Refuse the merge when the release branch has another head.
    #[serde(rename = "expect", skip_serializing_if = "Option::is_none")]
    #[serde(serialize_with = "expect_target")]
    pub expected_target: Option<u64>,
    /// An administrator's override of a failing merge gate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate_override: Option<GateOverride>,
}

fn expect_target<S: serde::Serializer>(
    head: &Option<u64>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Expect<'a> {
        target: &'a Option<u64>,
    }
    Expect { target: head }.serialize(serializer)
}

/// A merge request in a list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MergeProposalSummary {
    pub id: String,
    pub title: String,
    /// `draft`, `review`, `approved`, `rejected` or `merged`.
    pub status: String,
    pub source: String,
    pub target: String,
    pub revision: u64,
    pub archived: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A merge request, bound to the heads of its branches and to the gate's suites.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeProposal {
    pub id: String,
    pub dataset_id: String,
    pub title: String,
    pub description: String,
    pub author: String,
    pub created: String,
    /// `draft`, `review`, `approved`, `rejected` or `merged`.
    pub status: String,
    /// The revision that every action on the request names.
    pub revision: u64,
    pub source: String,
    pub source_id: String,
    pub source_head: u64,
    pub target: String,
    pub target_id: String,
    pub target_head: u64,
    /// Whether a branch has moved since the request was previewed.
    pub stale: bool,
    pub archived: bool,
    pub gate: Option<GateVerdict>,
    pub reviews: Vec<MergeProposalReviewed>,
    pub suites: Vec<Map<String, Value>>,
    /// The merge commit.
    pub commit: Option<u64>,
    pub format: u64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A recorded review of a merge request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MergeProposalReviewed {
    pub at: String,
    pub by: String,
    pub verdict: String,
    pub body: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A new merge request.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MergeProposalCreate {
    pub source: String,
    pub title: String,
    /// The protected branch, `main` by default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Submit the request for review instead of as a draft.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<bool>,
}

impl MergeProposalCreate {
    pub fn new(source: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            title: title.into(),
            target: None,
            description: None,
            review: None,
        }
    }
}

/// A review of one revision of a merge request.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MergeProposalReview {
    /// The revision that the reviewer read.
    pub revision: u64,
    /// `approve`, `changes`, `reject` or `comment`.
    pub verdict: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

impl MergeProposalReview {
    pub fn new(revision: u64, verdict: impl Into<String>) -> Self {
        Self {
            revision,
            verdict: verdict.into(),
            body: None,
        }
    }
}

/// The merge of an approved revision.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeProposalPublish {
    pub revision: u64,
    /// An administrator's override of a failing merge gate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate_override: Option<GateOverride>,
    /// The server's time limit for the merge in seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<f64>,
}

impl MergeProposalPublish {
    pub fn new(revision: u64) -> Self {
        Self {
            revision,
            gate_override: None,
            timeout: None,
        }
    }
}

#[derive(Serialize)]
struct Move<'a> {
    revision: u64,
    status: &'a str,
}

impl Dataset {
    /// A page of the change requests whose branches the caller can read
    /// (`GET /api/v1/datasets/{ds}/change-requests`).
    pub async fn change_requests(
        &self,
        options: &ChangeRequestsOptions,
    ) -> Result<ChangeRequestList> {
        let mut request = self.admin(&routes::LIST_CHANGE_REQUESTS, &[], &options.call)?;
        if let Some(vocabulary) = &options.vocabulary {
            request.param("vocabulary", vocabulary.clone());
        }
        if let Some(state) = &options.state {
            request.param("state", state.clone());
        }
        if let Some(limit) = options.limit {
            request.param("limit", limit.to_string());
        }
        if let Some(after) = &options.after {
            request.param("after", after.clone());
        }
        self.admin_send(request).await
    }

    /// One change request with its history.
    pub async fn change_request(&self, id: &str, options: &AdminOptions) -> Result<ChangeRequest> {
        self.admin_call(&routes::GET_CHANGE_REQUEST, &[("id", id)], &options.call)
            .await
    }

    /// Propose the edits of a branch to a vocabulary's release branch.
    pub async fn create_change_request(
        &self,
        body: &ChangeRequestCreate,
        options: &AdminOptions,
    ) -> Result<ChangeRequest> {
        let mut request = self.admin(&routes::CREATE_CHANGE_REQUEST, &[], &options.call)?;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }

    /// Edit a change request, submit or withdraw it, or reject it.
    pub async fn update_change_request(
        &self,
        id: &str,
        body: &ChangeRequestPatch,
        options: &AdminOptions,
    ) -> Result<ChangeRequest> {
        let path = [("id", id)];
        let mut request = self.admin(&routes::UPDATE_CHANGE_REQUEST, &path, &options.call)?;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }

    /// Record a comment, an approval or a request for changes.
    pub async fn review_change_request(
        &self,
        id: &str,
        body: &ChangeRequestReview,
        options: &AdminOptions,
    ) -> Result<ChangeRequest> {
        let path = [("id", id)];
        let mut request = self.admin(&routes::REVIEW_CHANGE_REQUEST, &path, &options.call)?;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }

    /// What merging an approved change request would do, without writing. `changes` is
    /// the most sampled quad changes. The report has the form of
    /// [`Self::preview_merge`](Dataset::preview_merge).
    pub async fn preview_change_request_merge(
        &self,
        id: &str,
        body: &ChangeRequestMerge,
        changes: Option<u32>,
        options: &AdminOptions,
    ) -> Result<MergeResult> {
        #[derive(Serialize)]
        struct Preview<'a> {
            #[serde(flatten)]
            merge: &'a ChangeRequestMerge,
            #[serde(rename = "dryRun")]
            dry_run: bool,
            #[serde(skip_serializing_if = "Option::is_none")]
            changes: Option<u32>,
        }
        let path = [("id", id)];
        let request = self.admin(&routes::MERGE_CHANGE_REQUEST, &path, &options.call)?;
        let body = Preview {
            merge: body,
            dry_run: true,
            changes,
        };
        self.merge_preview(request, &body).await
    }

    /// Merge an approved change request into the release branch. Conflicts are a `409`
    /// that [`ConflictReport::from_error`](crate::admin_types::ConflictReport::from_error)
    /// reads.
    pub async fn merge_change_request(
        &self,
        id: &str,
        body: &ChangeRequestMerge,
        options: &AdminOptions,
    ) -> Result<MergeResult> {
        let path = [("id", id)];
        let mut request = self.admin(&routes::MERGE_CHANGE_REQUEST, &path, &options.call)?;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }

    /// The visible merge requests (`GET /api/v1/datasets/{ds}/merge-requests`).
    pub async fn merge_requests(
        &self,
        options: &AdminOptions,
    ) -> Result<Vec<MergeProposalSummary>> {
        let list: MergeProposalList = self
            .admin_call(&routes::LIST_MERGE_REQUESTS, &[], &options.call)
            .await?;
        Ok(list.requests)
    }

    /// One merge request with its gate verdict and reviews.
    pub async fn merge_request(&self, id: &str, options: &AdminOptions) -> Result<MergeProposal> {
        self.admin_call(&routes::GET_MERGE_REQUEST, &[("id", id)], &options.call)
            .await
    }

    /// Preview a merge into a protected branch and open a request for it.
    pub async fn create_merge_request(
        &self,
        body: &MergeProposalCreate,
        options: &AdminOptions,
    ) -> Result<MergeProposal> {
        let mut request = self.admin(&routes::CREATE_MERGE_REQUEST, &[], &options.call)?;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }

    /// Move one revision of a merge request to `draft`, `review` or `rejected`.
    pub async fn update_merge_request(
        &self,
        id: &str,
        revision: u64,
        status: &str,
        options: &AdminOptions,
    ) -> Result<MergeProposal> {
        let path = [("id", id)];
        let mut request = self.admin(&routes::UPDATE_MERGE_REQUEST, &path, &options.call)?;
        request.body(json_body(&Move { revision, status })?);
        self.admin_send(request).await
    }

    /// Record a review of one revision of a merge request.
    pub async fn review_merge_request(
        &self,
        id: &str,
        body: &MergeProposalReview,
        options: &AdminOptions,
    ) -> Result<MergeProposal> {
        let path = [("id", id)];
        let mut request = self.admin(&routes::REVIEW_MERGE_REQUEST, &path, &options.call)?;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }

    /// Merge an approved revision under the target's current protections.
    pub async fn publish_merge_request(
        &self,
        id: &str,
        body: &MergeProposalPublish,
        options: &AdminOptions,
    ) -> Result<MergeResult> {
        let path = [("id", id)];
        let mut request = self.admin(&routes::MERGE_MERGE_REQUEST, &path, &options.call)?;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }
}

#[derive(Deserialize)]
pub(crate) struct MergeProposalList {
    pub requests: Vec<MergeProposalSummary>,
}
