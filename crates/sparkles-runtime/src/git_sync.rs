//! Git ref sync configuration, inbound webhooks and the durable job worker (F25 Phase 3).
//!
//! Routes:
//! - `GET  /api/v1/datasets/{ds}/settings/git-sync` reads the dataset's versioned `git-sync.json` (admin).
//! - `PUT  /api/v1/datasets/{ds}/settings/git-sync` validates and saves it, and registers the dataset's
//!   `git-import` durable job definitions (admin).
//! - `POST /api/v1/datasets/{ds}/git-sync/remotes/{remote}/sync` enqueues a durable job that imports a
//!   configured ref onto `git/<remote>/<ref>` and applies the configured merge policy. The
//!   caller needs unrestricted write on the dataset, and F09's merge grants when the policy
//!   merges, and the grants are checked again when the job runs.
//! - `POST /api/v1/datasets/{ds}/git-sync/webhook/{remote}` takes a push delivery authenticated by
//!   HMAC-SHA256 (`X-Hub-Signature-256` or Standard Webhooks `webhook-signature`) and
//!   enqueues the same job, deduplicated by a key derived from the signed content.
//!
//! Each dataset reads repositories only under its assigned directory. Fetches
//! use only remote names configured in those repositories.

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
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

type St = State<Arc<AppState>>;

/// Supported on-disk format version of `git-sync.json`.
pub const GIT_SYNC_CONFIG_VERSION: u32 = 1;
/// On-disk filename inside a persistent dataset root.
pub const GIT_SYNC_CONFIG_FILE: &str = "git-sync.json";
/// Maximum serialized size of `git-sync.json` and config PUT bodies (1 MiB).
pub const MAX_CONFIG_BYTES: usize = sparkles::formats::GIT_SYNC_MAX_BYTES;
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

/// Distinct webhook admissions per remote in a rolling minute.
pub const WEBHOOK_LIMIT: usize = 30;
const WINDOW: Duration = Duration::from_secs(60);

#[derive(Default)]
enum Roots {
    #[default]
    Disabled,
    Shared(PathBuf),
    Datasets(HashMap<String, PathBuf>),
}

#[derive(Default)]
struct Admissions {
    recent: HashMap<(Uuid, String), Vec<Instant>>,
}

/// Process-local state of Git sync: the operator's repository root, the config of
/// in-memory datasets, and the dispatcher's wake-up and in-flight datasets.
#[derive(Default)]
pub struct GitSyncState {
    /// Config of in-memory datasets by dataset id (persistent ones use `<root>/git-sync.json`).
    memory_configs: Mutex<HashMap<Uuid, GitSyncConfig>>,
    /// Canonical repository directories selected by the operator.
    root: RwLock<Roots>,
    // Serialize admissions and claims for the same dataset. Never hold a lock
    // across a Git command, an import, or a network call.
    admissions: [Mutex<Admissions>; 32],
    /// Wakes the dispatcher after a submission.
    wake: Arc<tokio::sync::Notify>,
    /// Datasets whose runs this process is executing.
    busy: Mutex<HashSet<String>>,
}

impl GitSyncState {
    #[cfg(feature = "backup")]
    pub(crate) fn memory_config(&self, id: Uuid) -> Option<GitSyncConfig> {
        self.memory_configs.lock().get(&id).cloned()
    }

    /// Set the directory under which server-side imports may read repositories.
    pub fn set_root(&self, root: Option<PathBuf>) {
        *self.root.write() = root.map_or(Roots::Disabled, Roots::Shared);
    }

    /// Install an exclusive allowlist. Several datasets can share a tenant directory.
    pub fn set_dataset_roots(&self, mappings: &[String]) -> Result<(), String> {
        let mut roots = HashMap::new();
        for mapping in mappings {
            let Some((name, dir)) = mapping.split_once('=') else {
                return Err("expected DATASET=DIR".into());
            };
            if !crate::state::valid_name(name) || dir.is_empty() {
                return Err(format!("invalid Git sync mapping {mapping:?}"));
            }
            let path = fs::canonicalize(dir).map_err(|e| format!("{dir}: {e}"))?;
            if !path.is_dir() {
                return Err(format!("{dir} is not a directory"));
            }
            if roots.insert(name.to_string(), path).is_some() {
                return Err(format!("duplicate Git sync root for {name}"));
            }
        }
        *self.root.write() = Roots::Datasets(roots);
        Ok(())
    }

