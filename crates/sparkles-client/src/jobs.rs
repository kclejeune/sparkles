//! Typed durable jobs: runs and their worker leases, publications, outbox deliveries,
//! recurring schedules and the recovery of a restored dataset.
//!
//! ```no_run
//! use sparkles_client::jobs::{JobClaim, JobPublish, JobRenew, JobSubmission};
//! use sparkles_client::{AdminOptions, Client};
//!
//! # async fn run() -> sparkles_client::Result<()> {
//! let ds = Client::new("http://localhost:3030")?.dataset("books");
//! let options = AdminOptions::new();
//! ds.submit_job(&JobSubmission::new("import", "import-2026-10"), &options).await?;
//!
//! // a worker
//! if let Some(job) = ds.claim_job(&JobClaim::default(), &options).await? {
//!     ds.renew_job(&job.run, &job.token, &JobRenew::default(), &options).await?;
//!     let mut result = JobPublish::new("3f0c5c1e-7c55-4a39-9f0e-0c4f1b9f2a10");
//!     result.insert.push("<urn:a> <urn:p> \"1\" <urn:g> .".into());
//!     ds.publish_job(&job.run, &job.token, &result, &options).await?;
//! }
//! # Ok(()) }
//! ```

use crate::client::{CallOptions, Req, call_options};
use crate::error::Result;
use crate::operations::json_body;
use crate::routes::Op;
use crate::{AdminOptions, Dataset, routes};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fmt;

/// A commit that a run reads, pinned by a source hold until the run ends.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobInput {
    /// The branch by id.
    pub branch_id: String,
    pub seq: u64,
}

/// A run to submit.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobSubmission {
    /// A registered definition's name.
    pub definition: String,
    /// The same key with the same request returns the existing run. It is scoped to the
    /// dataset, the branch, the caller and the definition's revision.
    pub idempotency_key: String,
    /// The typed payload the worker receives with its claim. It must hold no secret.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<Map<String, Value>>,
    /// The source checkpoint the run starts from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<JobInput>,
    /// Refuse the run when the definition has another revision.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<String>,
    /// For an analysis, the run that must still be its newest requested one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_predecessor: Option<String>,
    /// Accepted by the server but not recorded, since a submission makes no commit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl JobSubmission {
    pub fn new(definition: impl Into<String>, idempotency_key: impl Into<String>) -> Self {
        Self {
            definition: definition.into(),
            idempotency_key: idempotency_key.into(),
            payload: None,
            checkpoint: None,
            inputs: Vec::new(),
            expected_revision: None,
            expected_predecessor: None,
            message: None,
        }
    }
}

/// The durable receipt of a submission or a retry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobSubmitted {
    /// The run's id.
    pub run: String,
    /// `queued`, `leased`, `retry-wait`, `paused`, `succeeded`, `failed` or `cancelled`.
    pub state: String,
    pub version: u64,
    /// The head that the submission's ledger record follows. A submission makes no commit.
    pub commit: u64,
    /// Whether the key was known with the same request.
    pub replayed: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A page of visible runs, newest first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRuns {
    pub runs: Vec<JobRun>,
    /// Pass it to [`JobsOptions::cursor`] for the next page. The last page omits it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<u64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The redacted state of a run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRun {
    pub id: String,
    /// `queued`, `leased`, `retry-wait`, `paused`, `succeeded`, `failed` or `cancelled`.
    pub state: String,
    pub definition: String,
    /// The definition revision the run was accepted under.
    pub revision: String,
    pub kind: String,
    pub kind_version: u64,
    /// Raised by every transition, for the `expected_version` of a worker's requests.
    pub version: u64,
    /// The lease generation.
    pub generation: u64,
    pub attempts: u64,
    /// The submission operation, derived from the scope of the idempotency key.
    pub operation: String,
    /// The submitter's principal IRI.
    pub principal: String,
    pub payload_digest: String,
    pub submitted_commit: u64,
    /// Milliseconds since the epoch in UTC.
    pub submitted_ms: u64,
    pub inputs: Vec<JobInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<JobAttempt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publication: Option<JobPublication>,
    /// When a `retry-wait` run may be claimed again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_eligible_ms: Option<u64>,
    /// Why the run failed or was cancelled, redacted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The ended run that this one retries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_of: Option<String>,
    /// The private manifest of an analysis, for its defining administrator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis: Option<Map<String, Value>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl JobRun {
    /// Whether the run has ended, successfully or not.
    pub fn is_finished(&self) -> bool {
        matches!(self.state.as_str(), "succeeded" | "failed" | "cancelled")
    }
}

