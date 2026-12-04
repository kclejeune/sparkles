//! Git export of a Sparkles dataset branch (F25 Phase 2).
//!
//! Exports a branch's history into a standalone Git repository either commit-by-commit
//! ([`GitExportMode::Commits`]) or as a single squashed commit
//! ([`GitExportMode::Squash`]). Each Git commit carries the canonical tree produced by
//! [`crate::git::profile`], deterministic author/committer identity and UTC timestamps
//! derived from the Sparkles commits, RFC 822 commit trailers, and a versioned per-branch
//! bidirectional Sparkles-commit to Git-SHA mapping record (`format_version = 1`).

mod blobs;
#[cfg(unix)]
mod dirfd;
mod git_cmd;
mod history;
mod moveout;
mod publish;
#[cfg(unix)]
mod unix_worktree;
mod worktree_ops;
mod worktree_sync;

#[cfg(test)]
mod test_hooks;
#[cfg(test)]
#[path = "export_tests.rs"]
mod tests;

use blobs::*;
use git_cmd::*;
use history::*;
use publish::*;
use worktree_ops::*;
use worktree_sync::*;

use crate::Dataset;
use crate::branch::{CommitRef, MAIN, NamedCommitRef};
use crate::commit::{CommitInfo, CommitKind, CommitRange, rfc3339_ms};
#[cfg(not(unix))]
use crate::git::profile::open_regular_file_no_symlink;
use crate::git::profile::{
    CanonicalSyntax, DEFAULT_MAX_MANIFEST_BYTES, GRAPHS_DIR, MANIFEST_FORMAT_VERSION,
    MANIFEST_REL_PATH, METADATA_DIR, WriteOptions, check_dest_file_not_symlink, effective_parent,
    ensure_child_dir_no_symlink, ensure_dir_no_symlink, normalize_dir_for_lstat,
    read_bounded_regular_file, reject_duplicate_json_keys, resolve_safe_path,
    resolve_safe_path_allow_leaf_symlink, sanitize_slug, sha256_hex, validate_relative_path,
    verify_existing_dir_no_symlink, verify_no_symlink_components, write_snapshot_git_tree_tracked,
};
use crate::git::{GitError, GitResult};
use crate::history::{At, HistoryOptions};
use crate::store::{BranchCommit, Snapshot, Store};
use serde::{Deserialize, Serialize};
use sparkles_core::jobs::Sha256Stream;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use uuid::Uuid;

/// Supported format version of the bidirectional commit mapping record.
pub const MAPPING_FORMAT_VERSION: u32 = 1;
/// Supported format version of crash-recoverable pending publication journals
/// (versioned independently of [`MAPPING_FORMAT_VERSION`]).
const PENDING_PUBLICATION_FORMAT_VERSION: u32 = 5;
/// Prefix written inside `.git/index.lock` to prove Sparkles ownership during crash recovery.
const INDEX_LOCK_PREFIX: &str = "sparkles-git-index-lock-v1:";
/// Stable profile identifier recorded in the mapping file.
pub const MAPPING_PROFILE_NAME: &str = "sparkles-git-mapping-v1";
/// Default maximum size of a bidirectional commit mapping file in bytes (16 MiB).
pub const DEFAULT_MAX_MAPPING_BYTES: u64 = DEFAULT_MAX_MANIFEST_BYTES;
/// Directory inside `.git/` where Sparkles export metadata and locks live.
pub const DEFAULT_SPARKLES_GIT_SUBDIR: &str = "sparkles";
/// Directory inside `.git/sparkles/` holding per-branch bidirectional mapping files.
pub const DEFAULT_MAPPINGS_SUBDIR: &str = "mappings";
/// Directory inside `.git/sparkles/` holding crash-recoverable pending publication journals.
const DEFAULT_PENDING_SUBDIR: &str = "pending";
/// Directory inside `.git/sparkles/` holding isolated staging directories and temp indexes.
const DEFAULT_STAGING_SUBDIR: &str = "staging";

const GIT_ENV_SCRUB: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_SUPER_PREFIX",
    "GIT_PREFIX",
    "GIT_CEILING_DIRECTORIES",
];

const GIT_IN_PROGRESS_MARKERS: &[&str] = &[
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_LOG",
    "rebase-merge",
    "rebase-apply",
    "sequencer",
];

