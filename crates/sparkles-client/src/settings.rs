//! Typed dataset settings, quotas, compaction policies and the segment tier's status.

use crate::admin_types::{
    CompactionPolicy, CompactionStatus, DatasetQuota, DatasetSettings, QuotaRequest, SettingsKind,
    TieringStatus,
};
use crate::client::{CallOptions, Req, call_options};
use crate::error::{Error, Result};
use crate::operations::json_body;
use crate::routes::Op;
use crate::{AdminOptions, Dataset, routes};
use serde_json::Value;

// Only these variants return SettingsKind and support resetting a single field.
pub(crate) const LAYERED_KINDS: &[&str] = &[
    "assistant",
    "backup",
    "evidence",
    "forms",
    "gate",
    "graphrag",
    "index",
    "ingest",
    "memory",
    "paths",
    "prefixes",
    "temporal",
];

/// Selectors and controls of the operations on one kind of settings.
#[derive(Clone, Debug, Default)]
pub struct SettingsOptions {
    branch: Option<String>,
    if_match: Option<String>,
    call: CallOptions,
}

impl SettingsOptions {
    pub fn new() -> Self {
        Self::default()
    }
    /// The branch whose generation supplies the inherited codec of the `index` kind.
    pub fn branch(mut self, branch: impl Into<String>) -> Self {
        self.branch = Some(branch.into());
        self
    }
    /// Write only while the settings still have this entity tag, the `etag` member of
    /// [`SettingsKind`]. Reads ignore it.
    pub fn if_match(mut self, etag: impl Into<String>) -> Self {
        self.if_match = Some(etag.into());
        self
    }
}
call_options!(SettingsOptions);

impl Dataset {
    /// Every kind of settings of the dataset (`GET /api/v1/datasets/{ds}/settings`).
    pub async fn settings(&self, options: &AdminOptions) -> Result<DatasetSettings> {
        self.admin_call(&routes::DATASET_SETTINGS, &[], &options.call)
            .await
    }

    fn settings_request(
        &self,
        op: &'static Op,
        kind: &str,
        options: &SettingsOptions,
    ) -> Result<Req> {
        if !LAYERED_KINDS.contains(&kind) {
            return Err(Error::config(format!(
                "{kind:?} is not a layered settings kind"
            )));
        }
        let mut request = self.admin(op, &[("kind", kind)], &options.call)?;
        if let Some(branch) = &options.branch {
            request.param("branch", branch.clone());
        }
        if let (Some(etag), false) = (&options.if_match, request.safe) {
            request.header("If-Match", etag.clone());
        }
        Ok(request)
    }

    /// One layered kind, such as `prefixes` or `index`, with its effective values and
    /// where each comes from. The generic settings methods refuse other kinds
    /// before dispatch. Use the dedicated methods for quotas and validation.
    pub async fn settings_kind(
        &self,
        kind: &str,
        options: &SettingsOptions,
    ) -> Result<SettingsKind> {
        let request = self.settings_request(&routes::GET_SETTINGS, kind, options)?;
        self.admin_send(request).await
    }

    /// Make the effective settings of one kind equal to the document. Members it leaves
    /// out take the built-in defaults.
    pub async fn put_settings(
        &self,
        kind: &str,
        document: &Value,
        options: &SettingsOptions,
    ) -> Result<SettingsKind> {
        let mut request = self.settings_request(&routes::PUT_SETTINGS, kind, options)?;
        request.body(json_body(document)?);
        self.admin_send(request).await
    }

    /// Merge the document into the runtime layer of one kind (RFC 7396). A null member
    /// falls back to the declared value or the default.
    pub async fn patch_settings(
        &self,
        kind: &str,
        document: &Value,
        options: &SettingsOptions,
    ) -> Result<SettingsKind> {
        let mut request = self.settings_request(&routes::PATCH_SETTINGS, kind, options)?;
        request.body(json_body(document)?);
        self.admin_send(request).await
    }

    /// Clear the runtime value of one field of a kind, or of the whole kind when `field`
    /// is `None`.
    pub async fn reset_settings(
        &self,
        kind: &str,
        field: Option<&str>,
        options: &SettingsOptions,
    ) -> Result<SettingsKind> {
        let mut request = self.settings_request(&routes::RESET_SETTINGS, kind, options)?;
        if let Some(field) = field {
            request.param("field", field);
        }
        self.admin_send(request).await
    }

    /// The dataset's storage quota and use (`GET /api/v1/datasets/{ds}/settings/quota`).
    pub async fn quota(&self, options: &AdminOptions) -> Result<DatasetQuota> {
        self.admin_call(&routes::GET_SETTINGS, &[("kind", "quota")], &options.call)
            .await
    }

    /// Set the dataset's own quota. Zero means unlimited.
    pub async fn set_quota(
        &self,
        body: &QuotaRequest,
        options: &AdminOptions,
    ) -> Result<DatasetQuota> {
        let mut request = self.admin(&routes::PUT_SETTINGS, &[("kind", "quota")], &options.call)?;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }

    /// Return the dataset to the server's default quota.
    pub async fn clear_quota(&self, options: &AdminOptions) -> Result<DatasetQuota> {
        self.admin_call(&routes::RESET_SETTINGS, &[("kind", "quota")], &options.call)
            .await
    }

    /// The automatic compaction policy and its state (`GET /api/v1/datasets/{ds}/settings/compaction`).
    pub async fn compaction(&self, options: &AdminOptions) -> Result<CompactionStatus> {
        self.admin_call(
            &routes::GET_SETTINGS,
            &[("kind", "compaction")],
            &options.call,
        )
        .await
    }

    /// Set the dataset's own compaction policy. Omitted members follow the server's.
    pub async fn set_compaction(
        &self,
        body: &CompactionPolicy,
        options: &AdminOptions,
    ) -> Result<CompactionStatus> {
        let mut request = self.admin(
            &routes::PUT_SETTINGS,
            &[("kind", "compaction")],
            &options.call,
        )?;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }

    /// Return the dataset to the server's compaction policy.
    pub async fn clear_compaction(&self, options: &AdminOptions) -> Result<CompactionStatus> {
        self.admin_call(
            &routes::RESET_SETTINGS,
            &[("kind", "compaction")],
            &options.call,
        )
        .await
    }

    /// The transfers of the dataset's index to the segment tier (`GET /api/v1/datasets/{ds}/tiering`).
    pub async fn tiering(&self, options: &AdminOptions) -> Result<TieringStatus> {
        self.admin_call(&routes::GET_TIERING, &[], &options.call)
            .await
    }
}