/// An attempt of a run. It never carries the lease token.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobAttempt {
    pub id: String,
    pub number: u64,
    /// `active`, `published`, `failed`, `interrupted`, `expired` or `cancelled`.
    pub state: String,
    pub generation: u64,
    /// The worker's principal IRI.
    pub worker: String,
    /// The boot epoch of the process that granted the lease.
    pub epoch: String,
    /// Milliseconds since the epoch in UTC.
    pub claimed_ms: u64,
    /// Milliseconds since the epoch in UTC.
    pub lease_expires_ms: u64,
    /// The worker's redacted diagnostic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A committed publication.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobPublication {
    /// The publication operation id.
    pub id: String,
    /// The attempt that published.
    pub attempt: String,
    /// The commit the publication made, or the head it followed when it made none.
    pub commit: u64,
    /// Whether the publication made a commit. One whose result changed no quad makes none.
    pub committed: bool,
    pub inserted: u64,
    pub deleted: u64,
    /// The digest of the published result.
    pub digest: String,
    /// Milliseconds since the epoch in UTC.
    pub published_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Which runs a worker asks for. The default claims any permitted definition.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobClaim {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub definitions: Vec<String>,
}

/// The bearer token of a worker's lease, which the server returns once. Its debug form
/// is redacted.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LeaseToken(String);

impl LeaseToken {
    /// A token that a worker kept from an earlier claim.
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }
    /// The secret itself.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for LeaseToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LeaseToken([redacted])")
    }
}

/// A claimed run and its lease.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobClaimed {
    /// The run's id.
    pub run: String,
    /// The attempt's id.
    pub attempt: String,
    pub number: u64,
    pub definition: String,
    pub kind: String,
    pub kind_version: u64,
    pub version: u64,
    pub generation: u64,
    pub token: LeaseToken,
    /// Milliseconds since the epoch in UTC.
    pub lease_expires_ms: u64,
    /// The graphs the publication may change.
    pub graphs: Vec<String>,
    pub inputs: Vec<JobInput>,
    /// The submitted payload, which can be any JSON value. It is `null` when the
    /// submission had none.
    pub payload: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A lease renewal. The default extends the lease by its own length.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRenew {
    /// The extension in milliseconds, at most the definition's largest.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extend_ms: Option<u64>,
    /// Refuse the renewal with `412` when the run is at another version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
}

/// A renewed lease.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRenewed {
    pub run: String,
    pub version: u64,
    /// Milliseconds since the epoch in UTC.
    pub lease_expires_ms: u64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The result of a run's attempt.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobPublish {
    /// The publication's UUID, which the worker chooses and keeps across retries. The
    /// server answers a repeated one with the original receipt.
    pub operation: String,
    /// N-Quads lines, one quad each, in the definition's graphs.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub insert: Vec<String>,
    /// N-Quads lines, one quad each, in the definition's graphs.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub delete: Vec<String>,
    /// The source checkpoint that becomes visible with the quads.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<String>,
    /// The events that commit to the outbox with the quads.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deliveries: Vec<JobEvent>,
    /// The commit message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Refuse the publication with `412` when the run is at another version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
}

impl JobPublish {
    /// A publication without changes yet.
    pub fn new(operation: impl Into<String>) -> Self {
        Self {
            operation: operation.into(),
            insert: Vec::new(),
            delete: Vec::new(),
            checkpoint: None,
            deliveries: Vec::new(),
            message: None,
            expected_version: None,
        }
    }
}

/// An event for a registered destination.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobEvent {
    pub destination: String,
    pub event_type: String,
    pub schema_version: u64,
    pub payload: Value,
    /// Events of one stream are delivered in order.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
}

