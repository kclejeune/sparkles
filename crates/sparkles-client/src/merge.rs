//! Typed change feeds, dataset clones, branch settings, merges, cherry-picks and reverts.

use crate::admin_types::{
    Branch, BranchPatch, BranchSettings, ChangeFeed, CloneRequest, ConflictReport, EntailmentDiff,
    MergeRequest, MergeResult, PickRequest,
};
use crate::client::{CallOptions, Req, call_options};
use crate::error::{Error, Result};
use crate::operations::json_body;
use crate::routes::Op;
use crate::{AdminOptions, At, Dataset, Graph, Task, routes};
use std::time::Duration;

/// Selectors and controls of one page of a dataset's change feed.
#[derive(Clone, Debug, Default)]
pub struct ChangesOptions {
    pub(crate) after: Option<At>,
    limit: Option<u32>,
    pub(crate) wait: Option<Duration>,
    graph: Option<Graph>,
    pub(crate) call: CallOptions,
}

impl ChangesOptions {
    pub fn new() -> Self {
        Self::default()
    }
    /// List the commits after this one. The server starts after the head by default. The
    /// `next` member of a page is the value that continues the feed.
    pub fn after(mut self, at: impl Into<At>) -> Self {
        self.after = Some(at.into());
        self
    }
    /// The most commits listed.
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }
    /// Hold the request open until a commit arrives or this time passes, which the server
    /// caps at 60 seconds. A client deadline must be longer than the wait.
    pub fn wait(mut self, wait: Duration) -> Self {
        self.wait = Some(wait);
        self
    }
    /// List only the commits that touch this graph, each with its changes there. The
    /// union graph is not a graph of the feed.
    pub fn graph(mut self, graph: impl Into<Graph>) -> Self {
        self.graph = Some(graph.into());
        self
    }

    pub(crate) fn apply(&self, request: &mut Req) -> Result<()> {
        if let Some(after) = &self.after {
            request.param("after", after.to_string());
        }
        if let Some(limit) = self.limit {
            request.param("limit", limit.to_string());
        }
        if let Some(wait) = self.wait {
            request.param("wait", wait.as_secs_f64().to_string());
        }
        match &self.graph {
            None => {}
            Some(Graph::Default) => {
                request.param("graph", "default");
            }
            Some(Graph::Named(name)) => {
                request.param("graph", name.as_str());
            }
            Some(Graph::Union) => {
                return Err(Error::config("a change feed has no union graph"));
            }
        }
        Ok(())
    }
}
call_options!(ChangesOptions);

/// Selectors and controls of a merge preview.
#[derive(Clone, Debug, Default)]
pub struct MergePreviewOptions {
    target: Option<String>,
    conflicts: Option<String>,
    on_conflict: Option<String>,
    squash: Option<bool>,
    exempt: Vec<String>,
    limit: Option<u32>,
    entailments: Option<bool>,
    call: CallOptions,
}

impl MergePreviewOptions {
    pub fn new() -> Self {
        Self::default()
    }
    /// The branch to merge into, `main` by default.
    pub fn target(mut self, branch: impl Into<String>) -> Self {
        self.target = Some(branch.into());
        self
    }
    /// What counts as one value: `cell`, `subject` or `quad`.
    pub fn conflicts(mut self, unit: impl Into<String>) -> Self {
        self.conflicts = Some(unit.into());
        self
    }
    /// The rule for conflicts: `fail`, `ours`, `theirs` or `union`.
    pub fn on_conflict(mut self, rule: impl Into<String>) -> Self {
        self.on_conflict = Some(rule.into());
        self
    }
    pub fn squash(mut self, squash: bool) -> Self {
        self.squash = Some(squash);
        self
    }
    /// Add a predicate IRI that never conflicts in this merge.
    pub fn exempt(mut self, predicate: impl Into<String>) -> Self {
        self.exempt.push(predicate.into());
        self
    }
    /// The most conflict cells listed.
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }
    /// Include the reasoning changes of the merged candidate, with the recorded program.
    pub fn entailments(mut self, include: bool) -> Self {
        self.entailments = Some(include);
        self
    }
}
call_options!(MergePreviewOptions);

/// Selectors and controls of a cherry-pick or revert preview.
#[derive(Clone, Debug, Default)]
pub struct PickPreviewOptions {
    conflicts: Option<String>,
    on_conflict: Option<String>,
    limit: Option<u32>,
    call: CallOptions,
}

