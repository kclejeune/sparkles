//! Git ref sync configuration, inbound webhooks, and durable job worker (F25 Phase 3).
//!
//! Routes:
//! - `GET  /$/git-sync/{ds}/config` — read the dataset's versioned `git-sync.json` config (admin).
//! - `PUT  /$/git-sync/{ds}/config` — validate and persist `git-sync.json` (`formatVersion: 1`)
//!   and ensure the dataset's `git-import` durable job definition is registered (admin).
//! - `POST /$/git-sync/{ds}/remotes/{remote}/sync` — enqueue an async durable job (`339`) to
//!   import a configured git ref onto `git/<remote>/<ref>` and apply its F09 merge policy (write).
//! - `POST /$/git-sync/{ds}/webhook/{remote}` — inbound webhook authenticated by constant-time
//!   HMAC-SHA256 (`X-Hub-Signature-256` or Standard Webhooks `webhook-signature`), with replay
//!   protection via durable job idempotency keys, enqueueing the import job without blocking.

use crate::auth::{Level, Principal};
use crate::http::{AdminBody, ApiResult, blocking, err, err_code, main_dataset};
use crate::notify::config::SecretRef;
use crate::notify::sign::{hmac_sha256, key_of};
use crate::state::AppState;
use axum::Extension;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use oxrdf::NamedNode;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use sha2::{Digest, Sha256};
use sparkles::branch::{ConflictScope, MAIN, Take, valid_name as valid_branch_name};
use sparkles::git::{
    GitImportOptions, GitMergePolicy, ReadOptions, tracking_branch_name, validate_git_ref,
};
use sparkles::jobs::{
    Caller, Definition, Failure, KIND_GIT_IMPORT, MAX_IDEMPOTENCY_KEY_BYTES, Publication, Settings,
    Submission,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

type St = State<Arc<AppState>>;

/// Supported on-disk format version of `git-sync.json`.
pub const GIT_SYNC_CONFIG_VERSION: u32 = 1;
/// On-disk filename inside a persistent dataset root.
pub const GIT_SYNC_CONFIG_FILE: &str = "git-sync.json";
/// Maximum serialized size of `git-sync.json` and config PUT bodies (1 MiB).
pub const MAX_CONFIG_BYTES: usize = 1 << 20;
/// Maximum inbound webhook request body size (1 MiB).
pub const MAX_WEBHOOK_BODY_BYTES: usize = 1 << 20;
/// Maximum configured remotes per dataset.
pub const MAX_REMOTES: usize = 64;
/// Default durable job definition name used for git sync runs.
pub const DEFAULT_JOB_DEFINITION: &str = "git-sync";
/// Default Standard Webhooks timestamp replay window (5 minutes).
pub const DEFAULT_MAX_TIMESTAMP_SKEW_SECS: u64 = 300;
/// Maximum allowed timestamp skew configuration (1 hour).
pub const MAX_TIMESTAMP_SKEW_SECS: u64 = 3600;

/// Process-local state for git-sync config fallback (in-memory datasets) and coalesced
/// background durable-job drainers.
#[derive(Default)]
pub struct GitSyncState {
    /// Fallback config store for in-memory datasets (persistent datasets use `<root>/git-sync.json`).
    memory_configs: Mutex<HashMap<String, GitSyncConfig>>,
    /// Datasets currently running a background drainer task.
    active_drainers: Mutex<HashSet<String>>,
    /// Datasets that received new work while a drainer was already running.
    pending_recheck: Mutex<HashSet<String>>,
}

/// Supported HMAC signature verification schemes for inbound webhooks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WebhookSignatureScheme {
    /// Accept either GitHub (`X-Hub-Signature-256`) or Standard Webhooks (`webhook-signature`).
    #[default]
    Auto,
    /// GitHub `X-Hub-Signature-256: sha256=<64-hex>` over raw body bytes.
    Github,
    /// Standard Webhooks `webhook-id` + `webhook-timestamp` + `webhook-signature: v1,<b64>`.
    Standard,
}

/// Inbound webhook configuration for a single remote.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GitWebhookConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Secret reference (`{"secret": NAME}`), resolved via the server's secret store.
    pub signing_secret: SecretRef,
    #[serde(default)]
    pub signature_scheme: WebhookSignatureScheme,
    #[serde(default = "default_skew_secs")]
    pub max_timestamp_skew_secs: u64,
    #[serde(default = "default_job_definition")]
    pub job_definition: String,
}

fn default_true() -> bool {
    true
}

fn default_skew_secs() -> u64 {
    DEFAULT_MAX_TIMESTAMP_SKEW_SECS
}

fn default_job_definition() -> String {
    DEFAULT_JOB_DEFINITION.to_string()
}

fn default_ref() -> String {
    MAIN.to_string()
}

fn default_target_branch() -> Option<String> {
    Some(MAIN.to_string())
}

fn default_merge_policy() -> GitMergePolicy {
    GitMergePolicy::FastForward
}

/// Serializable conflict scope mirror for `git-sync.json`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SyncConflictScope {
    #[default]
    Cell,
    Subject,
    Quad,
}

impl From<SyncConflictScope> for ConflictScope {
    fn from(s: SyncConflictScope) -> Self {
        match s {
            SyncConflictScope::Cell => ConflictScope::Cell,
            SyncConflictScope::Subject => ConflictScope::Subject,
            SyncConflictScope::Quad => ConflictScope::Quad,
        }
    }
}

/// Serializable conflict resolution rule mirror for `git-sync.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SyncConflictRule {
    Ours,
    Theirs,
    Union,
}

impl From<SyncConflictRule> for Take {
    fn from(r: SyncConflictRule) -> Self {
        match r {
            SyncConflictRule::Ours => Take::Ours,
            SyncConflictRule::Theirs => Take::Theirs,
            SyncConflictRule::Union => Take::Union,
        }
    }
}