/// How Sparkles commits are mapped onto Git commits during export.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GitExportMode {
    /// Replay each Sparkles commit in chronological order as its own Git commit.
    #[default]
    Commits,
    /// Write a single Git commit representing the target Sparkles commit (default: head).
    Squash,
}

impl GitExportMode {
    pub fn as_str(self) -> &'static str {
        match self {
            GitExportMode::Commits => "commits",
            GitExportMode::Squash => "squash",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "commits" | "per-commit" | "per_commit" | "replay" => Some(GitExportMode::Commits),
            "squash" | "squashed" => Some(GitExportMode::Squash),
            _ => None,
        }
    }
}

/// Options for [`export_branch_to_git`] and [`Dataset::export_git`].
#[derive(Clone, Debug)]
pub struct GitExportOptions {
    /// Sparkles branch to export (`None`: this dataset's own branch, typically `main`).
    pub branch: Option<String>,
    /// Target Git branch name (`None`: defaults to the Sparkles branch name).
    pub git_branch: Option<String>,
    /// Per-commit replay or squashed single-commit export.
    pub mode: GitExportMode,
    /// Canonical RDF syntax for per-graph files (`turtle` or `nquads`).
    pub syntax: CanonicalSyntax,
    /// Optional lowest Sparkles commit `seq` (inclusive) to export.
    pub from_seq: Option<u64>,
    /// Optional highest Sparkles commit `seq` (inclusive) to export (default: branch head).
    pub to_seq: Option<u64>,
    /// Include an unannotated empty root `Create` commit 0 even when later commits exist
    /// (default: `false`).
    pub include_empty_root: bool,
    /// Fallback Git author/committer name when a Sparkles commit records no author.
    pub default_author_name: String,
    /// Fallback Git author/committer email when a Sparkles commit has no email address.
    pub default_author_email: String,
    /// Optional commit message override for [`GitExportMode::Squash`].
    pub squash_message: Option<String>,
    /// Extra RFC 822 commit trailers (`(key, value)`) appended to every exported Git commit.
    /// Keys starting with `Sparkles-` (case-insensitive) are reserved and rejected.
    pub extra_trailers: Vec<(String, String)>,
    /// Override location for the versioned bidirectional mapping file. When `None`, stored
    /// per Git branch at `<git-dir>/sparkles/mappings/<slug>-<hash16>.json`.
    pub mapping_path: Option<PathBuf>,
    /// Additional prefixes merged into the canonical profile's prefix table.
    pub extra_prefixes: BTreeMap<String, String>,
    /// Maximum serialized size of the bidirectional commit mapping file in bytes.
    pub max_mapping_bytes: u64,
}

impl Default for GitExportOptions {
    fn default() -> Self {
        Self {
            branch: None,
            git_branch: None,
            mode: GitExportMode::Commits,
            syntax: CanonicalSyntax::Turtle,
            from_seq: None,
            to_seq: None,
            include_empty_root: false,
            default_author_name: "Sparkles".to_string(),
            default_author_email: "sparkles@localhost".to_string(),
            squash_message: None,
            extra_trailers: Vec::new(),
            mapping_path: None,
            extra_prefixes: BTreeMap::new(),
            max_mapping_bytes: DEFAULT_MAX_MAPPING_BYTES,
        }
    }
}

/// One bidirectional entry linking a Sparkles commit to a Git commit SHA.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitMappingEntry {
    pub sparkles_branch_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sparkles_branch: Option<String>,
    pub sparkles_seq: u64,
    pub git_sha: String,
    pub mode: GitExportMode,
    pub timestamp_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub squashed_from: Option<u64>,
}

/// Versioned bidirectional mapping between Sparkles commits and Git commit SHAs for one
/// exported Git branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitMapping {
    pub format_version: u32,
    pub profile: String,
    pub dataset_id: Uuid,
    pub branch: String,
    pub branch_id: Uuid,
    pub git_branch: String,
    pub syntax: CanonicalSyntax,
    pub entries: Vec<CommitMappingEntry>,
}

