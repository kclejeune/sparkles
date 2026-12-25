//! Typed change feeds, dataset clones, branch settings, merges, cherry-picks and reverts.

use crate::admin_types::{
    Branch, BranchPatch, BranchSettings, ChangeFeed, CloneRequest, ConflictReport, MergeRequest,
    MergeResult, PickRequest,
};
use crate::client::{CallOptions, Req, call_options};
use crate::error::{Error, Result};
use crate::operations::json_body;
use crate::routes::Op;
use crate::{AdminOptions, At, Dataset, Task, routes};
use std::time::Duration;

/// Selectors and controls of one page of a dataset's change feed.
#[derive(Clone, Debug, Default)]
pub struct ChangesOptions {
    after: Option<At>,
    limit: Option<u32>,
    wait: Option<Duration>,
    call: CallOptions,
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

    fn apply(&self, request: &mut Req) {
        if let Some(unit) = &self.conflicts {
            request.param("conflicts", unit.clone());
        }
        if let Some(rule) = &self.on_conflict {
            request.param("onConflict", rule.clone());
        }
        if let Some(limit) = self.limit {
            request.param("limit", limit.to_string());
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
    /// One page of the change feed (`GET /{ds}/changes`): the commits after a given one,
    /// each with its net quads.
    pub async fn changes(&self, options: &ChangesOptions) -> Result<ChangeFeed> {
        let mut request = self.admin(&routes::CHANGES, &[], &options.call)?;
        if let Some(after) = &options.after {
            request.param("after", after.to_string());
        }
        if let Some(limit) = options.limit {
            request.param("limit", limit.to_string());
        }
        if let Some(wait) = options.wait {
            request.param("wait", wait.as_secs_f64().to_string());
        }
        self.admin_send(request).await
    }

    /// Start copying this dataset to a new one (`POST /$/datasets/{ds}/clone`). The task's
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

    /// What merging the branch `source` would do (`GET /$/merge/{ds}`), without writing.
    pub async fn preview_merge(
        &self,
        source: &str,
        options: &MergePreviewOptions,
    ) -> Result<MergeResult> {
        let mut request = self.admin(&routes::PREVIEW_MERGE, &[], &options.call)?;
        request.param("source", source);
        if let Some(target) = &options.target {
            request.param("target", target.clone());
        }
        if let Some(unit) = &options.conflicts {
            request.param("conflicts", unit.clone());
        }
        if let Some(rule) = &options.on_conflict {
            request.param("onConflict", rule.clone());
        }
        if let Some(squash) = options.squash {
            request.param("squash", squash.to_string());
        }
        for predicate in &options.exempt {
            request.param("exempt", predicate.clone());
        }
        if let Some(limit) = options.limit {
            request.param("limit", limit.to_string());
        }
        if let Some(entailments) = options.entailments {
            request.param("entailments", entailments.to_string());
        }
        self.admin_send(request).await
    }

    fn merge_request(&self, body: &MergeRequest, options: &AdminOptions) -> Result<Req> {
        refuse_dry_run(body.dry_run)?;
        let mut request = self.admin(&routes::MERGE, &[], &options.call)?;
        request.body(json_body(body)?);
        Ok(request)
    }

    /// Merge one branch into another and wait for the result. Conflicts are a `409` whose
    /// cells [`ConflictReport::from_error`] reads.
    pub async fn merge(&self, body: &MergeRequest, options: &AdminOptions) -> Result<MergeResult> {
        let request = self.merge_request(body, options)?;
        self.admin_send(request).await
    }

    /// Start a merge as a cancellable task, whose `detail` is the result.
    pub async fn merge_async(&self, body: &MergeRequest, options: &AdminOptions) -> Result<Task> {
        let mut request = self.merge_request(body, options)?;
        request.header("Prefer", RESPOND_ASYNC);
        self.admin_send(request).await
    }

    /// What applying `commit` of the branch `source` to `branch` would do. The target is
    /// `main` when `branch` is `None`.
    pub async fn preview_cherry_pick(
        &self,
        source: &str,
        commit: &str,
        branch: Option<&str>,
        options: &PickPreviewOptions,
    ) -> Result<MergeResult> {
        let mut request = self.admin(&routes::PREVIEW_CHERRY_PICK, &[], &options.call)?;
        request.param("source", source);
        select_commit(&mut request, commit, branch);
        options.apply(&mut request);
        self.admin_send(request).await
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
        select_commit(&mut request, commit, branch);
        request.body(json_body(body)?);
        Ok(request)
    }

    /// Apply one commit of the branch `source` to `branch`, `main` when it is `None`.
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
        let mut request = self.admin(&routes::PREVIEW_REVERT, &[], &options.call)?;
        select_commit(&mut request, commit, branch);
        options.apply(&mut request);
        self.admin_send(request).await
    }

    /// Undo one commit with a new commit on `branch`, `main` when it is `None`.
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

fn select_commit(request: &mut Req, commit: &str, branch: Option<&str>) {
    request.param("commit", commit);
    if let Some(branch) = branch {
        request.param("branch", branch);
    }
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
