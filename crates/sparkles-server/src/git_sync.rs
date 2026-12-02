//! Git ref sync configuration, inbound webhooks and the durable job worker (F25 Phase 3).
//!
//! Routes:
//! - `GET  /$/git-sync/{ds}/config` reads the dataset's versioned `git-sync.json` (admin).
//! - `PUT  /$/git-sync/{ds}/config` validates and saves it, and registers the dataset's
//!   `git-import` durable job definitions (admin).
//! - `POST /$/git-sync/{ds}/remotes/{remote}/sync` enqueues a durable job that imports a
//!   configured ref onto `git/<remote>/<ref>` and applies the configured merge policy. The
//!   caller needs unrestricted write on the dataset, and F09's merge grants when the policy
//!   merges, and the grants are checked again when the job runs.
//! - `POST /$/git-sync/{ds}/webhook/{remote}` takes a push delivery authenticated by
//!   HMAC-SHA256 (`X-Hub-Signature-256` or Standard Webhooks `webhook-signature`) and
//!   enqueues the same job, deduplicated by a key derived from the signed content.
//!
//! Repositories are read only under the operator's `serve --git-sync-root` directory, and a
//! remote fetches only from a remote name configured in that repository.

use crate::auth::{Endpoint, Level, Principal};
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
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use sha2::{Digest, Sha256};
use sparkles::branch::{ConflictScope, MAIN, Take, valid_name as valid_branch_name};
use sparkles::git::{
    GitEffectHook, GitError, GitImportOptions, GitImportStage, GitMergePolicy, ReadOptions,
    canonical_git_ref, tracking_branch_name, validate_git_ref,
};
use sparkles::jobs::{
    Caller, Claimed, Definition, Failure, GIT_IMPORT_SUBMITTER, GIT_IMPORT_WORKER, KIND_GIT_IMPORT,
    MAX_IDEMPOTENCY_KEY_BYTES, Publication, Settings, Submission,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Component, Path as FsPath, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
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
/// Deadline of one `git` subprocess of a sync run, below the run's lease.
pub const GIT_TIMEOUT: Duration = Duration::from_secs(240);
/// How often the dispatcher looks for due runs when nothing wakes it.
const TICK: Duration = Duration::from_secs(2);

/// Process-local state of Git sync: the operator's repository root, the config of
/// in-memory datasets, and the dispatcher's wake-up and in-flight datasets.
#[derive(Default)]
pub struct GitSyncState {
    /// Config of in-memory datasets by dataset id (persistent ones use `<root>/git-sync.json`).
    memory_configs: Mutex<HashMap<Uuid, GitSyncConfig>>,
    /// The canonical `serve --git-sync-root` directory (`None`: server-side sync is off).
    root: RwLock<Option<PathBuf>>,
    /// Wakes the dispatcher after a submission.
    wake: Arc<tokio::sync::Notify>,
    /// Datasets whose runs this process is executing.
    busy: Mutex<HashSet<String>>,
}

impl GitSyncState {
    /// Set the directory under which server-side imports may read repositories.
    pub fn set_root(&self, root: Option<PathBuf>) {
        *self.root.write() = root;
    }

    fn root(&self) -> Option<PathBuf> {
        self.root.read().clone()
    }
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
    /// The repository (normal or bare), relative to the server's `--git-sync-root`.
    pub repo_path: PathBuf,
    /// Optional name of a remote configured in that repository, fetched before importing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetch_remote: Option<String>,
    /// Default Git ref imported when a trigger does not name one (default: `"main"`).
    #[serde(default = "default_ref")]
    pub default_ref: String,
    /// Allowed Git refs for webhook and manual triggers. When empty, only `default_ref` is
    /// permitted. A trailing `*` makes a prefix pattern. Short names mean `refs/heads/…`.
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

type ConfigError = (StatusCode, &'static str, String);

fn bad(msg: String) -> ConfigError {
    (StatusCode::BAD_REQUEST, "invalid-request", msg)
}

impl GitSyncConfig {
    /// Parse and validate `bytes`, refusing an unknown `formatVersion` and inline secrets
    /// before deserializing into the typed struct.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, ConfigError> {
        if bytes.len() > MAX_CONFIG_BYTES {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                "config-too-large",
                format!("git-sync config holds at most {MAX_CONFIG_BYTES} bytes"),
            ));
        }
        let value: J = serde_json::from_slice(bytes)
            .map_err(|e| bad(format!("invalid git-sync config JSON: {e}")))?;
        let obj = value
            .as_object()
            .ok_or_else(|| bad("git-sync config must be a JSON object".into()))?;
        let version = obj
            .get("formatVersion")
            .and_then(J::as_u64)
            .ok_or_else(|| bad("git-sync config requires integer formatVersion".into()))?;
        if version != u64::from(GIT_SYNC_CONFIG_VERSION) {
            return Err((
                StatusCode::BAD_REQUEST,
                "unsupported-format-version",
                format!(
                    "git-sync.json has unsupported formatVersion {version}; this release reads formatVersion {GIT_SYNC_CONFIG_VERSION}"
                ),
            ));
        }
        // Refuse inline signing secrets before serde, so secret values are never echoed
        // in error messages.
        if let Some(remotes) = obj.get("remotes").and_then(J::as_object) {
            for (name, r) in remotes {
                if let Some(wh) = r.get("webhook").and_then(J::as_object)
                    && let Some(ss) = wh.get("signingSecret")
                {
                    let valid_ref = ss
                        .as_object()
                        .is_some_and(|m| m.len() == 1 && m.get("secret").is_some_and(J::is_string));
                    if !valid_ref {
                        return Err(bad(format!(
                            "remotes.{name}.webhook.signingSecret must be a secret reference {{\"secret\": \"NAME\"}}; inline secrets are refused"
                        )));
                    }
                }
            }
        }
        let cfg: GitSyncConfig = serde_json::from_value(value)
            .map_err(|e| bad(format!("invalid git-sync config: {e}")))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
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
            return Err(bad(format!(
                "at most {MAX_REMOTES} git-sync remotes may be configured per dataset"
            )));
        }
        for (remote, cfg) in &self.remotes {
            if !sparkles::history::valid_name(remote) {
                return Err(bad(format!("invalid remote name {remote:?}")));
            }
            relative_repo_path(&cfg.repo_path)
                .map_err(|why| bad(format!("remotes.{remote}.repoPath {why}")))?;
            if let Some(ref f) = cfg.fetch_remote
                && !sparkles::history::valid_name(f)
            {
                return Err(bad(format!(
                    "remotes.{remote}.fetchRemote must name a remote configured in the repository ([A-Za-z0-9][A-Za-z0-9._-]{{0,63}}); URLs are refused"
                )));
            }
            tracking_branch_name(remote, &cfg.default_ref)
                .map_err(|e| bad(format!("remotes.{remote}.defaultRef: {e}")))?;
            for pat in &cfg.allowed_refs {
                let valid = match pat.strip_suffix('*') {
                    Some(prefix) => {
                        !prefix.contains('*')
                            && pat.len() <= 256
                            && (prefix.is_empty() || validate_git_ref(prefix).is_ok())
                    }
                    None => canonical_git_ref(pat).is_ok(),
                };
                if !valid {
                    return Err(bad(format!(
                        "remotes.{remote}.allowedRefs contains invalid pattern {pat:?}"
                    )));
                }
            }
            if let Some(ref target) = cfg.target_branch
                && target != MAIN
                && (!valid_branch_name(target) || sparkles::branch::is_git_tracking_name(target))
            {
                return Err(bad(format!(
                    "remotes.{remote}.targetBranch {target:?} is not a valid target branch"
                )));
            }
            if let Some(ref wh) = cfg.webhook {
                crate::models::check_secret_name(&wh.signing_secret.secret)
                    .map_err(|e| bad(format!("remotes.{remote}.webhook.signingSecret: {e}")))?;
                if wh.max_timestamp_skew_secs == 0
                    || wh.max_timestamp_skew_secs > MAX_TIMESTAMP_SKEW_SECS
                {
                    return Err(bad(format!(
                        "remotes.{remote}.webhook.maxTimestampSkewSecs must be between 1 and {MAX_TIMESTAMP_SKEW_SECS}"
                    )));
                }
                if !sparkles::jobs::valid_name(&wh.job_definition) {
                    return Err(bad(format!(
                        "remotes.{remote}.webhook.jobDefinition {:?} is invalid",
                        wh.job_definition
                    )));
                }
            }
        }
        Ok(())
    }
}

/// `repo_path` as plain relative components, or why it is not one.
fn relative_repo_path(repo_path: &FsPath) -> Result<(), &'static str> {
    if repo_path.as_os_str().is_empty() {
        return Err("must not be empty");
    }
    if repo_path.to_str().is_none_or(|s| s.len() > 1024) {
        return Err("must be UTF-8 of at most 1024 bytes");
    }
    if !repo_path
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err("must be relative to the server's --git-sync-root, without '.' or '..'");
    }
    Ok(())
}