/// Configuration for one Git sync remote on a dataset.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GitSyncRemoteConfig {
    /// Local path to the Git repository (normal or bare) containing the canonical tree.
    pub repo_path: PathBuf,
    /// Optional Git remote name or URL to fetch from before importing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetch_remote: Option<String>,
    /// Default Git ref imported when a trigger does not specify one (default: `"main"`).
    #[serde(default = "default_ref")]
    pub default_ref: String,
    /// Allowed Git refs for webhook/manual triggers. When empty, only `default_ref` (and
    /// `refs/heads/<default_ref>`) is permitted. Supports trailing `*` prefix wildcards.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_refs: Vec<String>,
    /// Target Sparkles branch for F09 merges (default: `"main"`).
    #[serde(default = "default_target_branch")]
    pub target_branch: Option<String>,
    /// Merge policy after updating `git/<remote>/<ref>` (default: `fast-forward`).
    #[serde(default = "default_merge_policy")]
    pub merge_policy: GitMergePolicy,
    /// Conflict granularity for `merge_policy = "merge"`.
    #[serde(default)]
    pub conflict_scope: SyncConflictScope,
    /// Automatic conflict resolution rule for `merge_policy = "merge"` (`None`: fail).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_conflict: Option<SyncConflictRule>,
    /// Optional inbound webhook configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook: Option<GitWebhookConfig>,
}

/// Versioned per-dataset Git sync configuration (`git-sync.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GitSyncConfig {
    pub format_version: u32,
    #[serde(default)]
    pub remotes: BTreeMap<String, GitSyncRemoteConfig>,
}

impl Default for GitSyncConfig {
    fn default() -> Self {
        Self {
            format_version: GIT_SYNC_CONFIG_VERSION,
            remotes: BTreeMap::new(),
        }
    }
}

impl GitSyncConfig {
    /// Parse and validate `bytes`, refusing unknown `formatVersion` and inline credentials
    /// before deserializing into the typed struct.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, (StatusCode, &'static str, String)> {
        if bytes.len() > MAX_CONFIG_BYTES {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                "config-too-large",
                format!("git-sync config holds at most {MAX_CONFIG_BYTES} bytes"),
            ));
        }
        let value: J = serde_json::from_slice(bytes).map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                "invalid-request",
                format!("invalid git-sync config JSON: {e}"),
            )
        })?;
        let obj = value.as_object().ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "invalid-request",
                "git-sync config must be a JSON object".into(),
            )
        })?;
        let version = obj
            .get("formatVersion")
            .and_then(J::as_u64)
            .ok_or_else(|| {
                (
                    StatusCode::BAD_REQUEST,
                    "invalid-request",
                    "git-sync config requires integer formatVersion".into(),
                )
            })?;
        if version != u64::from(GIT_SYNC_CONFIG_VERSION) {
            return Err((
                StatusCode::BAD_REQUEST,
                "unsupported-format-version",
                format!(
                    "git-sync.json has unsupported formatVersion {version}; this release reads formatVersion {GIT_SYNC_CONFIG_VERSION}"
                ),
            ));
        }
        // Reject inline signing secrets before serde deserialization so secret values are
        // never echoed in error messages.
        if let Some(remotes) = obj.get("remotes").and_then(J::as_object) {
            for (name, r) in remotes {
                if let Some(wh) = r.get("webhook").and_then(J::as_object)
                    && let Some(ss) = wh.get("signingSecret")
                {
                    let valid_ref = ss
                        .as_object()
                        .is_some_and(|m| m.len() == 1 && m.get("secret").is_some_and(J::is_string));
                    if !valid_ref {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            "invalid-request",
                            format!(
                                "remotes.{name}.webhook.signingSecret must be a secret reference {{\"secret\": \"NAME\"}}; inline secrets are refused"
                            ),
                        ));
                    }
                }
            }
        }
        let cfg: GitSyncConfig = serde_json::from_value(value).map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                "invalid-request",
                format!("invalid git-sync config: {e}"),
            )
        })?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), (StatusCode, &'static str, String)> {
        if self.format_version != GIT_SYNC_CONFIG_VERSION {
            return Err((
                StatusCode::BAD_REQUEST,
                "unsupported-format-version",
                format!(
                    "git-sync.json has unsupported formatVersion {}; this release reads formatVersion {GIT_SYNC_CONFIG_VERSION}",
                    self.format_version
                ),
            ));
        }
        if self.remotes.len() > MAX_REMOTES {
            return Err((
                StatusCode::BAD_REQUEST,
                "invalid-request",
                format!("at most {MAX_REMOTES} git-sync remotes may be configured per dataset"),
            ));
        }
        for (remote, cfg) in &self.remotes {
            if !sparkles::history::valid_name(remote) {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "invalid-request",
                    format!("invalid remote name {remote:?}"),
                ));
            }
            if cfg.repo_path.as_os_str().is_empty() {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "invalid-request",
                    format!("remotes.{remote}.repoPath must not be empty"),
                ));
            }
            if let Some(ref f) = cfg.fetch_remote {
                let lower = f.to_ascii_lowercase();
                if f.is_empty()
                    || f.starts_with('-')
                    || lower.starts_with("ext::")
                    || lower.contains("::ext::")
                {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "invalid-request",
                        format!("remotes.{remote}.fetchRemote is invalid"),
                    ));
                }
            }
            validate_git_ref(&cfg.default_ref).map_err(|e| {
                (
                    StatusCode::BAD_REQUEST,
                    "invalid-request",
                    format!("remotes.{remote}.defaultRef: {e}"),
                )
            })?;
            tracking_branch_name(remote, &cfg.default_ref).map_err(|e| {
                (
                    StatusCode::BAD_REQUEST,
                    "invalid-request",
                    format!("remotes.{remote}.defaultRef: {e}"),
                )
            })?;
            for pat in &cfg.allowed_refs {
                let probe = pat.trim_end_matches('*');
                if pat.is_empty() || probe.contains('*') || pat.len() > 256 || pat.starts_with('-')
                {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "invalid-request",
                        format!("remotes.{remote}.allowedRefs contains invalid pattern {pat:?}"),
                    ));
                }
            }
            if let Some(ref target) = cfg.target_branch
                && target != MAIN
                && !valid_branch_name(target)
            {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "invalid-request",
                    format!("remotes.{remote}.targetBranch {target:?} is not a valid branch name"),
                ));
            }
            if let Some(ref wh) = cfg.webhook {
                crate::models::check_secret_name(&wh.signing_secret.secret).map_err(|e| {
                    (
                        StatusCode::BAD_REQUEST,
                        "invalid-request",
                        format!("remotes.{remote}.webhook.signingSecret: {e}"),
                    )
                })?;
                if wh.max_timestamp_skew_secs == 0
                    || wh.max_timestamp_skew_secs > MAX_TIMESTAMP_SKEW_SECS
                {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "invalid-request",
                        format!(
                            "remotes.{remote}.webhook.maxTimestampSkewSecs must be between 1 and {MAX_TIMESTAMP_SKEW_SECS}"
                        ),
                    ));
                }
                if !sparkles::jobs::valid_name(&wh.job_definition) {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "invalid-request",
                        format!(
                            "remotes.{remote}.webhook.jobDefinition {:?} is invalid",
                            wh.job_definition
                        ),
                    ));
                }
            }
        }
        Ok(())
    }
}