    fn root(&self, name: &str) -> Option<PathBuf> {
        match &*self.root.read() {
            Roots::Shared(path) => Some(path.clone()),
            Roots::Datasets(roots) => roots.get(name).cloned(),
            Roots::Disabled => None,
        }
    }

    fn admissions(&self, id: Uuid) -> &Mutex<Admissions> {
        &self.admissions[usize::from(id.as_bytes()[0]) % self.admissions.len()]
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
    /// The repository (normal or bare), relative to the dataset's Git root.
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
    if repo_path.to_str().is_some_and(|s| {
        s.contains('\\') || s.split('/').any(|part| matches!(part, "" | "." | ".."))
    }) || !repo_path
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err("must be relative to the dataset's Git root, without '.' or '..'");
    }
    Ok(())
}

/// The repository `repo_path` names under `root`: canonical, and inside the root.
fn resolve_repo(root: &FsPath, repo_path: &FsPath) -> Result<PathBuf, String> {
    relative_repo_path(repo_path).map_err(|why| format!("repoPath {why}"))?;
    if fs::canonicalize(root).ok().as_deref() != Some(root) {
        return Err("the configured Git sync root moved or is unavailable".into());
    }
    let repo = fs::canonicalize(root.join(repo_path))
        .map_err(|_| format!("repository {} does not exist", repo_path.display()))?;
    if !repo.starts_with(root) || repo == root {
        return Err(format!(
            "repository {} is outside the git-sync root",
            repo_path.display()
        ));
    }
    // Worktree gitfiles, symlinked Git directories and commondir can
    // otherwise select a repository outside the operator's directory.
    let dot = repo.join(".git");
    let git = match fs::symlink_metadata(&dot) {
        Ok(m) if m.is_dir() => dot,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => repo.clone(),
        _ => return Err("the repository needs a private Git directory".into()),
    };
    if git.join("commondir").exists() {
        return Err("shared Git directories are refused".into());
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
        .route(
            "/api/v1/datasets/{ds}/settings/git-sync",
            get(get_config).put(put_config),
        )
        .route(
            "/api/v1/datasets/{ds}/git-sync/remotes/{remote}/sync",
            post(trigger_sync),
        )
        .route(
            "/api/v1/datasets/{ds}/git-sync/remotes/{remote}/runs/{id}",
            get(get_manual_run),
        )
        .route(
            "/api/v1/datasets/{ds}/git-sync/webhook/{remote}",
            post(inbound_webhook).layer(DefaultBodyLimit::max(MAX_WEBHOOK_BODY_BYTES + 1024)),
        )
}

fn writable(st: &AppState) -> ApiResult<()> {
    if st.read_only {
        return Err(crate::config::Refusal::ServerReadOnly.into());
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
        let Some(root) = st.git_sync.root(&name) else {
            return Err(err_code(
                StatusCode::FORBIDDEN,
                "git-sync-disabled",
                "the operator has not configured a Git sync root for this dataset",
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

#[doc(hidden)]
pub fn submitter() -> Caller {
    Caller::admin(NamedNode::new_unchecked(GIT_IMPORT_SUBMITTER))
}

#[doc(hidden)]
pub fn worker() -> Caller {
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
#[doc(hidden)]
pub fn derived_key(kind: &str, parts: &[&[u8]]) -> String {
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
        if st_clone.git_sync.root(&name_clone).is_none() {
            return Err(err_code(
                StatusCode::FORBIDDEN,
                "git-sync-disabled",
                "Git sync is disabled for this dataset",
            ));
        }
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
        "/api/v1/datasets/{name}/git-sync/remotes/{remote}/runs/{}?ref={}",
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

/// `GET /api/v1/datasets/{ds}/git-sync/remotes/{remote}/runs/{id}?ref=`: a manual sync's run, for the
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
#[doc(hidden)]
pub enum Signed {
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

#[doc(hidden)]
pub fn verify_webhook_signature(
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
    if st.git_sync.root(&name).is_none() {
        return Err(err_code(
            StatusCode::FORBIDDEN,
            "git-sync-disabled",
            "Git sync is disabled for this dataset",
        ));
    }
    let state = Arc::clone(&st);
    let limit_remote = remote.clone();
    let submitted = blocking(move || {
        let id = ds.dataset.dataset_id();
        let mut admissions = state.git_sync.admissions(id).lock();
        let now = Instant::now();
        admissions.recent.retain(|_, times| {
            times.retain(|at| now.duration_since(*at) < WINDOW);
            !times.is_empty()
        });
        let times = admissions.recent.entry((id, limit_remote)).or_default();
        let jobs = ds.dataset.jobs();
        if times.len() >= WEBHOOK_LIMIT {
            return jobs
                .replay_git_import(&submission, &submitter())?
                .ok_or_else(|| {
                    err_code(
                        StatusCode::TOO_MANY_REQUESTS,
                        "webhook-rate-limit",
                        format!(
                            "at most {WEBHOOK_LIMIT} Git sync deliveries per remote per minute"
                        ),
                    )
                });
        }
        let submitted = jobs.submit(&submission, &submitter())?;
        if !submitted.replayed {
            times.push(now);
            coalesce(&ds.dataset)?;
        }
        Ok(submitted)
    })
    .await?;

    if !submitted.replayed {
        st.git_sync.wake.notify_one();
    }
    let location = format!("/api/v1/datasets/{name}/jobs/{}", submitted.run);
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

/// Keep the newest queued webhook for each remote and canonical ref. The
/// ledger orders submissions across restarts and retains cancelled replay keys.
/// Only the Git dispatcher claims these jobs, under the same admission lock.
fn coalesce(ds: &sparkles::Dataset) -> sparkles::Result<()> {
    let jobs = ds.jobs();
    let caller = submitter();
    let filter = sparkles::jobs::ListFilter {
        state: Some(sparkles::jobs::State::Queued),
        ..Default::default()
    };
    let mut seen = HashSet::new();
    let mut cursor = None;
    loop {
        let page = jobs.list_page(&filter, &caller, cursor)?;
        for run in page.runs {
            if run.kind != KIND_GIT_IMPORT || run.principal != GIT_IMPORT_SUBMITTER {
                continue;
            }
            let Some(p) = jobs
                .payload(run.id, &caller)?
                .and_then(|v| serde_json::from_value::<GitImportJobPayload>(v).ok())
            else {
                continue;
            };
            if p.requested_by.is_none() && !seen.insert((p.remote, p.git_ref)) {
                jobs.cancel(run.id, &caller)?;
            }
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok(());
        }
    }
}

/// Claim and run `defs`' runs of `ds` until none is due.
fn drain(st: &Arc<AppState>, name: &str, ds: &sparkles::Dataset, defs: &[String]) {
    let w = worker();
    let mut recovering = true;
    loop {
        if st.phase() != crate::obs::Phase::Ready {
            return;
        }
        let guard = st.git_sync.admissions(ds.dataset_id()).lock();
        if recovering {
            if let Err(e) = coalesce(ds) {
                tracing::warn!(dataset = %name, error = %e, "git sync: could not coalesce queued deliveries");
                return;
            }
            recovering = false;
        }
        let claimed = ds.jobs().claim_with_fence(defs, &w, false, |_, _| {
            if st.phase() != crate::obs::Phase::Ready {
                return Err(sparkles::Error::Cancelled);
            }
            Ok(Some(()))
        });
        drop(guard);
        match claimed {
            Ok(Some(job)) => execute_claimed_job(st, name, ds, job),
            Ok(None) | Err(sparkles::Error::Cancelled) => return,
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
    let Some(root) = st.git_sync.root(name) else {
        return fail_now("Git sync is disabled for this dataset");
    };
    let repo = match resolve_repo(&root, &remote_cfg.repo_path) {
        Ok(r) => r,
        Err(why) => return fail_now(why),
    };

    if remote_cfg.fetch_remote.is_some()
        && let Err(why) = st.outbound.check_enabled()
    {
        return fail_now(why.to_string());
    }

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
        fence_job_lease: true,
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
#[doc(hidden)]
pub fn lease_hook(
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