/// The repository `repo_path` names under `root`: canonical, and inside the root.
fn resolve_repo(root: &FsPath, repo_path: &FsPath) -> Result<PathBuf, String> {
    relative_repo_path(repo_path).map_err(|why| format!("repoPath {why}"))?;
    let root = fs::canonicalize(root).map_err(|e| format!("the git-sync root: {e}"))?;
    let repo = fs::canonicalize(root.join(repo_path))
        .map_err(|_| format!("repository {} does not exist", repo_path.display()))?;
    if !repo.starts_with(&root) || repo == root {
        return Err(format!(
            "repository {} is outside the git-sync root",
            repo_path.display()
        ));
    }
    Ok(repo)
}

impl GitSyncRemoteConfig {
    /// Whether `git_ref` is permitted by `allowed_refs` (or is `default_ref` when
    /// `allowed_refs` is empty). Refs compare as full refs.
    pub fn allows_ref(&self, git_ref: &str) -> bool {
        let Ok(full) = canonical_git_ref(git_ref) else {
            return false;
        };
        if self.allowed_refs.is_empty() {
            return canonical_git_ref(&self.default_ref).is_ok_and(|d| d == full);
        }
        self.allowed_refs
            .iter()
            .any(|pat| match pat.strip_suffix('*') {
                Some(prefix) => {
                    let prefix = if prefix.starts_with("refs/") || prefix.is_empty() {
                        prefix.to_string()
                    } else {
                        format!("refs/heads/{prefix}")
                    };
                    full.starts_with(&prefix)
                }
                None => canonical_git_ref(pat).is_ok_and(|p| p == full),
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
            "/$/git-sync/{ds}/remotes/{remote}/runs/{id}",
            get(get_manual_run),
        )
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

fn write_config_to_disk(root: &FsPath, bytes: &[u8]) -> ApiResult<()> {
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
    if let Err(e) = f.write_all(bytes).and_then(|_| f.sync_all()) {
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
    // the rename lasts once the directory entry is on disk
    fs::File::open(root)
        .and_then(|d| d.sync_all())
        .map_err(|e| {
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("sync the dataset directory: {e}"),
            )
        })?;
    Ok(())
}

fn load_config(st: &AppState, ds: &sparkles::Dataset) -> ApiResult<GitSyncConfig> {
    if let Some(root) = ds.store().root() {
        read_config_from_disk(root)
    } else {
        Ok(st
            .git_sync
            .memory_configs
            .lock()
            .get(&ds.store().dataset_id())
            .cloned()
            .unwrap_or_default())
    }
}

fn save_config(
    st: &AppState,
    ds: &sparkles::Dataset,
    cfg: &GitSyncConfig,
    bytes: &[u8],
) -> ApiResult<()> {
    if let Some(root) = ds.store().root() {
        write_config_to_disk(root, bytes)
    } else {
        st.git_sync
            .memory_configs
            .lock()
            .insert(ds.store().dataset_id(), cfg.clone());
        Ok(())
    }
}

/// Ensure durable jobs (`339`) are enabled on `ds` and every `git-import` definition named
/// by `cfg` is registered with the pinned worker and submitter, without disturbing other
/// definitions. Definitions of remotes removed from the config stay registered.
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
    let wanted = Definition::git_import();
    for def_name in needed {
        match settings.definitions.get(&def_name) {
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
            Some(existing) if *existing == wanted => {}
            _ => {
                settings.definitions.insert(def_name, wanted.clone());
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
    let cfg = blocking(move || load_config(&st_clone, &ds.dataset)).await?;
    Ok(Json(cfg))
}

async fn put_config(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    AdminBody(bytes): AdminBody,
) -> ApiResult<Json<GitSyncConfig>> {
    writable(&st)?;
    // A remote's webhook runs write its tracking and target branches under Git sync's
    // own authority, so configuring one needs admin on every branch and graph.
    if !p.admin_everywhere(&name) {
        return Err(err_code(
            StatusCode::FORBIDDEN,
            "git-sync-needs-full-admin",
            format!("configuring Git sync needs admin on every branch and graph of /{name}"),
        ));
    }
    let cfg = GitSyncConfig::from_slice(&bytes)
        .map_err(|(status, code, msg)| err_code(status, code, msg))?;
    // What is saved is what later reads must accept, so its size is checked as written.
    let saved = serde_json::to_vec_pretty(&cfg)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if saved.len() > MAX_CONFIG_BYTES {
        return Err(err_code(
            StatusCode::PAYLOAD_TOO_LARGE,
            "config-too-large",
            format!("the saved git-sync config would exceed {MAX_CONFIG_BYTES} bytes"),
        ));
    }
    if !cfg.remotes.is_empty() {
        let Some(root) = st.git_sync.root() else {
            return Err(err_code(
                StatusCode::FORBIDDEN,
                "git-sync-disabled",
                "server-side Git sync needs the operator to start the server with --git-sync-root",
            ));
        };
        for (remote, r) in &cfg.remotes {
            resolve_repo(&root, &r.repo_path).map_err(|why| {
                err_code(
                    StatusCode::BAD_REQUEST,
                    "invalid-request",
                    format!("remotes.{remote}: {why}"),
                )
            })?;
        }
    }
    let ds = main_dataset(&st, &name)?;
    let st_clone = Arc::clone(&st);
    let cfg_clone = cfg.clone();
    blocking(move || {
        // A file this release cannot read is not replaced: its writer may hold settings
        // that this config would silently drop.
        load_config(&st_clone, &ds.dataset).map_err(|_| {
            err_code(
                StatusCode::CONFLICT,
                "unsupported-format-version",
                "the saved git-sync.json cannot be read by this release and is not replaced",
            )
        })?;
        ensure_job_definitions(&ds.dataset, &cfg_clone)?;
        save_config(&st_clone, &ds.dataset, &cfg_clone, &saved)?;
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
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GitImportJobPayload {
    remote: String,
    git_ref: String,
    /// The principal of a manual trigger, whose grants are checked again when the run
    /// executes. Webhook runs carry the configured signing secret's authority instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    requested_by: Option<String>,
    /// The commit a webhook delivery announced. The run imports the ref's current tip,
    /// and its result names both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expected_sha: Option<String>,
}

fn submitter() -> Caller {
    Caller::admin(NamedNode::new_unchecked(GIT_IMPORT_SUBMITTER))
}

fn worker() -> Caller {
    Caller::admin(NamedNode::new_unchecked(GIT_IMPORT_WORKER))
}

/// The grants a manual trigger needs: unrestricted write on the dataset and the tracking
/// branch, and F09's merge grants on the tracking and target branches when `policy` merges.
fn authorize_trigger(
    p: &Principal,
    ds: &str,
    tracking: &str,
    target: &str,
    policy: GitMergePolicy,
) -> ApiResult<()> {
    use crate::http::branches::{check, whole};
    check(p, ds, MAIN, Level::Write, Some(Endpoint::Update))?;
    whole(p, ds, MAIN)?;
    check(p, ds, tracking, Level::Write, Some(Endpoint::Update))?;
    whole(p, ds, tracking)?;
    if policy != GitMergePolicy::None {
        check(p, ds, tracking, Level::Read, Some(Endpoint::Merge))?;
        check(p, ds, target, Level::Write, Some(Endpoint::Merge))?;
        whole(p, ds, target)?;
    }
    Ok(())
}

fn receipt(
    location: String,
    submitted: &sparkles::jobs::Submitted,
    remote: &str,
    git_ref: &str,
    tracking_branch: &str,
) -> axum::response::Response {
    let status = if submitted.replayed {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    (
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
        .into_response()
}

/// A job idempotency key from `parts`, collision-resistant and within the key limit.
fn derived_key(kind: &str, parts: &[&[u8]]) -> String {
    let mut h = Sha256::new();
    for part in parts {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part);
    }
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    format!("git-sync:{kind}:{hex}")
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
    if !crate::jobs::has_durable_identity(&p) {
        return Err(err_code(
            StatusCode::FORBIDDEN,
            "durable-identity-required",
            "a sync runs later, so it needs a credential whose grants the server can check again then (a user, a configured token or the local principal)",
        ));
    }
    let ds = main_dataset(&st, &name)?;
    let st_clone = Arc::clone(&st);
    let name_clone = name.clone();
    let remote_clone = remote.clone();
    let requester = crate::evidence::principal_iri(&p);

    let (submitted, git_ref, tracking_branch) = blocking(move || {
        let cfg = load_config(&st_clone, &ds.dataset)?;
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
        let full = canonical_git_ref(&git_ref)
            .map_err(|e| err_code(StatusCode::BAD_REQUEST, e.code(), e.to_string()))?;
        if !remote_cfg.allows_ref(&full) {
            return Err(err_code(
                StatusCode::FORBIDDEN,
                "ref-not-allowed",
                format!("git ref {full:?} is not allowed for remote {remote_clone:?}"),
            ));
        }
        let tracking = tracking_branch_name(&remote_clone, &full)
            .map_err(|e| err_code(StatusCode::BAD_REQUEST, e.code(), e.to_string()))?;
        let target = remote_cfg.target_branch.as_deref().unwrap_or(MAIN);
        authorize_trigger(&p, &name_clone, &tracking, target, remote_cfg.merge_policy)?;
        let idem_key = match req.idempotency_key {
            Some(k) if k.is_empty() || k.len() > MAX_IDEMPOTENCY_KEY_BYTES => {
                return Err(err_code(
                    StatusCode::BAD_REQUEST,
                    "invalid-request",
                    format!("idempotencyKey must be 1..={MAX_IDEMPOTENCY_KEY_BYTES} bytes"),
                ));
            }
            // the caller's key, scoped to the caller and the remote
            Some(k) => derived_key(
                "manual",
                &[
                    requester.as_str().as_bytes(),
                    remote_clone.as_bytes(),
                    k.as_bytes(),
                ],
            ),
            None => format!("git-sync:manual:{}", Uuid::new_v4()),
        };
        let payload = serde_json::to_value(GitImportJobPayload {
            remote: remote_clone.clone(),
            git_ref: full.clone(),
            requested_by: Some(requester.as_str().to_string()),
            expected_sha: None,
        })
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let mut sub = Submission::new(remote_cfg.job_definition(), payload, &idem_key);
        sub.message = Some(format!("git sync {remote_clone} {full}"));
        let s = ds.dataset.jobs().submit(&sub, &submitter())?;
        Ok((s, full, tracking))
    })
    .await?;

    if !submitted.replayed {
        st.git_sync.wake.notify_one();
    }
    // the requester reads the run through the Git sync route, which recognizes the
    // run they asked for
    let location = format!(
        "/$/git-sync/{name}/remotes/{remote}/runs/{}?ref={}",
        submitted.run,
        query_escape(&git_ref)
    );
    Ok(receipt(
        location,
        &submitted,
        &remote,
        &git_ref,
        &tracking_branch,
    ))
}

/// Percent-encode `s` for a query value, keeping only unreserved bytes and `/`.
fn query_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[derive(Deserialize)]
struct ManualRunQuery {
    #[serde(rename = "ref")]
    git_ref: String,
}

/// `GET /$/git-sync/{ds}/remotes/{remote}/runs/{id}?ref=`: a manual sync's run, for the
/// caller who asked for it and for admins of the whole dataset. The run must be a manual
/// trigger of this remote and ref, as its stored payload records, so webhook runs and
/// runs of other remotes or refs answer `404` to every caller, and so does the run of
/// another requester to a caller who is not an admin.
async fn get_manual_run(
    State(st): St,
    Path((name, remote, run)): Path<(String, String, String)>,
    axum::extract::Query(q): axum::extract::Query<ManualRunQuery>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    let ds = main_dataset(&st, &name)?;
    let not_found = || err(StatusCode::NOT_FOUND, format!("no such run {run}"));
    let id: Uuid = run.parse().map_err(|_| not_found())?;
    let full = canonical_git_ref(&q.git_ref).map_err(|_| not_found())?;
    let everywhere = p.admin_everywhere(&name);
    let requester = crate::evidence::principal_iri(&p);
    let found = blocking(move || {
        let jobs = ds.dataset.jobs();
        let Some(view) = jobs.get(id, &submitter())? else {
            return Ok(None);
        };
        let payload = jobs.payload(id, &submitter())?;
        Ok(Some((view, payload)))
    })
    .await?;
    let Some((view, Some(payload))) = found else {
        return Err(not_found());
    };
    if view.kind != KIND_GIT_IMPORT || view.principal != GIT_IMPORT_SUBMITTER {
        return Err(not_found());
    }
    let Ok(payload) = serde_json::from_value::<GitImportJobPayload>(payload) else {
        return Err(not_found());
    };
    let Some(requested_by) = payload.requested_by.as_deref() else {
        return Err(not_found());
    };
    if payload.remote != remote || payload.git_ref != full {
        return Err(not_found());
    }
    if !(everywhere || requested_by == requester.as_str()) {
        return Err(not_found());
    }
    Ok(Json(json!(view)))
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

/// What a verified delivery's signature covers, from which its job key is derived.
#[derive(Debug, PartialEq, Eq)]
enum Signed {
    /// A GitHub delivery: the body alone is signed, so the key comes from the body.
    Body,
    /// A Standard Webhooks delivery: its signed `webhook-id`.
    Id(String),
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
        .filter(|s| !s.is_empty() && s.len() <= 256)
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
) -> Result<Signed, &'static str> {
    let github =
        |headers: &HeaderMap| verify_github_signature(secret, headers, body).map(|()| Signed::Body);
    let standard = |headers: &HeaderMap| {
        verify_standard_signature(secret, headers, body, wh.max_timestamp_skew_secs, now_secs)
            .map(Signed::Id)
    };
    match wh.signature_scheme {
        WebhookSignatureScheme::Github => github(headers),
        WebhookSignatureScheme::Standard => standard(headers),
        WebhookSignatureScheme::Auto => {
            if headers.contains_key("x-hub-signature-256") {
                github(headers)
            } else if headers.contains_key("webhook-signature") {
                standard(headers)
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

#[derive(Deserialize)]
struct WebhookPushPayload {
    #[serde(rename = "ref", default)]
    git_ref: Option<String>,
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    deleted: bool,
}

/// The one answer to an unauthenticated delivery, whatever was wrong: an unknown dataset
/// or remote, a disabled webhook, an unresolvable secret or a bad signature.
fn unauthenticated() -> crate::http::ApiError {
    err_code(
        StatusCode::UNAUTHORIZED,
        "invalid-webhook-signature",
        "the webhook delivery could not be authenticated",
    )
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
    let ds = main_dataset(&st, &name).map_err(|_| unauthenticated())?;

    let st_clone = Arc::clone(&st);
    let remote_clone = remote.clone();
    let ds_clone = Arc::clone(&ds);
    let found = blocking(move || {
        let cfg = load_config(&st_clone, &ds_clone.dataset)?;
        let Some(remote_cfg) = cfg.remotes.get(&remote_clone).cloned() else {
            return Ok(None);
        };
        let Some(wh) = remote_cfg.webhook.as_ref().filter(|w| w.enabled) else {
            return Ok(None);
        };
        let Ok(secret) = crate::notify::read_secret(&st_clone, &wh.signing_secret.secret) else {
            return Ok(None);
        };
        Ok(Some((remote_cfg, secret)))
    })
    .await
    .map_err(|_| unauthenticated())?;
    let Some((remote_cfg, secret)) = found else {
        return Err(unauthenticated());
    };
    let wh = remote_cfg.webhook.as_ref().expect("checked above");
    let signed = verify_webhook_signature(wh, &secret, &headers, &body, unix_now_secs())
        .map_err(|_| unauthenticated())?;

    // Event filtering, after the signature is verified. GitHub signs only the body, so
    // a run needs a push event and a body that names its ref, and the event header alone
    // cannot turn another signed body into one.
    let event = headers.get("x-github-event").and_then(|v| v.to_str().ok());
    if matches!(signed, Signed::Body) && event.is_none() {
        return Ok((
            StatusCode::OK,
            Json(json!({ "ignored": true, "reason": "unsupported-event" })),
        )
            .into_response());
    }
    if let Some(event) = event {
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
    if matches!(signed, Signed::Body) && (push.git_ref.is_none() || push.after.is_none()) {
        return Ok((
            StatusCode::OK,
            Json(json!({ "ignored": true, "reason": "not-a-push" })),
        )
            .into_response());
    }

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
    let full = canonical_git_ref(&git_ref)
        .map_err(|e| err_code(StatusCode::BAD_REQUEST, e.code(), e.to_string()))?;
    if !remote_cfg.allows_ref(&full) {
        return Ok((
            StatusCode::OK,
            Json(json!({ "ignored": true, "reason": "ref-not-allowed", "gitRef": full })),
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
    let tracking_branch = tracking_branch_name(&remote, &full)
        .map_err(|e| err_code(StatusCode::BAD_REQUEST, e.code(), e.to_string()))?;

    // The replay key covers only what the signature authenticates: a GitHub body, or a
    // Standard Webhooks id. A changed unsigned header cannot make a new run.
    let idem_key = match &signed {
        Signed::Body => derived_key("github", &[remote.as_bytes(), &body]),
        Signed::Id(id) => derived_key("standard", &[remote.as_bytes(), id.as_bytes()]),
    };
    let payload = serde_json::to_value(GitImportJobPayload {
        remote: remote.clone(),
        git_ref: full.clone(),
        requested_by: None,
        expected_sha: push.after.map(|s| s.to_ascii_lowercase()),
    })
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut submission = Submission::new(remote_cfg.job_definition(), payload, &idem_key);
    submission.message = Some(format!("git webhook {remote} {full}"));
    let submitted =
        blocking(move || Ok(ds.dataset.jobs().submit(&submission, &submitter())?)).await?;

    if !submitted.replayed {
        st.git_sync.wake.notify_one();
    }
    let location = format!("/$/jobs/{name}/{}", submitted.run);
    Ok(receipt(
        location,
        &submitted,
        &remote,
        &full,
        &tracking_branch,
    ))
}

/// Start the dispatcher that runs every dataset's due `git-import` runs: after a
/// submission, every [`TICK`], at startup for runs accepted before a restart, and when a
/// retry comes due.
pub fn spawn(st: &Arc<AppState>) {
    if st.read_only {
        return;
    }
    let weak = Arc::downgrade(st);
    let wake = st.git_sync.wake.clone();
    tokio::spawn(async move {
        loop {
            let notified = wake.notified();
            {
                let Some(st) = weak.upgrade() else { break };
                if st.phase() == crate::obs::Phase::Draining {
                    break;
                }
                if st.phase() == crate::obs::Phase::Ready {
                    dispatch(&st).await;
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(TICK) => {}
                _ = notified => {}
            }
        }
    });
}

/// Find the datasets with due runs and start a drain for each one not already running.
async fn dispatch(st: &Arc<AppState>) {
    let probe = Arc::clone(st);
    let due = tokio::task::spawn_blocking(move || {
        let mut due = Vec::new();
        for (name, ds) in probe.datasets() {
            if probe.git_sync.busy.lock().contains(&name) {
                continue;
            }
            match due_definitions(&ds.dataset) {
                Ok(defs) if !defs.is_empty() => due.push((name, ds, defs)),
                Ok(_) => {}
                Err(e) => tracing::debug!(target: "sparkles::git_sync", dataset = %name, error = %e, "git sync: no due check"),
            }
        }
        due
    })
    .await
    .unwrap_or_default();
    for (name, ds, defs) in due {
        if !st.git_sync.busy.lock().insert(name.clone()) {
            continue;
        }
        let st = Arc::clone(st);
        tokio::task::spawn_blocking(move || {
            drain(&st, &name, &ds.dataset, &defs);
            st.git_sync.busy.lock().remove(&name);
        });
    }
}

/// The `git-import` definitions of `ds` that have a run to claim now, read without
/// writing: a queued run, a retry whose wait is over, or a lease that expired.
fn due_definitions(ds: &sparkles::Dataset) -> sparkles::Result<Vec<String>> {
    let jobs = ds.jobs();
    let settings = jobs.settings()?.settings;
    if !settings.enabled {
        return Ok(Vec::new());
    }
    let defs: Vec<String> = settings
        .definitions
        .iter()
        .filter(|(_, d)| d.kind == KIND_GIT_IMPORT && d.enabled)
        .map(|(n, _)| n.clone())
        .collect();
    if defs.is_empty() {
        return Ok(Vec::new());
    }
    // a read of the run headers only, with the claim's notion of due
    if jobs.has_due(&defs, &worker())? {
        return Ok(defs);
    }
    Ok(Vec::new())
}

/// Claim and run `defs`' runs of `ds` until none is due.
fn drain(st: &Arc<AppState>, name: &str, ds: &sparkles::Dataset, defs: &[String]) {
    let w = worker();
    loop {
        if st.phase() != crate::obs::Phase::Ready {
            return;
        }
        match ds.jobs().claim(defs, &w) {
            Ok(Some(job)) => execute_claimed_job(st, name, ds, job),
            Ok(None) => return,
            Err(e) => {
                tracing::warn!(target: "sparkles::git_sync", dataset = %name, error = %e, "git sync: claim failed");
                return;
            }
        }
    }
}

/// How a run ended, before it is recorded.
enum Ending {
    Done(Box<sparkles::git::GitImportReport>),
    Failed { transient: bool, reason: String },
}

fn fail_now(reason: impl Into<String>) -> Ending {
    Ending::Failed {
        transient: false,
        reason: reason.into(),
    }
}

fn execute_claimed_job(st: &Arc<AppState>, name: &str, ds: &sparkles::Dataset, job: Claimed) {
    let version = Arc::new(AtomicU64::new(job.version));
    let ending = run_job(st, name, ds, &job, &version);
    let w = worker();
    let expected = Some(version.load(Ordering::Acquire));
    match ending {
        Ending::Done(report) => {
            let mut p = Publication::new(Uuid::new_v4());
            p.expected_version = expected;
            p.checkpoint = Some(report.git_sha.clone());
            let requested = job
                .payload
                .get("expectedSha")
                .and_then(J::as_str)
                .filter(|s| *s != report.git_sha)
                .map(|s| format!(", delivery announced {}", &s[..12.min(s.len())]))
                .unwrap_or_default();
            p.message = Some(format!(
                "git-import {} {} -> {} (head {}{requested})",
                report.git_ref,
                &report.git_sha[..12],
                report.tracking_branch,
                report.tracking_head_seq,
            ));
            if let Err(e) = ds.jobs().publish(job.run, &job.token, &p, &w) {
                tracing::warn!(target: "sparkles::git_sync", dataset = %name, run = %job.run, error = %e, "git sync: the result was not recorded");
            }
        }
        Ending::Failed { transient, reason } => {
            let f = Failure {
                transient,
                reason: truncate_diagnostic(&reason),
                retry_after_ms: None,
            };
            if let Err(e) = ds.jobs().fail(job.run, &job.token, &f, expected, &w) {
                tracing::warn!(target: "sparkles::git_sync", dataset = %name, run = %job.run, error = %e, "git sync: the failure was not recorded");
            }
        }
    }
}

fn run_job(
    st: &Arc<AppState>,
    name: &str,
    ds: &sparkles::Dataset,
    job: &Claimed,
    version: &Arc<AtomicU64>,
) -> Ending {
    if job.kind != KIND_GIT_IMPORT || job.kind_version != 1 {
        return fail_now(format!(
            "the git sync worker does not run kind {} version {}",
            job.kind, job.kind_version
        ));
    }
    // Only the Git sync routes submit these runs, under their own principal, and a run
    // without a requester then carries webhook authority.
    match ds.jobs().get(job.run, &worker()) {
        Ok(Some(view)) if view.principal == GIT_IMPORT_SUBMITTER => {}
        Ok(_) => return fail_now("the run was not submitted by Git sync"),
        Err(_) => {
            return Ending::Failed {
                transient: true,
                reason: "failed to read the run".into(),
            };
        }
    }
    let payload: GitImportJobPayload = match serde_json::from_value(job.payload.clone()) {
        Ok(p) => p,
        Err(e) => return fail_now(format!("invalid git-import job payload: {e}")),
    };
    // Everything the run does comes from the current configuration, not the payload.
    let cfg = match load_config(st, ds) {
        Ok(c) => c,
        Err(_) => {
            return Ending::Failed {
                transient: true,
                reason: "failed to load git-sync.json".into(),
            };
        }
    };
    let Some(remote_cfg) = cfg.remotes.get(&payload.remote) else {
        return fail_now(format!(
            "git-sync remote {:?} is no longer configured",
            payload.remote
        ));
    };
    if remote_cfg.job_definition() != job.definition {
        return fail_now("the remote no longer uses this job definition");
    }
    let Ok(full) = canonical_git_ref(&payload.git_ref) else {
        return fail_now("the run's git ref is invalid");
    };
    if !remote_cfg.allows_ref(&full) {
        return fail_now(format!(
            "git ref {full:?} is no longer allowed for this remote"
        ));
    }
    let target = remote_cfg
        .target_branch
        .clone()
        .unwrap_or_else(|| MAIN.to_string());
    if let Some(requester) = &payload.requested_by {
        let Ok(tracking) = tracking_branch_name(&payload.remote, &full) else {
            return fail_now("the run's git ref has no tracking branch");
        };
        let allowed = crate::jobs::durable_principal(st, requester).is_some_and(|p| {
            authorize_trigger(&p, name, &tracking, &target, remote_cfg.merge_policy).is_ok()
        });
        if !allowed {
            return fail_now("the requester no longer holds the grants this sync needs");
        }
    }
    let Some(root) = st.git_sync.root() else {
        return fail_now("server-side Git sync is off (no --git-sync-root)");
    };
    let repo = match resolve_repo(&root, &remote_cfg.repo_path) {
        Ok(r) => r,
        Err(why) => return fail_now(why),
    };

    // Before each dataset change, and while a long preparation runs, the lease is
    // renewed, which also fails when the run was cancelled or its lease expired, and the
    // renewed version is the one later publication and failure expect. Right before a
    // change publishes the lease is checked again without writing.
    let hook = lease_hook(ds.jobs(), job.run, job.token.clone(), Arc::clone(version));
    let opts = GitImportOptions {
        remote: payload.remote.clone(),
        git_ref: full,
        tracking_ref_name: None,
        fetch_remote: remote_cfg.fetch_remote.clone(),
        target_branch: Some(target),
        merge_policy: remote_cfg.merge_policy,
        conflict_scope: remote_cfg.conflict_scope.into(),
        on_conflict: remote_cfg.on_conflict.map(Into::into),
        read_options: ReadOptions::default(),
        git_timeout: GIT_TIMEOUT,
        require_configured_remote: true,
        before_effect: Some(hook),
        ..GitImportOptions::default()
    };
    match sparkles::git::import_git_ref(ds, &repo, &opts) {
        Ok(report) => Ending::Done(Box::new(report)),
        Err(e) => {
            let transient = match &e {
                GitError::GitCommand { .. } | GitError::Timeout(_) | GitError::Io { .. } => true,
                GitError::Store(s) => matches!(
                    s,
                    sparkles::Error::Conflict(_)
                        | sparkles::Error::PreconditionFailed(_)
                        | sparkles::Error::WriterBusy
                ),
                _ => false,
            };
            Ending::Failed {
                transient,
                reason: format!("{}: {}", e.code(), e.public_reason()),
            }
        }
    }
}

/// The import hook of a run's lease: [`GitImportStage::Publish`] checks the lease without
/// writing, since that stage runs inside a commit and with target `main` under the
/// writer that a renewal needs, and every other stage renews it.
fn lease_hook(
    jobs: sparkles::jobs::Jobs,
    run: Uuid,
    token: String,
    version: Arc<AtomicU64>,
) -> GitEffectHook {
    GitEffectHook(Arc::new(move |stage: GitImportStage| {
        let v = version.load(Ordering::Acquire);
        let lost = |e: sparkles::Error| GitError::Aborted(format!("the run's lease is gone: {e}"));
        if stage == GitImportStage::Publish {
            return jobs
                .check_lease_live(run, &token, Some(v), &worker())
                .map_err(lost);
        }
        let r = jobs
            .renew(run, &token, None, Some(v), &worker())
            .map_err(lost)?;
        version.store(r.version, Ordering::Release);
        Ok(())
    }))
}

fn truncate_diagnostic(s: &str) -> String {
    s.chars().take(500).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::router;
    use crate::notify::sign::standard;
    use crate::state::DbType;
    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::HeaderValue;
    use oxrdf::{GraphName, Literal, Quad};
    use sparkles::git::{
        GitExportOptions, collect_dataset_quads, datasets_isomorphic, export_branch_to_git,
    };
    use sparkles::store::{Store, StoreOptions};
    use tower::ServiceExt;

    const SECRET: &str = "whsec_test_git_sync_secret";

    fn quad(s: &str, label: &str) -> Quad {
        Quad::new(
            NamedNode::new_unchecked(s),
            NamedNode::new_unchecked("http://www.w3.org/2000/01/rdf-schema#label"),
            Literal::new_simple_literal(label),
            GraphName::DefaultGraph,
        )
    }

    /// A source dataset and its export to `<root>/<rel>`.
    struct Source {
        _dir: tempfile::TempDir,
        ds: sparkles::Dataset,
        repo: PathBuf,
    }

    impl Source {
        fn new(root: &FsPath, rel: &str, quads: &[Quad]) -> Source {
            let dir = tempfile::tempdir().unwrap();
            let ds = sparkles::Dataset::from_store(
                Store::open(&dir.path().join("src"), StoreOptions::default()).unwrap(),
            );
            let repo = root.join(rel);
            fs::create_dir_all(&repo).unwrap();
            let s = Source {
                _dir: dir,
                ds,
                repo,
            };
            s.add(quads);
            s
        }

        fn add(&self, quads: &[Quad]) -> String {
            self.ds
                .transaction(|tx| {
                    for q in quads {
                        tx.insert(q.as_ref())?;
                    }
                    Ok(())
                })
                .unwrap();
            export_branch_to_git(&self.ds, &self.repo, &GitExportOptions::default())
                .unwrap()
                .head_git_sha
        }
    }

    struct Server {
        _dir: tempfile::TempDir,
        root: tempfile::TempDir,
        state: Arc<AppState>,
        app: Router,
    }

    fn server_with(state: AppState, dir: tempfile::TempDir) -> Server {
        let root = tempfile::tempdir().unwrap();
        state
            .git_sync
            .set_root(Some(fs::canonicalize(root.path()).unwrap()));
        state.attach("vocab", DbType::Persistent, None).unwrap();
        let secrets_dir = state.settings.server.secrets_dir().unwrap();
        fs::create_dir_all(&secrets_dir).unwrap();
        fs::write(secrets_dir.join("gh-vocab-hook"), SECRET).unwrap();
        state.set_phase(crate::obs::Phase::Ready);
        let state = Arc::new(state);
        let app = router(state.clone());
        Server {
            _dir: dir,
            root,
            state,
            app,
        }
    }

    fn server() -> Server {
        let dir = tempfile::tempdir().unwrap();
        let state =
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
        server_with(state, dir)
    }

    async fn call(
        app: &Router,
        method: &str,
        uri: &str,
        headers: &[(&str, String)],
        body: Vec<u8>,
    ) -> (StatusCode, J, Option<String>) {
        let mut req = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            req = req.header(*k, v);
        }
        if !body.is_empty() {
            req = req.header("content-type", "application/json");
        }
        let res = app
            .clone()
            .oneshot(req.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let loc = res
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(J::Null),
            loc,
        )
    }

    fn remote(rel: &str) -> J {
        json!({
            "repoPath": rel,
            "defaultRef": "main",
            "mergePolicy": "fast-forward",
            "webhook": {
                "enabled": true,
                "signingSecret": { "secret": "gh-vocab-hook" },
                "signatureScheme": "auto"
            }
        })
    }

    async fn put_config(app: &Router, remotes: J) -> (StatusCode, J) {
        let body = json!({ "formatVersion": 1, "remotes": remotes }).to_string();
        let (s, j, _) = call(
            app,
            "PUT",
            "/$/git-sync/vocab/config",
            &[],
            body.into_bytes(),
        )
        .await;
        (s, j)
    }

    /// Astra r2 12: a real response body matches the OpenAPI document's schema.
    fn matches_document(method: &str, path: &str, status: &str, body: &J) {
        let doc = crate::openapi::build("test");
        let schema = &doc["paths"][path][method]["responses"][status]["content"]["application/json"]
            ["schema"];
        assert!(!schema.is_null(), "{method} {path} {status} has no schema");
        if let Some(why) = crate::openapi::contract_tests::mismatch(&doc, schema, body, "body") {
            panic!("{method} {path} {status}: {why}\n{body}");
        }
    }

    const WEBHOOK: &str = "/$/git-sync/{ds}/webhook/{remote}";

    fn github_headers(body: &[u8], delivery: &str) -> Vec<(&'static str, String)> {
        let mac = hmac_sha256(SECRET.as_bytes(), body);
        let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        vec![
            ("x-github-event", "push".into()),
            ("x-github-delivery", delivery.into()),
            ("x-hub-signature-256", format!("sha256={hex}")),
        ]
    }

    async fn push(
        app: &Router,
        remote: &str,
        sha: &str,
        delivery: &str,
    ) -> (StatusCode, J, Option<String>) {
        let body = json!({"ref": "refs/heads/main", "after": sha})
            .to_string()
            .into_bytes();
        let h = github_headers(&body, delivery);
        call(
            app,
            "POST",
            &format!("/$/git-sync/vocab/webhook/{remote}"),
            &h,
            body,
        )
        .await
    }

    async fn wait_run(app: &Router, loc: &str) -> J {
        for _ in 0..400 {
            let (s, j, _) = call(app, "GET", loc, &[], Vec::new()).await;
            assert_eq!(s, StatusCode::OK, "{j}");
            if matches!(
                j["state"].as_str(),
                Some("succeeded" | "failed" | "retry-wait")
            ) {
                return j;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("run {loc} did not finish");
    }

    #[test]
    fn config_refuses_unknown_version_inline_secret_urls_and_escapes() {
        let (_, code, _) =
            GitSyncConfig::from_slice(br#"{"formatVersion": 99, "remotes": {}}"#).unwrap_err();
        assert_eq!(code, "unsupported-format-version");
        let inline = br#"{"formatVersion": 1, "remotes": {"origin": {"repoPath": "r",
            "webhook": {"enabled": true, "signingSecret": "super-secret-plaintext"}}}}"#;
        let (_, code, msg) = GitSyncConfig::from_slice(inline).unwrap_err();
        assert_eq!(code, "invalid-request");
        assert!(!msg.contains("super-secret-plaintext"), "{msg}");
        for remote in [
            json!({"repoPath": "/abs/repo"}),
            json!({"repoPath": "../up"}),
            json!({"repoPath": "a/../b"}),
            json!({"repoPath": "r", "fetchRemote": "https://user:pw@example.org/x.git"}),
            json!({"repoPath": "r", "fetchRemote": "ext::sh -c id"}),
            json!({"repoPath": "r", "targetBranch": "git/origin/main"}),
            json!({"repoPath": "r", "defaultRef": "refs/notes/x"}),
            json!({"repoPath": "r", "allowedRefs": ["refs/heads/*x*"]}),
        ] {
            let body = json!({"formatVersion": 1, "remotes": {"origin": remote}}).to_string();
            assert!(
                GitSyncConfig::from_slice(body.as_bytes()).is_err(),
                "{remote}"
            );
        }
        let ok = json!({"formatVersion": 1, "remotes": {"origin": {"repoPath": "team/vocab",
            "fetchRemote": "upstream", "allowedRefs": ["main", "refs/tags/*"]}}});
        let cfg = GitSyncConfig::from_slice(ok.to_string().as_bytes()).unwrap();
        let r = &cfg.remotes["origin"];
        assert!(r.allows_ref("main") && r.allows_ref("refs/heads/main"));
        assert!(r.allows_ref("refs/tags/v1"));
        assert!(!r.allows_ref("refs/heads/tags/v1") && !r.allows_ref("dev"));
    }

    #[test]
    fn signatures_and_derived_keys() {
        let body =
            br#"{"ref":"refs/heads/main","after":"0123456789abcdef0123456789abcdef01234567"}"#;
        let wh = GitWebhookConfig {
            enabled: true,
            signing_secret: SecretRef {
                secret: "gh-hook".into(),
            },
            signature_scheme: WebhookSignatureScheme::Auto,
            max_timestamp_skew_secs: 300,
            job_definition: DEFAULT_JOB_DEFINITION.into(),
        };
        let mut h = HeaderMap::new();
        for (k, v) in github_headers(body, "deliv-1") {
            h.insert(k, HeaderValue::from_str(&v).unwrap());
        }
        assert_eq!(
            verify_webhook_signature(&wh, SECRET, &h, body, 1_700_000_000).unwrap(),
            Signed::Body
        );
        assert!(verify_webhook_signature(&wh, SECRET, &h, b"{}", 1_700_000_000).is_err());
        let now = 1_700_000_000i64;
        let sig = standard(&key_of(SECRET), "msg_1", now, body);
        let mut sh = HeaderMap::new();
        sh.insert("webhook-id", HeaderValue::from_static("msg_1"));
        sh.insert(
            "webhook-timestamp",
            HeaderValue::from_str(&now.to_string()).unwrap(),
        );
        sh.insert("webhook-signature", HeaderValue::from_str(&sig).unwrap());
        assert_eq!(
            verify_webhook_signature(&wh, SECRET, &sh, body, now + 10).unwrap(),
            Signed::Id("msg_1".into())
        );
        assert!(verify_webhook_signature(&wh, SECRET, &sh, body, now + 301).is_err());
        // keys never collide by truncation or dropped characters
        let long = "x".repeat(300);
        assert_ne!(
            derived_key("standard", &[b"origin", format!("{long}a").as_bytes()]),
            derived_key("standard", &[b"origin", format!("{long}b").as_bytes()])
        );
        assert_ne!(
            derived_key("standard", &[b"origin", b"a b"]),
            derived_key("standard", &[b"origin", b"ab"])
        );
        assert_ne!(
            derived_key("standard", &[b"ori", b"gin:x"]),
            derived_key("standard", &[b"origin", b":x"])
        );
        assert!(derived_key("github", &[b"o", &[0u8; 2048]]).len() <= MAX_IDEMPOTENCY_KEY_BYTES);
    }

    /// Webhooks and manual triggers over HTTP: refusal, replay keyed by the signed body,
    /// a dispatcher that runs the queued work, and repeated fast-forward syncs.
    #[tokio::test]
    async fn webhook_and_sync_end_to_end_over_http() {
        let srv = server();
        let src = Source::new(
            srv.root.path(),
            "vocab-repo",
            &[quad("http://example.org/T1", "one")],
        );
        let (s, j) = put_config(&srv.app, json!({ "origin": remote("vocab-repo") })).await;
        assert_eq!(s, StatusCode::OK, "{j}");

        // a bad signature, an unknown remote and an unknown dataset look the same
        let body = json!({"ref": "refs/heads/main"}).to_string().into_bytes();
        let bad = vec![
            ("x-github-event", "push".to_string()),
            ("x-hub-signature-256", format!("sha256={}", "0".repeat(64))),
        ];
        for uri in [
            "/$/git-sync/vocab/webhook/origin",
            "/$/git-sync/vocab/webhook/nope",
            "/$/git-sync/nope/webhook/origin",
        ] {
            let (s, j, _) = call(&srv.app, "POST", uri, &bad, body.clone()).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED, "{uri}");
            assert_eq!(j["code"], "invalid-webhook-signature", "{uri}: {j}");
        }

        // accepted before the dispatcher runs, as across a restart
        let head = run_git_head(&src.repo);
        let (s, j, loc) = push(&srv.app, "origin", &head, "delivery-100").await;
        assert_eq!(s, StatusCode::ACCEPTED, "{j}");
        assert_eq!(j["trackingBranch"], "git/origin/main");
        let loc = loc.unwrap();
        // the same signed body under another delivery id is a replay
        let (s, j2, _) = push(&srv.app, "origin", &head, "delivery-other").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(j2["replayed"], true);
        assert_eq!(j2["run"], j["run"]);
        matches_document("post", WEBHOOK, "202", &j);
        matches_document("post", WEBHOOK, "200", &j2);
        // Astra r2 13: saving the configuration again keeps a delivery's replay key
        let (s, _) = put_config(&srv.app, json!({ "origin": remote("vocab-repo") })).await;
        assert_eq!(s, StatusCode::OK);
        let (s, j3, _) = push(&srv.app, "origin", &head, "delivery-third").await;
        assert_eq!((s, &j3["run"]), (StatusCode::OK, &j["run"]), "{j3}");
        // a null target branch is saved as null and matches the document
        let mut nulled = remote("vocab-repo");
        nulled["targetBranch"] = J::Null;
        let (s, saved) = put_config(&srv.app, json!({ "origin": nulled })).await;
        assert_eq!(s, StatusCode::OK, "{saved}");
        let (s, got, _) = call(&srv.app, "GET", "/$/git-sync/vocab/config", &[], Vec::new()).await;
        assert_eq!(s, StatusCode::OK);
        assert!(got["remotes"]["origin"]["targetBranch"].is_null(), "{got}");
        matches_document("get", "/$/git-sync/{ds}/config", "200", &got);

        spawn(&srv.state);
        let run = wait_run(&srv.app, &loc).await;
        assert_eq!(run["state"], "succeeded", "{run}");
        let dst = srv.state.get("vocab").unwrap();
        assert!(datasets_isomorphic(
            collect_dataset_quads(&src.ds).unwrap(),
            collect_dataset_quads(&dst.dataset).unwrap()
        ));

        // a second and third push both fast-forward the untouched target (Sol 6)
        for (i, label) in ["two", "three"].iter().enumerate() {
            let sha = src.add(&[quad(&format!("http://example.org/T{}", i + 2), label)]);
            let (s, j, loc) = push(&srv.app, "origin", &sha, &format!("d-{label}")).await;
            assert_eq!(s, StatusCode::ACCEPTED, "{j}");
            let run = wait_run(&srv.app, &loc.unwrap()).await;
            assert_eq!(run["state"], "succeeded", "{run}");
        }
        assert!(datasets_isomorphic(
            collect_dataset_quads(&src.ds).unwrap(),
            collect_dataset_quads(&dst.dataset).unwrap()
        ));

        // the tracking branch is reachable through the encoded name (Sol 14)
        let (s, j, _) = call(
            &srv.app,
            "GET",
            "/$/branches/vocab/git%2Forigin%2Fmain",
            &[],
            Vec::new(),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{j}");
        // and no caller creates a branch under git/ (Opus P2-10)
        let (s, _, _) = call(
            &srv.app,
            "POST",
            "/$/branches/vocab",
            &[],
            json!({"name": "git/origin/evil"}).to_string().into_bytes(),
        )
        .await;
        assert!(s.is_client_error(), "{s}");

        // ping and a ref outside the allowlist are acknowledged without a run
        let ping = b"{}".to_vec();
        let mut h = github_headers(&ping, "ping-1");
        h[0].1 = "ping".into();
        let (s, j, _) = call(
            &srv.app,
            "POST",
            "/$/git-sync/vocab/webhook/origin",
            &h,
            ping,
        )
        .await;
        assert_eq!((s, j["event"].clone()), (StatusCode::OK, json!("ping")));
        matches_document("post", WEBHOOK, "200", &j);
        // Astra r2 16: a signed body that is not a push makes no run, whatever the
        // unsigned event header says
        let not_push = b"{\"zen\": \"ok\"}".to_vec();
        let h = github_headers(&not_push, "not-push-1");
        let (s, j, _) = call(
            &srv.app,
            "POST",
            "/$/git-sync/vocab/webhook/origin",
            &h,
            not_push.clone(),
        )
        .await;
        assert_eq!(
            (s, j["reason"].clone()),
            (StatusCode::OK, json!("not-a-push")),
            "{j}"
        );
        matches_document("post", WEBHOOK, "200", &j);
        let mut h = github_headers(&not_push, "not-push-2");
        h.remove(0);
        let (s, j, _) = call(
            &srv.app,
            "POST",
            "/$/git-sync/vocab/webhook/origin",
            &h,
            not_push,
        )
        .await;
        assert_eq!(
            (s, j["reason"].clone()),
            (StatusCode::OK, json!("unsupported-event")),
            "{j}"
        );
        let other = json!({"ref": "refs/heads/feature-x", "after": head})
            .to_string()
            .into_bytes();
        let h = github_headers(&other, "other-1");
        let (s, j, _) = call(
            &srv.app,
            "POST",
            "/$/git-sync/vocab/webhook/origin",
            &h,
            other,
        )
        .await;
        assert_eq!(
            (s, j["reason"].clone()),
            (StatusCode::OK, json!("ref-not-allowed"))
        );
        matches_document("post", WEBHOOK, "200", &j);

        // a manual sync, replayed by its key, and refused with a merge-policy override
        let body = json!({"idempotencyKey": "manual-1"})
            .to_string()
            .into_bytes();
        let (s, j, loc) = call(
            &srv.app,
            "POST",
            "/$/git-sync/vocab/remotes/origin/sync",
            &[],
            body.clone(),
        )
        .await;
        assert_eq!(s, StatusCode::ACCEPTED, "{j}");
        let (s, j2, _) = call(
            &srv.app,
            "POST",
            "/$/git-sync/vocab/remotes/origin/sync",
            &[],
            body,
        )
        .await;
        assert_eq!((s, j2["run"].clone()), (StatusCode::OK, j["run"].clone()));
        // Astra r4 1: the ref is unchanged and the job ledger has written since the last
        // sync, and the mirror is still found up to date under the fast-forward policy
        let run = wait_run(&srv.app, &loc.unwrap()).await;
        assert_eq!(run["state"], "succeeded", "{run}");
        assert!(datasets_isomorphic(
            collect_dataset_quads(&src.ds).unwrap(),
            collect_dataset_quads(&dst.dataset).unwrap()
        ));
        let (s, _, _) = call(
            &srv.app,
            "POST",
            "/$/git-sync/vocab/remotes/origin/sync",
            &[],
            json!({"mergePolicy": "merge"}).to_string().into_bytes(),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    fn run_git_head(repo: &FsPath) -> String {
        let out = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(repo)
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// Generic `/$/jobs` routes neither submit, claim nor retry Git sync runs (Sol 2).
    #[tokio::test]
    async fn generic_jobs_routes_refuse_git_import_runs() {
        let srv = server();
        let src = Source::new(srv.root.path(), "r", &[quad("http://example.org/a", "a")]);
        let (s, _) = put_config(&srv.app, json!({ "origin": remote("r") })).await;
        assert_eq!(s, StatusCode::OK);
        let head = run_git_head(&src.repo);
        let (s, _, loc) = push(&srv.app, "origin", &head, "d1").await;
        assert_eq!(s, StatusCode::ACCEPTED);
        let sub = json!({"definition": "git-sync", "idempotencyKey": "k1",
            "payload": {"remote": "origin", "gitRef": "refs/tags/anything"}});
        let (s, j, _) = call(
            &srv.app,
            "POST",
            "/$/jobs/vocab",
            &[],
            sub.to_string().into_bytes(),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{j}");
        let (s, _, _) = call(
            &srv.app,
            "POST",
            "/$/jobs/vocab/claim",
            &[],
            json!({}).to_string().into_bytes(),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (s, _, _) = call(
            &srv.app,
            "POST",
            "/$/jobs/vocab/claim",
            &[],
            json!({"definitions": ["git-sync"]})
                .to_string()
                .into_bytes(),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        // the queued webhook run is still there for the worker
        spawn(&srv.state);
        let run = wait_run(&srv.app, &loc.unwrap()).await;
        assert_eq!(run["state"], "succeeded", "{run}");
        let run_id = run["id"].as_str().unwrap();
        let (s, _, _) = call(
            &srv.app,
            "POST",
            &format!("/$/jobs/vocab/{run_id}/retry"),
            &[],
            json!({"idempotencyKey": "again"}).to_string().into_bytes(),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        // Astra r2 3: a schedule cannot stage Git sync runs, even as its submitter
        let recurring = json!({"definition": {
            "definition": "git-sync",
            "principal": GIT_IMPORT_SUBMITTER,
            "schedule": {"kind": "interval", "everyMs": 1000}
        }});
        let (s, j, _) = call(
            &srv.app,
            "PUT",
            "/$/jobs/vocab/recurring/sneaky",
            &[],
            recurring.to_string().into_bytes(),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{j}");
        // and the settings cannot reopen the definition to other principals
        let (s, settings, _) =
            call(&srv.app, "GET", "/$/jobs/vocab/settings", &[], Vec::new()).await;
        assert_eq!(s, StatusCode::OK);
        let mut opened = settings["settings"].clone();
        opened["definitions"]["git-sync"]["submitters"] = json!([]);
        opened["definitions"]["git-sync"]["workers"] = json!([]);
        let (s, j, _) = call(
            &srv.app,
            "PUT",
            "/$/jobs/vocab/settings",
            &[],
            opened.to_string().into_bytes(),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{j}");
    }

    /// Repositories stay under the operator's root, fetches name configured remotes,
    /// failures keep transport details out of the job ledger, and two remotes with their
    /// own definitions both run (Sol 3, 4, 15 and 16).
    #[tokio::test]
    async fn repository_policy_diagnostics_and_two_definitions() {
        let srv = server();
        let a = Source::new(srv.root.path(), "a", &[quad("http://example.org/a", "a")]);
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), srv.root.path().join("escape")).unwrap();
        let (s, j) = put_config(&srv.app, json!({ "origin": remote("escape") })).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{j}");
        let (s, _) = put_config(&srv.app, json!({ "origin": remote("missing") })).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);

        // a fetch from a remote whose URL holds a credential fails without echoing it
        let sentinel = "SENTINEL-c4f1e";
        let st = std::process::Command::new("git")
            .args([
                "remote",
                "add",
                "up",
                &format!("https://user:{sentinel}@127.0.0.1:9/x.git"),
            ])
            .current_dir(&a.repo)
            .status()
            .unwrap();
        assert!(st.success());
        let mut broken = remote("a");
        broken["fetchRemote"] = json!("up");
        broken["webhook"]["jobDefinition"] = json!("git-sync-up");
        let (s, j) = put_config(&srv.app, json!({ "origin": remote("a"), "up": broken })).await;
        assert_eq!(s, StatusCode::OK, "{j}");
        let head = run_git_head(&a.repo);
        let (_, _, loc_a) = push(&srv.app, "origin", &head, "a1").await;
        let (_, _, loc_up) = push(&srv.app, "up", &head, "up1").await;
        spawn(&srv.state);
        let run = wait_run(&srv.app, &loc_a.unwrap()).await;
        assert_eq!(run["state"], "succeeded", "{run}");
        let run = wait_run(&srv.app, &loc_up.unwrap()).await;
        assert_eq!(run["state"], "retry-wait", "{run}");
        let text = run.to_string();
        assert!(text.contains("git fetch failed"), "{text}");
        assert!(
            !text.contains(sentinel) && !text.contains("127.0.0.1"),
            "{text}"
        );

        // a config this release cannot read is not replaced, and GET reports it
        let ds = srv.state.get("vocab").unwrap();
        let path = ds
            .dataset
            .store()
            .root()
            .unwrap()
            .join(GIT_SYNC_CONFIG_FILE);
        fs::write(&path, br#"{"formatVersion": 2, "remotes": {}}"#).unwrap();
        let (s, j) = put_config(&srv.app, json!({})).await;
        assert_eq!(s, StatusCode::CONFLICT, "{j}");
        let (s, _, _) = call(&srv.app, "GET", "/$/git-sync/vocab/config", &[], Vec::new()).await;
        assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);
        // and a config that would exceed the limit once saved is refused
        fs::remove_file(&path).unwrap();
        let body = |refs: usize| {
            let many: serde_json::Map<String, J> = (0..MAX_REMOTES)
                .map(|i| {
                    let mut r = remote("a");
                    r["allowedRefs"] = json!(
                        (0..refs)
                            .map(|k| format!("refs/heads/b{i}-{k}-{}", "x".repeat(180)))
                            .collect::<Vec<_>>()
                    );
                    (format!("r{i}"), r)
                })
                .collect();
            json!({"formatVersion": 1, "remotes": many})
        };
        // The most refs per remote whose compact body fits, so that only the saved,
        // indented form is over the limit.
        let refs = (1..200)
            .rev()
            .find(|&n| body(n).to_string().len() <= MAX_CONFIG_BYTES)
            .unwrap();
        let config = body(refs);
        let compact = config.to_string();
        assert!(compact.len() <= MAX_CONFIG_BYTES);
        assert!(serde_json::to_vec_pretty(&config).unwrap().len() > MAX_CONFIG_BYTES);
        let (s, j, _) = call(
            &srv.app,
            "PUT",
            "/$/git-sync/vocab/config",
            &[],
            compact.into_bytes(),
        )
        .await;
        assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE, "{j}");
        assert_eq!(j["code"], "config-too-large", "{j}");
        assert!(!path.exists(), "a refused config is not written");
    }

    /// Without `--git-sync-root`, no remote can be configured.
    #[tokio::test]
    async fn sync_is_off_without_a_root() {
        let srv = server();
        srv.state.git_sync.set_root(None);
        let (s, j) = put_config(&srv.app, json!({ "origin": remote("r") })).await;
        assert_eq!(
            (s, j["code"].clone()),
            (StatusCode::FORBIDDEN, json!("git-sync-disabled"))
        );
    }

    /// A writer whose grants are limited to some graphs or branches cannot trigger a
    /// whole-dataset import and merge, while a full writer can (Sol 1, Opus P1-4).
    #[cfg(feature = "auth")]
    #[tokio::test]
    async fn scoped_writers_cannot_trigger_sync() {
        use base64::Engine as _;
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("auth.toml");
        let hash = crate::auth::hash_password_with("pw", 8, 1, 1).unwrap();
        fs::write(
            &cfg,
            format!(
                r#"version = 1
[[users]]
name = "admin"
password = "{hash}"
datasets = {{ vocab = "admin" }}

[[users]]
name = "full"
password = "{hash}"
datasets = {{ vocab = "write" }}

[[users]]
name = "graphs"
password = "{hash}"
[[users.grants]]
dataset = "vocab"
level = "write"
graphs = ["urn:g:one"]

[[users]]
name = "branchy"
password = "{hash}"
[[users.grants]]
dataset = "vocab"
level = "write"
branches = ["dev"]

[[users]]
name = "mainadmin"
password = "{hash}"
[[users.grants]]
dataset = "vocab"
level = "admin"
branches = ["main"]

[[users]]
name = "other"
password = "{hash}"
datasets = {{ vocab = "write" }}
"#
            ),
        )
        .unwrap();
        let mut state =
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
        state.auth = Some(Arc::new(
            crate::auth::Auth::open(&cfg, dir.path()).unwrap().0,
        ));
        let srv = server_with(state, dir);
        let _src = Source::new(srv.root.path(), "r", &[quad("http://example.org/a", "a")]);
        let basic = |u: &str| {
            vec![(
                "authorization",
                format!(
                    "Basic {}",
                    base64::engine::general_purpose::STANDARD.encode(format!("{u}:pw"))
                ),
            )]
        };
        let body = json!({ "formatVersion": 1, "remotes": { "origin": remote("r") } }).to_string();
        let (s, j, _) = call(
            &srv.app,
            "PUT",
            "/$/git-sync/vocab/config",
            &basic("admin"),
            body.into_bytes(),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{j}");
        for user in ["graphs", "branchy"] {
            let (s, j, _) = call(
                &srv.app,
                "POST",
                "/$/git-sync/vocab/remotes/origin/sync",
                &basic(user),
                Vec::new(),
            )
            .await;
            assert!(
                s == StatusCode::FORBIDDEN || s == StatusCode::NOT_FOUND,
                "{user}: {s} {j}"
            );
        }
        let (s, j, loc) = call(
            &srv.app,
            "POST",
            "/$/git-sync/vocab/remotes/origin/sync",
            &basic("full"),
            Vec::new(),
        )
        .await;
        assert_eq!(s, StatusCode::ACCEPTED, "{j}");
        // Astra r2 11: the requester reads the run, and another writer does not
        let loc = loc.unwrap();
        assert!(
            loc.starts_with("/$/git-sync/vocab/remotes/origin/runs/"),
            "{loc}"
        );
        let (s, run, _) = call(&srv.app, "GET", &loc, &basic("full"), Vec::new()).await;
        assert_eq!(s, StatusCode::OK, "{run}");
        assert_eq!(run["id"], j["run"], "{run}");
        let (s, _, _) = call(&srv.app, "GET", &loc, &basic("other"), Vec::new()).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _, _) = call(&srv.app, "GET", &loc, &basic("admin"), Vec::new()).await;
        assert_eq!(s, StatusCode::OK);
        let wrong_ref = loc.replace("ref=refs/heads/main", "ref=refs/heads/other");
        let (s, _, _) = call(&srv.app, "GET", &wrong_ref, &basic("full"), Vec::new()).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        // Astra r3 6: the coordinates bind an admin too, and a webhook run is no manual run
        let wrong_remote = loc.replace("/remotes/origin/", "/remotes/other/");
        for uri in [&wrong_ref, &wrong_remote] {
            let (s, j, _) = call(&srv.app, "GET", uri, &basic("admin"), Vec::new()).await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{uri}: {j}");
        }
        let head = run_git_head(&_src.repo);
        let (s, hook, _) = push(&srv.app, "origin", &head, "r3-admin").await;
        assert_eq!(s, StatusCode::ACCEPTED, "{hook}");
        let hook_run = format!(
            "/$/git-sync/vocab/remotes/origin/runs/{}?ref=refs/heads/main",
            hook["run"].as_str().unwrap()
        );
        let (s, j, _) = call(&srv.app, "GET", &hook_run, &basic("admin"), Vec::new()).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{j}");
        // Astra r2 2: an admin of `main` alone cannot configure remotes
        let body = json!({ "formatVersion": 1, "remotes": { "origin": remote("r") } }).to_string();
        let (s, j, _) = call(
            &srv.app,
            "PUT",
            "/$/git-sync/vocab/config",
            &basic("mainadmin"),
            body.into_bytes(),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{j}");
        assert_eq!(j["code"], "git-sync-needs-full-admin", "{j}");
    }

    /// Astra r3 3: the run's hook renews its lease before a change, checks it without
    /// writing right before a change publishes, and fails both once the run is cancelled.
    #[tokio::test]
    async fn the_lease_hook_renews_and_checks_without_writing() {
        let srv = server();
        let _src = Source::new(srv.root.path(), "r", &[quad("http://example.org/a", "a")]);
        let (s, j) = put_config(&srv.app, json!({ "origin": remote("r") })).await;
        assert_eq!(s, StatusCode::OK, "{j}");
        let (s, j, _) = call(
            &srv.app,
            "POST",
            "/$/git-sync/vocab/remotes/origin/sync",
            &[],
            Vec::new(),
        )
        .await;
        assert_eq!(s, StatusCode::ACCEPTED, "{j}");
        let ds = srv.state.get("vocab").unwrap().dataset.clone();
        let defs: Vec<String> = ds
            .jobs()
            .settings()
            .unwrap()
            .settings
            .definitions
            .iter()
            .filter(|(_, d)| d.kind == KIND_GIT_IMPORT)
            .map(|(n, _)| n.clone())
            .collect();
        let job = ds
            .jobs()
            .claim(&defs, &worker())
            .unwrap()
            .expect("a due run");
        let version = Arc::new(AtomicU64::new(job.version));
        let hook = lease_hook(ds.jobs(), job.run, job.token.clone(), Arc::clone(&version));
        let head = ds.store().head_commit().seq;
        (hook.0)(GitImportStage::Publish).unwrap();
        assert_eq!(
            ds.store().head_commit().seq,
            head,
            "the check writes nothing"
        );
        (hook.0)(GitImportStage::TrackingCommit).unwrap();
        assert!(version.load(Ordering::Acquire) > job.version, "renewed");
        // the import's ticker renews from a thread of its own
        let renewed = version.load(Ordering::Acquire);
        let ticker = hook.clone();
        std::thread::spawn(move || (ticker.0)(GitImportStage::Prepare))
            .join()
            .unwrap()
            .unwrap();
        assert!(
            version.load(Ordering::Acquire) > renewed,
            "renewed off the thread"
        );
        (hook.0)(GitImportStage::Publish).unwrap();
        ds.jobs().cancel(job.run, &submitter()).unwrap();
        for stage in [GitImportStage::Publish, GitImportStage::Merge] {
            let e = (hook.0)(stage).unwrap_err();
            assert_eq!(e.code(), "aborted", "{stage:?}: {e}");
        }
    }
}