impl CommitMapping {
    /// Look up the Git commit SHA produced for `(branch_id, seq)`.
    pub fn git_sha(&self, branch_id: Uuid, seq: u64) -> Option<&str> {
        self.entries
            .iter()
            .rev()
            .find(|e| e.sparkles_branch_id == branch_id && e.sparkles_seq == seq)
            .map(|e| e.git_sha.as_str())
    }

    /// Look up the Git commit SHA for a Sparkles commit `seq` regardless of branch UUID
    /// (convenient when querying a single exported linear branch).
    pub fn git_sha_for_seq(&self, seq: u64) -> Option<&str> {
        self.entries
            .iter()
            .rev()
            .find(|e| e.sparkles_seq == seq)
            .map(|e| e.git_sha.as_str())
    }

    /// Look up the Sparkles commit entry corresponding to `git_sha`.
    pub fn sparkles_commit(&self, git_sha: &str) -> Option<&CommitMappingEntry> {
        let needle = git_sha.trim();
        self.entries
            .iter()
            .find(|e| e.git_sha.eq_ignore_ascii_case(needle))
    }

    /// Read and validate a versioned mapping file using [`DEFAULT_MAX_MAPPING_BYTES`],
    /// refusing unknown `format_version` with [`GitError::UnsupportedFormatVersion`],
    /// symlinks/non-regular files with [`GitError::UnsafePath`], and duplicate JSON keys
    /// with [`GitError::InvalidMapping`].
    pub fn read(path: &Path) -> GitResult<Self> {
        Self::read_with_max_bytes(path, DEFAULT_MAX_MAPPING_BYTES)
    }

    /// Read and validate a versioned mapping file with an explicit byte ceiling.
    pub fn read_with_max_bytes(path: &Path, max_bytes: u64) -> GitResult<Self> {
        let parent = effective_parent(path)?;
        verify_existing_dir_no_symlink(&parent, &parent.display().to_string())?;
        let file_name = path.file_name().ok_or_else(|| GitError::UnsafePath {
            path: path.display().to_string(),
            reason: "mapping path must name a file".into(),
        })?;
        let clean_path = parent.join(file_name);
        let label = clean_path.display().to_string();
        let bytes = read_bounded_regular_file(&clean_path, &label, max_bytes)?;
        parse_and_validate_mapping(&bytes, &label)
    }

    /// Serialize this mapping to deterministic JSON bytes and verify it fits within
    /// `max_bytes`.
    pub(crate) fn serialize_bounded(&self, max_bytes: u64) -> GitResult<Vec<u8>> {
        let mut bytes = serde_json::to_vec_pretty(self)
            .map_err(|e| GitError::InvalidMapping(format!("failed to serialize mapping: {e}")))?;
        bytes.push(b'\n');
        if bytes.len() as u64 > max_bytes {
            return Err(GitError::InvalidMapping(format!(
                "commit mapping ({} bytes) exceeds maximum mapping size ({max_bytes} bytes)",
                bytes.len()
            )));
        }
        Ok(bytes)
    }

    /// Persist this mapping file atomically with deterministic formatting via an
    /// exclusively created temp file, enforcing [`DEFAULT_MAX_MAPPING_BYTES`] and rejecting
    /// symlinked parents or targets.
    pub fn write(&self, path: &Path) -> GitResult<()> {
        self.write_with_max_bytes(path, DEFAULT_MAX_MAPPING_BYTES)
    }

    /// Persist this mapping file atomically with an explicit byte ceiling.
    pub fn write_with_max_bytes(&self, path: &Path, max_bytes: u64) -> GitResult<()> {
        let bytes = self.serialize_bounded(max_bytes)?;
        let parent = effective_parent(path)?;
        ensure_dir_no_symlink(&parent)?;
        write_publication_file(path, &bytes)
    }
}

/// Convenience helper for building a [`CommitRef`] from a mapping entry.
impl CommitMappingEntry {
    pub fn commit_ref(&self) -> CommitRef {
        CommitRef {
            branch_id: self.sparkles_branch_id,
            seq: self.sparkles_seq,
        }
    }
}