impl GitSyncRemoteConfig {
    /// Whether `git_ref` is permitted by `allowed_refs` (or `default_ref` when `allowed_refs`
    /// is empty).
    pub fn allows_ref(&self, git_ref: &str) -> bool {
        if self.allowed_refs.is_empty() {
            let full_default = format!("refs/heads/{}", self.default_ref);
            return git_ref == self.default_ref || git_ref == full_default;
        }
        self.allowed_refs.iter().any(|pat| {
            if let Some(prefix) = pat.strip_suffix('*') {
                git_ref.starts_with(prefix)
            } else {
                git_ref == pat
            }
        })
    }

    pub fn job_definition(&self) -> &str {
        self.webhook
            .as_ref()
            .map(|w| w.job_definition.as_str())
            .unwrap_or(DEFAULT_JOB_DEFINITION)
    }
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/$/git-sync/{ds}/config", get(get_config).put(put_config))
        .route("/$/git-sync/{ds}/remotes/{remote}/sync", post(trigger_sync))
        .route(
            "/$/git-sync/{ds}/webhook/{remote}",
            post(inbound_webhook).layer(DefaultBodyLimit::max(MAX_WEBHOOK_BODY_BYTES + 1024)),
        )
}

fn writable(st: &AppState) -> ApiResult<()> {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    Ok(())
}

fn read_config_from_disk(root: &FsPath) -> ApiResult<GitSyncConfig> {
    let path = root.join(GIT_SYNC_CONFIG_FILE);
    match fs::symlink_metadata(&path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(err_code(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "invalid-config",
                    "git-sync.json must be a regular file",
                ));
            }
            if meta.len() > MAX_CONFIG_BYTES as u64 {
                return Err(err_code(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "invalid-config",
                    "git-sync.json exceeds maximum allowed size",
                ));
            }
            let bytes = fs::read(&path).map_err(|e| {
                err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("read config: {e}"),
                )
            })?;
            GitSyncConfig::from_slice(&bytes).map_err(|(status, code, msg)| {
                let s = if status == StatusCode::BAD_REQUEST {
                    StatusCode::INTERNAL_SERVER_ERROR
                } else {
                    status
                };
                err_code(s, code, msg)
            })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(GitSyncConfig::default()),
        Err(e) => Err(err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("stat git-sync.json: {e}"),
        )),
    }
}

fn write_config_to_disk(root: &FsPath, cfg: &GitSyncConfig) -> ApiResult<()> {
    let path = root.join(GIT_SYNC_CONFIG_FILE);
    if let Ok(meta) = fs::symlink_metadata(&path)
        && (meta.file_type().is_symlink() || !meta.file_type().is_file())
    {
        return Err(err_code(
            StatusCode::INTERNAL_SERVER_ERROR,
            "invalid-config",
            "git-sync.json target is not a regular file",
        ));
    }
    let bytes = serde_json::to_vec_pretty(cfg).map_err(|e| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("serialize git-sync.json: {e}"),
        )
    })?;
    let tmp_path = root.join(format!(".{GIT_SYNC_CONFIG_FILE}.tmp.{}", Uuid::new_v4()));
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|e| {
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("create tmp: {e}"),
            )
        })?;
    if let Err(e) = f.write_all(&bytes).and_then(|_| f.sync_all()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("write git-sync.json: {e}"),
        ));
    }
    drop(f);
    if let Err(e) = fs::rename(&tmp_path, &path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("install git-sync.json: {e}"),
        ));
    }
    Ok(())
}

fn load_config(st: &AppState, name: &str, ds: &sparkles::Dataset) -> ApiResult<GitSyncConfig> {
    if let Some(root) = ds.store().root() {
        read_config_from_disk(root)
    } else {
        Ok(st
            .git_sync
            .memory_configs
            .lock()
            .get(name)
            .cloned()
            .unwrap_or_default())
    }
}

fn save_config(
    st: &AppState,
    name: &str,
    ds: &sparkles::Dataset,
    cfg: &GitSyncConfig,
) -> ApiResult<()> {
    if let Some(root) = ds.store().root() {
        write_config_to_disk(root, cfg)
    } else {
        st.git_sync
            .memory_configs
            .lock()
            .insert(name.to_string(), cfg.clone());
        Ok(())
    }
}

/// Ensure durable jobs (`339`) are enabled on `ds` and every `git-import` definition named
/// by `cfg` is registered without disturbing other definitions.
fn ensure_job_definitions(ds: &sparkles::Dataset, cfg: &GitSyncConfig) -> ApiResult<()> {
    if cfg.remotes.is_empty() {
        return Ok(());
    }
    let mut needed = HashSet::new();
    for remote in cfg.remotes.values() {
        needed.insert(remote.job_definition().to_string());
    }
    let current = ds.jobs().settings()?;
    let mut settings: Settings = current.settings;
    let mut changed = false;
    if !settings.enabled {
        settings.enabled = true;
        changed = true;
    }
    for def_name in needed {
        match settings.definitions.get(&def_name) {
            Some(existing) if existing.kind == KIND_GIT_IMPORT && existing.enabled => {}
            Some(existing) if existing.kind != KIND_GIT_IMPORT => {
                return Err(err_code(
                    StatusCode::CONFLICT,
                    "job-definition-conflict",
                    format!(
                        "job definition {def_name:?} already exists with kind {:?}, expected {KIND_GIT_IMPORT:?}",
                        existing.kind
                    ),
                ));
            }
            _ => {
                settings
                    .definitions
                    .insert(def_name, Definition::git_import());
                changed = true;
            }
        }
    }
    if changed {
        ds.jobs().configure(&settings)?;
    }
    Ok(())
}