impl PickPreviewOptions {
    pub fn new() -> Self {
        Self::default()
    }
    /// What counts as one value: `cell`, `subject` or `quad`.
    pub fn conflicts(mut self, unit: impl Into<String>) -> Self {
        self.conflicts = Some(unit.into());
        self
    }
    /// The rule for conflicts: `fail`, `ours`, `theirs` or `union`.
    pub fn on_conflict(mut self, rule: impl Into<String>) -> Self {
        self.on_conflict = Some(rule.into());
        self
    }
    /// The most conflict cells listed.
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    fn body(&self) -> PickRequest {
        PickRequest {
            dry_run: Some(true),
            conflicts: self.conflicts.clone(),
            on_conflict: self.on_conflict.clone(),
            limit: self.limit.map(i128::from),
            ..Default::default()
        }
    }
}
call_options!(PickPreviewOptions);

/// A write preview answers another document than a merge does, so the typed merges refuse
/// one before they send it.
fn refuse_dry_run(dry_run: Option<bool>) -> Result<()> {
    if dry_run == Some(true) {
        return Err(Error::config(
            "dryRun is not available on a typed merge. Use the preview methods or call_json",
        ));
    }
    Ok(())
}

const RESPOND_ASYNC: &str = "respond-async";

impl Dataset {
    /// One page of the change feed (`GET /api/v1/datasets/{ds}/change-feed`): the commits after a given one,
    /// each with its net quads.
    pub async fn changes(&self, options: &ChangesOptions) -> Result<ChangeFeed> {
        let mut request = self.admin(&routes::CHANGES, &[], &options.call)?;
        options.apply(&mut request)?;
        self.admin_send(request).await
    }

    /// Start copying this dataset to a new one (`POST /api/v1/datasets/{ds}/clone`). The task's
    /// `detail` describes the clone.
    pub async fn clone_dataset(&self, body: &CloneRequest, options: &AdminOptions) -> Result<Task> {
        let mut request = self.admin(&routes::CLONE_DATASET, &[], &options.call)?;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }

    /// Rename, protect or annotate a branch. Omitted members keep their values. Setting a
    /// member to JSON null, such as to remove the note, goes through `extra`.
    pub async fn update_branch(
        &self,
        name: &str,
        body: &BranchPatch,
        options: &AdminOptions,
    ) -> Result<Branch> {
        let mut request = self.admin(&routes::UPDATE_BRANCH, &[("name", name)], &options.call)?;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }

    /// Set the predicates that never conflict in a merge of this dataset.
    pub async fn update_branch_settings(
        &self,
        body: &BranchSettings,
        options: &AdminOptions,
    ) -> Result<BranchSettings> {
        let mut request = self.admin(&routes::UPDATE_BRANCH_SETTINGS, &[], &options.call)?;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }

    /// What merging the branch `source` would do (`POST /api/v1/datasets/{ds}/merge`), without writing.
    /// A candidate report sets `preview_outcome` and includes the write assessment
    /// in `extra`, including `storage` and any `validation`. Its candidate commit and
    /// sampled changes are `previewCommit` and `previewChanges` to keep them separate
    /// from the merge's own commit and counts.
    pub async fn preview_merge(
        &self,
        source: &str,
        options: &MergePreviewOptions,
    ) -> Result<MergeResult> {
        let request = self.admin(&routes::MERGE, &[], &options.call)?;
        let mut body = MergeRequest::new(source);
        body.dry_run = Some(true);
        body.target = options.target.clone();
        body.conflicts = options.conflicts.clone();
        body.on_conflict = options.on_conflict.clone();
        body.squash = options.squash;
        body.exempt = (!options.exempt.is_empty()).then(|| options.exempt.clone());
        body.limit = options.limit.map(i128::from);
        body.entailments = options.entailments;
        self.merge_preview(request, &body).await
    }

    pub(crate) async fn merge_preview(
        &self,
        mut request: Req,
        body: &impl serde::Serialize,
    ) -> Result<MergeResult> {
        // Up-to-date targets and unresolved conflicts return the merge fields directly.
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Preview {
            Report {
                merge: MergeResult,
                outcome: Option<String>,
                entailments: Option<Box<EntailmentDiff>>,
                #[serde(rename = "entailmentsUnavailable")]
                unavailable: Option<String>,
                #[serde(flatten)]
                fields: serde_json::Map<String, serde_json::Value>,
            },
            Direct(MergeResult),
        }
        request.body(json_body(body)?);
        request.safe = true;
        match self.admin_send(request).await? {
            Preview::Direct(merge) => Ok(merge),
            Preview::Report {
                mut merge,
                outcome,
                entailments,
                unavailable,
                mut fields,
            } => {
                if let Some(outcome) = outcome {
                    merge.preview_outcome = Some(outcome);
                }
                if entailments.is_some() || unavailable.is_some() {
                    merge.entailments = entailments.map(|diff| *diff);
                    merge.entailments_unavailable = unavailable;
                }
                for (key, alias) in [("commit", "previewCommit"), ("changes", "previewChanges")] {
                    if let Some(value) = fields.remove(key) {
                        merge.extra.insert(alias.into(), value);
                    }
                }
                merge.extra.extend(fields);
                Ok(merge)
            }
        }
    }

