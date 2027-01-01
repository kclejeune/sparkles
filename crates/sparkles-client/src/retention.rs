//! Typed history retention: how long the states and the changes of earlier commits are
//! kept.

use crate::error::Result;
use crate::operations::json_body;
use crate::{AdminOptions, Dataset, routes};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::time::Duration;

/// An age or a size: a number of seconds or bytes, or text with a unit such as `7d` or
/// `10GiB`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Amount {
    Number(u64),
    Text(String),
}

impl From<u64> for Amount {
    fn from(number: u64) -> Self {
        Amount::Number(number)
    }
}

impl From<&str> for Amount {
    fn from(text: &str) -> Self {
        Amount::Text(text.into())
    }
}

/// An age in whole seconds. A fraction of a second is rounded up.
impl From<Duration> for Amount {
    fn from(age: Duration) -> Self {
        let partial = u64::from(age.subsec_nanos() > 0);
        Amount::Number(age.as_secs().saturating_add(partial))
    }
}

/// The states of earlier commits that are kept. Without any limit, no state is kept
/// except those that something else holds, such as a snapshot.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetentionWindow {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_commits: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_age: Option<Amount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<Amount>,
}

/// How long the metadata of earlier commits is listed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogHorizon {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_commits: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_age: Option<Amount>,
}

/// The change log's settings. Omitted members follow the server's defaults.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeLogSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_commits: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_age: Option<Amount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<Amount>,
}

/// A schedule that pins a state as a named snapshot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PinSchedule {
    /// The prefix of the snapshots' names.
    pub prefix: String,
    pub every: Amount,
    /// The snapshots of the schedule that are kept.
    pub keep_last: u32,
}

/// New retention settings.
///
/// The request replaces the whole window, so a limit that `window` leaves out is removed.
/// The other members keep their present settings when they are `None`. To change one
/// limit, start from [`RetentionRequest::from_status`].
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetentionRequest {
    #[serde(flatten)]
    pub window: RetentionWindow,
    /// Replaces the pin schedules. An empty list removes them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedules: Option<Vec<PinSchedule>>,
    /// Replaces the commit catalog's horizon.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog: Option<CatalogHorizon>,
    /// Replaces the change log's settings. The default value restores the server's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_log: Option<ChangeLogSettings>,
}

impl RetentionRequest {
    /// The present window, with everything else unchanged.
    pub fn from_status(status: &RetentionStatus) -> Self {
        Self {
            window: status.retention.clone(),
            ..Self::default()
        }
    }
}

/// The retention settings and the history they keep.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetentionStatus {
    pub dataset: String,
    pub dataset_id: String,
    pub head: u64,
    pub retention: RetentionWindow,
    pub schedules: Vec<PinSchedule>,
    pub catalog: CatalogStatus,
    /// Absent for a dataset without a change log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_log: Option<ChangeLogStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_reconstructable: Option<u64>,
    /// The commits whose states are kept.
    pub reconstructable: Vec<CommitRange>,
    /// The other commits that a read rebuilds from the change log, or `None` when its
    /// index cannot be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconstructable_from_log: Option<Vec<CommitRange>>,
    pub generations: Vec<KeptGeneration>,
    /// The disk use of the kept generations that are not current.
    pub bytes: u64,
    /// The number of named snapshots.
    pub snapshots: u64,
    pub cache: HistoryCache,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// An inclusive range of commits.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommitRange {
    pub from: u64,
    pub to: u64,
}

/// The commit catalog's horizon and its first commit.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogStatus {
    pub first_retained: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_commits: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_age: Option<Amount>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The state of the change log.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeLogStatus {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<u64>,
    pub segments: u64,
    pub bytes: u64,
    pub pending: u64,
    pub max_bytes: u64,
    /// The dataset's own settings.
    pub settings: ChangeLogSettings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// An index generation that is kept.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeptGeneration {
    pub name: String,
    pub base_seq: u64,
    pub end_seq: u64,
    pub bytes: u64,
    pub current: bool,
    /// What keeps it, such as `head`, `retention` or `snapshot:NAME`.
    pub held_by: Vec<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The cache of reconstructed states.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HistoryCache {
    pub entries: u64,
    pub bytes: u64,
    pub hits: u64,
    pub misses: u64,
    pub materializations: u64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Dataset {
    /// The retention settings and the history they keep
    /// (`GET /api/v1/datasets/{ds}/settings/retention`).
    pub async fn retention(&self, options: &AdminOptions) -> Result<RetentionStatus> {
        let kind = [("kind", "retention")];
        self.admin_call(&routes::GET_SETTINGS, &kind, &options.call)
            .await
    }

    /// Replace the retention window, and the other settings that the request names. The
    /// server then drops the history that nothing keeps any more.
    pub async fn set_retention(
        &self,
        body: &RetentionRequest,
        options: &AdminOptions,
    ) -> Result<RetentionStatus> {
        let kind = [("kind", "retention")];
        let mut request = self.admin(&routes::PUT_SETTINGS, &kind, &options.call)?;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }
}