async fn get_config(State(st): St, Path(name): Path<String>) -> ApiResult<Json<GitSyncConfig>> {
    let ds = main_dataset(&st, &name)?;
    let st_clone = Arc::clone(&st);
    let name_clone = name.clone();
    let cfg = blocking(move || load_config(&st_clone, &name_clone, &ds.dataset)).await?;
    Ok(Json(cfg))
}

async fn put_config(
    State(st): St,
    Path(name): Path<String>,
    AdminBody(bytes): AdminBody,
) -> ApiResult<Json<GitSyncConfig>> {
    writable(&st)?;
    let cfg = GitSyncConfig::from_slice(&bytes)
        .map_err(|(status, code, msg)| err_code(status, code, msg))?;
    let ds = main_dataset(&st, &name)?;
    let st_clone = Arc::clone(&st);
    let name_clone = name.clone();
    let cfg_clone = cfg.clone();
    blocking(move || {
        ensure_job_definitions(&ds.dataset, &cfg_clone)?;
        save_config(&st_clone, &name_clone, &ds.dataset, &cfg_clone)?;
        Ok(())
    })
    .await?;
    Ok(Json(cfg))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SyncTriggerRequest {
    #[serde(default)]
    git_ref: Option<String>,
    #[serde(default)]
    idempotency_key: Option<String>,
    #[serde(default)]
    merge_policy: Option<GitMergePolicy>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GitImportJobPayload {
    remote: String,
    git_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expected_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delivery_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    merge_policy: Option<GitMergePolicy>,
}

async fn trigger_sync(
    State(st): St,
    Path((name, remote)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    AdminBody(bytes): AdminBody,
) -> ApiResult {
    writable(&st)?;
    let req: SyncTriggerRequest = if bytes.is_empty() {
        SyncTriggerRequest::default()
    } else {
        serde_json::from_slice(&bytes).map_err(|e| {
            err_code(
                StatusCode::BAD_REQUEST,
                "invalid-request",
                format!("invalid sync trigger body: {e}"),
            )
        })?
    };

    let ds = main_dataset(&st, &name)?;
    let st_clone = Arc::clone(&st);
    let name_clone = name.clone();
    let remote_clone = remote.clone();
    let caller = Caller {
        principal: crate::evidence::principal_iri(&p),
        admin: p.can(&name, Level::Admin),
        write: p.view(&name, crate::auth::Endpoint::Update),
    };

    let (submitted, git_ref, tracking_branch, def_name) = blocking(move || {
        let cfg = load_config(&st_clone, &name_clone, &ds.dataset)?;
        let remote_cfg = cfg.remotes.get(&remote_clone).ok_or_else(|| {
            err_code(
                StatusCode::NOT_FOUND,
                "no-such-remote",
                format!("git-sync remote {remote_clone:?} is not configured"),
            )
        })?;
        let git_ref = req
            .git_ref
            .unwrap_or_else(|| remote_cfg.default_ref.clone());
        validate_git_ref(&git_ref)
            .map_err(|e| err_code(StatusCode::BAD_REQUEST, e.code(), e.to_string()))?;
        if !remote_cfg.allows_ref(&git_ref) {
            return Err(err_code(
                StatusCode::FORBIDDEN,
                "ref-not-allowed",
                format!("git ref {git_ref:?} is not allowed for remote {remote_clone:?}"),
            ));
        }
        let tracking = tracking_branch_name(&remote_clone, &git_ref)
            .map_err(|e| err_code(StatusCode::BAD_REQUEST, e.code(), e.to_string()))?;
        let def_name = remote_cfg.job_definition().to_string();
        let idem_key = req
            .idempotency_key
            .unwrap_or_else(|| format!("git-sync:{remote_clone}:{}", Uuid::new_v4()));
        if idem_key.is_empty() || idem_key.len() > MAX_IDEMPOTENCY_KEY_BYTES {
            return Err(err_code(
                StatusCode::BAD_REQUEST,
                "invalid-request",
                format!("idempotencyKey must be 1..={MAX_IDEMPOTENCY_KEY_BYTES} bytes"),
            ));
        }
        let payload = serde_json::to_value(GitImportJobPayload {
            remote: remote_clone.clone(),
            git_ref: git_ref.clone(),
            expected_sha: None,
            delivery_id: None,
            merge_policy: req.merge_policy,
        })
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let mut sub = Submission::new(&def_name, payload, &idem_key);
        sub.message = Some(format!("git sync {remote_clone}/{git_ref}"));
        let s = ds.dataset.jobs().submit(&sub, &caller)?;
        Ok((s, git_ref, tracking, def_name))
    })
    .await?;

    if !submitted.replayed {
        spawn_drainer(Arc::clone(&st), name.clone(), def_name);
    }

    let location = format!("/$/jobs/{name}/{}", submitted.run);
    let status = if submitted.replayed {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    Ok((
        status,
        [(header::LOCATION, location)],
        Json(json!({
            "run": submitted.run,
            "replayed": submitted.replayed,
            "remote": remote,
            "gitRef": git_ref,
            "trackingBranch": tracking_branch,
        })),
    )
        .into_response())
}

/// Constant-time byte-slice equality (no early exit on mismatch).
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    let bytes = hex.as_bytes();
    for i in 0..32 {
        let hi = (bytes[i * 2] as char).to_digit(16)?;
        let lo = (bytes[i * 2 + 1] as char).to_digit(16)?;
        out[i] = ((hi << 4) | lo) as u8;
    }
    Some(out)
}

fn verify_github_signature(
    secret: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(), &'static str> {
    let raw = headers
        .get("x-hub-signature-256")
        .and_then(|v| v.to_str().ok())
        .ok_or("missing X-Hub-Signature-256 header")?;
    let hex = raw
        .strip_prefix("sha256=")
        .ok_or("malformed X-Hub-Signature-256 header")?;
    let provided = decode_hex_32(hex).ok_or("invalid hex in X-Hub-Signature-256")?;
    let expected = hmac_sha256(secret.as_bytes(), body);
    if ct_eq(&provided, &expected) {
        Ok(())
    } else {
        Err("webhook signature verification failed")
    }
}

fn verify_standard_signature(
    secret: &str,
    headers: &HeaderMap,
    body: &[u8],
    max_skew_secs: u64,
    now_secs: i64,
) -> Result<String, &'static str> {
    let id = headers
        .get("webhook-id")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .ok_or("missing or invalid webhook-id header")?;
    let ts_str = headers
        .get("webhook-timestamp")
        .and_then(|v| v.to_str().ok())
        .ok_or("missing webhook-timestamp header")?;
    let ts: i64 = ts_str.parse().map_err(|_| "invalid webhook-timestamp")?;
    let skew = now_secs.abs_diff(ts);
    if skew > max_skew_secs {
        return Err("webhook timestamp outside allowed replay window");
    }
    let sig_header = headers
        .get("webhook-signature")
        .and_then(|v| v.to_str().ok())
        .ok_or("missing webhook-signature header")?;

    let mut msg = format!("{id}.{ts}.").into_bytes();
    msg.extend_from_slice(body);
    let expected = hmac_sha256(&key_of(secret), &msg);

    for token in sig_header.split_whitespace() {
        if let Some(b64) = token.strip_prefix("v1,")
            && let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(b64)
            && ct_eq(&decoded, &expected)
        {
            return Ok(id.to_string());
        }
    }
    Err("webhook signature verification failed")
}

fn verify_webhook_signature(
    wh: &GitWebhookConfig,
    secret: &str,
    headers: &HeaderMap,
    body: &[u8],
    now_secs: i64,
) -> Result<Option<String>, &'static str> {
    match wh.signature_scheme {
        WebhookSignatureScheme::Github => {
            verify_github_signature(secret, headers, body)?;
            Ok(headers
                .get("x-github-delivery")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string))
        }
        WebhookSignatureScheme::Standard => {
            let id = verify_standard_signature(
                secret,
                headers,
                body,
                wh.max_timestamp_skew_secs,
                now_secs,
            )?;
            Ok(Some(id))
        }
        WebhookSignatureScheme::Auto => {
            if headers.contains_key("x-hub-signature-256") {
                verify_github_signature(secret, headers, body)?;
                Ok(headers
                    .get("x-github-delivery")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string))
            } else if headers.contains_key("webhook-signature") {
                let id = verify_standard_signature(
                    secret,
                    headers,
                    body,
                    wh.max_timestamp_skew_secs,
                    now_secs,
                )?;
                Ok(Some(id))
            } else {
                Err("missing webhook signature header")
            }
        }
    }
}

fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn sanitize_idempotency_key(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/'))
        .take(MAX_IDEMPOTENCY_KEY_BYTES)
        .collect();
    if cleaned.is_empty() {
        format!("git-webhook:{}", Uuid::new_v4())
    } else {
        cleaned
    }
}

#[derive(Deserialize)]
struct WebhookPushPayload {
    #[serde(rename = "ref", default)]
    git_ref: Option<String>,
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    deleted: bool,
}

async fn inbound_webhook(
    State(st): St,
    Path((name, remote)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult {
    writable(&st)?;
    if body.len() > MAX_WEBHOOK_BODY_BYTES {
        return Err(err_code(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload-too-large",
            format!("webhook body exceeds {MAX_WEBHOOK_BODY_BYTES} bytes"),
        ));
    }
    let ds = main_dataset(&st, &name)?;

    // Load remote config and resolve signing secret without leaking details on failure.
    let st_clone = Arc::clone(&st);
    let name_clone = name.clone();
    let remote_clone = remote.clone();
    let ds_clone = Arc::clone(&ds);
    let (remote_cfg, secret) = blocking(move || {
        let cfg = load_config(&st_clone, &name_clone, &ds_clone.dataset)?;
        let remote_cfg = cfg.remotes.get(&remote_clone).cloned().ok_or_else(|| {
            err_code(
                StatusCode::NOT_FOUND,
                "no-such-remote",
                "git-sync remote is not configured",
            )
        })?;
        let wh = remote_cfg
            .webhook
            .as_ref()
            .filter(|w| w.enabled)
            .ok_or_else(|| {
                err_code(
                    StatusCode::FORBIDDEN,
                    "webhook-disabled",
                    "inbound webhook is not enabled for this remote",
                )
            })?;
        let secret =
            crate::notify::read_secret(&st_clone, &wh.signing_secret.secret).map_err(|_| {
                err_code(
                    StatusCode::UNAUTHORIZED,
                    "webhook-secret-unavailable",
                    "webhook signing secret could not be resolved",
                )
            })?;
        Ok((remote_cfg, secret))
    })
    .await?;

    let wh = remote_cfg.webhook.as_ref().expect("checked above");
    let delivery_id = verify_webhook_signature(wh, &secret, &headers, &body, unix_now_secs())
        .map_err(|why| err_code(StatusCode::UNAUTHORIZED, "invalid-webhook-signature", why))?;

    // Handle GitHub event header filtering after signature verification.
    if let Some(event) = headers.get("x-github-event").and_then(|v| v.to_str().ok()) {
        if event == "ping" {
            return Ok(
                (StatusCode::OK, Json(json!({ "ok": true, "event": "ping" }))).into_response(),
            );
        }
        if event != "push" {
            return Ok((
                StatusCode::OK,
                Json(json!({ "ignored": true, "reason": "unsupported-event", "event": event })),
            )
                .into_response());
        }
    }

    let push: WebhookPushPayload = serde_json::from_slice(&body).map_err(|e| {
        err_code(
            StatusCode::BAD_REQUEST,
            "invalid-request",
            format!("invalid webhook JSON payload: {e}"),
        )
    })?;

    if push.deleted
        || push
            .after
            .as_deref()
            .is_some_and(|s| s == "0000000000000000000000000000000000000000")
    {
        return Ok((
            StatusCode::OK,
            Json(json!({ "ignored": true, "reason": "ref-deleted" })),
        )
            .into_response());
    }

    let git_ref = push
        .git_ref
        .unwrap_or_else(|| remote_cfg.default_ref.clone());
    validate_git_ref(&git_ref)
        .map_err(|e| err_code(StatusCode::BAD_REQUEST, e.code(), e.to_string()))?;

    if !remote_cfg.allows_ref(&git_ref) {
        return Ok((
            StatusCode::OK,
            Json(json!({ "ignored": true, "reason": "ref-not-allowed", "gitRef": git_ref })),
        )
            .into_response());
    }

    if let Some(ref sha) = push.after
        && (sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(err_code(
            StatusCode::BAD_REQUEST,
            "invalid-request",
            "webhook 'after' field must be a 40-hex commit SHA",
        ));
    }

    let tracking_branch = tracking_branch_name(&remote, &git_ref)
        .map_err(|e| err_code(StatusCode::BAD_REQUEST, e.code(), e.to_string()))?;

    // Deterministic idempotency key for durable replay / dedupe protection.
    let idem_key = if let Some(ref id) = delivery_id {
        sanitize_idempotency_key(&format!("git-webhook:{remote}:{id}"))
    } else if let Some(ref sha) = push.after {
        sanitize_idempotency_key(&format!("git-webhook:{remote}:{git_ref}:{sha}"))
    } else {
        let digest = Sha256::digest(&body);
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        sanitize_idempotency_key(&format!("git-webhook:{remote}:{hex}"))
    };

    let def_name = wh.job_definition.clone();
    let payload = serde_json::to_value(GitImportJobPayload {
        remote: remote.clone(),
        git_ref: git_ref.clone(),
        expected_sha: push.after.clone(),
        delivery_id: delivery_id.clone(),
        merge_policy: None,
    })
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let principal_iri =
        NamedNode::new_unchecked(format!("urn:x-sparkles:principal:git-webhook:{remote}"));
    let webhook_caller = Caller::admin(principal_iri);
    let mut submission = Submission::new(&def_name, payload, &idem_key);
    submission.message = Some(format!("git webhook {remote}/{git_ref}"));

    let submitted =
        blocking(move || Ok(ds.dataset.jobs().submit(&submission, &webhook_caller)?)).await?;

    if !submitted.replayed {
        spawn_drainer(Arc::clone(&st), name.clone(), def_name);
    }

    let location = format!("/$/jobs/{name}/{}", submitted.run);
    let status = if submitted.replayed {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    Ok((
        status,
        [(header::LOCATION, location)],
        Json(json!({
            "run": submitted.run,
            "replayed": submitted.replayed,
            "remote": remote,
            "gitRef": git_ref,
            "trackingBranch": tracking_branch,
        })),
    )
        .into_response())
}

/// Spawn (or wake) a coalesced background drainer task for `dataset_name` so HTTP handlers
/// return immediately while durable `git-import` jobs execute asynchronously.
pub fn spawn_drainer(st: Arc<AppState>, dataset_name: String, def_name: String) {
    {
        let mut active = st.git_sync.active_drainers.lock();
        if !active.insert(dataset_name.clone()) {
            st.git_sync.pending_recheck.lock().insert(dataset_name);
            return;
        }
    }
    tokio::spawn(async move {
        loop {
            let _ = drain_once(Arc::clone(&st), &dataset_name, &def_name).await;
            let recheck = st.git_sync.pending_recheck.lock().remove(&dataset_name);
            if !recheck {
                st.git_sync.active_drainers.lock().remove(&dataset_name);
                // Re-check pending once more to avoid missed wakeups across lock boundaries.
                let again = st.git_sync.pending_recheck.lock().remove(&dataset_name);
                if again
                    && st
                        .git_sync
                        .active_drainers
                        .lock()
                        .insert(dataset_name.clone())
                {
                    continue;
                }
                break;
            }
        }
    });
}

async fn drain_once(st: Arc<AppState>, dataset_name: &str, def_name: &str) -> Result<(), String> {
    let ds = match main_dataset(&st, dataset_name) {
        Ok(ds) => ds,
        Err(_) => return Ok(()),
    };
    let worker_caller = Caller::admin(NamedNode::new_unchecked(
        "urn:x-sparkles:jobs:worker:git-sync",
    ));
    let defs = vec![def_name.to_string()];

    loop {
        let ds_claim = Arc::clone(&ds);
        let defs_claim = defs.clone();
        let caller_claim = worker_caller.clone();
        let claimed = tokio::task::spawn_blocking(move || {
            ds_claim.dataset.jobs().claim(&defs_claim, &caller_claim)
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;

        let Some(job) = claimed else {
            break;
        };

        let st_run = Arc::clone(&st);
        let ds_run = Arc::clone(&ds);
        let ds_name_owned = dataset_name.to_string();
        let caller_run = worker_caller.clone();

        tokio::task::spawn_blocking(move || {
            execute_claimed_job(&st_run, &ds_name_owned, &ds_run.dataset, job, &caller_run);
        })
        .await
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn execute_claimed_job(
    st: &AppState,
    dataset_name: &str,
    ds: &sparkles::Dataset,
    job: sparkles::jobs::Claimed,
    worker_caller: &Caller,
) {
    let payload: GitImportJobPayload = match serde_json::from_value(job.payload.clone()) {
        Ok(p) => p,
        Err(e) => {
            let _ = ds.jobs().fail(
                job.run,
                &job.token,
                &Failure {
                    transient: false,
                    reason: truncate_diagnostic(&format!("invalid git-import job payload: {e}")),
                    retry_after_ms: None,
                },
                Some(job.version),
                worker_caller,
            );
            return;
        }
    };

    let cfg = match load_config(st, dataset_name, ds) {
        Ok(c) => c,
        Err(_) => {
            let _ = ds.jobs().fail(
                job.run,
                &job.token,
                &Failure {
                    transient: true,
                    reason: "failed to load git-sync.json".into(),
                    retry_after_ms: None,
                },
                Some(job.version),
                worker_caller,
            );
            return;
        }
    };

    let Some(remote_cfg) = cfg.remotes.get(&payload.remote) else {
        let _ = ds.jobs().fail(
            job.run,
            &job.token,
            &Failure {
                transient: false,
                reason: truncate_diagnostic(&format!(
                    "git-sync remote {:?} is no longer configured",
                    payload.remote
                )),
                retry_after_ms: None,
            },
            Some(job.version),
            worker_caller,
        );
        return;
    };

    let import_opts = GitImportOptions {
        remote: payload.remote.clone(),
        git_ref: payload.git_ref.clone(),
        tracking_ref_name: None,
        fetch_remote: remote_cfg.fetch_remote.clone(),
        target_branch: remote_cfg.target_branch.clone(),
        merge_policy: payload.merge_policy.unwrap_or(remote_cfg.merge_policy),
        conflict_scope: remote_cfg.conflict_scope.into(),
        on_conflict: remote_cfg.on_conflict.map(Into::into),
        read_options: ReadOptions::default(),
        author: None,
        message: None,
    };

    match ds.import_git_ref(&remote_cfg.repo_path, &import_opts) {
        Ok(report) => {
            let mut pub_req = Publication::new(Uuid::new_v4());
            pub_req.expected_version = Some(job.version);
            pub_req.checkpoint = Some(report.git_sha.clone());
            pub_req.message = Some(format!(
                "git-import {} ({}) -> {} (head {})",
                report.git_ref,
                &report.git_sha[..12.min(report.git_sha.len())],
                report.tracking_branch,
                report.tracking_head_seq
            ));
            let _ = ds
                .jobs()
                .publish(job.run, &job.token, &pub_req, worker_caller);
        }
        Err(e) => {
            let transient = matches!(
                e.code(),
                "git-command-failed" | "io" | "conflict" | "timeout"
            );
            let _ = ds.jobs().fail(
                job.run,
                &job.token,
                &Failure {
                    transient,
                    reason: truncate_diagnostic(&format!("{}: {e}", e.code())),
                    retry_after_ms: None,
                },
                Some(job.version),
                worker_caller,
            );
        }
    }
}

fn truncate_diagnostic(s: &str) -> String {
    s.chars().take(500).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::sign::standard;
    use axum::http::HeaderValue;

    #[test]
    fn config_refuses_unknown_format_version_and_inline_secret() {
        let bad_ver = br#"{"formatVersion": 99, "remotes": {}}"#;
        let (_, code, _) = GitSyncConfig::from_slice(bad_ver).unwrap_err();
        assert_eq!(code, "unsupported-format-version");

        let inline_secret = br#"{
            "formatVersion": 1,
            "remotes": {
                "origin": {
                    "repoPath": "/tmp/repo",
                    "webhook": {
                        "enabled": true,
                        "signingSecret": "super-secret-plaintext"
                    }
                }
            }
        }"#;
        let (_, code, msg) = GitSyncConfig::from_slice(inline_secret).unwrap_err();
        assert_eq!(code, "invalid-request");
        assert!(
            !msg.contains("super-secret-plaintext"),
            "error message must never echo inline secret: {msg}"
        );
    }

    #[test]
    fn github_and_standard_hmac_verification() {
        let secret = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";
        let body =
            br#"{"ref":"refs/heads/main","after":"0123456789abcdef0123456789abcdef01234567"}"#;

        // GitHub signature
        let mac = hmac_sha256(secret.as_bytes(), body);
        let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        let mut h = HeaderMap::new();
        h.insert(
            "x-hub-signature-256",
            HeaderValue::from_str(&format!("sha256={hex}")).unwrap(),
        );
        h.insert("x-github-delivery", HeaderValue::from_static("deliv-1"));
        let wh = GitWebhookConfig {
            enabled: true,
            signing_secret: SecretRef {
                secret: "gh-hook".into(),
            },
            signature_scheme: WebhookSignatureScheme::Auto,
            max_timestamp_skew_secs: 300,
            job_definition: DEFAULT_JOB_DEFINITION.into(),
        };
        assert_eq!(
            verify_webhook_signature(&wh, secret, &h, body, 1_700_000_000).unwrap(),
            Some("deliv-1".into())
        );

        // Tampered body fails
        assert!(verify_webhook_signature(&wh, secret, &h, b"{}", 1_700_000_000).is_err());

        // Standard Webhooks signature
        let now = 1_700_000_000i64;
        let sig = standard(&key_of(secret), "msg_1", now, body);
        let mut sh = HeaderMap::new();
        sh.insert("webhook-id", HeaderValue::from_static("msg_1"));
        sh.insert(
            "webhook-timestamp",
            HeaderValue::from_str(&now.to_string()).unwrap(),
        );
        sh.insert("webhook-signature", HeaderValue::from_str(&sig).unwrap());
        assert_eq!(
            verify_webhook_signature(&wh, secret, &sh, body, now + 10).unwrap(),
            Some("msg_1".into())
        );
        // Expired timestamp fails replay window
        assert!(verify_webhook_signature(&wh, secret, &sh, body, now + 301).is_err());
    }

    #[tokio::test]
    async fn webhook_and_sync_end_to_end_over_http() {
        use crate::http::router;
        use crate::state::DbType;
        use axum::body::Body;
        use axum::extract::Request;
        use oxrdf::{GraphName, Quad};
        use sparkles::git::{
            GitExportOptions, collect_dataset_quads, datasets_isomorphic, export_branch_to_git,
        };
        use sparkles::store::{Store, StoreOptions};
        use std::time::Duration;
        use tower::ServiceExt;

        // 1. Export a source dataset to a temporary Git repository.
        let src_dir = tempfile::tempdir().unwrap();
        let src_store = Store::open(&src_dir.path().join("src"), StoreOptions::default()).unwrap();
        let src_ds = sparkles::Dataset::from_store(src_store);
        src_ds
            .transaction(|tx| {
                tx.insert(
                    Quad::new(
                        NamedNode::new_unchecked("http://example.org/vocab/Term1"),
                        NamedNode::new_unchecked("http://www.w3.org/2000/01/rdf-schema#label"),
                        oxrdf::Literal::new_simple_literal("Term One"),
                        GraphName::DefaultGraph,
                    )
                    .as_ref(),
                )?;
                Ok(())
            })
            .unwrap();
        let repo_dir = tempfile::tempdir().unwrap();
        let exported =
            export_branch_to_git(&src_ds, repo_dir.path(), &GitExportOptions::default()).unwrap();

        // 2. Start server state with a persistent target dataset and signing secret.
        let srv_dir = tempfile::tempdir().unwrap();
        let state = Arc::new(
            AppState::new(
                srv_dir.path(),
                StoreOptions::default(),
                Duration::from_secs(30),
            )
            .unwrap(),
        );
        state.attach("vocab", DbType::Persistent, None).unwrap();
        let secrets_dir = state.settings.server.secrets_dir().unwrap();
        fs::create_dir_all(&secrets_dir).unwrap();
        let secret = "whsec_test_git_sync_secret";
        fs::write(secrets_dir.join("gh-vocab-hook"), secret).unwrap();

        let app = router(state.clone());

        // 3. PUT /$/git-sync/vocab/config
        let cfg_body = json!({
            "formatVersion": 1,
            "remotes": {
                "origin": {
                    "repoPath": repo_dir.path().to_string_lossy(),
                    "defaultRef": "main",
                    "targetBranch": "main",
                    "mergePolicy": "fast-forward",
                    "webhook": {
                        "enabled": true,
                        "signingSecret": { "secret": "gh-vocab-hook" },
                        "signatureScheme": "github"
                    }
                }
            }
        });
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/$/git-sync/vocab/config")
                    .header("content-type", "application/json")
                    .body(Body::from(cfg_body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        // 4. Unsigned / bad signature webhook is rejected with 401.
        let push_payload = json!({
            "ref": "refs/heads/main",
            "after": exported.head_git_sha,
            "deleted": false
        })
        .to_string();
        let bad_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/$/git-sync/vocab/webhook/origin")
                    .header("content-type", "application/json")
                    .header("x-github-event", "push")
                    .header(
                        "x-hub-signature-256",
                        "sha256=0000000000000000000000000000000000000000000000000000000000000000",
                    )
                    .body(Body::from(push_payload.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_res.status(), StatusCode::UNAUTHORIZED);

        // 5. Valid GitHub HMAC webhook enqueues durable job (202) and runs async.
        let mac = hmac_sha256(secret.as_bytes(), push_payload.as_bytes());
        let sig = format!(
            "sha256={}",
            mac.iter().map(|b| format!("{b:02x}")).collect::<String>()
        );
        let ok_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/$/git-sync/vocab/webhook/origin")
                    .header("content-type", "application/json")
                    .header("x-github-event", "push")
                    .header("x-github-delivery", "delivery-100")
                    .header("x-hub-signature-256", &sig)
                    .body(Body::from(push_payload.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok_res.status(), StatusCode::ACCEPTED);
        let loc = ok_res
            .headers()
            .get("location")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let body_bytes = axum::body::to_bytes(ok_res.into_body(), usize::MAX)
            .await
            .unwrap();
        let body_json: J = serde_json::from_slice(&body_bytes).unwrap();
        assert_eq!(body_json["replayed"], false);
        assert_eq!(body_json["trackingBranch"], "git/origin/main");

        // 6. Replaying the same delivery ID returns 200 OK with replayed: true and same run.
        let replay_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/$/git-sync/vocab/webhook/origin")
                    .header("content-type", "application/json")
                    .header("x-github-event", "push")
                    .header("x-github-delivery", "delivery-100")
                    .header("x-hub-signature-256", &sig)
                    .body(Body::from(push_payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(replay_res.status(), StatusCode::OK);
        let replay_bytes = axum::body::to_bytes(replay_res.into_body(), usize::MAX)
            .await
            .unwrap();
        let replay_json: J = serde_json::from_slice(&replay_bytes).unwrap();
        assert_eq!(replay_json["replayed"], true);
        assert_eq!(replay_json["run"], body_json["run"]);

        // 7. Poll durable job until succeeded and verify quads on main and git/origin/main.
        let mut final_state = String::new();
        for _ in 0..200 {
            let job_res = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(&loc)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(job_res.status(), StatusCode::OK);
            let jbytes = axum::body::to_bytes(job_res.into_body(), usize::MAX)
                .await
                .unwrap();
            let jj: J = serde_json::from_slice(&jbytes).unwrap();
            final_state = jj["state"].as_str().unwrap_or("").to_string();
            if final_state == "succeeded" || final_state == "failed" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(final_state, "succeeded");

        let dst_ds = state.get("vocab").unwrap();
        let src_quads = collect_dataset_quads(&src_ds).unwrap();
        let dst_main_quads = collect_dataset_quads(&dst_ds.dataset).unwrap();
        let dst_track_quads =
            collect_dataset_quads(&dst_ds.dataset.branch("git/origin/main").unwrap()).unwrap();
        assert!(datasets_isomorphic(src_quads.clone(), dst_main_quads));
        assert!(datasets_isomorphic(src_quads, dst_track_quads));

        // 8. Ping and unallowed-ref webhooks return 200 without enqueueing a job.
        let ping_body = b"{}";
        let ping_mac = hmac_sha256(secret.as_bytes(), ping_body);
        let ping_sig = format!(
            "sha256={}",
            ping_mac
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        let ping_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/$/git-sync/vocab/webhook/origin")
                    .header("content-type", "application/json")
                    .header("x-github-event", "ping")
                    .header("x-hub-signature-256", &ping_sig)
                    .body(Body::from(&ping_body[..]))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ping_res.status(), StatusCode::OK);

        let other_ref_body =
            json!({"ref": "refs/heads/feature-x", "after": exported.head_git_sha}).to_string();
        let other_mac = hmac_sha256(secret.as_bytes(), other_ref_body.as_bytes());
        let other_sig = format!(
            "sha256={}",
            other_mac
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        let other_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/$/git-sync/vocab/webhook/origin")
                    .header("content-type", "application/json")
                    .header("x-github-event", "push")
                    .header("x-hub-signature-256", &other_sig)
                    .body(Body::from(other_ref_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(other_res.status(), StatusCode::OK);
        let other_json: J = serde_json::from_slice(
            &axum::body::to_bytes(other_res.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(other_json["ignored"], true);
        assert_eq!(other_json["reason"], "ref-not-allowed");

        // 9. Manual POST /$/git-sync/vocab/remotes/origin/sync enqueues and succeeds.
        let sync_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/$/git-sync/vocab/remotes/origin/sync")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"idempotencyKey": "manual-1"}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sync_res.status(), StatusCode::ACCEPTED);
    }
}