/// The receipt of a publication.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobPublished {
    pub run: String,
    /// The publication operation id.
    pub publication: String,
    /// The commit the publication made, or the head it followed when it made none.
    pub commit: u64,
    /// Whether the publication made a commit.
    pub committed: bool,
    pub inserted: u64,
    pub deleted: u64,
    /// Whether this is the receipt of an operation that completed before.
    pub replayed: bool,
    pub version: u64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A failure of an attempt. The default ends the run.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobFailure {
    /// Whether another attempt may succeed.
    pub transient: bool,
    /// The least delay before the next attempt, in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
    /// A diagnostic without secrets, which the server cuts to 512 characters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Refuse the report with `412` when the run is at another version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
}

/// An outbox delivery without its payload.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobDelivery {
    /// The stable event id.
    pub id: String,
    /// The publishing run.
    pub run: String,
    pub commit: u64,
    pub destination: String,
    pub event_type: String,
    pub schema_version: u64,
    pub payload_digest: String,
    /// `pending`, `leased`, `retry-wait`, `paused`, `delivered`, `dead-letter` or
    /// `discarded`.
    pub state: String,
    pub attempts: u64,
    pub created_ms: u64,
    pub next_eligible_ms: u64,
    /// Whether an earlier send may have reached the destination.
    pub possible_duplicate: bool,
    pub stream: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// When a recurring job runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum JobSchedule {
    Interval {
        /// From one second to 31 days.
        #[serde(rename = "everyMs")]
        every_ms: u64,
    },
    Cron {
        /// A cron expression in UTC.
        expression: String,
    },
    /// A schedule that this client does not know, as the server sent it.
    #[serde(untagged)]
    Other(Value),
}

/// The recurring invocation of a registered job definition.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecurringJobDefinition {
    /// The registered job definition.
    pub definition: String,
    /// The principal that submits the runs.
    pub principal: String,
    pub schedule: JobSchedule,
    /// `skip` or `allow`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlap: Option<String>,
    /// The most missed occurrences that are submitted late, from 1 to 32.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catch_up: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl RecurringJobDefinition {
    pub fn new(
        definition: impl Into<String>,
        principal: impl Into<String>,
        schedule: JobSchedule,
    ) -> Self {
        Self {
            definition: definition.into(),
            principal: principal.into(),
            schedule,
            overlap: None,
            catch_up: None,
            payload: None,
            extra: Map::new(),
        }
    }
}

/// A recurring job and its cursor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecurringJob {
    pub name: String,
    pub definition: RecurringJobDefinition,
    /// The schedule's revision.
    pub revision: String,
    pub paused: bool,
    /// The next occurrence, in milliseconds since the epoch.
    pub next_ms: u64,
    /// The occurrences that were not submitted.
    pub skipped: u64,
    pub skipped_is_lower_bound: bool,
    pub updated_by: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The answer of the recovery route.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRecovery {
    /// Absent for a dataset that no backup with jobs was restored to.
    pub recovery: Option<JobRecoveryStatus>,
    /// The runs that the request resumed.
    pub resumed: Vec<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The recovery of a restored dataset's jobs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRecoveryStatus {
    pub id: String,
    /// `pausing` or `awaiting-decision`.
    pub phase: String,
    /// The dataset the restored backup was taken of.
    pub source_dataset: String,
    pub capture_commit: u64,
    pub capture_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_label: Option<String>,
    pub started_ms: u64,
    /// The restored runs that are still paused.
    pub paused: u64,
    pub resumed: u64,
    pub cancelled: u64,
    /// Whether no paused run is left.
    pub ended: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Filters and controls of a page of runs.
#[derive(Clone, Debug, Default)]
pub struct JobsOptions {
    state: Option<String>,
    definition: Option<String>,
    limit: Option<u32>,
    cursor: Option<u64>,
    call: CallOptions,
}

impl JobsOptions {
    pub fn new() -> Self {
        Self::default()
    }
    /// Only the runs in this state, such as `queued`.
    pub fn state(mut self, state: impl Into<String>) -> Self {
        self.state = Some(state.into());
        self
    }
    /// Only the runs of this definition.
    pub fn definition(mut self, name: impl Into<String>) -> Self {
        self.definition = Some(name.into());
        self
    }
    /// The most runs listed, 100 by default and at most 1000.
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }
    /// Continue after a page with its [`JobRuns::next_cursor`] and the same filters.
    pub fn cursor(mut self, cursor: u64) -> Self {
        self.cursor = Some(cursor);
        self
    }
}
call_options!(JobsOptions);