/// Summary returned after exporting a Sparkles branch to Git.
#[derive(Clone, Debug, Serialize)]
pub struct GitExportReport {
    pub repo_dir: PathBuf,
    pub mapping_path: PathBuf,
    pub dataset_id: Uuid,
    pub branch: String,
    pub branch_id: Uuid,
    pub git_branch: String,
    pub mode: GitExportMode,
    pub syntax: CanonicalSyntax,
    /// Number of newly created Git commits in this run.
    pub commits_exported: usize,
    /// Number of already-mapped prefix commits skipped during incremental continuation.
    pub commits_skipped: usize,
    /// Resulting Git HEAD SHA of `git_branch`.
    pub head_git_sha: String,
    /// Full bidirectional commit mapping record.
    pub mapping: CommitMapping,
}

/// Return the default per-branch mapping path
/// (`<git-dir>/sparkles/mappings/<slug>-<hash16>.json`) for `git_branch` in `repo_dir`.
pub fn default_mapping_path(repo_dir: &Path, git_branch: &str) -> GitResult<PathBuf> {
    validate_git_branch_name(git_branch)?;
    let git_dir = resolve_exact_git_dir(repo_dir)?;
    let slug = sanitize_slug(git_branch);
    let hash = sha256_hex(git_branch.as_bytes());
    Ok(git_dir
        .join(DEFAULT_SPARKLES_GIT_SUBDIR)
        .join(DEFAULT_MAPPINGS_SUBDIR)
        .join(format!("{slug}-{}.json", &hash[..16])))
}

/// Parse and strictly validate a mapping JSON payload.
pub(crate) fn parse_and_validate_mapping(
    bytes: &[u8],
    file_label: &str,
) -> GitResult<CommitMapping> {
    reject_duplicate_json_keys(bytes)
        .map_err(|e| GitError::InvalidMapping(format!("malformed JSON: {e}")))?;

    let raw: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|e| GitError::InvalidMapping(format!("malformed JSON: {e}")))?;
    let obj = raw
        .as_object()
        .ok_or_else(|| GitError::InvalidMapping("mapping root must be a JSON object".into()))?;
    let version_val = obj
        .get("format_version")
        .ok_or_else(|| GitError::InvalidMapping("missing required field format_version".into()))?;
    let found_u64 = version_val.as_u64().ok_or_else(|| {
        GitError::InvalidMapping("format_version must be a non-negative integer".into())
    })?;
    let found = u32::try_from(found_u64).unwrap_or(u32::MAX);
    if found != MAPPING_FORMAT_VERSION {
        return Err(GitError::UnsupportedFormatVersion {
            file: file_label.to_string(),
            found,
            supported: MAPPING_FORMAT_VERSION,
        });
    }

    let mapping: CommitMapping = serde_json::from_value(raw)
        .map_err(|e| GitError::InvalidMapping(format!("invalid mapping fields: {e}")))?;
    if mapping.profile != MAPPING_PROFILE_NAME {
        return Err(GitError::InvalidMapping(format!(
            "unsupported mapping profile {:?}; expected {:?}",
            mapping.profile, MAPPING_PROFILE_NAME
        )));
    }
    validate_git_branch_name(&mapping.git_branch)?;

    let mut seen_shas: HashSet<String> = HashSet::new();
    let mut seen_commits: HashSet<(Uuid, u64)> = HashSet::new();
    for entry in &mapping.entries {
        if !is_git_sha(&entry.git_sha) {
            return Err(GitError::InvalidMapping(format!(
                "invalid git_sha {:?} for commit {}",
                entry.git_sha, entry.sparkles_seq
            )));
        }
        let lower_sha = entry.git_sha.to_ascii_lowercase();
        if !seen_shas.insert(lower_sha) {
            return Err(GitError::InvalidMapping(format!(
                "duplicate git_sha {:?} in mapping",
                entry.git_sha
            )));
        }
        if !seen_commits.insert((entry.sparkles_branch_id, entry.sparkles_seq)) {
            return Err(GitError::InvalidMapping(format!(
                "duplicate sparkles commit ({}, {}) in commit mapping",
                entry.sparkles_branch_id, entry.sparkles_seq
            )));
        }
    }

    Ok(mapping)
}