    fn write_merge(&self, body: &MergeRequest, options: &AdminOptions) -> Result<Req> {
        refuse_dry_run(body.dry_run)?;
        let mut request = self.admin(&routes::MERGE, &[], &options.call)?;
        request.body(json_body(body)?);
        Ok(request)
    }

    /// Merge one branch into another and wait for the result. Conflicts are a `409` whose
    /// cells [`ConflictReport::from_error`] reads.
    pub async fn merge(&self, body: &MergeRequest, options: &AdminOptions) -> Result<MergeResult> {
        let request = self.write_merge(body, options)?;
        self.admin_send(request).await
    }

    /// Start a merge as a cancellable task, whose `detail` is the result.
    pub async fn merge_async(&self, body: &MergeRequest, options: &AdminOptions) -> Result<Task> {
        let mut request = self.write_merge(body, options)?;
        request.header("Prefer", RESPOND_ASYNC);
        self.admin_send(request).await
    }

    /// What applying `commit` of the branch `source` to `branch` would do.
    /// The target defaults to the handle's branch, or `main` for an unqualified handle.
    pub async fn preview_cherry_pick(
        &self,
        source: &str,
        commit: &str,
        branch: Option<&str>,
        options: &PickPreviewOptions,
    ) -> Result<MergeResult> {
        let mut request = self.admin(&routes::CHERRY_PICK, &[], &options.call)?;
        request.param("source", source);
        select_commit(&mut request, commit, branch)?;
        self.merge_preview(request, &options.body()).await
    }

    fn pick_request(
        &self,
        op: &'static Op,
        commit: &str,
        branch: Option<&str>,
        body: &PickRequest,
        options: &AdminOptions,
    ) -> Result<Req> {
        refuse_dry_run(body.dry_run)?;
        let mut request = self.admin(op, &[], &options.call)?;
        select_commit(&mut request, commit, branch)?;
        request.body(json_body(body)?);
        Ok(request)
    }

    /// Apply one commit of the branch `source` to `branch`.
    /// The target defaults to the handle's branch, or `main` for an unqualified handle.
    pub async fn cherry_pick(
        &self,
        source: &str,
        commit: &str,
        branch: Option<&str>,
        body: &PickRequest,
        options: &AdminOptions,
    ) -> Result<MergeResult> {
        let mut request = self.pick_request(&routes::CHERRY_PICK, commit, branch, body, options)?;
        request.param("source", source);
        self.admin_send(request).await
    }

    /// Start a cherry-pick as a cancellable task, whose `detail` is the result.
    pub async fn cherry_pick_async(
        &self,
        source: &str,
        commit: &str,
        branch: Option<&str>,
        body: &PickRequest,
        options: &AdminOptions,
    ) -> Result<Task> {
        let mut request = self.pick_request(&routes::CHERRY_PICK, commit, branch, body, options)?;
        request.param("source", source);
        request.header("Prefer", RESPOND_ASYNC);
        self.admin_send(request).await
    }

    /// What reverting `commit` on `branch` would do.
    pub async fn preview_revert(
        &self,
        commit: &str,
        branch: Option<&str>,
        options: &PickPreviewOptions,
    ) -> Result<MergeResult> {
        let mut request = self.admin(&routes::REVERT, &[], &options.call)?;
        select_commit(&mut request, commit, branch)?;
        self.merge_preview(request, &options.body()).await
    }

    /// Undo one commit with a new commit on `branch`.
    /// The target defaults to the handle's branch, or `main` for an unqualified handle.
    pub async fn revert(
        &self,
        commit: &str,
        branch: Option<&str>,
        body: &PickRequest,
        options: &AdminOptions,
    ) -> Result<MergeResult> {
        let request = self.pick_request(&routes::REVERT, commit, branch, body, options)?;
        self.admin_send(request).await
    }

    /// Start a revert as a cancellable task, whose `detail` is the result.
    pub async fn revert_async(
        &self,
        commit: &str,
        branch: Option<&str>,
        body: &PickRequest,
        options: &AdminOptions,
    ) -> Result<Task> {
        let mut request = self.pick_request(&routes::REVERT, commit, branch, body, options)?;
        request.header("Prefer", RESPOND_ASYNC);
        self.admin_send(request).await
    }
}

fn select_commit(request: &mut Req, commit: &str, branch: Option<&str>) -> Result<()> {
    request.param("commit", commit);
    if let Some(branch) = branch {
        request.select_branch(branch)?;
    }
    Ok(())
}

impl ConflictReport {
    /// The conflicts of a refused merge, cherry-pick or revert, when `error` is one.
    pub fn from_error(error: &Error) -> Option<Self> {
        let Error::Status(status) = error else {
            return None;
        };
        if status.status != 409 || status.code.as_deref() != Some("merge-conflict") {
            return None;
        }
        serde_json::from_value(status.body.clone()).ok()
    }
}