/// Selectors and controls of a page of outbox deliveries.
#[derive(Clone, Debug, Default)]
pub struct JobDeliveriesOptions {
    after: Option<String>,
    limit: Option<u32>,
    call: CallOptions,
}

impl JobDeliveriesOptions {
    pub fn new() -> Self {
        Self::default()
    }
    /// Continue after this event id, the last one of the previous page.
    pub fn after(mut self, id: impl Into<String>) -> Self {
        self.after = Some(id.into());
        self
    }
    /// The page size, 100 by default and at most 256.
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }
}
call_options!(JobDeliveriesOptions);

#[derive(Serialize)]
struct Retry<'a> {
    #[serde(rename = "idempotencyKey")]
    idempotency_key: &'a str,
}

#[derive(Serialize)]
struct Recover<'a> {
    resume: &'a [String],
}

#[derive(Serialize)]
struct Discard {
    discard: bool,
}

#[derive(Serialize)]
struct Paused {
    paused: bool,
}

#[derive(Serialize)]
struct Recurring<'a> {
    definition: &'a RecurringJobDefinition,
}

impl Dataset {
    fn job_request(
        &self,
        op: &'static Op,
        path: &[(&str, &str)],
        body: &impl Serialize,
        options: &AdminOptions,
    ) -> Result<Req> {
        let mut request = self.admin(op, path, &options.call)?;
        request.body(json_body(body)?);
        Ok(request)
    }

    /// A worker's request under its lease.
    fn lease_request(
        &self,
        op: &'static Op,
        run: &str,
        token: &LeaseToken,
        body: &impl Serialize,
        options: &AdminOptions,
    ) -> Result<Req> {
        let mut request = self.job_request(op, &[("id", run)], body, options)?;
        request.header("Sparkles-Job-Lease", token.as_str());
        Ok(request)
    }

    /// Submit a run (`POST /api/v1/datasets/{ds}/jobs`). The receipt returns once the run
    /// is durable. Repeating a submission with its idempotency key is safe.
    pub async fn submit_job(
        &self,
        body: &JobSubmission,
        options: &AdminOptions,
    ) -> Result<JobSubmitted> {
        let request = self.job_request(&routes::SUBMIT_JOB, &[], body, options)?;
        self.admin_send(request).await
    }

    /// A page of the runs the caller may see (`GET /api/v1/datasets/{ds}/jobs`).
    pub async fn jobs(&self, options: &JobsOptions) -> Result<JobRuns> {
        let mut request = self.admin(&routes::LIST_JOBS, &[], &options.call)?;
        if let Some(state) = &options.state {
            request.param("state", state.clone());
        }
        if let Some(definition) = &options.definition {
            request.param("definition", definition.clone());
        }
        if let Some(limit) = options.limit {
            request.param("limit", limit.to_string());
        }
        if let Some(cursor) = options.cursor {
            request.param("cursor", cursor.to_string());
        }
        self.admin_send(request).await
    }

    /// One run by its id. A run that the caller may not see is a `404`.
    pub async fn job(&self, run: &str, options: &AdminOptions) -> Result<JobRun> {
        self.admin_call(&routes::GET_JOB, &[("id", run)], &options.call)
            .await
    }

    /// Lease the first eligible run, or `None` when there is none.
    pub async fn claim_job(
        &self,
        body: &JobClaim,
        options: &AdminOptions,
    ) -> Result<Option<JobClaimed>> {
        let request = self.job_request(&routes::CLAIM_JOB, &[], body, options)?;
        self.admin_send(request).await
    }

    /// Extend a lease.
    pub async fn renew_job(
        &self,
        run: &str,
        token: &LeaseToken,
        body: &JobRenew,
        options: &AdminOptions,
    ) -> Result<JobRenewed> {
        let request = self.lease_request(&routes::RENEW_JOB, run, token, body, options)?;
        self.admin_send(request).await
    }