fn is_git_sha(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

enum PinnedBranchStore<'a> {
    Borrowed(&'a Store),
    Branch(crate::store::BranchStore<'a>),
}

impl PinnedBranchStore<'_> {
    fn as_store(&self) -> &Store {
        match self {
            PinnedBranchStore::Borrowed(s) => s,
            PinnedBranchStore::Branch(b) => b,
        }
    }
}

/// Export a Sparkles dataset branch to a standalone Git repository at `repo_dir`.
pub fn export_branch_to_git(
    dataset: &Dataset,
    repo_dir: &Path,
    options: &GitExportOptions,
) -> GitResult<GitExportReport> {
    export_branch_to_git_checked(dataset, repo_dir, options, |_, _, _| Ok(()))
}

/// Check the pinned export range before creating or modifying the Git repository.
#[doc(hidden)]
pub fn export_branch_to_git_checked(
    dataset: &Dataset,
    repo_dir: &Path,
    options: &GitExportOptions,
    check: impl FnOnce(&Store, &Store, std::ops::RangeInclusive<u64>) -> crate::Result<()>,
) -> GitResult<GitExportReport> {
    validate_extra_trailers(&options.extra_trailers)?;

    // Resolve the owning store and pin the exact branch store & UUID so branch deletion,
    // rename, or name reuse cannot silently redirect export to another branch.
    let owner_state = if dataset.store().is_branch() {
        let own_branch = dataset.store().branch_name();
        let own_id = dataset.store().branch_id();
        let state = dataset.owner_state().ok_or_else(|| {
            GitError::Store(crate::Error::invalid(
                "cannot export from a branch handle whose owning dataset is no longer open; \
                 call export_git on the owning dataset with GitExportOptions::branch",
            ))
        })?;
        // Require the handle's bound UUID to still be listed; never fall back to the old
        // branch name after deletion/recreation.
        let live_name = state
            .store
            .listed_branch_name(own_id, &crate::guard::WriteOptions::default())?
            .ok_or_else(|| {
                GitError::Store(crate::Error::invalid(format!(
                    "branch {own_branch:?} ({own_id}) no longer exists"
                )))
            })?;
        if let Some(requested) = options.branch.as_deref()
            && requested != live_name
        {
            return Err(GitError::Store(crate::Error::invalid(format!(
                "cannot export branch {requested:?} from a handle bound to branch {live_name:?}"
            ))));
        }
        Some((state, live_name))
    } else {
        None
    };

    let (store, pinned_store, target_branch): (&Store, PinnedBranchStore<'_>, String) =
        match &owner_state {
            Some((state, live_name)) => (
                &state.store,
                PinnedBranchStore::Borrowed(dataset.store()),
                live_name.clone(),
            ),
            None => {
                let b = options
                    .branch
                    .clone()
                    .unwrap_or_else(|| dataset.store().branch_name());
                let pinned = match dataset.store().branch(&b) {
                    Ok(bs) => PinnedBranchStore::Branch(bs),
                    Err(_) if b == MAIN => PinnedBranchStore::Borrowed(dataset.store()),
                    Err(e) => return Err(GitError::Store(e)),
                };
                (dataset.store(), pinned, b)
            }
        };

    let git_branch = options
        .git_branch
        .clone()
        .unwrap_or_else(|| target_branch.clone());
    validate_git_branch_name(&git_branch)?;

    // Gather target branch identity, prefixes, and validated commit range in ascending order
    // strictly from the pinned branch store.
    let BranchHistory {
        dataset_id,
        branch_id,
        prefixes: branch_prefixes,
        mut commits,
        dropped_empty_root,
    } = collect_branch_history(store, &pinned_store, &target_branch, options)?;

    if commits.is_empty() {
        return Err(GitError::HistoryUnavailable(format!(
            "no commits matched export range on branch {target_branch:?}"
        )));
    }
    let last = commits.last().expect("non-empty export").commit.seq;
    let first = match options.mode {
        GitExportMode::Commits => commits[0].commit.seq,
        GitExportMode::Squash => last,
    };
    check(store, pinned_store.as_store(), first..=last)?;

    // Ensure `repo_dir` is a safe standalone non-bare Git repository root (never hijacking
    // an enclosing ancestor repo, linked worktree, bare repo, or symlink).
    let (clean_repo, git_dir) = ensure_standalone_git_repo(repo_dir, &git_branch)?;
    #[cfg(not(unix))]
    for dir in [&clean_repo, &git_dir] {
        checkout_sync_dir(dir).map_err(|e| GitError::io(dir, e))?;
    }
    let canon_repo = fs::canonicalize(&clean_repo).map_err(|e| GitError::io(&clean_repo, e))?;

    // Serialize concurrent exports to the same repository.
    let _repo_lock = acquire_export_lock(&git_dir)?;

    // Refuse any in-progress Git merge/rebase/cherry-pick/revert/bisect before touching
    // pending recovery or refs.
    ensure_no_in_progress_git_op(&git_dir)?;

    let ref_name = format!("refs/heads/{git_branch}");
    let pending_path = pending_publication_path(&git_dir, &git_branch)?;

    let custom_mapping = options.mapping_path.is_some();
    let slug = sanitize_slug(&git_branch);
    let hash = sha256_hex(git_branch.as_bytes());
    let default_mapping = git_dir
        .join(DEFAULT_SPARKLES_GIT_SUBDIR)
        .join(DEFAULT_MAPPINGS_SUBDIR)
        .join(format!("{slug}-{}.json", &hash[..16]));
    let (mapping_path, mapping_sync_base) =
        resolve_mapping_path_readonly(options.mapping_path.as_deref().unwrap_or(&default_mapping))?;
    validate_mapping_destination_no_overlap(
        &mapping_path,
        &canon_repo,
        &git_dir,
        &pending_path,
        custom_mapping,
    )?;

    // Refuse if `mapping_path` aliases any file currently tracked on `HEAD` BEFORE creating
    // directories, running recovery, or publishing commits.
    let initial_head = git_rev_parse_opt(&clean_repo, "HEAD")?;
    let initial_tracked = list_tracked_paths_in_commit(&clean_repo, initial_head.as_deref())?;
    ensure_mapping_not_tracked(&mapping_path, &canon_repo, &initial_tracked)?;

    // Refuse if another branch has an unreconciled interrupted publication pending.
    ensure_no_other_pending_publications(&git_dir, &pending_path)?;

    // Reconcile any interrupted previous publication on this branch before checking clean
    // repository state, so a failure on either side of `git update-ref` or mid-checkout
    // recovers cleanly without manual resets or duplicate commits.
    reconcile_pending_publication(ReconcilePendingRequest {
        clean_repo: &clean_repo,
        canon_repo: &canon_repo,
        git_dir: &git_dir,
        pending_path: &pending_path,
        mapping_path: &mapping_path,
        ref_name: &ref_name,
        git_branch: &git_branch,
        dataset_id,
        branch_id,
        syntax: options.syntax,
        max_mapping_bytes: options.max_mapping_bytes,
    })?;

    // Refuse if the Git index has pre-existing staged changes or dirty tracked files so we
    // never clobber local work.
    ensure_clean_git_state(&clean_repo, &git_dir)?;

    #[cfg(test)]
    test_hooks::after_clean_check(&clean_repo);

    // Inspect target Git branch tip and existing mapping BEFORE mutating anything.
    let branch_head = git_rev_parse_opt(&clean_repo, &ref_name)?;
    let mapping_exists = match fs::symlink_metadata(&mapping_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(GitError::UnsafePath {
                    path: mapping_path.display().to_string(),
                    reason: "mapping path must not be a symlink".into(),
                });
            }
            if !meta.file_type().is_file() {
                return Err(GitError::UnsafePath {
                    path: mapping_path.display().to_string(),
                    reason: "mapping path must be a regular file".into(),
                });
            }
            true
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(GitError::io(&mapping_path, e)),
    };

    let (mut entries, mut skipped, squash_already_up_to_date) = validate_continuation(
        ContinuationRequest {
            repo_dir: &clean_repo,
            ref_name: &ref_name,
            branch_head: branch_head.as_deref(),
            mapping_path: &mapping_path,
            mapping_exists,
            dataset_id,
            branch_id,
            git_branch: &git_branch,
            options,
        },
        &mut commits,
        dropped_empty_root,
    )?;

    // Populate change-log metadata (author, message) ONLY for commits that will actually be
    // exported. Propagate segment/record read failures BEFORE publishing any Git commit so
    // damaged change logs never silently erase branch authors.
    match options.mode {
        GitExportMode::Commits => {
            if skipped < commits.len() {
                populate_changelog_metadata(store, &mut commits[skipped..])?;
            }
        }
        GitExportMode::Squash => {
            if !squash_already_up_to_date {
                let last_idx = commits.len() - 1;
                populate_changelog_metadata(store, &mut commits[last_idx..])?;
            }
        }
    }

    let write_opts = WriteOptions {
        syntax: options.syntax,
        extra_prefixes: options.extra_prefixes.clone(),
        prune_stale_graphs: true,
        ..WriteOptions::default()
    };

    let mut current_ref_sha = branch_head;
    let mut exported_count = 0usize;

    match options.mode {
        GitExportMode::Commits => {
            for item in commits.iter().skip(skipped) {
                let snap = snapshot_for_commit(store, &pinned_store, &target_branch, item)?;
                let message = build_commit_message(CommitMessageInput {
                    dataset_id,
                    target_branch: &target_branch,
                    branch_id,
                    item,
                    mode: GitExportMode::Commits,
                    squash_message: None,
                    squashed_from: None,
                    extra_trailers: &options.extra_trailers,
                });
                let (author_name, author_email) = resolve_author(
                    item.author.as_deref(),
                    &options.default_author_name,
                    &options.default_author_email,
                );

                let (new_sha, entry) = build_and_publish_commit(PublishCommitRequest {
                    clean_repo: &clean_repo,
                    canon_repo: &canon_repo,
                    git_dir: &git_dir,
                    ref_name: &ref_name,
                    git_branch: &git_branch,
                    old_ref_sha: current_ref_sha.as_deref(),
                    snapshot: snap.as_ref(),
                    branch_prefixes: &branch_prefixes,
                    write_opts: &write_opts,
                    message: &message,
                    author_name: &author_name,
                    author_email: &author_email,
                    timestamp_ms: item.commit.timestamp_ms,
                    entry_template: CommitMappingEntry {
                        sparkles_branch_id: item.branch_id,
                        sparkles_branch: item.branch.clone(),
                        sparkles_seq: item.commit.seq,
                        git_sha: String::new(),
                        mode: GitExportMode::Commits,
                        timestamp_ms: item.commit.timestamp_ms,
                        squashed_from: None,
                    },
                    prior_entries: &entries,
                    dataset_id,
                    target_branch: &target_branch,
                    branch_id,
                    syntax: options.syntax,
                    max_mapping_bytes: options.max_mapping_bytes,
                    mapping_path: &mapping_path,
                    mapping_sync_base: &mapping_sync_base,
                    pending_path: &pending_path,
                })?;
                entries.push(entry);
                current_ref_sha = Some(new_sha);
                exported_count += 1;
            }
        }
        GitExportMode::Squash => {
            if !squash_already_up_to_date {
                let head_item = commits.last().expect("commits non-empty");
                let first_seq = commits.first().expect("commits non-empty").commit.seq;
                let squashed_from = (commits.len() > 1).then_some(first_seq);

                let snap = snapshot_for_commit(store, &pinned_store, &target_branch, head_item)?;
                let message = build_commit_message(CommitMessageInput {
                    dataset_id,
                    target_branch: &target_branch,
                    branch_id,
                    item: head_item,
                    mode: GitExportMode::Squash,
                    squash_message: options.squash_message.as_deref(),
                    squashed_from,
                    extra_trailers: &options.extra_trailers,
                });
                let (author_name, author_email) = resolve_author(
                    head_item.author.as_deref(),
                    &options.default_author_name,
                    &options.default_author_email,
                );

                let (_, entry) = build_and_publish_commit(PublishCommitRequest {
                    clean_repo: &clean_repo,
                    canon_repo: &canon_repo,
                    git_dir: &git_dir,
                    ref_name: &ref_name,
                    git_branch: &git_branch,
                    old_ref_sha: current_ref_sha.as_deref(),
                    snapshot: snap.as_ref(),
                    branch_prefixes: &branch_prefixes,
                    write_opts: &write_opts,
                    message: &message,
                    author_name: &author_name,
                    author_email: &author_email,
                    timestamp_ms: head_item.commit.timestamp_ms,
                    entry_template: CommitMappingEntry {
                        sparkles_branch_id: head_item.branch_id,
                        sparkles_branch: head_item.branch.clone(),
                        sparkles_seq: head_item.commit.seq,
                        git_sha: String::new(),
                        mode: GitExportMode::Squash,
                        timestamp_ms: head_item.commit.timestamp_ms,
                        squashed_from,
                    },
                    prior_entries: &entries,
                    dataset_id,
                    target_branch: &target_branch,
                    branch_id,
                    syntax: options.syntax,
                    max_mapping_bytes: options.max_mapping_bytes,
                    mapping_path: &mapping_path,
                    mapping_sync_base: &mapping_sync_base,
                    pending_path: &pending_path,
                })?;
                entries.push(entry);
                exported_count = 1;
                skipped = 0;
            }
        }
    }

    let head_git_sha = entries
        .last()
        .map(|e| e.git_sha.clone())
        .ok_or_else(|| GitError::HistoryUnavailable("no commits were exported".into()))?;

    // Even when up to date (0 new commits), ensure `HEAD`, `.git/index`, and the working
    // tree are checked out to `git_branch` byte-exact without `.gitattributes` filters,
    // using a crash-recoverable pending journal whenever a branch switch is needed.
    if exported_count == 0 {
        let prev_head = git_rev_parse_opt(&clean_repo, "HEAD")?;
        let prev_head_ref = git_symbolic_ref_opt(&clean_repo);
        let already_on_target = prev_head_ref.as_deref() == Some(ref_name.as_str())
            && prev_head
                .as_deref()
                .is_some_and(|h| h.eq_ignore_ascii_case(&head_git_sha));
        if !already_on_target {
            // Verify `mapping_path` aliases neither the currently checked-out branch's
            // tracked files (which the switch would unlink) nor the target commit's files.
            let old_tracked = list_tracked_paths_in_commit(&clean_repo, prev_head.as_deref())?;
            let target_tracked = list_tracked_paths_in_commit(&clean_repo, Some(&head_git_sha))?;
            ensure_mapping_not_tracked(&mapping_path, &canon_repo, &old_tracked)?;
            ensure_mapping_not_tracked(&mapping_path, &canon_repo, &target_tracked)?;
            ensure_clean_git_state(&clean_repo, &git_dir)?;
            let lock_token = Uuid::new_v4().to_string();
            let pending = PendingPublication {
                format_version: PENDING_PUBLICATION_FORMAT_VERSION,
                index_lock_token: lock_token.clone(),
                mapping_path: mapping_path.clone(),
                mapping_sync_base: mapping_sync_base.clone(),
                ref_name: ref_name.clone(),
                old_ref_sha: Some(head_git_sha.clone()),
                prev_checkout_sha: prev_head.clone(),
                prev_head_ref: prev_head_ref.clone(),
                new_commit_sha: head_git_sha.clone(),
                mapping: None,
            };
            let pending_bytes = serialize_pending_bounded(&pending, options.max_mapping_bytes)?;
            write_pending_publication(&pending_path, &pending_bytes, &canon_repo)?;
            #[cfg(test)]
            test_hooks::during_worktree_sync(&clean_repo)?;
            sync_worktree_to_commit_no_filters(WorktreeSyncRequest {
                clean_repo: &clean_repo,
                git_dir: &git_dir,
                git_branch: &git_branch,
                previous_commit_sha: prev_head.as_deref(),
                prev_head_ref: prev_head_ref.as_deref(),
                commit_sha: &head_git_sha,
                lock_token: &lock_token,
                mode: SyncMode::Normal,
            })?;
            remove_pending_file(&pending_path)?;
        }
    }

    let mapping = CommitMapping {
        format_version: MAPPING_FORMAT_VERSION,
        profile: MAPPING_PROFILE_NAME.to_string(),
        dataset_id,
        branch: target_branch.clone(),
        branch_id,
        git_branch: git_branch.clone(),
        syntax: options.syntax,
        entries,
    };

    Ok(GitExportReport {
        repo_dir: clean_repo,
        mapping_path,
        dataset_id,
        branch: target_branch,
        branch_id,
        git_branch,
        mode: options.mode,
        syntax: options.syntax,
        commits_exported: exported_count,
        commits_skipped: skipped,
        head_git_sha,
        mapping,
    })
}