    /// Commit a run's quads, checkpoint and events in one commit and complete the run.
    /// After an unknown outcome, send the same body again. The server then answers with
    /// the original receipt.
    pub async fn publish_job(
        &self,
        run: &str,
        token: &LeaseToken,
        body: &JobPublish,
        options: &AdminOptions,
    ) -> Result<JobPublished> {
        let request = self.lease_request(&routes::PUBLISH_JOB, run, token, body, options)?;
        self.admin_send(request).await
    }

    /// Report that an attempt failed.
    pub async fn fail_job(
        &self,
        run: &str,
        token: &LeaseToken,
        body: &JobFailure,
        options: &AdminOptions,
    ) -> Result<JobRun> {
        let request = self.lease_request(&routes::FAIL_JOB, run, token, body, options)?;
        self.admin_send(request).await
    }

    /// End a run and invalidate its lease. Work that is already committed stays.
    pub async fn cancel_job(&self, run: &str, options: &AdminOptions) -> Result<JobRun> {
        self.admin_call(&routes::CANCEL_JOB, &[("id", run)], &options.call)
            .await
    }

    /// Start a new run from a failed or cancelled one under a new idempotency key.
    pub async fn retry_job(
        &self,
        run: &str,
        idempotency_key: &str,
        options: &AdminOptions,
    ) -> Result<JobSubmitted> {
        let body = Retry { idempotency_key };
        let request = self.job_request(&routes::RETRY_JOB, &[("id", run)], &body, options)?;
        self.admin_send(request).await
    }

    /// Resume the listed runs that the recovery of a restored dataset paused, at most 256.
    /// An empty list only reports the recovery.
    pub async fn recover_jobs(
        &self,
        resume: &[String],
        options: &AdminOptions,
    ) -> Result<JobRecovery> {
        let request = self.job_request(&routes::RECOVER_JOBS, &[], &Recover { resume }, options)?;
        self.admin_send(request).await
    }

    /// A page of the outbox deliveries in the order of their ids, without payloads.
    pub async fn job_deliveries(&self, options: &JobDeliveriesOptions) -> Result<Vec<JobDelivery>> {
        let mut request = self.admin(&routes::LIST_JOB_DELIVERIES, &[], &options.call)?;
        if let Some(after) = &options.after {
            request.param("after", after.clone());
        }
        if let Some(limit) = options.limit {
            request.param("limit", limit.to_string());
        }
        self.admin_send(request).await
    }

    /// Resume a paused or dead-lettered delivery under its event id, or discard it, which
    /// releases its stream.
    pub async fn resolve_job_delivery(
        &self,
        id: &str,
        discard: bool,
        options: &AdminOptions,
    ) -> Result<JobDelivery> {
        let request = self.job_request(
            &routes::RESOLVE_JOB_DELIVERY,
            &[("id", id)],
            &Discard { discard },
            options,
        )?;
        self.admin_send(request).await
    }

    /// The dataset's recurring jobs.
    pub async fn recurring_jobs(&self, options: &AdminOptions) -> Result<Vec<RecurringJob>> {
        self.admin_call(&routes::LIST_RECURRING_JOBS, &[], &options.call)
            .await
    }

    /// Create or update a recurring job. An update starts at the next future occurrence.
    pub async fn put_recurring_job(
        &self,
        name: &str,
        definition: &RecurringJobDefinition,
        options: &AdminOptions,
    ) -> Result<RecurringJob> {
        let body = Recurring { definition };
        let request = self.job_request(
            &routes::PUT_RECURRING_JOB,
            &[("name", name)],
            &body,
            options,
        )?;
        self.admin_send(request).await
    }

    /// Pause a recurring job, or resume it at its next future occurrence.
    pub async fn pause_recurring_job(
        &self,
        name: &str,
        paused: bool,
        options: &AdminOptions,
    ) -> Result<RecurringJob> {
        let request = self.job_request(
            &routes::PAUSE_RECURRING_JOB,
            &[("name", name)],
            &Paused { paused },
            options,
        )?;
        self.admin_send(request).await
    }

    /// Stop the future occurrences of a recurring job. Submitted runs continue.
    pub async fn delete_recurring_job(&self, name: &str, options: &AdminOptions) -> Result<()> {
        self.admin_empty(
            &routes::DELETE_RECURRING_JOB,
            &[("name", name)],
            &options.call,
        )
        .await
    }
}
